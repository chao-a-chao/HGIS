//! 栅格符号（T1016）：拉伸方法、分类、唯一值、RGB 与色带的符号规格及纯 CPU 解析。
//!
//! 设计口径：`ValueRange` 是图层固定的归一化口径（样本写入瓦片纹理时只按它归一化一次），
//! 本模块在其上用样本统计量 / 直方图把符号规格解析成 256 级 `StretchLut`（或 RGB 通道映射）。
//! 切换拉伸方式或色带只重建 LUT（1 KiB），不会改变 `ValueRange`，因此无需重传瓦片。
//!
//! - 拉伸：`StretchMethod`（线性、最小最大、直方图均衡、标准差默认 2σ、百分比截断默认 2%）；
//! - 分类：`ClassificationSpec`（等间隔、分位数、手动断点）→ `RasterClassification`
//!   （含完整边界 `breaks` 与每级颜色 `classes`）；
//! - 唯一值：`UniqueValuesSpec`（唯一值 → 颜色，未命中可设 `other`，默认透明）；
//! - RGB：`RgbMapping`（真彩色 / 多波段组合与逐通道值域，直通输出不走 LUT）；
//! - 统计：`RasterSampleStats` / `RasterHistogram`，NoData 与非有限值不参与统计；
//! - 规格：`RasterSymbolSpec`（serde 可序列化），`RasterSymbolSpec::resolve` 解析为
//!   `ResolvedRasterSymbol`（LUT 或 RGB 映射）。

use hgis_core::{HgisError, Result};
use hgis_data::RasterTile;
use serde::{Deserialize, Serialize};

use super::stretch::{ColorRamp, Stretch, StretchLut, ValueRange};
use super::tile::TileImage;

fn default_std_dev_factor() -> f32 {
    2.0
}

fn default_percent_clip() -> f32 {
    2.0
}

fn sample_is_valid(value: f64, nodata: Option<f64>) -> bool {
    if !value.is_finite() {
        return false;
    }
    match nodata {
        Some(nodata) if nodata.is_nan() => true,
        Some(nodata) => value != nodata,
        None => true,
    }
}

fn bin_index_for(min: f64, max: f64, bin_count: usize, value: f64) -> usize {
    if bin_count == 0 {
        return 0;
    }
    if max <= min || !min.is_finite() || !max.is_finite() {
        return 0;
    }
    let t = ((value - min) / (max - min)).clamp(0.0, 1.0);
    ((t * bin_count as f64).floor() as usize).min(bin_count - 1)
}

fn to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn to_rgba8(color: [f32; 4]) -> [u8; 4] {
    [
        to_u8(color[0]),
        to_u8(color[1]),
        to_u8(color[2]),
        to_u8(color[3]),
    ]
}

fn validate_color(color: [f32; 4], what: &str) -> Result<()> {
    for (channel, &value) in color.iter().enumerate() {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(HgisError::InvalidInput(format!(
                "{what} 颜色通道 {channel} 无效: {value}（要求 0..=1）"
            )));
        }
    }
    Ok(())
}

/// 把可能退化的数据范围扩展为严格非空范围（常量数据映射到区间中点）。
fn non_degenerate_range(min: f64, max: f64) -> Result<(f64, f64)> {
    if !min.is_finite() || !max.is_finite() || max < min {
        return Err(HgisError::InvalidInput(format!(
            "样本范围无效: {min}..{max}（要求有限且 max >= min）"
        )));
    }
    if max > min {
        Ok((min, max))
    } else {
        let pad = (min.abs() * 0.01).max(0.5);
        Ok((min - pad, max + pad))
    }
}

// ---------------------------------------------------------------------------
// 样本统计与直方图
// ---------------------------------------------------------------------------

/// 样本值直方图（有效值计数，不含 NoData 与非有限值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterHistogram {
    /// 直方图域下限（样本最小值或调用方给定范围）。
    pub min: f64,
    /// 直方图域上限。
    pub max: f64,
    /// 各分箱计数（等宽，`bins[i]` 覆盖 `[min + i·w, min + (i+1)·w)`，最后一个含上限）。
    pub bins: Vec<u64>,
}

impl RasterHistogram {
    /// 默认分箱数（256，与 LUT 级数一致）。
    pub const DEFAULT_BINS: usize = 256;

