//! 扫描过滤条件：外包框、属性谓词、字段裁剪与行数上限。
//!
//! 语义约定：
//! - `bbox` 按几何的外包矩形相交（闭区间）过滤，空值几何与空几何不匹配；
//! - 属性谓词采用 SQL 式空值语义：除 `IsNull` / `IsNotNull` 外，空值一律不匹配（包括 `Ne`）；
//! - `Not` 对已求值的布尔结果取反（`Not` 内部的空值比较结果为 `false`，取反后为 `true`）；
//! - 字段裁剪仅保留几何列 + 请求的属性列（按请求顺序输出），空字段列表表示仅几何。

use std::cmp::Ordering;

use hgis_geom::Extent;

use crate::error::{DataError, Result};
use crate::model::{Field, FieldType, RowView, Scalar, Schema};

/// 比较运算符。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareOp {
    /// 等于。
    Eq,
    /// 不等于。
    Ne,
    /// 小于。
    Lt,
    /// 小于等于。
    Le,
    /// 大于。
    Gt,
    /// 大于等于。
    Ge,
}

impl CompareOp {
    /// 运算符名称（用于错误信息与调试）。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }

    fn apply(self, ordering: Ordering) -> bool {
        match self {
            Self::Eq => ordering == Ordering::Equal,
            Self::Ne => ordering != Ordering::Equal,
            Self::Lt => ordering == Ordering::Less,
            Self::Le => ordering != Ordering::Greater,
            Self::Gt => ordering == Ordering::Greater,
            Self::Ge => ordering != Ordering::Less,
        }
    }
}

/// 属性谓词（可组合的逻辑表达式）。
#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    /// 字段与标量比较（字段为空值时不匹配）。
    Compare {
        /// 字段名。
        field: String,
        /// 比较运算符。
        op: CompareOp,
        /// 比较目标值（不能为 `Null`）。
        value: Scalar,
    },
    /// 字段为空值。
    IsNull {
        /// 字段名。
        field: String,
    },
    /// 字段非空。
    IsNotNull {
        /// 字段名。
        field: String,
    },
    /// 全部子谓词成立（空列表恒为真）。
    And(Vec<Predicate>),
    /// 任一子谓词成立（空列表恒为假）。
    Or(Vec<Predicate>),
    /// 子谓词取反。
    Not(Box<Predicate>),
}

impl Predicate {
    /// 构造字段比较谓词。
    pub fn compare(field: impl Into<String>, op: CompareOp, value: Scalar) -> Self {
        Self::Compare {
            field: field.into(),
            op,
            value,
        }
    }

