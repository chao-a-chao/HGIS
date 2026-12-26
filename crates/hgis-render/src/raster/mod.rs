//! 栅格渲染（T0035/T1016）：纹理上传、mipmap、拉伸/分类/唯一值/RGB 栅格符号、按需瓦片加载。
//!
//! 设计口径见 `docs/25-栅格渲染口径.md`：
//!
//! - [`stretch`]：值域 [`ValueRange`]、拉伸 [`Stretch`]（线性/最小最大/均衡/标准差/百分比截断）、
//!   色带 [`ColorRamp`] 与 256 级 RGBA8 查找表 [`StretchLut`]（CPU 侧纯计算，可单测）；
//! - [`raster_symbol`]：栅格符号规格 [`RasterSymbolSpec`]（可序列化）、样本统计/直方图
//!   [`RasterSampleStats`]、分类 [`RasterClassification`]、唯一值 [`UniqueValuesSpec`] 与
//!   RGB 映射 [`RgbMapping`] 的纯 CPU 解析；
//! - [`tile`]：波段组合 [`BandCombination`]（单波段 LUT 上色 / RGB 真彩色直通）、样本归一化为
//!   RGBA8 [`TileImage`]、缓存键 [`RasterTileKey`] 与按字节计费的 LRU [`TileImageLru`]；
//! - [`source`]：层级元数据 [`RasterLevel`]、按需读取抽象 [`RasterTileSource`]（[`GeoTiff`] 直接实现）、
//!   程序化合成源 [`SyntheticRasterSource`]（测试/基准）；
//! - [`renderer`]：[`RasterRenderer`]（栅格绘制管线 + mipmap 生成管线 + 动态顶点缓冲）；
//! - [`manager`]：[`RasterLayer`] / [`RasterConfig`] / [`RasterManager`]：按缩放选层、视口瓦片按需
//!   加载（每帧上传预算 + 预取）、CPU/GPU 字节预算淘汰、样式切换只重写 1 KiB LUT。
//!
//! 坐标与数据流：瓦片纹理按层级像素网格划分（默认 512×512 像素），像素值按图层固定的
//! [`ValueRange`] 归一化为 RGBA8（A 为 NoData 掩膜）；片元着色器按归一化值查 LUT 得到颜色，
//! 四边形顶点由 CPU 用 f64 相机变换投影到屏幕像素（支持旋转相机）。
//! 仅支持北朝上（无旋转/斜切地理变换）栅格；重投影由后续 T1072 warp mesh 处理。

pub mod manager;
pub mod raster_symbol;
pub mod renderer;
pub mod source;
pub mod stretch;
pub mod tile;

#[cfg(test)]
mod raster_symbol_tests;
#[cfg(test)]
mod tests;

pub use manager::{
    DEFAULT_TILE_SIZE, RasterConfig, RasterLayer, RasterLayerStats, RasterManager, RasterStats,
};
pub use raster_symbol::{
    ClassificationMethod, ClassificationSpec, RasterClass, RasterClassification, RasterHistogram,
    RasterSampleStats, RasterSymbolSpec, ResolvedRasterSymbol, RgbMapping, StretchMethod,
    UniqueValueEntry, UniqueValuesSpec,
};
pub use renderer::RasterRenderer;
pub use source::{RasterLevel, RasterTileSource, SyntheticRasterSource};
pub use stretch::{ColorRamp, RampStop, Stretch, StretchLut, ValueRange};
pub use tile::{BandCombination, RasterTileKey, TileImage, TileImageLru};

use hgis_core::{HgisError, Result};
use hgis_data::RasterDataType;

/// 栅格采样过滤方式（缩小时的纹理过滤；mipmap 始终启用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RasterFilter {
    /// 最近邻（分类数据/保持像元边界清晰）。
    Nearest,
    /// 线性过滤（连续数据/平滑显示）。
    Linear,
}

