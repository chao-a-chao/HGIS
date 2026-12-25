//! 栅格瓦片数据源：层级元数据、按窗口读取抽象、GeoTIFF 适配与程序化合成源（测试/基准）。

use hgis_core::{HgisError, Result};
use hgis_data::{GeoTiff, RasterData, RasterDataType, RasterTile, RasterWindow};
use hgis_geom::Extent;

/// 栅格层级元数据（北朝上：像素网格与 `extent` 线性对应）。
///
/// T0035 的瓦片划分与四边形映射假设层级为北朝上（无旋转/斜切）；带旋转/斜切的栅格
/// 重投影由后续 T1072 warp mesh 处理。
#[derive(Debug, Clone, PartialEq)]
pub struct RasterLevel {
    /// 该层像素宽。
    pub width: u32,
    /// 该层像素高。
    pub height: u32,
    /// 该层世界范围（左上角为 `(min_x, max_y)`）。
    pub extent: Extent,
    /// 相对基础层的分辨率比例（基础层 1.0，概览层 < 1）。
    pub scale: f64,
}

impl RasterLevel {
    /// 像素坐标 → 世界坐标（`px` 向右、`py` 向下，左上原点）。
    pub fn pixel_to_world(&self, px: f64, py: f64) -> (f64, f64) {
        let x = self.extent.min_x + px / f64::from(self.width) * self.extent.width();
        let y = self.extent.max_y - py / f64::from(self.height) * self.extent.height();
        (x, y)
    }

    /// 世界坐标 → 像素坐标（`pixel_to_world` 的逆变换）。
    pub fn world_to_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        let px = (x - self.extent.min_x) / self.extent.width() * f64::from(self.width);
        let py = (self.extent.max_y - y) / self.extent.height() * f64::from(self.height);
        (px, py)
    }

    /// 像素矩形（`x0..x1`, `y0..y1`）对应的世界矩形（`Extent`）。
    pub fn pixel_rect_extent(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Extent {
        let (left, top) = self.pixel_to_world(x0, y0);
        let (right, bottom) = self.pixel_to_world(x1, y1);
        Extent::new(
            left.min(right),
            top.min(bottom),
            left.max(right),
            top.max(bottom),
        )
        .unwrap_or(self.extent)
    }
}

/// 栅格瓦片源：提供金字塔层级元数据与按窗口读取（按需加载的抽象）。
///
/// 实现者需保证 `level(0)` 为基础层，其余层级按分辨率从高到低排列（与 [`GeoTiff::levels`] 一致）。
/// `read_window` 允许返回小于请求窗口的瓦片（越界/边缘裁剪）或空瓦片（完全越界）。
pub trait RasterTileSource: Send + Sync {
    /// 层级数（至少 1）。
    fn level_count(&self) -> usize;

    /// 第 `index` 层的元数据（越界或范围无效返回 `None`）。
    fn level(&self, index: usize) -> Option<RasterLevel>;

    /// 波段数。
    fn bands(&self) -> u16;

    /// 样本数据类型。
    fn data_type(&self) -> RasterDataType;

    /// 读取指定层级的像素窗口（越界部分裁剪）。
    fn read_window(&self, level: usize, window: RasterWindow) -> Result<RasterTile>;

    /// 数据源版本指纹（默认 0；数据内容变化时可据此失效缓存）。
    fn fingerprint(&self) -> u64 {
        0
    }
}

impl RasterTileSource for GeoTiff {
    fn level_count(&self) -> usize {
        GeoTiff::levels(self).len()
    }

    fn level(&self, index: usize) -> Option<RasterLevel> {
        let info = GeoTiff::levels(self).get(index)?;
        let extent = info.extent()?;
        if info.width == 0 || info.height == 0 {
            return None;
        }
        Some(RasterLevel {
            width: info.width,
            height: info.height,
            extent,
            scale: info.scale,
        })
    }

    fn bands(&self) -> u16 {
        GeoTiff::bands(self)
    }

    fn data_type(&self) -> RasterDataType {
        GeoTiff::data_type(self)
    }

    fn read_window(&self, level: usize, window: RasterWindow) -> Result<RasterTile> {
        Ok(self.read_level_window(level, window)?)
    }
}

