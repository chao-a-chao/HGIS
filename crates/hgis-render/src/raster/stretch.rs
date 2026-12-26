//! 栅格拉伸与色带 LUT（T0035/T1016）：值域、拉伸方式、色带与 256 级 RGBA8 查找表。
//!
//! 数据流：样本值 → [`ValueRange::normalize`] 归一化到 `0..=1`（写入瓦片纹理的字节）→
//! 片元着色器按归一化值查 [`StretchLut`] 得到最终颜色。拉伸参数变化只需重建 LUT
//! （256×4 字节）并写回 256×1 纹理，瓦片纹理无需重新上传（拉伸切换无卡顿）。
//!
//! 拉伸方式包括线性（[`Stretch::Linear`]）、样本最小最大（[`Stretch::MinMax`]）、
//! 直方图均衡（[`Stretch::Equalize`]）、标准差（[`Stretch::StdDev`]）与百分比截断
//! （[`Stretch::PercentClip`]）。由样本统计量解析为 `Stretch` 的逻辑在
//! [`super::raster_symbol`]；本模块只负责数据值到色带位置的映射与 LUT 生成。

use hgis_core::{HgisError, Result};
use hgis_data::RasterDataType;
use serde::{Deserialize, Serialize};

/// 栅格样本值域（数据值空间），用于把样本归一化到 `0..=1`。
///
/// 归一化口径必须与图层样式绑定且不随拉伸方式变化，否则切换拉伸需要重传全部瓦片纹理。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ValueRange {
    /// 下限（数据值）。
    pub min: f64,
    /// 上限（数据值，必须大于 `min`）。
    pub max: f64,
}

impl ValueRange {
    /// 校验并构造值域（要求有限且 `max > min`）。
    pub fn new(min: f64, max: f64) -> Result<Self> {
        if !min.is_finite() || !max.is_finite() || max <= min {
            return Err(HgisError::InvalidInput(format!(
                "栅格值域无效: {min}..{max}（要求有限且 max > min）"
            )));
        }
        Ok(Self { min, max })
    }

    /// 数据类型全域：整数类型按位宽取最小/最大；浮点类型默认 `0..=1`
    /// （浮点栅格应通过 [`ValueRange::new`] 指定统计值域）。
    pub fn full(data_type: RasterDataType) -> Self {
        match data_type {
            RasterDataType::UInt8 => Self {
                min: 0.0,
                max: 255.0,
            },
            RasterDataType::Int8 => Self {
                min: -128.0,
                max: 127.0,
            },
            RasterDataType::UInt16 => Self {
                min: 0.0,
                max: 65535.0,
            },
            RasterDataType::Int16 => Self {
                min: -32768.0,
                max: 32767.0,
            },
            RasterDataType::UInt32 => Self {
                min: 0.0,
                max: 4_294_967_295.0,
            },
            RasterDataType::Int32 => Self {
                min: -2_147_483_648.0,
                max: 2_147_483_647.0,
            },
            RasterDataType::Float32 | RasterDataType::Float64 => Self { min: 0.0, max: 1.0 },
        }
    }

    /// 把数据值线性归一化到 `[0, 1]`（越界钳制，非有限值返回 0）。
    pub fn normalize(&self, value: f64) -> f32 {
        if !value.is_finite() {
            return 0.0;
        }
        let t = (value - self.min) / (self.max - self.min);
        t.clamp(0.0, 1.0) as f32
    }

    /// 把归一化值还原为数据值。
    pub fn denormalize(&self, t: f32) -> f64 {
        self.min + f64::from(t.clamp(0.0, 1.0)) * (self.max - self.min)
    }
}