    /// 从样本构建 256 箱直方图；`nodata` 与非有限值跳过。
    pub fn from_samples(samples: &[f64], nodata: Option<f64>) -> Result<Self> {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut valid = 0u64;
        for &value in samples {
            if !sample_is_valid(value, nodata) {
                continue;
            }
            valid += 1;
            if value < min {
                min = value;
            }
            if value > max {
                max = value;
            }
        }
        if valid == 0 {
            return Err(HgisError::InvalidInput(
                "栅格样本无有效值（全部为 NoData 或非有限值）".to_string(),
            ));
        }
        Self::from_samples_in_range(samples, nodata, min, max)
    }

    /// 在给定数据范围 `min..=max` 内从样本构建 256 箱直方图。
    pub fn from_samples_in_range(
        samples: &[f64],
        nodata: Option<f64>,
        min: f64,
        max: f64,
    ) -> Result<Self> {
        if !min.is_finite() || !max.is_finite() || max < min {
            return Err(HgisError::InvalidInput(format!(
                "直方图范围无效: {min}..{max}（要求有限且 max >= min）"
            )));
        }
        let bin_count = Self::DEFAULT_BINS;
        let mut bins = vec![0u64; bin_count];
        for &value in samples {
            if !sample_is_valid(value, nodata) {
                continue;
            }
            let index = bin_index_for(min, max, bin_count, value);
            bins[index] += 1;
        }
        if bins.iter().all(|&count| count == 0) {
            return Err(HgisError::InvalidInput(
                "栅格样本无有效值（全部为 NoData 或非有限值）".to_string(),
            ));
        }
        Ok(Self { min, max, bins })
    }

    /// 由已有计数构造直方图（用于外部已算好直方图的场景）。
    pub fn from_counts(min: f64, max: f64, bins: Vec<u64>) -> Result<Self> {
        if !min.is_finite() || !max.is_finite() || max < min {
            return Err(HgisError::InvalidInput(format!(
                "直方图范围无效: {min}..{max}（要求有限且 max >= min）"
            )));
        }
        if bins.is_empty() {
            return Err(HgisError::InvalidInput(
                "直方图至少需要 1 个分箱".to_string(),
            ));
        }
        if bins.iter().all(|&count| count == 0) {
            return Err(HgisError::InvalidInput(
                "直方图无有效计数（至少一个分箱需大于 0）".to_string(),
            ));
        }
        Ok(Self { min, max, bins })
    }

    /// 分箱数。
    pub fn bin_count(&self) -> usize {
        self.bins.len()
    }

    /// 有效样本总数。
    pub fn total(&self) -> u64 {
        self.bins.iter().sum()
    }

    /// 数据值落入的分箱下标（越界钳制，非有限值按 0）。
    pub fn bin_index(&self, value: f64) -> usize {
        if !value.is_finite() {
            return 0;
        }
        bin_index_for(self.min, self.max, self.bins.len(), value)
    }

    /// 从直方图估算分位数 `q ∈ [0, 1]`（箱内线性插值；`q=0` 返 `min`，`q=1` 返 `max`）。
    pub fn quantile(&self, q: f64) -> f64 {
        let total = self.total();
        if total == 0 || self.max <= self.min {
            return self.min;
        }
        let q = if q.is_finite() {
            q.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if q <= 0.0 {
            return self.min;
        }
        if q >= 1.0 {
            return self.max;
        }
        let target = q * total as f64;
        let bin_count = self.bins.len() as f64;
        let mut cumulative = 0u64;
        for (index, &count) in self.bins.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let next = cumulative + count;
            if target <= next as f64 {
                let fraction = ((target - cumulative as f64) / count as f64).clamp(0.0, 1.0);
                let position = (index as f64 + fraction) / bin_count;
                return self.min + position * (self.max - self.min);
            }
            cumulative = next;
        }
        self.max
    }

    /// 累计分布（每个分箱右端的累计占比 `0..=1`）。
    pub fn cdf(&self) -> Vec<f64> {
        let total = self.total();
        let mut cumulative = 0u64;
        self.bins
            .iter()
            .map(|&count| {
                cumulative += count;
                if total == 0 {
                    0.0
                } else {
                    cumulative as f64 / total as f64
                }
            })
            .collect()
    }

    /// 由分箱中点估计均值与总体标准差（用于只有直方图的场景）。
    fn moments(&self) -> (f64, f64) {
        let total = self.total();
        if total == 0 {
            return (self.min, 0.0);
        }
        let bin_count = self.bins.len() as f64;
        let width = (self.max - self.min) / bin_count;
        let center = |index: usize| self.min + (index as f64 + 0.5) * width;
        let mut sum = 0.0f64;
        for (index, &count) in self.bins.iter().enumerate() {
            sum += center(index) * count as f64;
        }
        let mean = sum / total as f64;
        let mut squares = 0.0f64;
        for (index, &count) in self.bins.iter().enumerate() {
            let delta = center(index) - mean;
            squares += count as f64 * delta * delta;
        }
        let std_dev = (squares / total as f64).max(0.0).sqrt();
        (mean, std_dev)
    }
}

