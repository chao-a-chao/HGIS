//! 分级算法库（T1012，对应 M05-03 分级算法）。
//!
//! 统一入口：[`classify`] 接收数值切片、[`ClassificationMethod`] 与 [`ClassificationOptions`]，
//! 返回完整断点（含首尾 min/max）、每级统计量（计数/极值/均值/总体标准差）与诊断信息。
//!
//! # 口径约定
//!
//! - **非有限值**：`NaN`、`+∞`、`-∞` 不参与任何计算，只计入 `ignored_count`；
//!   全部为非有限值（或无输入）时返回 `HgisError::InvalidInput`。
//! - **区间归属**：断点数组 `breaks = [b_0, b_1, ..., b_k]`，`b_0 = min`、`b_k = max`；
//!   第 `i` 级区间为 `(b_i, b_{i+1}]`（第一级含 `min`），即断点值归入**较低**一级，
//!   最大值归入最后一级。相邻断点允许相等（空级，统计量为 `None`）。
//! - **全相同值**：`min == max` 时（手动断点为空）折叠为单级 `[v, v]`。
//! - **抽样加速**：分位数与 Jenks 在 `values.len() > max_samples` 且策略为
//!   [`SamplingPolicy::Auto`] 时，按确定等距下标抽取 `max_samples` 个有效值后排序优化，
//!   结果完全可复现；[`SamplingPolicy::Disabled`] 关闭抽样做全量精确计算。
//!   其余算法只需一次线性扫描（极值/均值/标准差/手动断点），始终使用全量数据。

use hgis_core::{HgisError, Result};
use serde::{Deserialize, Serialize};

/// 分级方法。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum ClassificationMethod {
    /// 等间隔：在 `[min, max]` 上等分 `classes` 级。
    EqualInterval {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 分位数：按线性插值分位点（numpy 默认 / R type 7）取 `classes + 1` 个断点。
    Quantile {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 自然断点（Fisher-Jenks 最优分割，最小化类内平方和）。
    Jenks {
        /// 分级数（至少 1）；超过唯一值数时有效级数收缩到唯一值数。
        classes: usize,
    },
    /// 标准差：以均值为中心、总体标准差为级宽切分，内部断点
    /// `mean + (i - classes / 2) * std`（钳制到 `[min, max]`），两端取样本极值。
    StandardDeviation {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 几何间隔：按 `min * (max / min)^(i / classes)` 等比切分（要求全部有效值 `> 0`）。
    GeometricInterval {
        /// 分级数（至少 1）。
        classes: usize,
    },
    /// 手动断点：`breaks` 为内部断点（不含样本 min/max），必须有限、严格递增，
    /// 且严格位于样本范围 `(min, max)` 内。
    Manual {
        /// 内部断点（升序）。
        breaks: Vec<f64>,
    },
}

impl ClassificationMethod {
    /// 返回请求的分级数（手动断点为内部断点数 + 1）。
    pub fn class_count(&self) -> usize {
        match self {
            Self::Manual { breaks } => breaks.len() + 1,
            Self::EqualInterval { classes }
            | Self::Quantile { classes }
            | Self::Jenks { classes }
            | Self::StandardDeviation { classes }
            | Self::GeometricInterval { classes } => *classes,
        }
    }

    /// 校验方法参数：分级数至少为 1；手动断点有限且严格递增。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::EqualInterval { classes }
            | Self::Quantile { classes }
            | Self::Jenks { classes }
            | Self::StandardDeviation { classes }
            | Self::GeometricInterval { classes } => {
                if *classes == 0 {
                    return Err(HgisError::InvalidInput(
                        "分级数无效: 0（至少 1 级）".to_string(),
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
                            "手动断点必须严格递增: 第 {index} 个断点 {value} 不大于前一个 {previous}"
                        )));
                    }
                    previous = value;
                }
                Ok(())
            }
        }
    }
}

/// 大数据抽样策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplingPolicy {
    /// 自动：有效值数超过 `max_samples` 时对分位数/Jenks 抽样，否则全量。
    Auto,
    /// 关闭抽样：始终使用全部有效值精确计算。
    Disabled,
}

/// 分级选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassificationOptions {
    /// 抽样策略（默认 [`SamplingPolicy::Auto`]）。
    pub sampling: SamplingPolicy,
    /// 自动抽样的最大样本数（默认 [`ClassificationOptions::DEFAULT_MAX_SAMPLES`]，至少 2）。
    pub max_samples: usize,
}

impl ClassificationOptions {
    /// 默认自动抽样样本上限：2048。
    pub const DEFAULT_MAX_SAMPLES: usize = 2048;

