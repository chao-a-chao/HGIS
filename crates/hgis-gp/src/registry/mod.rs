//! ToolDef DSL 与工具注册表（T2020）。
//!
//! 提供声明式工具定义（分类、参数、输出、环境、验证器、执行器）、统一注册表与调用管线。
//! UI/CLI/Python/MCP/ModelBuilder 共用同一注册表与元数据（[`ToolCatalog`]）。

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use hgis_core::{CancellationToken, HgisError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::tool_def;

/// 注册表内部统一结果别名（供 `tool_def!` 宏展开使用）。
pub type ToolResult<T> = Result<T>;

/// 进度回调。
pub type ProgressCallback = Arc<dyn Fn(ToolProgress) + Send + Sync>;

/// 工具执行器：接收已校验参数与上下文，返回输出表。
pub type ToolExecutor = Arc<dyn Fn(&ToolInput, &ToolContext) -> Result<ToolOutputs> + Send + Sync>;

/// 工具验证器：在参数 schema 校验与默认值补全之后执行，返回可读错误。
pub type ToolValidator = Arc<dyn Fn(&ToolInput) -> Result<()> + Send + Sync>;

/// 稳定工具 ID（`[a-z0-9._-]`，1–64 字符，以字母/数字开头，如 `analysis.buffer`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ToolId(String);

impl ToolId {
    /// 校验并创建工具 ID。
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        validate_id(&id, "工具")?;
        Ok(Self(id))
    }

    /// 字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ToolId> for String {
    fn from(id: ToolId) -> Self {
        id.0
    }
}

impl FromStr for ToolId {
    type Err = HgisError;

    fn from_str(text: &str) -> Result<Self> {
        Self::new(text)
    }
}

impl TryFrom<String> for ToolId {
    type Error = HgisError;

    fn try_from(text: String) -> Result<Self> {
        Self::new(text)
    }
}

/// 稳定分类 ID（规则同工具 ID，如 `analysis`、`data.management`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CategoryId(String);

impl CategoryId {
    /// 校验并创建分类 ID。
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        validate_id(&id, "分类")?;
        Ok(Self(id))
    }

    /// 字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CategoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<CategoryId> for String {
    fn from(id: CategoryId) -> Self {
        id.0
    }
}

impl FromStr for CategoryId {
    type Err = HgisError;

    fn from_str(text: &str) -> Result<Self> {
        Self::new(text)
    }
}

impl TryFrom<String> for CategoryId {
    type Error = HgisError;

    fn try_from(text: String) -> Result<Self> {
        Self::new(text)
    }
}

fn validate_id(id: &str, kind: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if !valid {
        return Err(HgisError::InvalidInput(format!(
            "非法{kind} ID {id:?}：须为 1–64 个 [a-z0-9._-] 字符且以字母或数字开头"
        )));
    }
    Ok(())
}

fn validate_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 工具分类（工具箱/工具集节点，可带父分类）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCategory {
    /// 分类 ID。
    pub id: CategoryId,
    /// 显示名（非空）。
    pub title: String,
    /// 说明（可空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 父分类 ID（可选，用于树形展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<CategoryId>,
}

impl ToolCategory {
    /// 创建分类。
    pub fn new(id: CategoryId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
            parent: None,
        }
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 设置父分类。
    pub fn with_parent(mut self, parent: CategoryId) -> Self {
        self.parent = Some(parent);
        self
    }

    /// 校验分类定义。
    pub fn validate_definition(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "分类 {} 定义非法：标题不能为空",
                self.id
            )));
        }
        if self.parent.as_ref() == Some(&self.id) {
            return Err(HgisError::InvalidInput(format!(
                "分类 {} 定义非法：不能以自身为父分类",
                self.id
            )));
        }
        Ok(())
    }
}

/// 参数类型（T2021 将扩展完整 `ParamValue` 与表单联动；此处提供声明与基础校验）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamType {
    /// 字符串。
    String,
    /// 整数（拒绝浮点）。
    Integer,
    /// 有限浮点数。
    Number,
    /// 布尔值。
    Boolean,
    /// 枚举字符串（取值必须在 `values` 中）。
    Enum {
        /// 允许的取值（非空且不重复）。
        values: Vec<String>,
    },
    /// 图层（图层 ID 或名称）。
    Layer,
    /// 表。
    Table,
    /// 字段名。
    Field,
    /// 工作空间。
    Workspace,
    /// 文件夹。
    Folder,
    /// 文件。
    File,
    /// 栅格。
    Raster,
    /// 表达式。
    Expression,
    /// 坐标系（如 `EPSG:4326`）。
    CoordinateSystem,
    /// 范围（四元数组 `[xmin, ymin, xmax, ymax]`）。
    Extent,
    /// 多值（数组，元素按 `item` 校验）。
    MultiValue {
        /// 元素类型。
        item: Box<ParamType>,
    },
}