/// 栅格样本统计量（`&[f64]` 精确统计，或由直方图近似均值和标准差）。
///
/// NoData 与 NaN/Inf 不参与 `valid_count`、极值、均值、标准差与直方图；`nodata_count`
/// 记录这些被忽略的样本数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterSampleStats {
    /// 有效样本数。
    pub valid_count: u64,
    /// 被忽略的 NoData / 非有限值样本数。
    pub nodata_count: u64,
    /// 有效样本最小值。
    pub min: f64,
    /// 有效样本最大值。
    pub max: f64,
    /// 有效样本均值。
    pub mean: f64,
    /// 有效样本总体标准差。
    pub std_dev: f64,
    /// 256 箱直方图。
    pub histogram: RasterHistogram,
}

impl RasterSampleStats {
    /// 从样本精确统计（排除 `nodata` 与非有限值）。
    pub fn from_samples(samples: &[f64], nodata: Option<f64>) -> Result<Self> {
        let mut valid_count = 0u64;
        let mut nodata_count = 0u64;
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut sum = 0.0f64;
        for &value in samples {
            if !sample_is_valid(value, nodata) {
                nodata_count += 1;
                continue;
            }
            valid_count += 1;
            sum += value;
            if value < min {
                min = value;
            }
            if value > max {
                max = value;
            }
        }
        if valid_count == 0 {
            return Err(HgisError::InvalidInput(
                "栅格样本无有效值（全部为 NoData 或非有限值）".to_string(),
            ));
        }
        let mean = sum / valid_count as f64;
        let mut squares = 0.0f64;
        for &value in samples {
            if sample_is_valid(value, nodata) {
                let delta = value - mean;
                squares += delta * delta;
            }
        }
        let std_dev = (squares / valid_count as f64).max(0.0).sqrt();
        let histogram = RasterHistogram::from_samples_in_range(samples, nodata, min, max)?;
        Ok(Self {
            valid_count,
            nodata_count,
            min,
            max,
            mean,
            std_dev,
            histogram,
        })
    }

    /// 从直方图构建统计量：极值取直方图域，均值/标准差由分箱中点近似。
    pub fn from_histogram(histogram: RasterHistogram) -> Result<Self> {
        let total = histogram.total();
        if total == 0 {
            return Err(HgisError::InvalidInput("直方图无有效计数".to_string()));
        }
        let (mean, std_dev) = histogram.moments();
        Ok(Self {
            valid_count: total,
            nodata_count: 0,
            min: histogram.min,
            max: histogram.max,
            mean,
            std_dev,
            histogram,
        })
    }

    /// 分位数（委托直方图；`q ∈ [0, 1]`）。
    pub fn quantile(&self, q: f64) -> f64 {
        self.histogram.quantile(q)
    }
}

// ---------------------------------------------------------------------------
// 拉伸方法
// ---------------------------------------------------------------------------

/// 拉伸方式规格（可序列化；由样本统计量解析为 `Stretch`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StretchMethod {
    /// 线性拉伸：显式数据值范围 `min..max`。
    Linear {
        /// 映射下限。
        min: f64,
        /// 映射上限（大于 `min`）。
        max: f64,
    },
    /// 最小最大拉伸：自动取样本有效值的最小/最大值。
    #[default]
    MinMax,
    /// 直方图均衡：按累计分布把数据值映射到近似均匀的色带位置。
    Equalize,
    /// 标准差拉伸：`mean ± factor × std_dev`（`factor` 默认 2）。
    StdDev {
        /// 标准差倍数（默认 2）。
        #[serde(default = "default_std_dev_factor")]
        factor: f32,
    },
    /// 百分比截断：两端各去掉 `percent`% 的样本后按分位值线性拉伸（默认 2%）。
    PercentClip {
        /// 每侧截断百分比（`0..50`，默认 2）。
        #[serde(default = "default_percent_clip")]
        percent: f32,
    },
}

impl StretchMethod {
    /// 默认标准差倍数（2σ）。
    pub const DEFAULT_STD_DEV_FACTOR: f32 = 2.0;
    /// 默认百分比截断（每侧 2%）。
    pub const DEFAULT_PERCENT_CLIP: f32 = 2.0;

    /// 显式线性拉伸（校验范围）。
    pub fn linear(min: f64, max: f64) -> Result<Self> {
        let method = Self::Linear { min, max };
        method.validate()?;
        Ok(method)
    }