    /// 关闭抽样，始终精确计算。
    pub const fn exact() -> Self {
        Self {
            sampling: SamplingPolicy::Disabled,
            max_samples: Self::DEFAULT_MAX_SAMPLES,
        }
    }

    /// 校验选项。
    pub fn validate(&self) -> Result<()> {
        if self.max_samples < 2 {
            return Err(HgisError::InvalidInput(format!(
                "抽样上限无效: {}（至少 2）",
                self.max_samples
            )));
        }
        Ok(())
    }
}

impl Default for ClassificationOptions {
    fn default() -> Self {
        Self {
            sampling: SamplingPolicy::Auto,
            max_samples: Self::DEFAULT_MAX_SAMPLES,
        }
    }
}

/// 单级统计量（只统计归属于该级的有效有限值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassStats {
    /// 该级值的数量（空级为 0）。
    pub count: usize,
    /// 最小值（空级为 `None`）。
    pub min: Option<f64>,
    /// 最大值（空级为 `None`）。
    pub max: Option<f64>,
    /// 均值（空级为 `None`）。
    pub mean: Option<f64>,
    /// 总体标准差（空级为 `None`，单值为 `Some(0.0)`）。
    pub std_dev: Option<f64>,
}

/// 分级结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Classification {
    /// 完整断点数组 `[min, ..., max]`，长度 = 级数 + 1，非递减。
    pub breaks: Vec<f64>,
    /// 每级统计量，长度 = `breaks.len() - 1`。
    pub classes: Vec<ClassStats>,
    /// 有效值的全局最小值。
    pub min: f64,
    /// 有效值的全局最大值。
    pub max: f64,
    /// 参与统计的有效有限值个数。
    pub valid_count: usize,
    /// 被忽略的非有限值（NaN/±∞）个数。
    pub ignored_count: usize,
    /// 是否对断点优化做了抽样。
    pub sampled: bool,
    /// 断点优化实际使用的值个数（抽样时为样本数，否则为 `valid_count`）。
    pub sample_size: usize,
}

impl Classification {
    /// 返回分级数。
    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    /// 按左开右闭 `(b_i, b_{i+1}]`（第一级含 min）归属值；非有限或越界返回 `None`。
    pub fn class_index(&self, value: f64) -> Option<usize> {
        if !value.is_finite() || self.breaks.len() < 2 {
            return None;
        }
        let min = self.breaks[0];
        let max = self.breaks[self.breaks.len() - 1];
        if value < min || value > max {
            return None;
        }
        let interiors = &self.breaks[1..self.breaks.len() - 1];
        Some(interiors.partition_point(|&boundary| boundary < value))
    }
}

/// 逐值归类并更新单级统计（Welford 在线均值/方差）。
#[derive(Clone, Default)]
struct ClassAcc {
    count: usize,
    min: f64,
    max: f64,
    mean: f64,
    m2: f64,
}

impl ClassAcc {
    fn add(&mut self, value: f64) {
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        self.count += 1;
        let delta = value - self.mean;
        self.mean += delta / self.count as f64;
        let delta2 = value - self.mean;
        self.m2 += delta * delta2;
    }

    fn finish(self) -> ClassStats {
        if self.count == 0 {
            return ClassStats {
                count: 0,
                min: None,
                max: None,
                mean: None,
                std_dev: None,
            };
        }
        ClassStats {
            count: self.count,
            min: Some(self.min),
            max: Some(self.max),
            mean: Some(self.mean),
            std_dev: Some((self.m2 / self.count as f64).max(0.0).sqrt()),
        }
    }
}

/// 全量均值与总体标准差。
fn mean_and_std_dev(values: &[f64]) -> (f64, f64) {
    let mut acc = ClassAcc::default();
    for &value in values {
        acc.add(value);
    }
    let stats = acc.finish();
    (stats.mean.unwrap_or(0.0), stats.std_dev.unwrap_or(0.0))
}

/// 线性插值分位数（numpy 默认 type 7；`sorted` 非空且升序，`q ∈ [0, 1]`）。
fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let h = q.clamp(0.0, 1.0) * (n - 1) as f64;
    let lower = h.floor() as usize;
    let upper = h.ceil() as usize;
    if lower == upper {
        sorted[lower]
    } else {
        let fraction = h - lower as f64;
        sorted[lower] + (sorted[upper] - sorted[lower]) * fraction
    }
}

/// 按确定性等距下标抽取样本并升序排序。
fn sample_sorted(values: &[f64], max_samples: usize) -> Vec<f64> {
    let n = values.len();
    let count = max_samples.min(n);
    let mut sample = Vec::with_capacity(count);
    if count == n {
        sample.extend_from_slice(values);
    } else {
        let denominator = (count - 1) as u128;
        for index in 0..count {
            let source = ((index as u128) * ((n - 1) as u128) / denominator) as usize;
            sample.push(values[source]);
        }
    }
    sample.sort_unstable_by(f64::total_cmp);
    sample
}