/// 栅格图层显示样式：波段组合、归一化值域、拉伸、色带、颜色表、不透明度与过滤方式。
///
/// 拉伸/色带/颜色表变化只需重建 LUT（256×4 字节）并写回 256×1 纹理；波段组合或值域变化会
/// 改变瓦片纹理内容，管理器会失效该图层的瓦片缓存并重新加载。
#[derive(Debug, Clone, PartialEq)]
pub struct RasterStyle {
    /// 波段组合（单波段 LUT 上色或 RGB 真彩色直通）。
    pub bands: BandCombination,
    /// 样本归一化值域（必须与拉伸无关地保持稳定，否则切换拉伸需重传瓦片）。
    pub value_range: ValueRange,
    /// 拉伸方式。
    pub stretch: Stretch,
    /// 色带。
    pub ramp: ColorRamp,
    /// 可选颜色查找表覆盖（分类/唯一值符号解析结果）；`Some` 时构建 LUT 直接使用它。
    pub color_table: Option<StretchLut>,
    /// 图层不透明度（`0..=1`）。
    pub opacity: f32,
    /// 纹理过滤方式。
    pub filter: RasterFilter,
}

impl RasterStyle {
    /// 默认样式：单波段 0、数据类型全域值域、全域线性拉伸、指定色带、不透明、线性过滤。
    pub fn new(data_type: RasterDataType, ramp: ColorRamp) -> Self {
        let value_range = ValueRange::full(data_type);
        let stretch = Stretch::Linear {
            min: value_range.min,
            max: value_range.max,
        };
        Self {
            bands: BandCombination::Single(0),
            value_range,
            stretch,
            ramp,
            color_table: None,
            opacity: 1.0,
            filter: RasterFilter::Linear,
        }
    }

    /// 设置波段组合。
    pub fn with_bands(mut self, bands: BandCombination) -> Self {
        self.bands = bands;
        self
    }

    /// 设置归一化值域（同时把默认线性拉伸范围设为该值域，除非已单独设置拉伸）。
    pub fn with_value_range(mut self, value_range: ValueRange) -> Self {
        self.value_range = value_range;
        self.stretch = Stretch::Linear {
            min: value_range.min,
            max: value_range.max,
        };
        self
    }

    /// 设置拉伸方式。
    pub fn with_stretch(mut self, stretch: Stretch) -> Self {
        self.stretch = stretch;
        self
    }

    /// 设置色带。
    pub fn with_ramp(mut self, ramp: ColorRamp) -> Self {
        self.ramp = ramp;
        self
    }

    /// 设置颜色表覆盖（分类/唯一值符号的 LUT）。只影响 LUT，不改变 `value_range` 归一化口径。
    pub fn with_color_table(mut self, lut: StretchLut) -> Self {
        self.color_table = Some(lut);
        self
    }

    /// 用样本统计量解析拉伸方式并设置 `stretch`（只改变 LUT 输入，`value_range` 保持不变）。
    pub fn with_stretch_method(
        mut self,
        method: raster_symbol::StretchMethod,
        stats: &raster_symbol::RasterSampleStats,
    ) -> Result<Self> {
        self.stretch = method.resolve(stats)?;
        Ok(self)
    }

    /// 设置不透明度（`0..=1`，越界在 [`RasterStyle::validate`] 报错）。
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// 设置纹理过滤方式。
    pub fn with_filter(mut self, filter: RasterFilter) -> Self {
        self.filter = filter;
        self
    }

    /// 校验样式：波段下标小于源波段数、值域与拉伸合法、不透明度在 `0..=1`。
    pub fn validate(&self, available_bands: u16) -> Result<()> {
        self.bands.validate(available_bands)?;
        ValueRange::new(self.value_range.min, self.value_range.max)?;
        self.stretch.validate()?;
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return Err(HgisError::InvalidInput(format!(
                "栅格不透明度无效: {}（要求 0..=1）",
                self.opacity
            )));
        }
        Ok(())
    }

    /// 按当前样式构建 256 级 LUT（有颜色表覆盖时直接返回颜色表）。
    pub fn build_lut(&self) -> StretchLut {
        if let Some(lut) = &self.color_table {
            return lut.clone();
        }
        StretchLut::build(&self.stretch, &self.ramp, self.value_range)
    }
}