    /// 最小最大拉伸。
    pub fn min_max() -> Self {
        Self::MinMax
    }

    /// 直方图均衡。
    pub fn equalize() -> Self {
        Self::Equalize
    }

    /// 标准差拉伸（默认 2σ）。
    pub fn std_dev() -> Self {
        Self::StdDev {
            factor: Self::DEFAULT_STD_DEV_FACTOR,
        }
    }

    /// 标准差倍数（仅 `StdDev` 返回 `Some`，默认 2）。
    pub fn factor(&self) -> Option<f32> {
        match self {
            Self::StdDev { factor } => Some(*factor),
            _ => None,
        }
    }

    /// 每侧截断百分比（仅 `PercentClip` 返回 `Some`，默认 2）。
    pub fn percent(&self) -> Option<f32> {
        match self {
            Self::PercentClip { percent } => Some(*percent),
            _ => None,
        }
    }

    /// 指定倍数的标准差拉伸。
    pub fn std_dev_with_factor(factor: f32) -> Result<Self> {
        let method = Self::StdDev { factor };
        method.validate()?;
        Ok(method)
    }

    /// 百分比截断拉伸（默认每侧 2%）。
    pub fn percent_clip() -> Self {
        Self::PercentClip {
            percent: Self::DEFAULT_PERCENT_CLIP,
        }
    }

    /// 指定每侧百分比的截断拉伸。
    pub fn percent_clip_with(percent: f32) -> Result<Self> {
        let method = Self::PercentClip { percent };
        method.validate()?;
        Ok(method)
    }

    /// 校验参数。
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
            Self::MinMax | Self::Equalize => Ok(()),
            Self::StdDev { factor } => {
                if !factor.is_finite() || *factor <= 0.0 {
                    return Err(HgisError::InvalidInput(format!(
                        "标准差拉伸倍数无效: {factor}（要求有限且大于 0）"
                    )));
                }
                Ok(())
            }
            Self::PercentClip { percent } => {
                if !percent.is_finite() || !(0.0..50.0).contains(percent) {
                    return Err(HgisError::InvalidInput(format!(
                        "百分比截断比例无效: {percent}（要求 0..50，每侧截断）"
                    )));
                }
                Ok(())
            }
        }
    }

    /// 依据样本统计量/直方图解析为可直接求值的 `Stretch`。
    pub fn resolve(&self, stats: &RasterSampleStats) -> Result<Stretch> {
        self.validate()?;
        match self {
            Self::Linear { min, max } => Ok(Stretch::Linear {
                min: *min,
                max: *max,
            }),
            Self::MinMax => {
                let (min, max) = non_degenerate_range(stats.min, stats.max)?;
                Ok(Stretch::MinMax { min, max })
            }
            Self::StdDev { factor } => Stretch::std_dev(stats.mean, stats.std_dev, *factor),
            Self::PercentClip { percent } => {
                let tail = f64::from(*percent) / 100.0;
                let low = stats.histogram.quantile(tail);
                let high = stats.histogram.quantile(1.0 - tail);
                let (min, max) = non_degenerate_range(low, high)?;
                Stretch::percent_clip(min, max, *percent)
            }
            Self::Equalize => {
                let (min, max) = non_degenerate_range(stats.min, stats.max)?;
                let lut = equalize_lut(&stats.histogram);
                Stretch::equalize(min, max, lut)
            }
        }
    }

    /// 依据样本解析 LUT（`range` 为图层固定归一化值域，不随拉伸方式改变）。
    pub fn build_lut(
        &self,
        ramp: &ColorRamp,
        range: ValueRange,
        stats: &RasterSampleStats,
    ) -> Result<StretchLut> {
        ValueRange::new(range.min, range.max)?;
        let stretch = self.resolve(stats)?;
        Ok(StretchLut::build(&stretch, ramp, range))
    }
}

fn equalize_lut(histogram: &RasterHistogram) -> [u8; 256] {
    let mut lut = [128u8; 256];
    let total = histogram.total();
    if total == 0 {
        return lut;
    }
    let bins = &histogram.bins;
    let mut cumulative = Vec::with_capacity(bins.len());
    let mut acc = 0u64;
    for &count in bins {
        acc += count;
        cumulative.push(acc);
    }
    let cdf_min = bins
        .iter()
        .position(|&count| count > 0)
        .map(|index| cumulative[index] as f64 / total as f64)
        .unwrap_or(0.0);
    let denominator = 1.0 - cdf_min;
    if denominator <= f64::EPSILON {
        // 所有有效值落在同一箱：统一映射到色带中点。
        return lut;
    }
    let size = lut.len();
    let bin_count = bins.len() as f64;
    for (index, slot) in lut.iter_mut().enumerate() {
        let position = index as f64 / (size - 1) as f64;
        let bin = ((position * bin_count).floor() as usize).min(bins.len() - 1);
        let cdf = cumulative[bin] as f64 / total as f64;
        let t = ((cdf - cdf_min) / denominator).clamp(0.0, 1.0);
        *slot = (t * 255.0).round() as u8;
    }
    lut
}