impl ParamType {
    /// 类型显示名（用于错误提示与元数据展示）。
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::String => "字符串",
            Self::Integer => "整数",
            Self::Number => "数值",
            Self::Boolean => "布尔值",
            Self::Enum { .. } => "枚举",
            Self::Layer => "图层",
            Self::Table => "表",
            Self::Field => "字段",
            Self::Workspace => "工作空间",
            Self::Folder => "文件夹",
            Self::File => "文件",
            Self::Raster => "栅格",
            Self::Expression => "表达式",
            Self::CoordinateSystem => "坐标系",
            Self::Extent => "范围",
            Self::MultiValue { .. } => "多值",
        }
    }

    /// 校验类型定义本身是否合法。
    pub fn validate_definition(&self) -> Result<()> {
        match self {
            Self::Enum { values } => {
                if values.is_empty() {
                    return Err(HgisError::InvalidInput("枚举类型至少需要一个取值".into()));
                }
                let mut seen = HashSet::new();
                for value in values {
                    if value.is_empty() {
                        return Err(HgisError::InvalidInput("枚举取值不能为空".into()));
                    }
                    if !seen.insert(value.as_str()) {
                        return Err(HgisError::InvalidInput(format!("枚举取值重复：{value}")));
                    }
                }
                Ok(())
            }
            Self::MultiValue { item } => item.validate_definition(),
            _ => Ok(()),
        }
    }

    /// 校验单个值是否符合该类型；错误信息可读（含路径）。
    pub fn validate_value(&self, value: &Value) -> Result<()> {
        self.validate_value_at(value, "")
    }

    fn validate_value_at(&self, value: &Value, path: &str) -> Result<()> {
        let label = if path.is_empty() { "值" } else { path };
        match self {
            Self::String => {
                if value.is_string() {
                    Ok(())
                } else {
                    Err(type_error(label, "字符串", value))
                }
            }
            Self::Integer => {
                let ok = value.as_i64().is_some()
                    || value.as_u64().is_some_and(|v| v <= i64::MAX as u64);
                if ok {
                    Ok(())
                } else {
                    Err(type_error(label, "整数", value))
                }
            }
            Self::Number => {
                if value.as_f64().is_some_and(f64::is_finite) {
                    Ok(())
                } else {
                    Err(type_error(label, "数值", value))
                }
            }
            Self::Boolean => {
                if value.is_boolean() {
                    Ok(())
                } else {
                    Err(type_error(label, "布尔值", value))
                }
            }
            Self::Enum { values } => {
                let Some(text) = value.as_str() else {
                    return Err(type_error(
                        label,
                        &format!("枚举（{}）", values.join(" / ")),
                        value,
                    ));
                };
                if values.iter().any(|v| v == text) {
                    Ok(())
                } else {
                    Err(HgisError::InvalidInput(format!(
                        "{label} 取值 {text:?} 不在允许范围（{}）",
                        values.join(" / ")
                    )))
                }
            }
            Self::MultiValue { item } => {
                let Some(array) = value.as_array() else {
                    return Err(type_error(label, "数组（多值）", value));
                };
                for (index, element) in array.iter().enumerate() {
                    let child = if path.is_empty() {
                        format!("[{index}]")
                    } else {
                        format!("{path}[{index}]")
                    };
                    item.validate_value_at(element, &child)?;
                }
                Ok(())
            }
            Self::Extent => {
                let Some(array) = value.as_array() else {
                    return Err(type_error(
                        label,
                        "范围数组 [xmin, ymin, xmax, ymax]",
                        value,
                    ));
                };
                let all_numbers = array.len() == 4
                    && array.iter().all(|v| v.as_f64().is_some_and(f64::is_finite));
                if all_numbers {
                    Ok(())
                } else {
                    Err(type_error(
                        label,
                        "范围数组 [xmin, ymin, xmax, ymax]",
                        value,
                    ))
                }
            }
            // 其余 GP 引用类型在 T2020 阶段统一要求非空字符串标识。
            Self::Layer
            | Self::Table
            | Self::Field
            | Self::Workspace
            | Self::Folder
            | Self::File
            | Self::Raster
            | Self::Expression
            | Self::CoordinateSystem => {
                if value.as_str().is_some_and(|s| !s.trim().is_empty()) {
                    Ok(())
                } else {
                    Err(type_error(
                        label,
                        &format!("非空{}标识", self.type_name()),
                        value,
                    ))
                }
            }
        }
    }
}

fn type_error(label: &str, expected: &str, value: &Value) -> HgisError {
    HgisError::InvalidInput(format!("{label} 应为{expected}，实际为 {value}"))
}