/// Fisher-Jenks 最优分割：对已排序样本返回最小类内平方和的 `k + 1` 个断点。
fn jenks_sorted(sorted: &[f64], requested: usize) -> Vec<f64> {
    let n = sorted.len();
    if n == 0 {
        return Vec::new();
    }
    let first = sorted[0];
    let last = sorted[n - 1];
    if first == last {
        return vec![first, last];
    }
    // 有效级数不超过唯一值数（相同值不拆分）。
    let mut unique = 1usize;
    for pair in sorted.windows(2) {
        if pair[1] != pair[0] {
            unique += 1;
        }
    }
    let k = requested.min(unique).max(1);
    if k == 1 {
        return vec![first, last];
    }

    // 前缀和用于 O(1) 计算区间 [i, j) 的平方误差和。
    let mut prefix = vec![0.0_f64; n + 1];
    let mut prefix_sq = vec![0.0_f64; n + 1];
    for (index, &value) in sorted.iter().enumerate() {
        prefix[index + 1] = prefix[index] + value;
        prefix_sq[index + 1] = prefix_sq[index] + value * value;
    }
    let cost = |i: usize, j: usize| -> f64 {
        let count = (j - i) as f64;
        let sum = prefix[j] - prefix[i];
        let sum_sq = prefix_sq[j] - prefix_sq[i];
        (sum_sq - sum * sum / count).max(0.0)
    };

    let mut dp = vec![vec![f64::INFINITY; n + 1]; k + 1];
    let mut back = vec![vec![0usize; n + 1]; k + 1];
    dp[0][0] = 0.0;
    for classes in 1..=k {
        let (done, rest) = dp.split_at_mut(classes);
        let previous_row = &done[classes - 1];
        let current_row = &mut rest[0];
        let back_row = &mut back[classes];
        for end in classes..=n {
            let mut best = f64::INFINITY;
            let mut best_start = classes - 1;
            for (start, &previous) in previous_row[..end].iter().enumerate().skip(classes - 1) {
                if !previous.is_finite() {
                    continue;
                }
                let candidate = previous + cost(start, end);
                if candidate < best {
                    best = candidate;
                    best_start = start;
                }
            }
            current_row[end] = best;
            back_row[end] = best_start;
        }
    }

    // 回溯每级的结束下标（开区间），生成前 k-1 级的上界。
    let mut ends = vec![0usize; k];
    let mut end = n;
    for classes in (1..=k).rev() {
        ends[classes - 1] = end;
        end = back[classes][end];
    }
    let mut breaks = Vec::with_capacity(k + 1);
    breaks.push(first);
    for &segment_end in &ends[..k - 1] {
        breaks.push(sorted[segment_end - 1]);
    }
    breaks.push(last);
    breaks
}

/// 按方法生成断点，返回 `(breaks, sampled, sample_size)`。
fn compute_breaks(
    valid: &[f64],
    min: f64,
    max: f64,
    method: &ClassificationMethod,
    options: ClassificationOptions,
) -> (Vec<f64>, bool, usize) {
    let n = valid.len();
    match method {
        ClassificationMethod::EqualInterval { classes } => {
            let span = max - min;
            let mut breaks = Vec::with_capacity(classes + 1);
            for index in 0..=*classes {
                let value = if index == *classes {
                    max
                } else {
                    min + span * index as f64 / *classes as f64
                };
                breaks.push(value);
            }
            (breaks, false, n)
        }
        ClassificationMethod::Quantile { classes } => {
            let should_sample = options.sampling == SamplingPolicy::Auto && n > options.max_samples;
            let sorted = if should_sample {
                sample_sorted(valid, options.max_samples)
            } else {
                let mut all = valid.to_vec();
                all.sort_unstable_by(f64::total_cmp);
                all
            };
            let mut breaks = Vec::with_capacity(classes + 1);
            for index in 0..=*classes {
                let value = if index == 0 {
                    min
                } else if index == *classes {
                    max
                } else {
                    quantile_sorted(&sorted, index as f64 / *classes as f64)
                };
                breaks.push(value);
            }
            // 浮点插值保证单调非递减（理论已单调，防御性钳制）。
            for index in 1..breaks.len() {
                if breaks[index] < breaks[index - 1] {
                    breaks[index] = breaks[index - 1];
                }
            }
            (breaks, should_sample, sorted.len())
        }
        ClassificationMethod::Jenks { classes } => {
            let should_sample = options.sampling == SamplingPolicy::Auto && n > options.max_samples;
            let sorted = if should_sample {
                sample_sorted(valid, options.max_samples)
            } else {
                let mut all = valid.to_vec();
                all.sort_unstable_by(f64::total_cmp);
                all
            };
            let breaks = jenks_sorted(&sorted, *classes);
            (breaks, should_sample, sorted.len())
        }
        ClassificationMethod::StandardDeviation { classes } => {
            let (mean, std_dev) = mean_and_std_dev(valid);
            let mut breaks = Vec::with_capacity(classes + 1);
            breaks.push(min);
            for index in 1..*classes {
                let raw = mean + (index as f64 - *classes as f64 / 2.0) * std_dev;
                breaks.push(raw.clamp(min, max));
            }
            breaks.push(max);
            (breaks, false, n)
        }
        ClassificationMethod::GeometricInterval { classes } => {
            let log_min = min.ln();
            let log_max = max.ln();
            let mut breaks = Vec::with_capacity(classes + 1);
            for index in 0..=*classes {
                let value = if index == 0 {
                    min
                } else if index == *classes {
                    max
                } else {
                    (log_min + (log_max - log_min) * index as f64 / *classes as f64).exp()
                };
                breaks.push(value);
            }
            (breaks, false, n)
        }
        ClassificationMethod::Manual { breaks: inner } => {
            let mut breaks = Vec::with_capacity(inner.len() + 2);
            breaks.push(min);
            breaks.extend_from_slice(inner);
            breaks.push(max);
            (breaks, false, n)
        }
    }
}