// ---------------------------------------------------------------------------
// 分类
// ---------------------------------------------------------------------------

/// 分类方法。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum ClassificationMethod {
    /// 等间隔分类：在样本 `min..=max` 上等分 `classes` 级。
    EqualInterval {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 分位数分类：按直方图累计分布取 `classes` 级分位断点。
    Quantile {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 手动断点分类：`breaks` 为内部断点（不含样本 min/max），必须严格递增且位于样本范围内。
    Manual {
        /// 内部断点（升序）。
        breaks: Vec<f64>,
    },
}

impl ClassificationMethod {
    /// 分级数。
    pub fn class_count(&self) -> usize {
        match self {
            Self::EqualInterval { classes } | Self::Quantile { classes } => *classes,
            Self::Manual { breaks } => breaks.len() + 1,
        }
    }

    /// 校验方法参数。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::EqualInterval { classes } | Self::Quantile { classes } => {
                if *classes == 0 {
                    return Err(HgisError::InvalidInput(
                        "分类级数无效: 0（至少 1 级）".to_string(),
                    ));
                }
                Ok(())
            }
            Self::Manual { breaks } => {
                let mut previous = f64::NEG_INFINITY;
                for (index, &value) in breaks.iter().enumerate() {
                    if !value.is_finite() {
                        return Err(HgisError::InvalidInput(format!(
                            "手动断点 {index} 无效: {value}（要求有限）"
                        )));
                    }
                    if value <= previous {
                        return Err(HgisError::InvalidInput(format!(
                            "手动断点必须严格升序: 第 {index} 个断点 {value} 不大于前一个 {previous}"
                        )));
                    }
                    previous = value;
                }
                Ok(())
            }
        }
    }
}

/// 分类规格（方法 + 每级颜色；`colors` 为空时按 `ramp` 在各级中心采样生成）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassificationSpec {
    /// 分类方法。
    pub method: ClassificationMethod,
    /// 显式每级颜色（RGBA，`0..=1`）；空则用 `ramp` 生成。
    #[serde(default)]
    pub colors: Vec<[f32; 4]>,
    /// 生成每级颜色用的色带（`colors` 非空时不使用）。
    pub ramp: ColorRamp,
}

impl ClassificationSpec {
    /// 用色带自动配色构造分类规格。
    pub fn new(method: ClassificationMethod, ramp: ColorRamp) -> Self {
        Self {
            method,
            colors: Vec::new(),
            ramp,
        }
    }

    /// 设置显式每级颜色（长度必须等于分级数）。
    pub fn with_colors(mut self, colors: Vec<[f32; 4]>) -> Self {
        self.colors = colors;
        self
    }

    /// 分级数。
    pub fn class_count(&self) -> usize {
        self.method.class_count()
    }

    /// 校验分类规格。
    pub fn validate(&self) -> Result<()> {
        self.method.validate()?;
        let class_count = self.method.class_count();
        if !self.colors.is_empty() && self.colors.len() != class_count {
            return Err(HgisError::InvalidInput(format!(
                "分类颜色数 {} 与分级数 {class_count} 不一致",
                self.colors.len()
            )));
        }
        for (index, &color) in self.colors.iter().enumerate() {
            validate_color(color, &format!("分类第 {index} 级"))?;
        }
        if self.colors.is_empty() && self.ramp.stops().len() < 2 {
            return Err(HgisError::InvalidInput(
                "分类自动配色的色带至少需要 2 个色标".to_string(),
            ));
        }
        Ok(())
    }

