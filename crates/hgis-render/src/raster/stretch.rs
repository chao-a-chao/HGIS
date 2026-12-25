//! 栅格拉伸与色带 LUT（T0035）：值域、线性拉伸、色带与 256 级 RGBA8 查找表。
//!
//! 数据流：样本值 → [`ValueRange::normalize`] 归一化到 `0..=1`（写入瓦片纹理的字节）→
//! 片元着色器按归一化值查 [`StretchLut`] 得到最终颜色。拉伸参数变化只需重建 LUT
//! （256×4 字节）并写回 256×1 纹理，瓦片纹理无需重新上传（拉伸切换无卡顿）。
//!
//! T0035 提供线性（最小最大）拉伸；直方图均衡、标准差、百分比截断等拉伸方式在 T1016 扩展。

use hgis_core::{HgisError, Result};
use hgis_data::RasterDataType;

/// 栅格样本值域（数据值空间），用于把样本归一化到 `0..=1`。
///
/// 归一化口径必须与图层样式绑定且不随拉伸方式变化，否则切换拉伸需要重传全部瓦片纹理。
#[derive(Debug, Clone, Copy, PartialEq)]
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

/// 拉伸方式（T0035：线性/最小最大拉伸；其余方式由 T1016 扩展）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stretch {
    /// 线性拉伸：数据值 `min..=max` 线性映射到色带位置 `0..=1`（越界钳制）。
    Linear {
        /// 映射下限（数据值）。
        min: f64,
        /// 映射上限（数据值，必须大于 `min`）。
        max: f64,
    },
}

impl Stretch {
    /// 构造线性拉伸（要求有限且 `max > min`）。
    pub fn linear(min: f64, max: f64) -> Result<Self> {
        if !min.is_finite() || !max.is_finite() || max <= min {
            return Err(HgisError::InvalidInput(format!(
                "线性拉伸范围无效: {min}..{max}（要求有限且 max > min）"
            )));
        }
        Ok(Self::Linear { min, max })
    }

    /// 校验拉伸参数。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Linear { min, max } => {
                if !min.is_finite() || !max.is_finite() || max <= min {
                    return Err(HgisError::InvalidInput(format!(
                        "线性拉伸范围无效: {min}..{max}（要求有限且 max > min）"
                    )));
                }
                Ok(())
            }
        }
    }

    /// 数据值 → 色带位置 `[0, 1]`（非有限值按 0，越界钳制）。
    pub fn apply(&self, value: f64) -> f32 {
        if !value.is_finite() {
            return 0.0;
        }
        match self {
            Self::Linear { min, max } => ((value - min) / (max - min)).clamp(0.0, 1.0) as f32,
        }
    }
}

/// 色带色标：位置 `t ∈ [0, 1]` 与颜色（非预乘 RGBA，`0..=1`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RampStop {
    /// 色带位置（`0..=1`）。
    pub t: f32,
    /// 颜色（非预乘 RGBA，`0..=1`）。
    pub color: [f32; 4],
}

/// 色带：按位置升序的色标，采样时相邻色标线性插值。
#[derive(Debug, Clone, PartialEq)]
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