/// 参数定义。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamDef {
    /// 参数名（字母/数字/下划线，不能以数字开头）。
    pub name: String,
    /// 显示名（非空）。
    pub title: String,
    /// 类型（序列化为 `{"type": "..."}` 并平铺到参数对象）。
    #[serde(flatten)]
    pub param_type: ParamType,
    /// 是否必填。
    #[serde(default)]
    pub required: bool,
    /// 默认值（可选；与必填互斥）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// 说明（可空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl ParamDef {
    /// 创建参数（默认必填，可用 `optional` 改为可选）。
    pub fn new(name: impl Into<String>, title: impl Into<String>, param_type: ParamType) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            param_type,
            required: true,
            default: None,
            description: String::new(),
        }
    }

    /// 设为必填。
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// 设为可选。
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// 设置默认值。
    pub fn with_default(mut self, value: Value) -> Self {
        self.default = Some(value);
        self
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 校验参数定义。
    pub fn validate_definition(&self) -> Result<()> {
        if !validate_field_name(&self.name) {
            return Err(HgisError::InvalidInput(format!(
                "参数名 {:?} 非法：须由字母/数字/下划线组成且不以数字开头",
                self.name
            )));
        }
        if self.title.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "参数 {} 的标题不能为空",
                self.name
            )));
        }
        self.param_type.validate_definition()?;
        if self.required && self.default.is_some() {
            return Err(HgisError::InvalidInput(format!(
                "参数 {} 不能同时为必填且带默认值",
                self.name
            )));
        }
        if let Some(default) = &self.default {
            self.param_type.validate_value(default).map_err(|err| {
                HgisError::InvalidInput(format!("参数 {} 默认值非法：{err}", self.name))
            })?;
        }
        Ok(())
    }
}

/// 创建参数定义（默认必填）。
pub fn param(name: impl Into<String>, title: impl Into<String>, param_type: ParamType) -> ParamDef {
    ParamDef::new(name, title, param_type)
}

/// 输出类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// 要素类。
    FeatureClass,
    /// 表。
    Table,
    /// 栅格。
    Raster,
    /// 标量/结构值。
    Value,
    /// 文件夹。
    Folder,
    /// 文件。
    File,
    /// 地图。
    Map,
    /// 任意。
    Any,
}

impl OutputKind {
    /// 字符串形式。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FeatureClass => "feature_class",
            Self::Table => "table",
            Self::Raster => "raster",
            Self::Value => "value",
            Self::Folder => "folder",
            Self::File => "file",
            Self::Map => "map",
            Self::Any => "any",
        }
    }
}

impl fmt::Display for OutputKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 输出定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDef {
    /// 输出名（规则同参数名）。
    pub name: String,
    /// 显示名（非空）。
    pub title: String,
    /// 输出类型。
    pub kind: OutputKind,
    /// 是否必填（缺省 `true`）。
    #[serde(default = "default_true")]
    pub required: bool,
    /// 说明（可空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

fn default_true() -> bool {
    true
}

impl OutputDef {
    /// 创建输出（默认必填）。
    pub fn new(name: impl Into<String>, title: impl Into<String>, kind: OutputKind) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            kind,
            required: true,
            description: String::new(),
        }
    }

    /// 设为可选。
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 校验输出定义。
    pub fn validate_definition(&self) -> Result<()> {
        if !validate_field_name(&self.name) {
            return Err(HgisError::InvalidInput(format!(
                "输出名 {:?} 非法：须由字母/数字/下划线组成且不以数字开头",
                self.name
            )));
        }
        if self.title.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "输出 {} 的标题不能为空",
                self.name
            )));
        }
        Ok(())
    }
}

/// 创建输出定义（默认必填）。
pub fn output(name: impl Into<String>, title: impl Into<String>, kind: OutputKind) -> OutputDef {
    OutputDef::new(name, title, kind)
}

/// 环境设置键（T2022 将实现环境继承/覆盖系统；此处用于声明工具支持的环境）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentKey {
    /// 输出坐标系。
    OutputCrs,
    /// 处理范围。
    Extent,
    /// 像元大小。
    CellSize,
    /// XY 容差。
    Tolerance,
    /// 并行因子。
    ParallelFactor,
    /// 临时工作空间。
    TempWorkspace,
    /// 压缩方式。
    Compression,
    /// 捕捉栅格。
    SnapRaster,
    /// 掩膜。
    Mask,
}

impl EnvironmentKey {
    /// 字符串形式。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OutputCrs => "output_crs",
            Self::Extent => "extent",
            Self::CellSize => "cell_size",
            Self::Tolerance => "tolerance",
            Self::ParallelFactor => "parallel_factor",
            Self::TempWorkspace => "temp_workspace",
            Self::Compression => "compression",
            Self::SnapRaster => "snap_raster",
            Self::Mask => "mask",
        }
    }
}

impl fmt::Display for EnvironmentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 环境设置声明。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvDef {
    /// 环境键。
    pub key: EnvironmentKey,
    /// 显示名（非空）。
    pub title: String,
    /// 是否必填（缺省 `true`）。
    #[serde(default = "default_true")]
    pub required: bool,
    /// 默认值（可选；与必填互斥）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// 说明（可空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl EnvDef {
    /// 创建环境声明（默认必填，可用 `optional` 改为可选）。
    pub fn new(key: EnvironmentKey, title: impl Into<String>) -> Self {
        Self {
            key,
            title: title.into(),
            required: true,
            default: None,
            description: String::new(),
        }
    }

    /// 设为必填。
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// 设为可选。
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// 设置默认值。
    pub fn with_default(mut self, value: Value) -> Self {
        self.default = Some(value);
        self
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 校验环境声明。
    pub fn validate_definition(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "环境 {} 的标题不能为空",
                self.key
            )));
        }
        if self.required && self.default.is_some() {
            return Err(HgisError::InvalidInput(format!(
                "环境 {} 不能同时为必填且带默认值",
                self.key
            )));
        }
        Ok(())
    }
}