/// 拉伸方式（已解析为可独立求值的形式）。
///
/// 线性、最小最大、标准差与百分比截断最终都是数据值区间到 `[0, 1]` 的线性映射；
/// 直方图均衡则在 `min..=max` 域上保存 256 级累计分布映射。由样本统计量解析见
/// [`super::raster_symbol::StretchMethod::resolve`]。
///
/// 均衡映射表的 256 字节内联保存以保持 `Copy` 且避免堆分配，故枚举尺寸差异是有意为之。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stretch {
    /// 线性拉伸：数据值 `min..=max` 线性映射到色带位置 `0..=1`（越界钳制）。
    Linear {
        /// 映射下限（数据值）。
        min: f64,
        /// 映射上限（数据值，必须大于 `min`）。
        max: f64,
    },
    /// 样本最小最大拉伸：`min/max` 为样本有效值的最小值/最大值。
    MinMax {
        /// 样本最小值（映射到色带 0）。
        min: f64,
        /// 样本最大值（映射到色带 1）。
        max: f64,
    },
    /// 标准差拉伸：`mean ± factor × std_dev` 线性映射到 `0..=1`。
    StdDev {
        /// 样本均值。
        mean: f64,
        /// 样本标准差（总体标准差，`>= 0`）。
        std_dev: f64,
        /// 标准差倍数（默认 2）。
        factor: f32,
    },
    /// 百分比截断拉伸：`min/max` 为按百分比截断后的分位值。
    PercentClip {
        /// 截断后的下限（映射到色带 0）。
        min: f64,
        /// 截断后的上限（映射到色带 1）。
        max: f64,
        /// 每侧截断百分比（`0..50`，默认 2，即两端各去掉 2%）。
        percent: f32,
    },
    /// 直方图均衡：`lut[i]` 把 `min..=max` 域内第 `i` 个等分位置映射到色带位置 `lut[i]/255`。
    Equalize {
        /// 直方图域下限。
        min: f64,
        /// 直方图域上限（必须大于 `min`）。
        max: f64,
        /// 256 级均衡映射表（输出为 `0..=255` 的色带位置）。
        lut: [u8; 256],
    },
}

impl Stretch {
    /// 构造线性拉伸（要求有限且 `max > min`）。
    pub fn linear(min: f64, max: f64) -> Result<Self> {
        check_bounds(min, max, "线性拉伸范围无效")?;
        Ok(Self::Linear { min, max })
    }

    /// 构造最小最大拉伸（要求有限且 `max > min`）。
    pub fn min_max(min: f64, max: f64) -> Result<Self> {
        check_bounds(min, max, "最小最大拉伸范围无效")?;
        Ok(Self::MinMax { min, max })
    }

    /// 构造标准差拉伸（`std_dev >= 0`、`factor > 0`）。
    pub fn std_dev(mean: f64, std_dev: f64, factor: f32) -> Result<Self> {
        let stretch = Self::StdDev {
            mean,
            std_dev,
            factor,
        };
        stretch.validate()?;
        Ok(stretch)
    }

    /// 构造百分比截断拉伸（`min..max` 有效、`percent ∈ [0, 50)`）。
    pub fn percent_clip(min: f64, max: f64, percent: f32) -> Result<Self> {
        let stretch = Self::PercentClip { min, max, percent };
        stretch.validate()?;
        Ok(stretch)
    }

    /// 构造直方图均衡拉伸（`min..max` 有效）。
    pub fn equalize(min: f64, max: f64, lut: [u8; 256]) -> Result<Self> {
        check_bounds(min, max, "直方图均衡范围无效")?;
        Ok(Self::Equalize { min, max, lut })
    }

