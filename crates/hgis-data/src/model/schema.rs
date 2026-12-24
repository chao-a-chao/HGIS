//! Schema：几何类型 + 属性字段定义。

use std::collections::HashSet;

use hgis_geom::GeoArrowType;
use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};

/// 属性字段数据类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// 布尔。
    Bool,
    /// 32 位有符号整数。
    Int32,
    /// 64 位有符号整数（要素 ID 常用）。
    Int64,
    /// 32 位浮点。
    Float32,
    /// 64 位浮点。
    Float64,
    /// UTF-8 字符串。
    Utf8,
    /// 二进制字节串。
    Binary,
}

impl FieldType {
    /// 类型名称（用于错误信息与 Schema 序列化）。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int32 => "int32",
            Self::Int64 => "int64",
            Self::Float32 => "float32",
            Self::Float64 => "float64",
            Self::Utf8 => "utf8",
            Self::Binary => "binary",
        }
    }

    /// 是否数值类型（Int32 / Int64 / Float32 / Float64）。
    pub const fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::Int32 | Self::Int64 | Self::Float32 | Self::Float64
        )
    }
}

/// 属性字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    name: String,
    data_type: FieldType,
    nullable: bool,
}

impl Field {
    /// 构造可空字段。
    pub fn new(name: impl Into<String>, data_type: FieldType) -> Self {
        Self {
            name: name.into(),
            data_type,
            nullable: true,
        }
    }

    /// 设置是否可空。
    pub fn with_nullable(mut self, nullable: bool) -> Self {
        self.nullable = nullable;
        self
    }

    /// 字段名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 字段类型。
    pub fn data_type(&self) -> FieldType {
        self.data_type
    }

    /// 是否允许空值。
    pub fn is_nullable(&self) -> bool {
        self.nullable
    }
}

/// 要素 Schema：几何字段名 + 几何类型 + 属性字段列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    fields: Vec<Field>,
    geometry_name: String,
    geometry_type: GeoArrowType,
}

impl Schema {
    /// 默认几何字段名。
    pub const DEFAULT_GEOMETRY_NAME: &'static str = "geometry";

    /// 构造 Schema（几何字段名默认 `geometry`）。
    pub fn new(fields: Vec<Field>, geometry_type: GeoArrowType) -> Result<Self> {
        let schema = Self {
            fields,
            geometry_name: Self::DEFAULT_GEOMETRY_NAME.to_string(),
            geometry_type,
        };
        schema.validate()?;
        Ok(schema)
    }

    /// 设置几何字段名并校验。
    pub fn with_geometry_name(mut self, name: impl Into<String>) -> Result<Self> {
        self.geometry_name = name.into();
        self.validate()?;
        Ok(self)
    }

    /// 属性字段列表。
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// 按名称查找字段。
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// 按名称查找字段下标。
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }

    /// 几何字段名。
    pub fn geometry_name(&self) -> &str {
        &self.geometry_name
    }

    /// 几何类型。
    pub fn geometry_type(&self) -> GeoArrowType {
        self.geometry_type
    }

    /// 属性字段数量。
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// 是否没有属性字段。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// 校验：几何字段名非空、字段名非空且唯一、字段名不与几何字段名冲突。
    pub fn validate(&self) -> Result<()> {
        if self.geometry_name.trim().is_empty() {
            return Err(DataError::InvalidSchema("几何字段名不能为空".to_string()));
        }
        let mut seen = HashSet::with_capacity(self.fields.len() + 1);
        seen.insert(self.geometry_name.as_str());
        for field in &self.fields {
            if field.name.trim().is_empty() {
                return Err(DataError::InvalidSchema("字段名不能为空".to_string()));
            }
            if !seen.insert(field.name.as_str()) {
                return Err(DataError::InvalidSchema(format!(
                    "字段名重复或与几何字段冲突: {}",
                    field.name
                )));
            }
        }
        Ok(())
    }
}