/// 创建环境声明（默认必填）。
pub fn env(key: EnvironmentKey, title: impl Into<String>) -> EnvDef {
    EnvDef::new(key, title)
}

/// 工具参数输入（JSON 对象）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct ToolInput(Map<String, Value>);

impl ToolInput {
    /// 空参数。
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 JSON 对象创建。
    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    /// 从 JSON 值创建（必须是对象）。
    pub fn from_json(value: Value) -> Result<Self> {
        match value {
            Value::Object(map) => Ok(Self(map)),
            other => Err(HgisError::InvalidInput(format!(
                "工具参数必须为 JSON 对象，实际为 {other}"
            ))),
        }
    }

    /// 从 JSON 字符串解析参数对象。
    pub fn from_json_str(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)
            .map_err(|err| HgisError::InvalidInput(format!("参数 JSON 解析失败：{err}")))?;
        Self::from_json(value)
    }

    /// 底层 map 引用。
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    /// 参数名列表。
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// 参数数量。
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// 是否无参数。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 按名取值。
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    /// 是否包含参数。
    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    fn missing(&self, name: &str) -> HgisError {
        HgisError::InvalidInput(format!("参数 params.{name} 缺失"))
    }

    /// 取字符串参数（缺失或类型不符返回可读错误）。
    pub fn get_str(&self, name: &str) -> Result<&str> {
        let value = self.get(name).ok_or_else(|| self.missing(name))?;
        value.as_str().ok_or_else(|| {
            HgisError::InvalidInput(format!("参数 params.{name} 应为字符串，实际为 {value}"))
        })
    }

    /// 取数值参数。
    pub fn get_f64(&self, name: &str) -> Result<f64> {
        let value = self.get(name).ok_or_else(|| self.missing(name))?;
        value.as_f64().ok_or_else(|| {
            HgisError::InvalidInput(format!("参数 params.{name} 应为数值，实际为 {value}"))
        })
    }

    /// 取整数参数。
    pub fn get_i64(&self, name: &str) -> Result<i64> {
        let value = self.get(name).ok_or_else(|| self.missing(name))?;
        value.as_i64().ok_or_else(|| {
            HgisError::InvalidInput(format!("参数 params.{name} 应为整数，实际为 {value}"))
        })
    }

    /// 取布尔参数。
    pub fn get_bool(&self, name: &str) -> Result<bool> {
        let value = self.get(name).ok_or_else(|| self.missing(name))?;
        value.as_bool().ok_or_else(|| {
            HgisError::InvalidInput(format!("参数 params.{name} 应为布尔值，实际为 {value}"))
        })
    }
}

/// 工具输出（JSON 对象，按输出名索引）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct ToolOutputs(Map<String, Value>);

impl ToolOutputs {
    /// 空输出。
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 map 创建。
    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    /// 写入输出。
    pub fn insert(&mut self, name: &str, value: Value) {
        self.0.insert(name.to_string(), value);
    }

    /// 按名取值。
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    /// 输出名列表。
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// 输出数量。
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// 是否无输出。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 底层 map 引用。
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    /// 序列化为紧凑 JSON 字符串。
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// 序列化为缩进 JSON 字符串。
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}

impl std::ops::Index<&str> for ToolOutputs {
    type Output = Value;

    fn index(&self, name: &str) -> &Value {
        &self.0[name]
    }
}

/// 工具进度。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolProgress {
    /// 已完成进度。
    pub current: u64,
    /// 总量（`None` 表示不确定）。
    pub total: Option<u64>,
    /// 阶段消息。
    pub message: String,
}

impl ToolProgress {
    /// 百分比（0–100）；总量未知或为 0 时返回 `None`。
    pub fn percent(&self) -> Option<u32> {
        let total = self.total?;
        if total == 0 {
            return None;
        }
        Some((self.current.min(total) * 100 / total) as u32)
    }
}

/// 工具执行上下文：取消、环境、进度。
pub struct ToolContext {
    cancel: CancellationToken,
    environment: BTreeMap<EnvironmentKey, Value>,
    on_progress: Option<ProgressCallback>,
}

impl ToolContext {
    /// 创建默认上下文（未取消、无环境、无进度回调）。
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            environment: BTreeMap::new(),
            on_progress: None,
        }
    }

    /// 设置取消令牌。
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// 设置环境值。
    pub fn with_environment(mut self, key: EnvironmentKey, value: Value) -> Self {
        self.environment.insert(key, value);
        self
    }

    /// 设置进度回调。
    pub fn with_progress(
        mut self,
        callback: impl Fn(ToolProgress) + Send + Sync + 'static,
    ) -> Self {
        self.on_progress = Some(Arc::new(callback));
        self
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 已取消则返回 `Err(Cancelled)`。
    pub fn check_cancelled(&self) -> Result<()> {
        self.cancel.check()
    }

    /// 读取生效的环境值（默认值已由注册表合并，调用方覆盖优先）。
    pub fn environment(&self, key: EnvironmentKey) -> Option<&Value> {
        self.environment.get(&key)
    }

    /// 上报进度。
    pub fn report_progress(&self, current: u64, total: Option<u64>, message: impl Into<String>) {
        let progress = ToolProgress {
            current,
            total,
            message: message.into(),
        };
        if let Some(callback) = &self.on_progress {
            callback(progress);
        }
    }
}