    /// `field = value`。
    pub fn eq(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Eq, value)
    }

    /// `field <> value`。
    pub fn ne(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Ne, value)
    }

    /// `field < value`。
    pub fn lt(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Lt, value)
    }

    /// `field <= value`。
    pub fn le(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Le, value)
    }

    /// `field > value`。
    pub fn gt(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Gt, value)
    }

    /// `field >= value`。
    pub fn ge(field: impl Into<String>, value: Scalar) -> Self {
        Self::compare(field, CompareOp::Ge, value)
    }

    /// `field IS NULL`。
    pub fn is_null(field: impl Into<String>) -> Self {
        Self::IsNull {
            field: field.into(),
        }
    }

    /// `field IS NOT NULL`。
    pub fn is_not_null(field: impl Into<String>) -> Self {
        Self::IsNotNull {
            field: field.into(),
        }
    }

    /// 逻辑与。
    pub fn and(predicates: impl IntoIterator<Item = Predicate>) -> Self {
        Self::And(predicates.into_iter().collect())
    }

    /// 逻辑或。
    pub fn or(predicates: impl IntoIterator<Item = Predicate>) -> Self {
        Self::Or(predicates.into_iter().collect())
    }

    /// 逻辑非。
    pub fn negate(predicate: Predicate) -> Self {
        Self::Not(Box::new(predicate))
    }

    /// 按 Schema 校验谓词（字段存在、比较值类型兼容、比较值非空）。
    pub fn validate(&self, schema: &Schema) -> Result<()> {
        match self {
            Self::Compare { field, op, value } => {
                let Some(definition) = schema.field(field) else {
                    return Err(DataError::InvalidFilter(format!("未知字段: {field}")));
                };
                validate_compare_value(definition, *op, value)
            }
            Self::IsNull { field } | Self::IsNotNull { field } => {
                if schema.field(field).is_none() {
                    return Err(DataError::InvalidFilter(format!("未知字段: {field}")));
                }
                Ok(())
            }
            Self::And(children) | Self::Or(children) => {
                for child in children {
                    child.validate(schema)?;
                }
                Ok(())
            }
            Self::Not(child) => child.validate(schema),
        }
    }

    /// 收集谓词引用的字段名（按出现顺序，可能重复）。
    pub fn collect_fields(&self, out: &mut Vec<String>) {
        match self {
            Self::Compare { field, .. } | Self::IsNull { field } | Self::IsNotNull { field } => {
                out.push(field.clone());
            }
            Self::And(children) | Self::Or(children) => {
                for child in children {
                    child.collect_fields(out);
                }
            }
            Self::Not(child) => child.collect_fields(out),
        }
    }

    /// 对一行求值（未通过校验的谓词遇到未知字段返回 `false`，不 panic）。
    pub fn matches(&self, row: &RowView<'_>) -> bool {
        self.matches_with(&|field| row.get(field))
    }

    /// 对一组属性值求值（用于不构造行视图的流式扫描；未知字段按空值处理）。
    pub fn matches_attributes(&self, schema: &Schema, attributes: &[Scalar]) -> bool {
        self.matches_with(&|field| {
            schema
                .field_index(field)
                .and_then(|index| attributes.get(index).cloned())
        })
    }

    fn matches_with<F>(&self, get: &F) -> bool
    where
        F: Fn(&str) -> Option<Scalar>,
    {
        match self {
            Self::Compare { field, op, value } => {
                let Some(actual) = get(field) else {
                    return false;
                };
                if actual.is_null() {
                    return false;
                }
                compare_scalars(&actual, value).is_some_and(|ordering| op.apply(ordering))
            }
            Self::IsNull { field } => matches!(get(field), Some(Scalar::Null)),
            Self::IsNotNull { field } => get(field).is_some_and(|value| !value.is_null()),
            Self::And(children) => children.iter().all(|child| child.matches_with(get)),
            Self::Or(children) => children.iter().any(|child| child.matches_with(get)),
            Self::Not(child) => !child.matches_with(get),
        }
    }
}

impl std::ops::Not for Predicate {
    type Output = Self;

    fn not(self) -> Self::Output {
        Self::Not(Box::new(self))
    }
}

fn validate_compare_value(field: &Field, op: CompareOp, value: &Scalar) -> Result<()> {
    if value.is_null() {
        return Err(DataError::InvalidFilter(format!(
            "字段 {} 的 {} 比较不接受空值，请使用 IS NULL / IS NOT NULL",
            field.name(),
            op.name()
        )));
    }
    let compatible = match field.data_type() {
        FieldType::Bool => matches!(value, Scalar::Bool(_)),
        FieldType::Utf8 => matches!(value, Scalar::Utf8(_)),
        FieldType::Binary => matches!(value, Scalar::Binary(_)),
        data_type if data_type.is_numeric() => value.data_type().is_some_and(FieldType::is_numeric),
        _ => false,
    };
    if compatible {
        Ok(())
    } else {
        Err(DataError::InvalidFilter(format!(
            "字段 {} 类型 {} 与比较值类型 {} 不兼容",
            field.name(),
            field.data_type().name(),
            value.data_type().map(FieldType::name).unwrap_or("null")
        )))
    }
}

fn numeric_as_f64(value: &Scalar) -> Option<f64> {
    match value {
        Scalar::Int32(v) => Some(f64::from(*v)),
        Scalar::Int64(v) => Some(*v as f64),
        Scalar::Float32(v) => Some(f64::from(*v)),
        Scalar::Float64(v) => Some(*v),
        _ => None,
    }
}

