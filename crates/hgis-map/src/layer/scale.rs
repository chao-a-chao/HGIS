//! 可见比例范围（T1003）：最小/最大比例分母、范围判断与校验。
//!
//! 约定：比例尺写作 `1:N`，`N` 为比例分母；`N` 越小表示放大得越多。
//! - `min_denominator`：放大极限（可见的最放大比例，如 `1:1_000`）；`None` 表示不限；
//! - `max_denominator`：缩小极限（可见的最缩小比例，如 `1:50_000`）；`None` 表示不限；
//! - 可见区间为闭区间 `[min_denominator, max_denominator]`（两端都可见，避免在边界比例抖动）。

use hgis_core::{HgisError, Result};
use serde::{Deserialize, Serialize};

/// [`ScaleRange`] 的序列化表示（仅在反序列化时做校验）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScaleRangeRepr {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_denominator: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_denominator: Option<f64>,
}

/// 图层可见比例范围：比例分母闭区间 `[min_denominator, max_denominator]`。
///
/// 只能通过 [`ScaleRange::new`] / [`ScaleRange::with_min`] / [`ScaleRange::with_max`] 构造，
/// 非法范围（非有限、`<= 0`、`min > max`）会被拒绝；反序列化走 `TryFrom`，同样校验。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ScaleRangeRepr", into = "ScaleRangeRepr")]
pub struct ScaleRange {
    min_denominator: Option<f64>,
    max_denominator: Option<f64>,
}

/// 校验单个比例分母：`None` 表示不限；`Some` 必须有限且 `> 0`。
fn validate_denominator(label: &str, value: Option<f64>) -> Result<()> {
    if let Some(v) = value
        && (!v.is_finite() || v <= 0.0)
    {
        return Err(HgisError::InvalidInput(format!(
            "{label}必须为有限正数（比例分母），实际 {v}"
        )));
    }
    Ok(())
}

impl ScaleRange {
    /// 不限制比例（任意比例下都可见）。
    pub const fn all() -> Self {
        Self {
            min_denominator: None,
            max_denominator: None,
        }
    }

    /// 创建比例范围并校验：两个分母均为有限正数，且 `min <= max`。
    pub fn new(min_denominator: Option<f64>, max_denominator: Option<f64>) -> Result<Self> {
        let range = Self {
            min_denominator,
            max_denominator,
        };
        range.validate()?;
        Ok(range)
    }

    /// 以 `[min, max]` 比例分母创建。
    pub fn between(min_denominator: f64, max_denominator: f64) -> Result<Self> {
        Self::new(Some(min_denominator), Some(max_denominator))
    }

    /// 校验范围（幂等；字段私有，经构造器创建的范围必然合法）。
    pub fn validate(&self) -> Result<()> {
        validate_denominator("最小比例分母", self.min_denominator)?;
        validate_denominator("最大比例分母", self.max_denominator)?;
        if let (Some(min), Some(max)) = (self.min_denominator, self.max_denominator)
            && min > max
        {
            return Err(HgisError::InvalidInput(format!(
                "最小比例分母 {min} 不能大于最大比例分母 {max}"
            )));
        }
        Ok(())
    }

    /// 放大极限（可见的最放大比例分母）。
    pub const fn min_denominator(&self) -> Option<f64> {
        self.min_denominator
    }

    /// 缩小极限（可见的最缩小比例分母）。
    pub const fn max_denominator(&self) -> Option<f64> {
        self.max_denominator
    }

    /// 返回仅替换放大极限的新范围（校验失败不改动原范围）。
    pub fn with_min(self, min_denominator: Option<f64>) -> Result<Self> {
        Self::new(min_denominator, self.max_denominator)
    }

    /// 返回仅替换缩小极限的新范围（校验失败不改动原范围）。
    pub fn with_max(self, max_denominator: Option<f64>) -> Result<Self> {
        Self::new(self.min_denominator, max_denominator)
    }

    /// 是否两方向都不限。
    pub fn is_unbounded(&self) -> bool {
        self.min_denominator.is_none() && self.max_denominator.is_none()
    }

    /// 给定比例分母是否落在范围内（闭区间）。
    ///
    /// 非法分母（非有限或 `<= 0`）一律返回 `false`。
    pub fn contains(&self, denominator: f64) -> bool {
        if !denominator.is_finite() || denominator <= 0.0 {
            return false;
        }
        let above_min = self
            .min_denominator
            .is_none_or(|min| denominator >= min);
        let below_max = self
            .max_denominator
            .is_none_or(|max| denominator <= max);
        above_min && below_max
    }
}

impl Default for ScaleRange {
    fn default() -> Self {
        Self::all()
    }
}

impl TryFrom<ScaleRangeRepr> for ScaleRange {
    type Error = HgisError;

    fn try_from(repr: ScaleRangeRepr) -> Result<Self> {
        Self::new(repr.min_denominator, repr.max_denominator)
    }
}

impl From<ScaleRange> for ScaleRangeRepr {
    fn from(range: ScaleRange) -> Self {
        Self {
            min_denominator: range.min_denominator,
            max_denominator: range.max_denominator,
        }
    }
}