impl Default for ToolContext {
    fn default() -> Self {
        Self::new()
    }
}

/// 工具调用选项。
#[derive(Clone, Default)]
pub struct ToolCallOptions {
    cancel: CancellationToken,
    environment: BTreeMap<EnvironmentKey, Value>,
    on_progress: Option<ProgressCallback>,
}

impl ToolCallOptions {
    /// 创建默认选项。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置取消令牌。
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// 覆盖一个环境值。
    pub fn with_environment(mut self, key: EnvironmentKey, value: Value) -> Self {
        self.environment.insert(key, value);
        self
    }

    /// 设置进度回调。
    pub fn with_progress(
        mut self,
        callback: impl Fn(ToolProgress) + Send + Sync + 'static,
    ) -> Self {
        self.on_progress = Some(Arc::new(callback));
        self
    }

    /// 取消令牌。
    pub fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }
}

/// 可序列化的工具元数据（供 UI/CLI/Python/MCP/ModelBuilder 发现与生成表单）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolMetadata {
    /// 工具 ID。
    pub id: ToolId,
    /// 所属分类。
    pub category: CategoryId,
    /// 显示名。
    pub title: String,
    /// 说明。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 参数声明。
    #[serde(default)]
    pub params: Vec<ParamDef>,
    /// 输出声明。
    #[serde(default)]
    pub outputs: Vec<OutputDef>,
    /// 环境声明。
    #[serde(default)]
    pub environment: Vec<EnvDef>,
}

/// 声明式工具定义：元数据 + 验证器 + 执行器。
#[derive(Clone)]
pub struct ToolDef {
    /// 工具 ID。
    pub id: ToolId,
    /// 所属分类。
    pub category: CategoryId,
    /// 显示名（非空）。
    pub title: String,
    /// 说明（可空）。
    pub description: String,
    /// 参数声明。
    pub params: Vec<ParamDef>,
    /// 输出声明。
    pub outputs: Vec<OutputDef>,
    /// 环境声明。
    pub environment: Vec<EnvDef>,
    validators: Vec<ToolValidator>,
    executor: Option<ToolExecutor>,
}

impl fmt::Debug for ToolDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolDef")
            .field("id", &self.id)
            .field("category", &self.category)
            .field("title", &self.title)
            .field("params", &self.params.len())
            .field("outputs", &self.outputs.len())
            .field("environment", &self.environment.len())
            .field("validators", &self.validators.len())
            .field("has_executor", &self.executor.is_some())
            .finish()
    }
}