/// 对数值切片执行分级。
///
/// # 规则
///
/// - 忽略 `NaN`/±∞ 并计入 `ignored_count`；无有效值时返回 `HgisError::InvalidInput`。
/// - `classes == 0`、手动断点非法（非有限、重复、乱序或不在 `(min, max)` 内）、
///   几何间隔遇到非正值、`max_samples < 2` 均返回 `HgisError::InvalidInput`。
/// - 所有有效值相同时（手动断点为空）返回单级 `[v, v]`。
/// - 采样策略见 [`ClassificationOptions`]；结果与输入顺序无关（抽样按输入下标等距抽取，
///   同一输入多次调用完全一致）。
///
/// # 示例
///
/// ```
/// use hgis_map::classification::{classify, ClassificationMethod, ClassificationOptions};
///
/// let values = [1.0, 2.0, 3.0, 4.0, 5.0];
/// let result = classify(
///     &values,
///     &ClassificationMethod::EqualInterval { classes: 2 },
///     ClassificationOptions::default(),
/// )
/// .expect("分类成功");
/// assert_eq!(result.breaks, vec![1.0, 3.0, 5.0]);
/// assert_eq!(result.classes[0].count, 3); // 第一级含 min：1, 2, 3
/// ```
pub fn classify(
    values: &[f64],
    method: &ClassificationMethod,
    options: ClassificationOptions,
) -> Result<Classification> {
    method.validate()?;
    options.validate()?;

    let mut valid = Vec::with_capacity(values.len());
    let mut ignored_count = 0usize;
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for &value in values {
        if value.is_finite() {
            valid.push(value);
            min = min.min(value);
            max = max.max(value);
        } else {
            ignored_count += 1;
        }
    }
    if valid.is_empty() {
        return Err(HgisError::InvalidInput(
            "无有效数值：输入为空或全部为 NaN/∞".to_string(),
        ));
    }

    if matches!(method, ClassificationMethod::GeometricInterval { .. }) && min <= 0.0 {
        return Err(HgisError::InvalidInput(format!(
            "几何间隔要求所有有效值大于 0，实际最小值 {min}"
        )));
    }
    if let ClassificationMethod::Manual { breaks } = method {
        for (index, &value) in breaks.iter().enumerate() {
            if value <= min || value >= max {
                return Err(HgisError::InvalidInput(format!(
                    "手动断点 {index} 无效: {value}（必须严格位于样本范围 {min}..{max} 内）"
                )));
            }
        }
    }

    let valid_count = valid.len();
    let all_equal = min == max;
    let (breaks, sampled, sample_size) = if all_equal {
        (vec![min, max], false, valid_count)
    } else {
        compute_breaks(&valid, min, max, method, options)
    };

    let class_count = breaks.len() - 1;
    let mut accumulators = vec![ClassAcc::default(); class_count];
    for &value in &valid {
        // 断点首尾即 min/max，有效值必在范围内。
        let interiors = &breaks[1..breaks.len() - 1];
        let index = interiors.partition_point(|&boundary| boundary < value);
        accumulators[index].add(value);
    }
    let classes = accumulators.into_iter().map(ClassAcc::finish).collect();

    Ok(Classification {
        breaks,
        classes,
        min,
        max,
        valid_count,
        ignored_count,
        sampled,
        sample_size,
    })
}

#[cfg(test)]
mod tests;