    /// 校验拉伸参数。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Linear { min, max } => check_bounds(*min, *max, "线性拉伸范围无效"),
            Self::MinMax { min, max } => check_bounds(*min, *max, "最小最大拉伸范围无效"),
            Self::StdDev {
                mean,
                std_dev,
                factor,
            } => {
                if !mean.is_finite() || !std_dev.is_finite() || *std_dev < 0.0 {
                    return Err(HgisError::InvalidInput(format!(
                        "标准差拉伸统计量无效: 均值 {mean}, 标准差 {std_dev}（要求有限且标准差不小于 0）"
                    )));
                }
                if !factor.is_finite() || *factor <= 0.0 {
                    return Err(HgisError::InvalidInput(format!(
                        "标准差拉伸倍数无效: {factor}（要求有限且大于 0）"
                    )));
                }
                Ok(())
            }
            Self::PercentClip { min, max, percent } => {
                check_bounds(*min, *max, "百分比截断范围无效")?;
                if !percent.is_finite() || !(0.0..50.0).contains(percent) {
                    return Err(HgisError::InvalidInput(format!(
                        "百分比截断比例无效: {percent}（要求 0..50，每侧截断）"
                    )));
                }
                Ok(())
            }
            Self::Equalize { min, max, .. } => check_bounds(*min, *max, "直方图均衡范围无效"),
        }
    }

    /// 生效的数据值区间（标准差为 `mean ± factor×std_dev`；无效/退化时返回 `None`）。
    pub fn bounds(&self) -> Option<(f64, f64)> {
        match self {
            Self::Linear { min, max }
            | Self::MinMax { min, max }
            | Self::PercentClip { min, max, .. }
            | Self::Equalize { min, max, .. } => {
                if min.is_finite() && max.is_finite() && max > min {
                    Some((*min, *max))
                } else {
                    None
                }
            }
            Self::StdDev {
                mean,
                std_dev,
                factor,
            } => {
                let span = f64::from(*factor) * *std_dev;
                if mean.is_finite() && span.is_finite() && span > 0.0 {
                    Some((*mean - span, *mean + span))
                } else {
                    None
                }
            }
        }
    }

    /// 数据值 → 色带位置 `[0, 1]`（非有限值按 0，越界钳制）。
    pub fn apply(&self, value: f64) -> f32 {
        if !value.is_finite() {
            return 0.0;
        }
        match self {
            Self::Linear { min, max } | Self::MinMax { min, max } => {
                linear_apply(*min, *max, value)
            }
            Self::StdDev {
                mean,
                std_dev,
                factor,
            } => {
                let span = f64::from(*factor) * *std_dev;
                if !mean.is_finite() || !span.is_finite() || span <= 0.0 {
                    // 常量数据（标准差为 0）：所有有效值映射到色带中点，避免除零。
                    return 0.5;
                }
                linear_apply(*mean - span, *mean + span, value)
            }
            Self::PercentClip { min, max, .. } => linear_apply(*min, *max, value),
            Self::Equalize { min, max, lut } => {
                if !min.is_finite() || !max.is_finite() || max <= min {
                    return 0.5;
                }
                let t = ((value - min) / (max - min)).clamp(0.0, 1.0);
                let index = ((t * (lut.len() - 1) as f64).round() as usize).min(lut.len() - 1);
                f32::from(lut[index]) / 255.0
            }
        }
    }
}

fn check_bounds(min: f64, max: f64, label: &str) -> Result<()> {
    if !min.is_finite() || !max.is_finite() || max <= min {
        return Err(HgisError::InvalidInput(format!(
            "{label}: {min}..{max}（要求有限且 max > min）"
        )));
    }
    Ok(())
}

fn linear_apply(min: f64, max: f64, value: f64) -> f32 {
    if !min.is_finite() || !max.is_finite() || max <= min {
        return 0.5;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0) as f32
}

/// 色带色标：位置 `t ∈ [0, 1]` 与颜色（非预乘 RGBA，`0..=1`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RampStop {
    /// 色带位置（`0..=1`）。
    pub t: f32,
    /// 颜色（非预乘 RGBA，`0..=1`）。
    pub color: [f32; 4],
}

/// 色带：按位置升序的色标，采样时相邻色标线性插值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorRamp {
    stops: Vec<RampStop>,
}