impl ToolDef {
    /// 创建工具定义。
    pub fn new(id: ToolId, category: CategoryId, title: impl Into<String>) -> Self {
        Self {
            id,
            category,
            title: title.into(),
            description: String::new(),
            params: Vec::new(),
            outputs: Vec::new(),
            environment: Vec::new(),
            validators: Vec::new(),
            executor: None,
        }
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 追加参数声明。
    pub fn with_param(mut self, param: ParamDef) -> Self {
        self.params.push(param);
        self
    }

    /// 追加输出声明。
    pub fn with_output(mut self, output: OutputDef) -> Self {
        self.outputs.push(output);
        self
    }

    /// 追加环境声明。
    pub fn with_environment(mut self, environment: EnvDef) -> Self {
        self.environment.push(environment);
        self
    }

    /// 追加验证器。
    pub fn with_validator<F>(mut self, validator: F) -> Self
    where
        F: Fn(&ToolInput) -> Result<()> + Send + Sync + 'static,
    {
        self.validators.push(Arc::new(validator));
        self
    }

    /// 设置执行器（覆盖已有执行器）。
    pub fn with_executor<F>(mut self, executor: F) -> Self
    where
        F: Fn(&ToolInput, &ToolContext) -> Result<ToolOutputs> + Send + Sync + 'static,
    {
        self.executor = Some(Arc::new(executor));
        self
    }

    /// 移除执行器（保留元数据，便于之后通过注册表 `register_executor` 延迟挂载）。
    pub fn without_executor(mut self) -> Self {
        self.executor = None;
        self
    }

    /// 是否已挂载执行器。
    pub fn has_executor(&self) -> bool {
        self.executor.is_some()
    }

    /// 已挂载执行器数量（0 或 1）。
    pub fn executor_count(&self) -> usize {
        usize::from(self.executor.is_some())
    }

    /// 已注册验证器数量。
    pub fn validator_count(&self) -> usize {
        self.validators.len()
    }

    /// 导出可序列化元数据。
    pub fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            id: self.id.clone(),
            category: self.category.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            params: self.params.clone(),
            outputs: self.outputs.clone(),
            environment: self.environment.clone(),
        }
    }

    /// 校验工具定义（标题、参数/输出/环境声明与重复名）。
    pub fn validate_definition(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "工具 {} 定义非法：标题不能为空",
                self.id
            )));
        }
        let mut param_names = HashSet::new();
        for param in &self.params {
            param.validate_definition().map_err(|err| {
                HgisError::InvalidInput(format!(
                    "工具 {} 定义非法（参数 {}）：{err}",
                    self.id, param.name
                ))
            })?;
            if !param_names.insert(param.name.as_str()) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 定义非法：参数名重复 {}",
                    self.id, param.name
                )));
            }
        }
        let mut output_names = HashSet::new();
        for output in &self.outputs {
            output.validate_definition().map_err(|err| {
                HgisError::InvalidInput(format!(
                    "工具 {} 定义非法（输出 {}）：{err}",
                    self.id, output.name
                ))
            })?;
            if !output_names.insert(output.name.as_str()) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 定义非法：输出名重复 {}",
                    self.id, output.name
                )));
            }
        }
        let mut env_keys = HashSet::new();
        for environment in &self.environment {
            environment.validate_definition().map_err(|err| {
                HgisError::InvalidInput(format!(
                    "工具 {} 定义非法（环境 {}）：{err}",
                    self.id, environment.key
                ))
            })?;
            if !env_keys.insert(environment.key) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 定义非法：环境键重复 {}",
                    self.id, environment.key
                )));
            }
        }
        Ok(())
    }

    fn prepare_input(&self, input: &ToolInput) -> Result<ToolInput> {
        for key in input.keys() {
            if !self.params.iter().any(|p| p.name == *key) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 参数错误：未知参数 params.{key}",
                    self.id
                )));
            }
        }
        let mut prepared = Map::new();
        for param in &self.params {
            match input.get(&param.name) {
                Some(value) => {
                    param.param_type.validate_value(value).map_err(|err| {
                        HgisError::InvalidInput(format!(
                            "工具 {} 参数错误：params.{}：{err}",
                            self.id, param.name
                        ))
                    })?;
                    prepared.insert(param.name.clone(), value.clone());
                }
                None if param.required => {
                    return Err(HgisError::InvalidInput(format!(
                        "工具 {} 参数错误：缺少必填参数 params.{}",
                        self.id, param.name
                    )));
                }
                None => {
                    if let Some(default) = &param.default {
                        prepared.insert(param.name.clone(), default.clone());
                    }
                }
            }
        }
        Ok(ToolInput::from_map(prepared))
    }

    fn resolve_environment(
        &self,
        overrides: &BTreeMap<EnvironmentKey, Value>,
    ) -> Result<BTreeMap<EnvironmentKey, Value>> {
        let mut resolved = BTreeMap::new();
        for environment in &self.environment {
            if let Some(default) = &environment.default {
                resolved.insert(environment.key, default.clone());
            }
        }
        for (key, value) in overrides {
            resolved.insert(*key, value.clone());
        }
        for environment in &self.environment {
            if environment.required && !resolved.contains_key(&environment.key) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 缺少必填环境设置 {}（{}）",
                    self.id, environment.key, environment.title
                )));
            }
        }
        Ok(resolved)
    }

    fn validate_outputs(&self, outputs: &ToolOutputs) -> Result<()> {
        for key in outputs.keys() {
            if !self.outputs.iter().any(|o| o.name == *key) {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 输出错误：未知输出 outputs.{key}",
                    self.id
                )));
            }
        }
        for output in &self.outputs {
            if output.required && outputs.get(&output.name).is_none() {
                return Err(HgisError::InvalidInput(format!(
                    "工具 {} 输出错误：缺少必填输出 outputs.{}",
                    self.id, output.name
                )));
            }
        }
        Ok(())
    }

    /// 调用工具：预取消 → 参数校验/默认值 → 验证器 → 环境合并/必填 → 执行器 → 输出校验。
    pub fn call(&self, input: ToolInput, options: &ToolCallOptions) -> Result<ToolOutputs> {
        options.cancel.check()?;
        let prepared = self.prepare_input(&input)?;
        options.cancel.check()?;
        for validator in &self.validators {
            validator(&prepared).map_err(|err| match err {
                HgisError::InvalidInput(message) => {
                    HgisError::InvalidInput(format!("工具 {} 校验失败：{message}", self.id))
                }
                other => other,
            })?;
        }
        options.cancel.check()?;
        let environment = self.resolve_environment(&options.environment)?;
        let executor = self
            .executor
            .as_ref()
            .ok_or_else(|| HgisError::InvalidInput(format!("工具 {} 未注册执行器", self.id)))?;
        let context = ToolContext {
            cancel: options.cancel.clone(),
            environment,
            on_progress: options.on_progress.clone(),
        };
        let outputs = executor(&prepared, &context)?;
        self.validate_outputs(&outputs)?;
        Ok(outputs)
    }
}

impl From<&ToolDef> for ToolMetadata {
    fn from(def: &ToolDef) -> Self {
        def.metadata()
    }
}

/// 可发现目录（分类 + 工具元数据），可直接序列化为 JSON 供 UI/CLI 使用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolCatalog {
    /// 分类列表（按 ID 排序）。
    pub categories: Vec<ToolCategory>,
    /// 工具元数据列表（按 ID 排序）。
    pub tools: Vec<ToolMetadata>,
}