/// 程序化合成栅格源（测试/基准用）：按确定性函数生成各层级像素，无需磁盘文件。
///
/// - 基础层 `width × height`，概览层按 2 倍递减直到最长边 `≤ min_size`（至少 1 层）；
/// - 所有层级共用 `extent`，`scale = 层宽 / 基础宽`；
/// - 单波段或多波段 `UInt8`，样本值 = 水平/垂直渐变 + 确定性噪声，无 NoData。
#[derive(Debug, Clone)]
pub struct SyntheticRasterSource {
    levels: Vec<RasterLevel>,
    bands: u16,
    min_size: u32,
}

impl SyntheticRasterSource {
    /// 默认概览最小尺寸（最长边不超过该值后停止降采样）。
    pub const DEFAULT_MIN_SIZE: u32 = 256;

    /// 构造合成源：`extent` 世界范围、基础层 `width × height`、`bands` 个 `UInt8` 波段。
    pub fn new(extent: Extent, width: u32, height: u32, bands: u16) -> Result<Self> {
        if width == 0 || height == 0 || bands == 0 {
            return Err(HgisError::InvalidInput(format!(
                "合成栅格尺寸/波段无效: {width}×{height}×{bands}"
            )));
        }
        let mut levels = Vec::new();
        let (mut w, mut h) = (width, height);
        loop {
            levels.push(RasterLevel {
                width: w,
                height: h,
                extent,
                scale: f64::from(w) / f64::from(width),
            });
            if w.max(h) <= Self::DEFAULT_MIN_SIZE || (w <= 1 && h <= 1) {
                break;
            }
            w = w.div_ceil(2).max(1);
            h = h.div_ceil(2).max(1);
        }
        Ok(Self {
            levels,
            bands,
            min_size: Self::DEFAULT_MIN_SIZE,
        })
    }

    /// 层级列表。
    pub fn levels(&self) -> &[RasterLevel] {
        &self.levels
    }

    /// 生成某层某像素某波段的样本值（`0..=255`）。
    fn sample(&self, level: usize, band: u16, gx: u32, gy: u32) -> u8 {
        let info = &self.levels[level];
        let fx = (gx as f64 + 0.5) / f64::from(info.width);
        let fy = (gy as f64 + 0.5) / f64::from(info.height);
        let hash = gx
            .wrapping_mul(2_654_435_761)
            .wrapping_add(gy.wrapping_mul(40_503))
            .wrapping_add(u32::from(band).wrapping_mul(97))
            ^ (level as u32).wrapping_mul(7919);
        let noise = f64::from(hash % 251) / 251.0;
        let value = 255.0 * (0.55 * fx + 0.30 * fy + 0.15 * noise);
        value.round().clamp(0.0, 255.0) as u8
    }
}

impl RasterTileSource for SyntheticRasterSource {
    fn level_count(&self) -> usize {
        self.levels.len()
    }

    fn level(&self, index: usize) -> Option<RasterLevel> {
        self.levels.get(index).cloned()
    }

    fn bands(&self) -> u16 {
        self.bands
    }

    fn data_type(&self) -> RasterDataType {
        RasterDataType::UInt8
    }

    fn read_window(&self, level: usize, window: RasterWindow) -> Result<RasterTile> {
        let Some(info) = self.levels.get(level).cloned() else {
            return Err(HgisError::InvalidInput(format!("层级下标越界: {level}")));
        };
        let x0 = window.x.min(info.width);
        let y0 = window.y.min(info.height);
        let x1 = window.x.saturating_add(window.width).min(info.width);
        let y1 = window.y.saturating_add(window.height).min(info.height);
        let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        let mut data = vec![0u8; w as usize * h as usize * self.bands as usize];
        for row in 0..h {
            for col in 0..w {
                let base = ((row as usize * w as usize) + col as usize) * self.bands as usize;
                for band in 0..self.bands {
                    data[base + band as usize] = self.sample(level, band, x0 + col, y0 + row);
                }
            }
        }
        let tile = RasterTile::new(
            w,
            h,
            self.bands,
            RasterDataType::UInt8,
            RasterData::U8(data),
            None,
        )?;
        Ok(tile)
    }
}

impl SyntheticRasterSource {
    /// 合成源的最小概览尺寸（当前固定为 [`Self::DEFAULT_MIN_SIZE`]）。
    pub fn min_size(&self) -> u32 {
        self.min_size
    }
}