/// 标量比较：整数之间精确比较，混合数值提升为 f64，NaN 与不兼容类型返回 `None`。
pub(crate) fn compare_scalars(left: &Scalar, right: &Scalar) -> Option<Ordering> {
    match (left, right) {
        (Scalar::Bool(a), Scalar::Bool(b)) => Some(a.cmp(b)),
        (Scalar::Utf8(a), Scalar::Utf8(b)) => Some(a.cmp(b)),
        (Scalar::Binary(a), Scalar::Binary(b)) => Some(a.cmp(b)),
        (Scalar::Int32(a), Scalar::Int32(b)) => Some(a.cmp(b)),
        (Scalar::Int32(a), Scalar::Int64(b)) => Some(i64::from(*a).cmp(b)),
        (Scalar::Int64(a), Scalar::Int32(b)) => Some(a.cmp(&i64::from(*b))),
        (Scalar::Int64(a), Scalar::Int64(b)) => Some(a.cmp(b)),
        (Scalar::Float32(a), Scalar::Float32(b)) => a.partial_cmp(b),
        (Scalar::Float64(a), Scalar::Float64(b)) => a.partial_cmp(b),
        (a, b) => numeric_as_f64(a)?.partial_cmp(&numeric_as_f64(b)?),
    }
}

/// 扫描过滤条件（支持下推：外包框、属性谓词、字段裁剪、行数上限）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScanFilter {
    bbox: Option<Extent>,
    predicate: Option<Predicate>,
    fields: Option<Vec<String>>,
    limit: Option<usize>,
}

impl ScanFilter {
    /// 空过滤（扫描全部要素、全部字段）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 外包框过滤条件。
    pub fn bbox(&self) -> Option<Extent> {
        self.bbox
    }

    /// 属性谓词。
    pub fn predicate(&self) -> Option<&Predicate> {
        self.predicate.as_ref()
    }

    /// 字段裁剪列表（`None` 表示不裁剪）。
    pub fn fields(&self) -> Option<&[String]> {
        self.fields.as_deref()
    }

    /// 行数上限（在过滤之后生效）。
    pub fn limit(&self) -> Option<usize> {
        self.limit
    }

    /// 是否没有任何过滤条件。
    pub fn is_empty(&self) -> bool {
        self.bbox.is_none()
            && self.predicate.is_none()
            && self.fields.is_none()
            && self.limit.is_none()
    }

    /// 设置外包框过滤。
    pub fn with_bbox(mut self, bbox: Extent) -> Self {
        self.bbox = Some(bbox);
        self
    }

    /// 设置属性谓词。
    pub fn with_predicate(mut self, predicate: Predicate) -> Self {
        self.predicate = Some(predicate);
        self
    }

    /// 设置字段裁剪列表（按给定顺序输出）。
    pub fn with_fields<I, S>(mut self, fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.fields = Some(fields.into_iter().map(Into::into).collect());
        self
    }

    /// 设置行数上限（过滤之后最多返回的行数）。
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// 按 Schema 校验过滤条件。
    pub fn validate(&self, schema: &Schema) -> Result<()> {
        if let Some(bbox) = self.bbox {
            Extent::new(bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y)
                .map_err(|err| DataError::InvalidFilter(format!("bbox 无效: {err}")))?;
        }
        if let Some(predicate) = &self.predicate {
            predicate.validate(schema)?;
        }
        if let Some(fields) = &self.fields {
            let geometry_name = schema.geometry_name();
            let mut seen = std::collections::HashSet::with_capacity(fields.len());
            for name in fields {
                if name == geometry_name {
                    return Err(DataError::InvalidFilter(format!(
                        "字段名 {name} 与几何字段冲突"
                    )));
                }
                if schema.field(name).is_none() {
                    return Err(DataError::InvalidFilter(format!("未知字段: {name}")));
                }
                if !seen.insert(name.as_str()) {
                    return Err(DataError::InvalidFilter(format!("字段重复: {name}")));
                }
            }
        }
        Ok(())
    }

    /// 计算输出 Schema（字段裁剪后；未裁剪时返回原 Schema 的克隆）。
    pub fn project_schema(&self, schema: &Schema) -> Result<Schema> {
        self.validate(schema)?;
        let Some(fields) = &self.fields else {
            return Ok(schema.clone());
        };
        let projected: Vec<Field> = fields
            .iter()
            .filter_map(|name| schema.field(name).cloned())
            .collect();
        let projected = Schema::new(projected, schema.geometry_type())
            .and_then(|projected| projected.with_geometry_name(schema.geometry_name().to_string()))
            .map_err(|err| DataError::InvalidFilter(err.to_string()))?;
        Ok(projected)
    }
}