/// 工具注册表：分类、工具、验证器与执行器的统一注册与调用入口。
#[derive(Debug, Clone, Default)]
pub struct ToolRegistry {
    categories: BTreeMap<CategoryId, ToolCategory>,
    tools: BTreeMap<ToolId, ToolDef>,
}

impl ToolRegistry {
    /// 空注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册内置示例分类与示例工具（`sample.add` / `sample.greet`）。
    pub fn with_builtins() -> Result<Self> {
        let mut registry = Self::new();
        registry.register_category(
            ToolCategory::new(CategoryId::new("sample")?, "示例工具")
                .with_description("用于验证 ToolDef 发现与调用链路的示例工具"),
        )?;
        for def in sample_tools()? {
            registry.register(def)?;
        }
        Ok(registry)
    }

    /// 注册分类：校验定义、拒绝重复 ID，并确认父分类已存在。
    pub fn register_category(&mut self, category: ToolCategory) -> Result<()> {
        category.validate_definition()?;
        if self.categories.contains_key(&category.id) {
            return Err(HgisError::InvalidInput(format!(
                "分类 {} 已注册",
                category.id
            )));
        }
        if let Some(parent) = &category.parent {
            if !self.categories.contains_key(parent) {
                return Err(HgisError::InvalidInput(format!(
                    "分类 {} 的父分类 {} 未注册",
                    category.id, parent
                )));
            }
        }
        self.categories.insert(category.id.clone(), category);
        Ok(())
    }

    /// 注册工具：校验定义、确认分类存在、拒绝重复 ID。
    pub fn register(&mut self, def: ToolDef) -> Result<()> {
        def.validate_definition()?;
        if !self.categories.contains_key(&def.category) {
            return Err(HgisError::InvalidInput(format!(
                "工具 {} 的分类 {} 未注册",
                def.id, def.category
            )));
        }
        if self.tools.contains_key(&def.id) {
            return Err(HgisError::InvalidInput(format!("工具 {} 已注册", def.id)));
        }
        self.tools.insert(def.id.clone(), def);
        Ok(())
    }

    /// 为已注册工具挂载/替换执行器。
    pub fn register_executor<F>(&mut self, id: &ToolId, executor: F) -> Result<()>
    where
        F: Fn(&ToolInput, &ToolContext) -> Result<ToolOutputs> + Send + Sync + 'static,
    {
        let def = self
            .tools
            .get_mut(id)
            .ok_or_else(|| HgisError::InvalidInput(format!("未知工具：{id}")))?;
        def.executor = Some(Arc::new(executor));
        Ok(())
    }

    /// 为已注册工具追加验证器。
    pub fn register_validator<F>(&mut self, id: &ToolId, validator: F) -> Result<()>
    where
        F: Fn(&ToolInput) -> Result<()> + Send + Sync + 'static,
    {
        let def = self
            .tools
            .get_mut(id)
            .ok_or_else(|| HgisError::InvalidInput(format!("未知工具：{id}")))?;
        def.validators.push(Arc::new(validator));
        Ok(())
    }

    /// 按 ID 查询工具。
    pub fn get(&self, id: &ToolId) -> Option<&ToolDef> {
        self.tools.get(id)
    }

    /// 是否已注册。
    pub fn contains(&self, id: &ToolId) -> bool {
        self.tools.contains_key(id)
    }

    /// 工具数量。
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// 是否没有工具。
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// 所有分类（按 ID 排序）。
    pub fn categories(&self) -> impl Iterator<Item = &ToolCategory> {
        self.categories.values()
    }

    /// 按 ID 查询分类。
    pub fn category(&self, id: &CategoryId) -> Option<&ToolCategory> {
        self.categories.get(id)
    }

    /// 工具所属分类。
    pub fn categories_for_tool(&self, tool_id: &ToolId) -> Option<&ToolCategory> {
        let def = self.tools.get(tool_id)?;
        self.categories.get(&def.category)
    }

    /// 所有工具（按 ID 排序）。
    pub fn tools(&self) -> impl Iterator<Item = &ToolDef> {
        self.tools.values()
    }

    /// 某分类下的工具（按 ID 排序）。
    pub fn tools_in_category(&self, category: &CategoryId) -> Vec<&ToolDef> {
        self.tools
            .values()
            .filter(|def| &def.category == category)
            .collect()
    }

    /// 导出某工具的可序列化元数据。
    pub fn metadata(&self, id: &ToolId) -> Option<ToolMetadata> {
        self.tools.get(id).map(ToolDef::metadata)
    }

    /// 导出所有工具元数据（按 ID 排序）。
    pub fn metadata_list(&self) -> Vec<ToolMetadata> {
        self.tools.values().map(ToolDef::metadata).collect()
    }

    /// 导出可发现目录。
    pub fn catalog(&self) -> ToolCatalog {
        ToolCatalog {
            categories: self.categories.values().cloned().collect(),
            tools: self.metadata_list(),
        }
    }