    /// 依据样本统计量解析分类：输出完整边界（含样本 min/max）与每级区间/颜色。
    pub fn resolve(&self, stats: &RasterSampleStats) -> Result<RasterClassification> {
        self.validate()?;
        let class_count = self.method.class_count();
        let breaks = match &self.method {
            ClassificationMethod::EqualInterval { classes } => {
                let span = stats.max - stats.min;
                let mut breaks = Vec::with_capacity(classes + 1);
                for index in 0..*classes {
                    breaks.push(stats.min + span * index as f64 / *classes as f64);
                }
                breaks.push(stats.max);
                breaks
            }
            ClassificationMethod::Quantile { classes } => {
                let mut breaks = Vec::with_capacity(classes + 1);
                for index in 0..=*classes {
                    let value = if index == 0 {
                        stats.min
                    } else if index == *classes {
                        stats.max
                    } else {
                        stats.histogram.quantile(index as f64 / *classes as f64)
                    };
                    breaks.push(value);
                }
                for index in 1..breaks.len() {
                    if breaks[index] < breaks[index - 1] {
                        breaks[index] = breaks[index - 1];
                    }
                }
                breaks
            }
            ClassificationMethod::Manual { breaks: inner } => {
                let mut previous = stats.min;
                for (index, &value) in inner.iter().enumerate() {
                    if value <= previous || value >= stats.max {
                        return Err(HgisError::InvalidInput(format!(
                            "手动断点 {index} 无效: {value}（必须位于样本范围 {}..{} 内且严格递增）",
                            stats.min, stats.max
                        )));
                    }
                    previous = value;
                }
                let mut breaks = Vec::with_capacity(inner.len() + 2);
                breaks.push(stats.min);
                breaks.extend_from_slice(inner);
                breaks.push(stats.max);
                breaks
            }
        };
        let colors: Vec<[f32; 4]> = if self.colors.is_empty() {
            let count = class_count as f32;
            (0..class_count)
                .map(|index| self.ramp.sample((index as f32 + 0.5) / count))
                .collect()
        } else {
            self.colors.clone()
        };
        let classes = breaks
            .windows(2)
            .zip(colors)
            .map(|(pair, color)| RasterClass {
                min: pair[0],
                max: pair[1],
                color,
            })
            .collect();
        Ok(RasterClassification { breaks, classes })
    }
}

/// 分类结果中的一级：区间 `min..max` 与颜色。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterClass {
    /// 区间下限（含）。
    pub min: f64,
    /// 区间上限（除最后一级外不含；最后一级含上限）。
    pub max: f64,
    /// 本级颜色（RGBA，`0..=1`）。
    pub color: [f32; 4],
}

/// 解析后的分类结果：完整边界与每级颜色。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterClassification {
    /// 完整边界（长度 = 级数 + 1，首尾为样本 min/max）。
    pub breaks: Vec<f64>,
    /// 每级区间与颜色（长度 = 级数）。
    pub classes: Vec<RasterClass>,
}

impl RasterClassification {
    /// 分级数。
    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    /// 数据值所属级下标（低于首级归第 0 级、高于末级归末级；非有限值返回 `None`）。
    pub fn class_index(&self, value: f64) -> Option<usize> {
        if !value.is_finite() || self.classes.is_empty() || self.breaks.len() < 2 {
            return None;
        }
        let first_min = self.classes[0].min;
        let last_index = self.classes.len() - 1;
        if value <= first_min {
            return Some(0);
        }
        if value >= self.classes[last_index].max {
            return Some(last_index);
        }
        let inner = &self.breaks[1..self.breaks.len() - 1];
        let index = inner.partition_point(|&boundary| boundary <= value);
        Some(index.min(last_index))
    }

    /// 数据值对应的分类颜色（非有限值返回 `None`）。
    pub fn color_for(&self, value: f64) -> Option<[f32; 4]> {
        let index = self.class_index(value)?;
        self.classes.get(index).map(|class| class.color)
    }

    /// 生成离散分类 LUT：每个 LUT 条目按数据值落入的级取该级颜色，不插值。
    pub fn build_lut(&self, range: ValueRange) -> Result<StretchLut> {
        ValueRange::new(range.min, range.max)?;
        Ok(StretchLut::from_fn(range, |value| self.color_for(value)))
    }
}

// ---------------------------------------------------------------------------
// 唯一值
// ---------------------------------------------------------------------------

/// 唯一值条目：一个数据值与对应颜色。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UniqueValueEntry {
    /// 唯一数据值（有限且位于值域内）。
    pub value: f64,
    /// 颜色（RGBA，`0..=1`）。
    pub color: [f32; 4],
}

impl UniqueValueEntry {
    /// 构造唯一值条目。
    pub fn new(value: f64, color: [f32; 4]) -> Self {
        Self { value, color }
    }
}

/// 唯一值符号规格：按唯一值列表映射颜色；未匹配值用 `other`，默认透明。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UniqueValuesSpec {
    /// 唯一值 → 颜色列表。
    pub entries: Vec<UniqueValueEntry>,
    /// 未匹配值的颜色；`None` 表示透明（`[0, 0, 0, 0]`）。
    #[serde(default)]
    pub other: Option<[f32; 4]>,
}