impl ColorRamp {
    /// 校验并构造色带：至少 2 个色标、`t` 升序且位于 `0..=1`、颜色有限且位于 `0..=1`。
    pub fn new(stops: Vec<RampStop>) -> Result<Self> {
        if stops.len() < 2 {
            return Err(HgisError::InvalidInput(format!(
                "色带至少需要 2 个色标，实际 {} 个",
                stops.len()
            )));
        }
        let mut previous = f32::NEG_INFINITY;
        for (index, stop) in stops.iter().enumerate() {
            if !stop.t.is_finite() || !(0.0..=1.0).contains(&stop.t) {
                return Err(HgisError::InvalidInput(format!(
                    "色标 {index} 位置无效: {}（要求 0..=1）",
                    stop.t
                )));
            }
            if stop.t <= previous {
                return Err(HgisError::InvalidInput(format!(
                    "色标位置必须严格升序: 第 {index} 个位置 {} 不大于前一个 {previous}",
                    stop.t
                )));
            }
            for (channel, &value) in stop.color.iter().enumerate() {
                if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                    return Err(HgisError::InvalidInput(format!(
                        "色标 {index} 颜色通道 {channel} 无效: {value}（要求 0..=1）"
                    )));
                }
            }
            previous = stop.t;
        }
        Ok(Self { stops })
    }

    /// 灰度色带：`(0, 黑)` → `(1, 白)`。
    pub fn grayscale() -> Self {
        Self {
            stops: vec![
                RampStop {
                    t: 0.0,
                    color: [0.0, 0.0, 0.0, 1.0],
                },
                RampStop {
                    t: 1.0,
                    color: [1.0, 1.0, 1.0, 1.0],
                },
            ],
        }
    }

    /// 高程色带：蓝 → 绿 → 黄 → 白。
    pub fn elevation() -> Self {
        Self {
            stops: vec![
                RampStop {
                    t: 0.0,
                    color: [0.05, 0.25, 0.65, 1.0],
                },
                RampStop {
                    t: 0.4,
                    color: [0.1, 0.65, 0.3, 1.0],
                },
                RampStop {
                    t: 0.75,
                    color: [0.95, 0.85, 0.2, 1.0],
                },
                RampStop {
                    t: 1.0,
                    color: [1.0, 1.0, 1.0, 1.0],
                },
            ],
        }
    }

    /// Viridis 感知均匀色带（深紫 → 蓝 → 青绿 → 黄绿 → 亮黄）。
    pub fn viridis() -> Self {
        Self {
            stops: vec![
                RampStop {
                    t: 0.0,
                    color: [0.267, 0.005, 0.329, 1.0],
                },
                RampStop {
                    t: 0.25,
                    color: [0.229, 0.322, 0.546, 1.0],
                },
                RampStop {
                    t: 0.5,
                    color: [0.128, 0.567, 0.551, 1.0],
                },
                RampStop {
                    t: 0.75,
                    color: [0.369, 0.789, 0.383, 1.0],
                },
                RampStop {
                    t: 1.0,
                    color: [0.993, 0.906, 0.144, 1.0],
                },
            ],
        }
    }

    /// 地形色带：蓝（水域）→ 绿（低地）→ 黄褐（高地）→ 白（雪线）。
    pub fn terrain() -> Self {
        Self {
            stops: vec![
                RampStop {
                    t: 0.0,
                    color: [0.13, 0.40, 0.67, 1.0],
                },
                RampStop {
                    t: 0.25,
                    color: [0.25, 0.62, 0.35, 1.0],
                },
                RampStop {
                    t: 0.5,
                    color: [0.75, 0.75, 0.40, 1.0],
                },
                RampStop {
                    t: 0.75,
                    color: [0.55, 0.42, 0.27, 1.0],
                },
                RampStop {
                    t: 1.0,
                    color: [1.0, 1.0, 1.0, 1.0],
                },
            ],
        }
    }

    /// 红蓝发散色带：蓝 → 浅灰 → 红（适合正负距平）。
    pub fn red_blue() -> Self {
        Self {
            stops: vec![
                RampStop {
                    t: 0.0,
                    color: [0.13, 0.40, 0.67, 1.0],
                },
                RampStop {
                    t: 0.5,
                    color: [0.96, 0.96, 0.96, 1.0],
                },
                RampStop {
                    t: 1.0,
                    color: [0.80, 0.19, 0.18, 1.0],
                },
            ],
        }
    }

    /// 反转色带（色标位置取 `1 - t` 并反序）。
    pub fn reversed(&self) -> Self {
        let stops = self
            .stops
            .iter()
            .rev()
            .map(|stop| RampStop {
                t: 1.0 - stop.t,
                color: stop.color,
            })
            .collect();
        Self { stops }
    }

    /// 色标列表。
    pub fn stops(&self) -> &[RampStop] {
        &self.stops
    }

    /// 在位置 `t` 采样（`t` 钳制到 `0..=1`，非有限值按 0；相邻色标线性插值）。
    pub fn sample(&self, t: f32) -> [f32; 4] {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let first = self.stops[0];
        let last = self.stops[self.stops.len() - 1];
        if t <= first.t {
            return first.color;
        }
        if t >= last.t {
            return last.color;
        }
        for pair in self.stops.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if t <= b.t {
                let span = b.t - a.t;
                let f = if span <= 0.0 { 0.0 } else { (t - a.t) / span };
                let mut color = [0.0f32; 4];
                for channel in 0..4 {
                    color[channel] = a.color[channel] + (b.color[channel] - a.color[channel]) * f;
                }
                return color;
            }
        }
        last.color
    }
}