    /// 导出目录 JSON（缩进，供 CLI/UI 展示）。
    pub fn catalog_json(&self) -> Result<String> {
        serde_json::to_string_pretty(&self.catalog())
            .map_err(|err| HgisError::Internal(format!("目录序列化失败：{err}")))
    }

    /// 使用默认选项调用工具。
    pub fn call(&self, id: &ToolId, input: ToolInput) -> Result<ToolOutputs> {
        self.call_with(id, input, &ToolCallOptions::default())
    }

    /// 使用指定选项调用工具。
    pub fn call_with(
        &self,
        id: &ToolId,
        input: ToolInput,
        options: &ToolCallOptions,
    ) -> Result<ToolOutputs> {
        let def = self
            .tools
            .get(id)
            .ok_or_else(|| HgisError::InvalidInput(format!("未知工具：{id}")))?;
        def.call(input, options)
    }

    /// 从 JSON 字符串解析参数并调用工具（CLI/MCP 便捷入口）。
    pub fn call_json(&self, id: &ToolId, json: &str) -> Result<ToolOutputs> {
        let input = ToolInput::from_json_str(json)?;
        self.call(id, input)
    }
}

/// 内置示例工具定义（供 UI/CLI 发现与调用验收）。
pub fn sample_tools() -> Result<Vec<ToolDef>> {
    let category = CategoryId::new("sample")?;
    let add = tool_def! {
        id: "sample.add",
        category: "sample",
        title: "两数相加",
        description: "将两个数值相加并乘以可选比例系数（示例工具）。",
        params: [
            param("a", "数值 A", ParamType::Number).required(),
            param("b", "数值 B", ParamType::Number).required(),
            param("scale", "比例系数", ParamType::Number)
                .optional()
                .with_default(serde_json::json!(1.0)),
        ],
        outputs: [
            output("sum", "结果", OutputKind::Value),
        ],
        environment: [
            env(EnvironmentKey::ParallelFactor, "并行因子")
                .optional()
                .with_default(serde_json::json!(1)),
        ],
        validators: [
            |input: &ToolInput| {
                let scale = input.get_f64("scale")?;
                if scale <= 0.0 {
                    return Err(HgisError::InvalidInput("scale 必须大于 0".into()));
                }
                Ok(())
            },
        ],
        executor: |input: &ToolInput, ctx: &ToolContext| {
            ctx.check_cancelled()?;
            let a = input.get_f64("a")?;
            let b = input.get_f64("b")?;
            let scale = input.get_f64("scale")?;
            let mut out = ToolOutputs::new();
            out.insert("sum", serde_json::json!((a + b) * scale));
            Ok(out)
        },
    }?;

    let greet = tool_def! {
        id: "sample.greet",
        category: "sample",
        title: "问候",
        description: "按姓名生成问候语（示例工具）。",
        params: [
            param("name", "姓名", ParamType::String).required(),
            param("loud", "大写强调", ParamType::Boolean)
                .optional()
                .with_default(serde_json::json!(false)),
        ],
        outputs: [
            output("message", "问候语", OutputKind::Value),
        ],
        environment: [],
        validators: [],
        executor: |input: &ToolInput, ctx: &ToolContext| {
            ctx.check_cancelled()?;
            let name = input.get_str("name")?;
            let loud = input.get_bool("loud")?;
            let message = if loud {
                format!("HELLO, {}!", name.to_uppercase())
            } else {
                format!("Hello, {name}.")
            };
            let mut out = ToolOutputs::new();
            out.insert("message", serde_json::json!(message));
            Ok(out)
        },
    }?;

    // 确保两个示例工具与传入分类一致（避免编译期字符串与变量脱节）。
    debug_assert_eq!(add.category, category);
    debug_assert_eq!(greet.category, category);
    Ok(vec![add, greet])
}

/// ToolDef 声明宏（返回 `Result<ToolDef>`，ID 非法时以错误返回而非 panic）。
///
/// 字段顺序固定：`id/category/title/description/params/outputs/environment/validators/executor`。
/// 列表内使用 `param(...)`、`output(...)`、`env(...)` 与闭包表达式。
#[macro_export]
macro_rules! tool_def {
    (
        id: $id:expr,
        category: $category:expr,
        title: $title:expr,
        description: $description:expr,
        params: [ $($param:expr),* $(,)? ],
        outputs: [ $($output:expr),* $(,)? ],
        environment: [ $($env_def:expr),* $(,)? ],
        validators: [ $($validator:expr),* $(,)? ],
        executor: $executor:expr $(,)?
    ) => {{
        (|| -> $crate::registry::ToolResult<$crate::registry::ToolDef> {
            #[allow(unused_mut)]
            let mut def = $crate::registry::ToolDef::new(
                $crate::registry::ToolId::new($id)?,
                $crate::registry::CategoryId::new($category)?,
                $title,
            )
            .with_description($description)
            .with_executor($executor);
            $( def = def.with_param($param); )*
            $( def = def.with_output($output); )*
            $( def = def.with_environment($env_def); )*
            $( def = def.with_validator($validator); )*
            Ok(def)
        })()
    }};
}

#[cfg(test)]
mod tests;