impl UniqueValuesSpec {
    /// 构造唯一值规格（未匹配值默认透明）。
    pub fn new(entries: Vec<UniqueValueEntry>) -> Self {
        Self {
            entries,
            other: None,
        }
    }

    /// 设置未匹配值颜色。
    pub fn with_other(mut self, color: [f32; 4]) -> Self {
        self.other = Some(color);
        self
    }

    /// 校验唯一值有限、颜色合法。
    pub fn validate(&self) -> Result<()> {
        for (index, entry) in self.entries.iter().enumerate() {
            if !entry.value.is_finite() {
                return Err(HgisError::InvalidInput(format!(
                    "唯一值 {index} 无效: {}（要求有限）",
                    entry.value
                )));
            }
            validate_color(entry.color, &format!("唯一值 {index}"))?;
        }
        if let Some(color) = self.other {
            validate_color(color, "唯一值 other")?;
        }
        Ok(())
    }

    /// 构建唯一值 LUT：每个唯一值按其归一化位置量化为对应 LUT 条目；
    /// 未匹配条目用 `other`（默认透明），与瓦片归一化字节口径一致。
    pub fn build_lut(&self, range: ValueRange) -> Result<StretchLut> {
        self.validate()?;
        ValueRange::new(range.min, range.max)?;
        let mut entries = [[0u8; 4]; StretchLut::SIZE];
        if let Some(color) = self.other {
            entries.fill(to_rgba8(color));
        }
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.value < range.min || entry.value > range.max {
                return Err(HgisError::InvalidInput(format!(
                    "唯一值 {index}（{}）超出值域 {}..{}",
                    entry.value, range.min, range.max
                )));
            }
            let normalized = range.normalize(entry.value);
            let lut_index = ((normalized * (StretchLut::SIZE - 1) as f32).round() as usize)
                .min(StretchLut::SIZE - 1);
            entries[lut_index] = to_rgba8(entry.color);
        }
        Ok(StretchLut::from_rgba8(entries))
    }
}

// ---------------------------------------------------------------------------
// RGB 合成
// ---------------------------------------------------------------------------

/// RGB 真彩色 / 多波段合成映射：三个波段分别按各自值域归一化后直通输出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RgbMapping {
    /// 红色通道波段下标。
    pub red: u16,
    /// 绿色通道波段下标。
    pub green: u16,
    /// 蓝色通道波段下标。
    pub blue: u16,
    /// 三个通道各自的数据值域（R/G/B）。
    pub ranges: [ValueRange; 3],
}

impl RgbMapping {
    /// 真彩色默认映射：波段 0/1/2 → R/G/B，逐通道 `0..=255`。
    pub fn true_color() -> Self {
        Self::new(0, 1, 2)
    }

    /// 指定波段映射（逐通道值域为 `0..=255`，适合 UInt8 真彩色）。
    pub fn new(red: u16, green: u16, blue: u16) -> Self {
        let range = ValueRange {
            min: 0.0,
            max: 255.0,
        };
        Self {
            red,
            green,
            blue,
            ranges: [range; 3],
        }
    }

    /// 设置逐通道值域（R/G/B）。
    pub fn with_ranges(mut self, ranges: [ValueRange; 3]) -> Self {
        self.ranges = ranges;
        self
    }

    /// 设置单个通道值域（`channel`: 0=R, 1=G, 2=B）。
    pub fn with_range(mut self, channel: usize, range: ValueRange) -> Result<Self> {
        if channel >= 3 {
            return Err(HgisError::InvalidInput(format!(
                "RGB 通道下标无效: {channel}（要求 0..=2）"
            )));
        }
        ValueRange::new(range.min, range.max)?;
        self.ranges[channel] = range;
        Ok(self)
    }

    /// 三个波段下标 `[R, G, B]`。
    pub fn bands(&self) -> [u16; 3] {
        [self.red, self.green, self.blue]
    }

    /// 校验波段下标均在源波段数内、逐通道值域合法。
    pub fn validate(&self, available_bands: u16) -> Result<()> {
        for (channel, &band) in self.bands().iter().enumerate() {
            if band >= available_bands {
                return Err(HgisError::InvalidInput(format!(
                    "RGB 第 {channel} 通道波段 {band} 超出源波段数 {available_bands}"
                )));
            }
        }
        for range in &self.ranges {
            ValueRange::new(range.min, range.max)?;
        }
        Ok(())
    }