/// 256 级 RGBA8 拉伸查找表（GPU 端作为 `256×1` 纹理上传；切换拉伸只重写 1 KiB）。
///
/// 索引口径：`entries[i]` 对应归一化值 `i / 255`（即瓦片纹理字节 `i`），
/// 对应数据值 `range.min + i / 255 × (range.max - range.min)`，经 `stretch` 映射到色带位置后取色。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StretchLut {
    entries: [[u8; 4]; Self::SIZE],
}

impl StretchLut {
    /// 查找表级数（256）。
    pub const SIZE: usize = 256;

    /// 按值域、拉伸方式与色带构建 LUT。
    pub fn build(stretch: &Stretch, ramp: &ColorRamp, range: ValueRange) -> Self {
        let mut entries = [[0u8; 4]; Self::SIZE];
        for (index, entry) in entries.iter_mut().enumerate() {
            let t = index as f32 / (Self::SIZE - 1) as f32;
            let value = range.denormalize(t);
            let color = ramp.sample(stretch.apply(value));
            *entry = [
                to_u8(color[0]),
                to_u8(color[1]),
                to_u8(color[2]),
                to_u8(color[3]),
            ];
        }
        Self { entries }
    }

    /// 直接由 256 个 RGBA8 条目构造 LUT。
    pub fn from_rgba8(entries: [[u8; 4]; Self::SIZE]) -> Self {
        Self { entries }
    }

    /// 按归一化位置构造 LUT：回调参数为条目下标（0..256）与 `index / 255`；
    /// 返回 `None` 的条目写入透明黑 `[0, 0, 0, 0]`（分类/唯一值未命中场景）。
    pub fn from_index_fn(mut color_at: impl FnMut(usize, f32) -> Option<[f32; 4]>) -> Self {
        let mut entries = [[0u8; 4]; Self::SIZE];
        for (index, entry) in entries.iter_mut().enumerate() {
            let t = index as f32 / (Self::SIZE - 1) as f32;
            if let Some(color) = color_at(index, t) {
                *entry = [
                    to_u8(color[0]),
                    to_u8(color[1]),
                    to_u8(color[2]),
                    to_u8(color[3]),
                ];
            }
        }
        Self { entries }
    }

    /// 按数据值构造 LUT：回调用 `range.denormalize(index / 255)` 求色；`None` 写入透明。
    pub fn from_fn(range: ValueRange, mut color_at: impl FnMut(f64) -> Option<[f32; 4]>) -> Self {
        Self::from_index_fn(|_index, t| color_at(range.denormalize(t)))
    }

    /// 全部 256 个 RGBA8 条目。
    pub fn entries(&self) -> &[[u8; 4]; Self::SIZE] {
        &self.entries
    }

    /// 连续字节（`SIZE × 4 = 1024` 字节，RGBA8 行优先），可直接写入 `256×1` `Rgba8Unorm` 纹理。
    pub fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.entries)
    }

    /// 按归一化值采样（CPU 侧测试/预览用；四舍五入到最近条目）。
    pub fn sample(&self, normalized: f32) -> [u8; 4] {
        let t = if normalized.is_finite() {
            normalized.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let index = (t * (Self::SIZE - 1) as f32).round() as usize;
        self.entries[index.min(Self::SIZE - 1)]
    }
}

fn to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}