    /// 归一化一个 RGB 像素（各自值域；任一分量非有限返回 `None`）。
    pub fn normalize_pixel(&self, pixel: [f64; 3]) -> Option<[u8; 3]> {
        if !pixel.iter().all(|value| value.is_finite()) {
            return None;
        }
        Some([
            to_u8(self.ranges[0].normalize(pixel[0])),
            to_u8(self.ranges[1].normalize(pixel[1])),
            to_u8(self.ranges[2].normalize(pixel[2])),
        ])
    }

    /// 按本映射把多波段瓦片归一化为 RGBA8 瓦片图像（NoData 透明）。
    pub fn to_tile_image(&self, tile: &RasterTile) -> Result<TileImage> {
        self.validate(tile.bands)?;
        TileImage::from_raster_tile_ranges(tile, self.bands(), self.ranges)
    }
}

// ---------------------------------------------------------------------------
// 统一符号规格
// ---------------------------------------------------------------------------

/// 栅格符号规格（可序列化为 JSON 等格式）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RasterSymbolSpec {
    /// 连续拉伸 + 色带。
    Stretch {
        /// 拉伸方式。
        stretch: StretchMethod,
        /// 色带。
        ramp: ColorRamp,
    },
    /// 分级分类。
    Classification {
        /// 分类规格。
        classification: ClassificationSpec,
    },
    /// 唯一值映射。
    UniqueValues {
        /// 唯一值规格。
        unique_values: UniqueValuesSpec,
    },
    /// RGB 真彩色 / 多波段合成（直通，不使用 LUT）。
    Rgb {
        /// RGB 通道映射。
        rgb: RgbMapping,
    },
}

/// 解析后的栅格符号：LUT（拉伸/分类/唯一值）或 RGB 直通映射。
///
/// LUT 内联 256 级 RGBA8（1 KiB）避免热路径堆分配，故枚举尺寸差异是有意为之。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedRasterSymbol {
    /// 256 级 RGBA8 查找表。
    Lut(StretchLut),
    /// RGB 通道映射（直通输出）。
    Rgb(RgbMapping),
}

impl RasterSymbolSpec {
    /// 拉伸符号的便捷构造。
    pub fn stretch(stretch: StretchMethod, ramp: ColorRamp) -> Self {
        Self::Stretch { stretch, ramp }
    }

    /// 分类符号的便捷构造。
    pub fn classification(classification: ClassificationSpec) -> Self {
        Self::Classification { classification }
    }

    /// 唯一值符号的便捷构造。
    pub fn unique_values(unique_values: UniqueValuesSpec) -> Self {
        Self::UniqueValues { unique_values }
    }

    /// RGB 符号的便捷构造。
    pub fn rgb(rgb: RgbMapping) -> Self {
        Self::Rgb { rgb }
    }

    /// 校验规格（不需要样本统计量；RGB 波段越界需在解析后用 `validate` 检查）。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Stretch { stretch, .. } => stretch.validate(),
            Self::Classification { classification } => classification.validate(),
            Self::UniqueValues { unique_values } => unique_values.validate(),
            Self::Rgb { rgb } => {
                for range in &rgb.ranges {
                    ValueRange::new(range.min, range.max)?;
                }
                Ok(())
            }
        }
    }

    /// 依据固定值域与样本统计量解析符号。
    pub fn resolve(
        &self,
        range: ValueRange,
        stats: &RasterSampleStats,
    ) -> Result<ResolvedRasterSymbol> {
        self.validate()?;
        match self {
            Self::Stretch { stretch, ramp } => Ok(ResolvedRasterSymbol::Lut(
                stretch.build_lut(ramp, range, stats)?,
            )),
            Self::Classification { classification } => Ok(ResolvedRasterSymbol::Lut(
                classification.resolve(stats)?.build_lut(range)?,
            )),
            Self::UniqueValues { unique_values } => {
                Ok(ResolvedRasterSymbol::Lut(unique_values.build_lut(range)?))
            }
            Self::Rgb { rgb } => Ok(ResolvedRasterSymbol::Rgb(rgb.clone())),
        }
    }

    /// 解析为 LUT；RGB 直通符号不构建 LUT，返回错误。
    pub fn build_lut(&self, range: ValueRange, stats: &RasterSampleStats) -> Result<StretchLut> {
        match self.resolve(range, stats)? {
            ResolvedRasterSymbol::Lut(lut) => Ok(lut),
            ResolvedRasterSymbol::Rgb(_) => Err(HgisError::InvalidInput(
                "RGB 符号直通输出，不构建 LUT".to_string(),
            )),
        }
    }
}
