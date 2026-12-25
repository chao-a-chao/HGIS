//! 命令注册表与命令总线（T0041）：所有界面/脚本操作进入引擎的唯一入口。
//!
//! 设计要点（契约见 `docs/adr/0001-engine-command-event-undo.md`）：
//! - **命令不直接改状态**：处理器拿到 `&mut Session` 后仍通过 `Session` 的变更方法/`apply` 产生
//!   [`EngineEvent`]，总线在执行结束后对比事件日志增量得到 [`CommandOutcome::events`] 并通知订阅者；
//! - **先校验、后执行、失败回滚**：未知命令 → 确认标记 → 参数 schema 校验 → 取消检查依次进行；
//!   处理器返回错误或 panic 时把会话整体回滚到执行前（状态与事件日志均不变），不通知订阅者；
//! - **参数 schema 自描述**：[`ParamSchema`]/[`ParamField`]/[`ParamKind`] 可序列化为 JSON，供 UI 生成表单、
//!   FFI 侧校验；校验失败的错误信息包含字段路径（如 `params.layer_id`）；
//! - **同步与异步**：[`CommandBus::execute`] 在当前线程执行；[`CommandBus::execute_async`] 在独立工作线程
//!   基于会话副本执行长任务，返回 [`AsyncCommand`] 句柄（`progress()` 查询进度、`cancel()` 取消、
//!   `finish()` 等待并在调用线程一次性应用结果）；完成时校验会话未被并发修改，否则拒绝应用过期结果；
//! - **事件顺序**：事件在 `finish()`/`execute()` 返回之前已应用到会话并通知订阅者；失败/取消不产生事件。
//!
//! 线程模型：`Session` 为单写者（`&mut`）；异步命令在副本上运行，结果只由调用线程写回，因此不会出现
//! 两个线程同时写同一 `Session`。`CommandBus` 本身不可变共享（`&self`），订阅者列表用互斥量保护。

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use hgis_core::{CancellationToken, HgisError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::session::{EngineEvent, LayerEntry, Session, ViewState};
use crate::undo::{HistoryOutcome, UndoStack};

/// 稳定的命令 ID（小写字母/数字/`.`/`_`/`-`，1–64 字符，如 `layer.add`），与显示名/分类/图标等元数据分离。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommandId(String);

impl CommandId {
    /// 校验并创建命令 ID。
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        validate_command_id(&id)?;
        Ok(Self(id))
    }

    /// 字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<CommandId> for String {
    fn from(id: CommandId) -> Self {
        id.0
    }
}

impl FromStr for CommandId {
    type Err = HgisError;

    fn from_str(text: &str) -> Result<Self> {
        Self::new(text)
    }
}

impl TryFrom<String> for CommandId {
    type Error = HgisError;

    fn try_from(text: String) -> Result<Self> {
        Self::new(text)
    }
}

fn validate_command_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if !valid {
        return Err(HgisError::InvalidInput(format!(
            "非法命令 ID {id:?}：须为 1–64 个 [a-z0-9._-] 字符且以字母或数字开头"
        )));
    }
    Ok(())
}

/// 参数类型（可序列化为 `{"type": "..."}` 形式，供 UI 生成表单）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamKind {
    /// 字符串；长度按 Unicode 字符数计。
    String {
        /// 最小字符数。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_len: Option<usize>,
        /// 最大字符数。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_len: Option<usize>,
    },
    /// 整数（JSON 中不能是浮点数）。
    Integer {
        /// 最小值（含）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        /// 最大值（含）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
    },
    /// 有限浮点数。
    Number {
        /// 最小值（含）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        /// 最大值（含）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    /// 布尔值。
    Boolean,
    /// 枚举字符串（取值必须在 `values` 中）。
    Enum {
        /// 允许的取值（非空）。
        values: Vec<String>,
    },
    /// 数组，元素按 `items` 校验。
    Array {
        /// 元素类型。
        items: Box<ParamKind>,
    },
}

impl ParamKind {
    /// 无约束字符串。
    pub fn string() -> Self {
        Self::String {
            min_len: None,
            max_len: None,
        }
    }

    /// 无约束整数。
    pub fn integer() -> Self {
        Self::Integer {
            min: None,
            max: None,
        }
    }

    /// 无约束有限数。
    pub fn number() -> Self {
        Self::Number {
            min: None,
            max: None,
        }
    }

    /// 布尔值。
    pub fn boolean() -> Self {
        Self::Boolean
    }

    /// 枚举字符串。
    pub fn enumeration(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Enum {
            values: values.into_iter().map(Into::into).collect(),
        }
    }

    /// 数组。
    pub fn array(items: ParamKind) -> Self {
        Self::Array {
            items: Box::new(items),
        }
    }

    /// 类型名称（用于错误信息）。
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::String { .. } => "string",
            Self::Integer { .. } => "integer",
            Self::Number { .. } => "number",
            Self::Boolean => "boolean",
            Self::Enum { .. } => "enum",
            Self::Array { .. } => "array",
        }
    }

    fn validate_definition(&self, path: &str) -> std::result::Result<(), String> {
        match self {
            Self::String { min_len, max_len } => {
                if let (Some(min), Some(max)) = (min_len, max_len)
                    && min > max
                {
                    return Err(format!("字段 {path} 的 min_len({min}) 大于 max_len({max})"));
                }
            }
            Self::Integer { min, max } => {
                if let (Some(min), Some(max)) = (min, max)
                    && min > max
                {
                    return Err(format!("字段 {path} 的 min({min}) 大于 max({max})"));
                }
            }
            Self::Number { min, max } => {
                for (name, value) in [("min", *min), ("max", *max)] {
                    if let Some(value) = value
                        && !value.is_finite()
                    {
                        return Err(format!("字段 {path} 的 {name} 必须为有限数"));
                    }
                }
                if let (Some(min), Some(max)) = (min, max)
                    && min > max
                {
                    return Err(format!("字段 {path} 的 min({min}) 大于 max({max})"));
                }
            }
            Self::Boolean => {}
            Self::Enum { values } => {
                if values.is_empty() {
                    return Err(format!("字段 {path} 的枚举取值列表不能为空"));
                }
            }
            Self::Array { items } => items.validate_definition(path)?,
        }
        Ok(())
    }

    fn check(&self, path: &str, value: &Value) -> std::result::Result<(), String> {
        match self {
            Self::String { min_len, max_len } => {
                let Some(text) = value.as_str() else {
                    return Err(format!(
                        "字段 {path} 应为字符串，实际为 {}",
                        json_type(value)
                    ));
                };
                let len = text.chars().count();
                if let Some(min) = min_len
                    && len < *min
                {
                    return Err(format!("字段 {path} 长度至少 {min}，实际 {len}"));
                }
                if let Some(max) = max_len
                    && len > *max
                {
                    return Err(format!("字段 {path} 长度至多 {max}，实际 {len}"));
                }
                Ok(())
            }
            Self::Integer { min, max } => {
                let Some(number) = value.as_i64() else {
                    return Err(format!("字段 {path} 应为整数，实际为 {}", json_type(value)));
                };
                if let Some(min) = min
                    && number < *min
                {
                    return Err(format!("字段 {path} 不能小于 {min}，实际 {number}"));
                }
                if let Some(max) = max
                    && number > *max
                {
                    return Err(format!("字段 {path} 不能大于 {max}，实际 {number}"));
                }
                Ok(())
            }
            Self::Number { min, max } => {
                let Some(number) = value.as_f64() else {
                    return Err(format!("字段 {path} 应为数值，实际为 {}", json_type(value)));
                };
                if !number.is_finite() {
                    return Err(format!("字段 {path} 必须为有限数"));
                }
                if let Some(min) = min
                    && number < *min
                {
                    return Err(format!("字段 {path} 不能小于 {min}，实际 {number}"));
                }
                if let Some(max) = max
                    && number > *max
                {
                    return Err(format!("字段 {path} 不能大于 {max}，实际 {number}"));
                }
                Ok(())
            }
            Self::Boolean => {
                if value.is_boolean() {
                    Ok(())
                } else {
                    Err(format!(
                        "字段 {path} 应为布尔值，实际为 {}",
                        json_type(value)
                    ))
                }
            }
            Self::Enum { values } => {
                let Some(text) = value.as_str() else {
                    return Err(format!(
                        "字段 {path} 应为字符串，实际为 {}",
                        json_type(value)
                    ));
                };
                if !values.iter().any(|allowed| allowed == text) {
                    return Err(format!(
                        "字段 {path} 取值 {text:?} 不在允许列表 [{}] 中",
                        values.join(", ")
                    ));
                }
                Ok(())
            }
            Self::Array { items } => {
                let Some(array) = value.as_array() else {
                    return Err(format!("字段 {path} 应为数组，实际为 {}", json_type(value)));
                };
                for (index, item) in array.iter().enumerate() {
                    items.check(&format!("{path}[{index}]"), item)?;
                }
                Ok(())
            }
        }
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 命令参数的一个字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamField {
    /// 字段名（字母/数字/下划线）。
    pub name: String,
    /// 字段类型。
    pub kind: ParamKind,
    /// 是否必填（缺省 `true`）。
    #[serde(default = "default_true")]
    pub required: bool,
    /// 缺省值（可选字段；缺省时省略该字段）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// 字段说明（供 UI 提示）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

fn default_true() -> bool {
    true
}

impl ParamField {
    /// 必填字段。
    pub fn required(name: impl Into<String>, kind: ParamKind) -> Self {
        Self {
            name: name.into(),
            kind,
            required: true,
            default: None,
            description: String::new(),
        }
    }

    /// 可选字段（未提供时从解析后的参数对象中省略）。
    pub fn optional(name: impl Into<String>, kind: ParamKind) -> Self {
        Self {
            name: name.into(),
            kind,
            required: false,
            default: None,
            description: String::new(),
        }
    }

    /// 设置缺省值（调用方提供该字段时仍会按 `kind` 校验）。
    pub fn with_default(mut self, default: Value) -> Self {
        self.default = Some(default);
        self
    }

    /// 设置字段说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

/// 命令参数 schema：字段列表 + 校验/默认值填充。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParamSchema {
    /// 字段列表（顺序即表单顺序）。
    pub fields: Vec<ParamField>,
}

impl ParamSchema {
    /// 由字段列表创建 schema。
    pub fn new(fields: Vec<ParamField>) -> Self {
        Self { fields }
    }

    /// 无参数。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 校验 schema 定义本身（字段名、重复、默认值类型、范围合法性）。
    pub fn validate_definition(&self) -> std::result::Result<(), String> {
        for (index, field) in self.fields.iter().enumerate() {
            let valid_name = !field.name.is_empty()
                && field
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid_name {
                return Err(format!(
                    "非法字段名 {:?}：须为字母/数字/下划线组成的非空字符串",
                    field.name
                ));
            }
            if self.fields[..index].iter().any(|f| f.name == field.name) {
                return Err(format!("字段名 {} 重复", field.name));
            }
            let path = format!("params.{}", field.name);
            field.kind.validate_definition(&path)?;
            if field.required && field.default.is_some() {
                return Err(format!("必填字段 {path} 不能同时设置默认值"));
            }
            if let Some(default) = &field.default {
                field
                    .kind
                    .check(&path, default)
                    .map_err(|msg| format!("默认值非法：{msg}"))?;
            }
        }
        Ok(())
    }

    /// 校验参数并填充默认值，返回解析后的参数对象（内部使用，错误为不含命令 ID 的说明文本）。
    fn prepare_raw(&self, params: &Value) -> std::result::Result<Value, String> {
        let Some(object) = params.as_object() else {
            return Err(format!(
                "参数必须为 JSON 对象，实际为 {}",
                json_type(params)
            ));
        };
        for key in object.keys() {
            if !self.fields.iter().any(|field| &field.name == key) {
                return Err(format!("未知参数 params.{key}"));
            }
        }
        let mut resolved = Map::new();
        for field in &self.fields {
            let path = format!("params.{}", field.name);
            match object.get(&field.name) {
                Some(value) => {
                    field.kind.check(&path, value)?;
                    resolved.insert(field.name.clone(), value.clone());
                }
                None => {
                    if let Some(default) = &field.default {
                        resolved.insert(field.name.clone(), default.clone());
                    } else if field.required {
                        return Err(format!("缺少必填字段 {path}"));
                    }
                }
            }
        }
        Ok(Value::Object(resolved))
    }

    /// 校验参数并填充默认值（失败时返回 [`HgisError::InvalidInput`]，信息含字段路径）。
    pub fn prepare(&self, params: &Value) -> Result<Value> {
        self.prepare_raw(params).map_err(HgisError::InvalidInput)
    }

    /// 仅校验参数（不返回解析结果）。
    pub fn validate(&self, params: &Value) -> Result<()> {
        self.prepare(params).map(|_| ())
    }
}

/// 命令元数据（可序列化，供 FFI 传给 Swift 生成菜单/命令面板）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandMetadata {
    /// 稳定命令 ID。
    pub id: CommandId,
    /// 显示名（非空）。
    pub title: String,
    /// 说明（可空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 分组/分类（非空，如 `layer`、`view`、`project`）。
    pub category: String,
    /// 图标标识（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 是否为破坏性操作（执行前需用户确认）。
    #[serde(default)]
    pub requires_confirmation: bool,
    /// 是否可撤销（T0042 Undo 框架的占位标记）。
    #[serde(default)]
    pub undoable: bool,
    /// 参数 schema。
    #[serde(default)]
    pub params: ParamSchema,
}

impl CommandMetadata {
    /// 创建元数据（标题非空；其余字段用链式方法设置）。
    pub fn new(id: CommandId, title: impl Into<String>, category: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
            category: category.into(),
            icon: None,
            requires_confirmation: false,
            undoable: false,
            params: ParamSchema::empty(),
        }
    }

    /// 设置说明。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// 设置图标标识。
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// 设置是否需要确认。
    pub fn with_confirmation(mut self, requires_confirmation: bool) -> Self {
        self.requires_confirmation = requires_confirmation;
        self
    }

    /// 设置是否可撤销（占位）。
    pub fn with_undoable(mut self, undoable: bool) -> Self {
        self.undoable = undoable;
        self
    }

    /// 设置参数 schema。
    pub fn with_params(mut self, params: ParamSchema) -> Self {
        self.params = params;
        self
    }

    /// 校验元数据（标题/分类非空、参数 schema 定义合法）。
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.title.trim().is_empty() {
            return Err(format!("命令 {} 的标题不能为空", self.id));
        }
        if self.category.trim().is_empty() {
            return Err(format!("命令 {} 的分类不能为空", self.id));
        }
        self.params.validate_definition()
    }
}

/// 进度快照（命令主动上报；`current/total` 单调递增由处理器自行保证）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// 已完成量。
    pub current: u64,
    /// 总量（未知时为 `None`）。
    pub total: Option<u64>,
    /// 阶段说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Progress {
    /// 创建进度快照。
    pub fn new(current: u64, total: Option<u64>) -> Self {
        Self {
            current,
            total,
            message: None,
        }
    }

    /// 设置阶段说明。
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// 完成比例（`total` 为 `Some(0)` 时返回 `None`）。
    pub fn fraction(&self) -> Option<f64> {
        match self.total {
            Some(total) if total > 0 => Some(self.current as f64 / total as f64),
            _ => None,
        }
    }

    /// 完成百分比（0–100；`total` 未知时返回 `None`）。
    pub fn percent(&self) -> Option<f64> {
        self.fraction()
            .map(|fraction| (fraction * 100.0).clamp(0.0, 100.0))
    }
}

/// 进度回调（在工作线程中调用，必须 `Send + Sync`）。
pub type ProgressCallback = Arc<dyn Fn(&Progress) + Send + Sync>;

/// 进度上报器：保存最新进度并可回调通知外部（线程安全、可克隆）。
#[derive(Clone)]
pub struct ProgressReporter {
    state: Arc<Mutex<Option<Progress>>>,
    callback: Option<ProgressCallback>,
}

impl Default for ProgressReporter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl fmt::Debug for ProgressReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressReporter")
            .field("latest", &self.latest())
            .finish()
    }
}

impl ProgressReporter {
    /// 创建上报器（可选回调；无回调时仅保存最新进度供轮询）。
    pub fn new(callback: Option<ProgressCallback>) -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            callback,
        }
    }

    /// 上报一条进度：更新最新值后（释放锁再）调用回调。
    pub fn report(&self, progress: Progress) {
        {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = Some(progress.clone());
        }
        if let Some(callback) = &self.callback {
            callback(&progress);
        }
    }

    /// 最新进度。
    pub fn latest(&self) -> Option<Progress> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }

    /// 清除进度。
    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = None;
    }
}

/// 命令执行上下文：取消令牌 + 进度上报器。
#[derive(Debug, Clone)]
pub struct CommandContext {
    cancel: CancellationToken,
    progress: ProgressReporter,
}

impl CommandContext {
    /// 创建上下文。
    pub fn new(cancel: CancellationToken, progress: ProgressReporter) -> Self {
        Self { cancel, progress }
    }

    /// 取消令牌。
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 已取消则返回 [`HgisError::Cancelled`]（长任务循环内定期调用）。
    pub fn check_cancelled(&self) -> Result<()> {
        self.cancel.check()
    }

    /// 进度上报器。
    pub fn progress(&self) -> &ProgressReporter {
        &self.progress
    }

    /// 便捷上报：`current/total` + 阶段说明。
    pub fn report_progress(&self, current: u64, total: Option<u64>, message: impl Into<String>) {
        self.progress
            .report(Progress::new(current, total).with_message(message));
    }
}

/// 命令处理器：接收会话、已校验并填充默认值的参数、执行上下文；返回可选结果值。
///
/// 处理器必须通过 `Session` 的方法/`apply` 修改状态（事件由此产生），不得绕过事件日志。
pub type CommandHandler =
    Arc<dyn Fn(&mut Session, &Value, &CommandContext) -> Result<Option<Value>> + Send + Sync>;

/// 一条已注册命令：元数据 + 处理器。
pub struct CommandSpec {
    metadata: CommandMetadata,
    handler: CommandHandler,
}

impl CommandSpec {
    /// 由元数据与处理器创建命令。
    pub fn new<F>(metadata: CommandMetadata, handler: F) -> Self
    where
        F: Fn(&mut Session, &Value, &CommandContext) -> Result<Option<Value>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            metadata,
            handler: Arc::new(handler),
        }
    }

    /// 命令元数据。
    pub fn metadata(&self) -> &CommandMetadata {
        &self.metadata
    }

    /// 命令处理器。
    pub fn handler(&self) -> &CommandHandler {
        &self.handler
    }
}

/// 命令注册表：注册、查询与元数据列举（保持注册顺序）。
#[derive(Default)]
pub struct CommandRegistry {
    commands: Vec<CommandSpec>,
}

impl CommandRegistry {
    /// 空注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册内置命令（`layer.*`、`view.set`），按菜单展示顺序排列。
    pub fn with_builtins() -> Result<Self> {
        let mut registry = Self::new();
        register_builtins(&mut registry)?;
        Ok(registry)
    }

    /// 注册命令：校验元数据并拒绝重复 ID。
    pub fn register(&mut self, spec: CommandSpec) -> Result<()> {
        spec.metadata()
            .validate()
            .map_err(|msg| HgisError::InvalidInput(format!("命令定义非法：{msg}")))?;
        let id = &spec.metadata().id;
        if self.contains(id) {
            return Err(HgisError::InvalidInput(format!("命令 {id} 已注册")));
        }
        self.commands.push(spec);
        Ok(())
    }

    /// 按 ID 查找命令。
    pub fn get(&self, id: &CommandId) -> Option<&CommandSpec> {
        self.commands.iter().find(|spec| &spec.metadata().id == id)
    }

    /// 是否已注册。
    pub fn contains(&self, id: &CommandId) -> bool {
        self.get(id).is_some()
    }

    /// 已注册命令数量。
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// 全部命令元数据（注册顺序，可序列化）。
    pub fn metadata(&self) -> Vec<CommandMetadata> {
        self.commands
            .iter()
            .map(|spec| spec.metadata().clone())
            .collect()
    }

    /// 全部命令 ID（注册顺序）。
    pub fn ids(&self) -> Vec<CommandId> {
        self.commands
            .iter()
            .map(|spec| spec.metadata().id.clone())
            .collect()
    }
}

/// 命令执行选项：确认标记、取消令牌、进度回调。
#[derive(Clone, Default)]
pub struct ExecuteOptions {
    /// 是否已确认执行破坏性命令（对应元数据 `requires_confirmation`）。
    pub confirm: bool,
    /// 取消令牌（取消后命令返回 [`HgisError::Cancelled`]，结果不应用）。
    pub cancel: CancellationToken,
    /// 进度回调（在命令执行线程中调用）。
    pub on_progress: Option<ProgressCallback>,
}

impl fmt::Debug for ExecuteOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecuteOptions")
            .field("confirm", &self.confirm)
            .field("cancelled", &self.cancel.is_cancelled())
            .field("has_progress_callback", &self.on_progress.is_some())
            .finish()
    }
}

impl ExecuteOptions {
    /// 默认选项（未确认、全新取消令牌、无进度回调）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置确认标记。
    pub fn with_confirm(mut self, confirm: bool) -> Self {
        self.confirm = confirm;
        self
    }

    /// 设置取消令牌。
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// 设置进度回调。
    pub fn with_progress<F>(mut self, callback: F) -> Self
    where
        F: Fn(&Progress) + Send + Sync + 'static,
    {
        self.on_progress = Some(Arc::new(callback));
        self
    }
}

/// 命令执行结果：产生的事件（增量，按应用顺序）与可选返回值。
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    /// 执行的命令 ID。
    pub command_id: CommandId,
    /// 本次执行产生的 `EngineEvent`（失败/取消时不会返回结果）。
    pub events: Vec<EngineEvent>,
    /// 处理器返回的可选结果（如 `layer.add` 返回 `{"layer_id": 1}`）。
    pub value: Option<Value>,
}

impl CommandOutcome {
    /// 是否未产生任何事件（查询类命令）。
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// 事件订阅回调（命令成功执行后按事件顺序逐个调用）。
pub type EventListener = Arc<dyn Fn(&EngineEvent) + Send + Sync>;

/// 命令总线：执行命令、回滚失败、发布事件、管理订阅者。
pub struct CommandBus {
    registry: CommandRegistry,
    listeners: Mutex<Vec<(u64, EventListener)>>,
    next_listener_id: AtomicU64,
}

impl CommandBus {
    /// 由注册表创建总线。
    pub fn new(registry: CommandRegistry) -> Self {
        Self {
            registry,
            listeners: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(1),
        }
    }

    /// 创建带内置命令的总线。
    pub fn with_builtins() -> Result<Self> {
        Ok(Self::new(CommandRegistry::with_builtins()?))
    }

    /// 底层注册表。
    pub fn registry(&self) -> &CommandRegistry {
        &self.registry
    }

    /// 订阅引擎事件，返回订阅 ID（事件在命令成功应用后按顺序逐个通知）。
    pub fn subscribe(&self, listener: EventListener) -> u64 {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push((id, listener));
        id
    }

    /// 取消订阅；返回是否存在该订阅。
    pub fn unsubscribe(&self, listener_id: u64) -> bool {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|(id, _)| *id != listener_id);
        guard.len() != before
    }

    /// 当前订阅者数量。
    pub fn listener_count(&self) -> usize {
        let guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.len()
    }

    /// 同步执行命令：未知命令 → 确认标记 → 参数校验 → 取消检查 → 执行（失败/panic 回滚）。
    ///
    /// 成功时事件已应用到 `session` 并通知订阅者，随后返回结果。
    pub fn execute(
        &self,
        session: &mut Session,
        command: &CommandId,
        params: Value,
        options: &ExecuteOptions,
    ) -> Result<CommandOutcome> {
        let (handler, params) = self.prepare_call(command, &params, options)?;
        let before = session.clone();
        let events_before = before.events().len();
        let context = CommandContext::new(
            options.cancel.clone(),
            ProgressReporter::new(options.on_progress.clone()),
        );
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler(session, &params, &context)
        }));
        let result = match outcome {
            Ok(result) => result,
            Err(_) => Err(HgisError::Internal(format!(
                "命令 {command} 执行时发生 panic"
            ))),
        };
        match result {
            Ok(value) => {
                let events: Vec<EngineEvent> = session
                    .events()
                    .iter()
                    .skip(events_before)
                    .cloned()
                    .collect();
                self.publish(&events);
                Ok(CommandOutcome {
                    command_id: command.clone(),
                    events,
                    value,
                })
            }
            Err(err) => {
                // 回滚：状态与事件日志都恢复到执行前，订阅者不会收到任何事件。
                *session = before;
                Err(err)
            }
        }
    }

    /// 异步执行命令：校验通过后在工作线程基于会话副本运行，返回句柄。
    ///
    /// 处理器在副本上修改状态；调用 [`AsyncCommand::finish`] 时先确认调用方会话未被并发修改，
    /// 再把结果整体写回并发布事件。`Drop` 未完成的句柄会请求取消。
    pub fn execute_async(
        &self,
        session: &mut Session,
        command: &CommandId,
        params: Value,
        options: ExecuteOptions,
    ) -> Result<AsyncCommand<'_>> {
        let (handler, params) = self.prepare_call(command, &params, &options)?;
        let base = session.clone();
        let events_before = base.events().len();
        let cancel = options.cancel.child();
        let reporter = ProgressReporter::new(options.on_progress.clone());
        let mut worker_session = session.clone();
        let worker_cancel = cancel.clone();
        let worker_reporter = reporter.clone();
        let command_id = command.clone();
        let (sender, receiver) = mpsc::channel();
        let thread_name = format!("hgis-cmd-{command}");
        thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let context = CommandContext::new(worker_cancel, worker_reporter);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handler(&mut worker_session, &params, &context)
                }));
                let result = match outcome {
                    Ok(result) => result.map(|value| (worker_session, value)),
                    Err(_) => Err(HgisError::Internal(format!(
                        "命令 {command_id} 执行时发生 panic"
                    ))),
                };
                let _ = sender.send(result);
            })
            .map_err(|err| HgisError::Internal(format!("无法启动命令线程：{err}")))?;
        Ok(AsyncCommand {
            bus: self,
            command_id: command.clone(),
            receiver,
            base,
            events_before,
            reporter,
            cancel,
            result: None,
            finished: false,
        })
    }

    /// 在事务中执行命令（T0042）：`history.begin` → 执行命令 → 成功 `history.commit`，失败 `history.rollback`。
    ///
    /// 事务标签取命令元数据的 `title`；失败的命令（校验失败、处理器错误、确认缺失）不会留下历史记录，
    /// 事务栈保持调用前深度。元数据 `undoable = false` 的命令（如 `view.set` 高频相机交互）
    /// 直接执行、不开启事务，避免平移/缩放污染撤销栈。
    pub fn execute_in_transaction(
        &self,
        session: &mut Session,
        history: &mut UndoStack,
        command: &CommandId,
        params: Value,
        options: &ExecuteOptions,
    ) -> Result<CommandOutcome> {
        let metadata = self
            .registry
            .get(command)
            .ok_or_else(|| HgisError::InvalidInput(format!("未知命令：{command}")))?
            .metadata()
            .clone();
        if !metadata.undoable {
            return self.execute(session, command, params, options);
        }
        history.begin(session, metadata.title)?;
        match self.execute(session, command, params, options) {
            Ok(outcome) => {
                if let Err(err) = history.commit(session) {
                    if let Ok(rollback) = history.rollback(session) {
                        self.publish(&rollback.events);
                    }
                    return Err(err);
                }
                Ok(outcome)
            }
            Err(err) => {
                let _ = history.rollback(session);
                Err(err)
            }
        }
    }

    /// 撤销最近一条历史并通知订阅者（返回 `None` 表示无可撤销记录）。
    pub fn undo(
        &self,
        session: &mut Session,
        history: &mut UndoStack,
    ) -> Result<Option<HistoryOutcome>> {
        let outcome = history.undo(session)?;
        if let Some(outcome) = &outcome {
            self.publish(&outcome.events);
        }
        Ok(outcome)
    }

    /// 重做最近一次撤销并通知订阅者（返回 `None` 表示无可重做记录）。
    pub fn redo(
        &self,
        session: &mut Session,
        history: &mut UndoStack,
    ) -> Result<Option<HistoryOutcome>> {
        let outcome = history.redo(session)?;
        if let Some(outcome) = &outcome {
            self.publish(&outcome.events);
        }
        Ok(outcome)
    }

    /// 公共前置检查：未知命令、确认标记、参数校验、预取消检查。
    fn prepare_call(
        &self,
        command: &CommandId,
        params: &Value,
        options: &ExecuteOptions,
    ) -> Result<(CommandHandler, Value)> {
        let spec = self
            .registry
            .get(command)
            .ok_or_else(|| HgisError::InvalidInput(format!("未知命令：{command}")))?;
        if spec.metadata().requires_confirmation && !options.confirm {
            return Err(HgisError::InvalidInput(format!(
                "命令 {command} 需要确认后才能执行（设置 confirm=true 重试）"
            )));
        }
        let resolved =
            spec.metadata().params.prepare_raw(params).map_err(|msg| {
                HgisError::InvalidInput(format!("命令 {command} 参数错误：{msg}"))
            })?;
        options.cancel.check()?;
        Ok((Arc::clone(spec.handler()), resolved))
    }

    pub(crate) fn publish(&self, events: &[EngineEvent]) {
        if events.is_empty() {
            return;
        }
        let listeners: Vec<EventListener> = {
            let guard = self
                .listeners
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .iter()
                .map(|(_, listener)| Arc::clone(listener))
                .collect()
        };
        for event in events {
            for listener in &listeners {
                listener(event);
            }
        }
    }
}

type WorkerResult = Result<(Session, Option<Value>)>;

/// 异步命令句柄：查询进度、取消、轮询/等待结果并写回会话。
pub struct AsyncCommand<'a> {
    bus: &'a CommandBus,
    command_id: CommandId,
    receiver: Receiver<WorkerResult>,
    base: Session,
    events_before: usize,
    reporter: ProgressReporter,
    cancel: CancellationToken,
    result: Option<WorkerResult>,
    finished: bool,
}

impl fmt::Debug for AsyncCommand<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncCommand")
            .field("command_id", &self.command_id)
            .field("progress", &self.reporter.latest())
            .field("cancelled", &self.cancel.is_cancelled())
            .field("finished", &self.finished)
            .finish()
    }
}

impl Drop for AsyncCommand<'_> {
    fn drop(&mut self) {
        if !self.finished {
            // 未等待结果即丢弃句柄：请求取消，避免后台线程无意义地继续计算。
            self.cancel.cancel();
        }
    }
}

impl<'a> AsyncCommand<'a> {
    /// 命令 ID。
    pub fn command_id(&self) -> &CommandId {
        &self.command_id
    }

    /// 最新进度（尚未上报时为 `None`）。
    pub fn progress(&self) -> Option<Progress> {
        self.reporter.latest()
    }

    /// 请求取消（协作式：处理器需定期调用 `CommandContext::check_cancelled`）。
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// 是否已请求取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 阻塞等待命令完成，并在调用线程把结果应用到 `session`（随后发布事件、返回结果）。
    ///
    /// 失败、取消或会话在等待期间被修改时不应用结果，`session` 保持不变。
    pub fn finish(&mut self, session: &mut Session) -> Result<CommandOutcome> {
        if self.finished {
            return Err(HgisError::InvalidInput(format!(
                "异步命令 {} 已完成，不能重复等待",
                self.command_id
            )));
        }
        if self.result.is_none() {
            let result = self.receiver.recv().unwrap_or_else(|_| {
                Err(HgisError::Internal(format!(
                    "命令 {} 执行线程异常终止",
                    self.command_id
                )))
            });
            self.result = Some(result);
        }
        self.complete(session)
    }

    /// 非阻塞轮询：命令未完成时返回 `Ok(None)`；完成时行为与 [`Self::finish`] 相同。
    pub fn try_finish(&mut self, session: &mut Session) -> Result<Option<CommandOutcome>> {
        if self.finished {
            return Err(HgisError::InvalidInput(format!(
                "异步命令 {} 已完成，不能重复等待",
                self.command_id
            )));
        }
        if self.result.is_none() {
            match self.receiver.try_recv() {
                Ok(result) => self.result = Some(result),
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => {
                    self.result = Some(Err(HgisError::Internal(format!(
                        "命令 {} 执行线程异常终止",
                        self.command_id
                    ))));
                }
            }
        }
        self.complete(session).map(Some)
    }

    /// 应用工作线程结果（校验取消与会话未被并发修改），写回会话并发布事件。
    fn complete(&mut self, session: &mut Session) -> Result<CommandOutcome> {
        self.finished = true;
        let result = match self.result.take() {
            Some(result) => result,
            None => {
                return Err(HgisError::Internal(format!(
                    "命令 {} 没有可应用的结果",
                    self.command_id
                )));
            }
        };
        let (new_session, value) = result?;
        if self.cancel.is_cancelled() {
            return Err(HgisError::Cancelled);
        }
        if *session != self.base {
            return Err(HgisError::InvalidInput(format!(
                "命令 {} 执行期间会话已被修改，已拒绝应用过期结果",
                self.command_id
            )));
        }
        let events: Vec<EngineEvent> = new_session
            .events()
            .iter()
            .skip(self.events_before)
            .cloned()
            .collect();
        *session = new_session;
        self.bus.publish(&events);
        Ok(CommandOutcome {
            command_id: self.command_id.clone(),
            events,
            value,
        })
    }
}

// ---------------------------------------------------------------------------
// 内置命令
// ---------------------------------------------------------------------------

/// 内置命令 ID 常量（供 Rust 调用方与测试引用，避免魔法字符串）。
pub mod builtin_ids {
    /// 新增图层：`layer.add`。
    pub const LAYER_ADD: &str = "layer.add";
    /// 删除图层：`layer.remove`（需确认）。
    pub const LAYER_REMOVE: &str = "layer.remove";
    /// 调整图层顺序：`layer.reorder`。
    pub const LAYER_REORDER: &str = "layer.reorder";
    /// 设置图层可见性：`layer.set_visibility`。
    pub const LAYER_SET_VISIBILITY: &str = "layer.set_visibility";
    /// 选中图层要素：`layer.select_features`。
    pub const LAYER_SELECT_FEATURES: &str = "layer.select_features";
    /// 打开本地数据文件并追加图层：`layer.open_file`。
    pub const LAYER_OPEN_FILE: &str = "layer.open_file";
    /// 设置视图：`view.set`。
    pub const VIEW_SET: &str = "view.set";
}

fn register_builtins(registry: &mut CommandRegistry) -> Result<()> {
    registry.register(CommandSpec::new(
        CommandMetadata::new(CommandId::new(builtin_ids::LAYER_ADD)?, "添加图层", "layer")
            .with_description("追加一个图层到图层列表末尾，返回新图层 ID")
            .with_icon("plus.square.on.square")
            .with_undoable(true)
            .with_params(ParamSchema::new(vec![
                ParamField::required(
                    "name",
                    ParamKind::String {
                        min_len: Some(1),
                        max_len: Some(128),
                    },
                )
                .with_description("图层显示名"),
                ParamField::optional(
                    "source",
                    ParamKind::String {
                        min_len: None,
                        max_len: Some(1024),
                    },
                )
                .with_description("数据源引用（路径/URI）"),
                ParamField::optional("symbol", ParamKind::string()).with_description("符号引用"),
                ParamField::optional("visible", ParamKind::boolean())
                    .with_default(Value::Bool(true))
                    .with_description("是否可见"),
            ])),
        |session, params, _ctx| {
            let name = param_str(params, "name")?;
            let id = session.next_layer_id();
            let mut layer = LayerEntry::new(id, name)?;
            if let Some(source) = optional_str(params, "source")? {
                layer = layer.with_source(source);
            }
            if let Some(symbol) = optional_str(params, "symbol")? {
                layer = layer.with_symbol(symbol);
            }
            let visible = optional_bool(params, "visible")?.unwrap_or(true);
            session.push_layer(layer.with_visible(visible))?;
            Ok(Some(serde_json::json!({ "layer_id": id })))
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(
            CommandId::new(builtin_ids::LAYER_REMOVE)?,
            "删除图层",
            "layer",
        )
        .with_description("删除图层并清理其选择集（破坏性操作，需确认）")
        .with_icon("trash")
        .with_confirmation(true)
        .with_undoable(true)
        .with_params(ParamSchema::new(vec![
            ParamField::required(
                "layer_id",
                ParamKind::Integer {
                    min: Some(1),
                    max: None,
                },
            )
            .with_description("待删除图层 ID"),
        ])),
        |session, params, _ctx| {
            let layer_id = param_layer_id(params)?;
            session.remove_layer(layer_id)?;
            Ok(None)
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(
            CommandId::new(builtin_ids::LAYER_REORDER)?,
            "调整图层顺序",
            "layer",
        )
        .with_description("把图层移动到指定位置（移除后插入语义）")
        .with_icon("arrow.up.arrow.down")
        .with_undoable(true)
        .with_params(ParamSchema::new(vec![
            ParamField::required(
                "layer_id",
                ParamKind::Integer {
                    min: Some(1),
                    max: None,
                },
            )
            .with_description("图层 ID"),
            ParamField::required(
                "index",
                ParamKind::Integer {
                    min: Some(0),
                    max: None,
                },
            )
            .with_description("目标位置（0 起）"),
        ])),
        |session, params, _ctx| {
            let layer_id = param_layer_id(params)?;
            let index = param_u64(params, "index")? as usize;
            session.reorder_layer(layer_id, index)?;
            Ok(None)
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(
            CommandId::new(builtin_ids::LAYER_SET_VISIBILITY)?,
            "设置图层可见性",
            "layer",
        )
        .with_description("显示或隐藏图层")
        .with_icon("eye")
        .with_undoable(true)
        .with_params(ParamSchema::new(vec![
            ParamField::required(
                "layer_id",
                ParamKind::Integer {
                    min: Some(1),
                    max: None,
                },
            )
            .with_description("图层 ID"),
            ParamField::required("visible", ParamKind::boolean()).with_description("是否可见"),
        ])),
        |session, params, _ctx| {
            let layer_id = param_layer_id(params)?;
            let visible = param_bool(params, "visible")?;
            session.set_visibility(layer_id, visible)?;
            Ok(None)
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(
            CommandId::new(builtin_ids::LAYER_SELECT_FEATURES)?,
            "选中图层要素",
            "layer",
        )
        .with_description("把指定图层设为活动图层并选中其若干要素")
        .with_icon("cursorarrow.rays")
        .with_undoable(true)
        .with_params(ParamSchema::new(vec![
            ParamField::required(
                "layer_id",
                ParamKind::Integer {
                    min: Some(1),
                    max: None,
                },
            )
            .with_description("图层 ID"),
            ParamField::required(
                "feature_ids",
                ParamKind::array(ParamKind::Integer {
                    min: Some(0),
                    max: None,
                }),
            )
            .with_description("要素 ID 列表"),
        ])),
        |session, params, _ctx| {
            let layer_id = param_layer_id(params)?;
            let Some(values) = params.get("feature_ids").and_then(Value::as_array) else {
                return Err(HgisError::InvalidInput(
                    "参数 feature_ids 应为数组".to_string(),
                ));
            };
            let mut features = Vec::with_capacity(values.len());
            for value in values {
                let Some(id) = value.as_u64() else {
                    return Err(HgisError::InvalidInput(
                        "参数 feature_ids 的元素应为非负整数".to_string(),
                    ));
                };
                features.push(id);
            }
            session.select_features(layer_id, features)?;
            Ok(None)
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(
            CommandId::new(builtin_ids::LAYER_OPEN_FILE)?,
            "打开数据文件",
            "layer",
        )
        .with_description(
            "打开 SHP / GeoPackage / GeoJSON / GeoTIFF 数据文件并按图层加入工程（可自动采用 CRS 并适配视图）",
        )
        .with_icon("doc.badge.plus")
        .with_undoable(true)
        .with_params(ParamSchema::new(vec![
            ParamField::required(
                "path",
                ParamKind::String {
                    min_len: Some(1),
                    max_len: Some(4096),
                },
            )
            .with_description("数据文件路径"),
            ParamField::optional(
                "layer",
                ParamKind::String {
                    min_len: Some(1),
                    max_len: Some(256),
                },
            )
            .with_description("GeoPackage 图层（表名或图层标识；省略时打开全部矢量图层）"),
            ParamField::optional(
                "name",
                ParamKind::String {
                    min_len: Some(1),
                    max_len: Some(128),
                },
            )
            .with_description("单图层数据源的显示名覆盖"),
            ParamField::optional("fit", ParamKind::boolean())
                .with_default(Value::Bool(true))
                .with_description("是否把视图适配到打开图层的范围"),
        ])),
        |session, params, _ctx| {
            let path = param_str(params, "path")?;
            let layer_filter = optional_str(params, "layer")?;
            let name_override = optional_str(params, "name")?;
            let fit = optional_bool(params, "fit")?.unwrap_or(true);
            let opened = crate::open::open_data(
                std::path::Path::new(path),
                layer_filter,
                name_override,
            )?;

            let file_crs = opened.iter().find_map(|layer| layer.crs.clone());
            let combined_extent =
                crate::open::union_extents(opened.iter().filter_map(|layer| layer.extent));

            let mut summaries = Vec::with_capacity(opened.len());
            for item in &opened {
                let layer_id = session.next_layer_id();
                let mut entry = LayerEntry::new(layer_id, item.name.clone())?
                    .with_source(item.source.clone());
                if let Some(symbol) = &item.symbol {
                    entry = entry.with_symbol(symbol.clone());
                }
                session.push_layer(entry)?;
                summaries.push(serde_json::json!({
                    "layer_id": layer_id,
                    "name": item.name,
                    "source": item.source,
                    "kind": item.kind,
                    "geometry": item.geometry,
                    "feature_count": item.feature_count,
                    "crs": item.crs,
                    "extent": item.extent.map(|extent| serde_json::json!({
                        "min_x": extent.min_x,
                        "min_y": extent.min_y,
                        "max_x": extent.max_x,
                        "max_y": extent.max_y,
                    })),
                    "warnings": item.warnings,
                }));
            }

            if session.project().crs.is_none()
                && let Some(crs) = file_crs
            {
                session.set_project_crs(Some(crs))?;
            }

            if fit
                && let Some(extent) = combined_extent
                && let Some(view) = fit_view(session.view(), extent)
            {
                session.set_view(view)?;
            }

            Ok(Some(serde_json::json!({
                "path": path,
                "layers": summaries,
                "crs": session.project().crs,
            })))
        },
    ))?;

    registry.register(CommandSpec::new(
        CommandMetadata::new(CommandId::new(builtin_ids::VIEW_SET)?, "设置视图", "view")
            .with_description("设置地图视图中心、缩放、旋转与视口尺寸（高频交互，不进入撤销栈）")
            .with_icon("map")
            .with_undoable(false)
            .with_params(ParamSchema::new(vec![
                ParamField::optional("center_x", ParamKind::number())
                    .with_default(serde_json::json!(0.0))
                    .with_description("中心 X（地图坐标）"),
                ParamField::optional("center_y", ParamKind::number())
                    .with_default(serde_json::json!(0.0))
                    .with_description("中心 Y（地图坐标）"),
                ParamField::optional("scale", ParamKind::number())
                    .with_default(serde_json::json!(1.0))
                    .with_description("每地图单位对应像素数（> 0）"),
                ParamField::optional("rotation", ParamKind::number())
                    .with_default(serde_json::json!(0.0))
                    .with_description("顺时针旋转角（弧度）"),
                ParamField::optional(
                    "viewport_width",
                    ParamKind::Number {
                        min: Some(0.0),
                        max: None,
                    },
                )
                .with_default(serde_json::json!(0.0))
                .with_description("视口宽度（像素）"),
                ParamField::optional(
                    "viewport_height",
                    ParamKind::Number {
                        min: Some(0.0),
                        max: None,
                    },
                )
                .with_default(serde_json::json!(0.0))
                .with_description("视口高度（像素）"),
            ])),
        |session, params, _ctx| {
            let view = ViewState {
                center_x: param_f64(params, "center_x")?,
                center_y: param_f64(params, "center_y")?,
                scale: param_f64(params, "scale")?,
                rotation: param_f64(params, "rotation")?,
                viewport_width: param_f64(params, "viewport_width")?,
                viewport_height: param_f64(params, "viewport_height")?,
            };
            session.set_view(view)?;
            Ok(None)
        },
    ))?;

    Ok(())
}

fn param_str<'a>(params: &'a Value, name: &str) -> Result<&'a str> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| HgisError::InvalidInput(format!("参数 {name} 缺失或不是字符串")))
}

fn optional_str<'a>(params: &'a Value, name: &str) -> Result<Option<&'a str>> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(HgisError::InvalidInput(format!("参数 {name} 应为字符串"))),
    }
}

fn param_bool(params: &Value, name: &str) -> Result<bool> {
    params
        .get(name)
        .and_then(Value::as_bool)
        .ok_or_else(|| HgisError::InvalidInput(format!("参数 {name} 缺失或不是布尔值")))
}

fn optional_bool(params: &Value, name: &str) -> Result<Option<bool>> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(HgisError::InvalidInput(format!("参数 {name} 应为布尔值"))),
    }
}

fn param_f64(params: &Value, name: &str) -> Result<f64> {
    params
        .get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| HgisError::InvalidInput(format!("参数 {name} 缺失或不是数值")))
}

fn param_u64(params: &Value, name: &str) -> Result<u64> {
    let value = params
        .get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| HgisError::InvalidInput(format!("参数 {name} 缺失或不是整数")))?;
    u64::try_from(value).map_err(|_| HgisError::InvalidInput(format!("参数 {name} 必须为非负整数")))
}

fn param_layer_id(params: &Value) -> Result<u64> {
    param_u64(params, "layer_id")
}

/// 把视图适配到给定范围（保留旋转与视口尺寸，四周留 10% 边距；单点范围只居中不改缩放）。
///
/// 视口尚未同步（宽或高为 0）时返回 `None`；结果保证通过 `ViewState::validate`。
fn fit_view(view: ViewState, extent: hgis_geom::Extent) -> Option<ViewState> {
    if !view.viewport_width.is_finite()
        || !view.viewport_height.is_finite()
        || view.viewport_width <= 0.0
        || view.viewport_height <= 0.0
    {
        return None;
    }
    let width = extent.max_x - extent.min_x;
    let height = extent.max_y - extent.min_y;
    if !width.is_finite() || !height.is_finite() || width < 0.0 || height < 0.0 {
        return None;
    }
    let center_x = (extent.min_x + extent.max_x) * 0.5;
    let center_y = (extent.min_y + extent.max_y) * 0.5;
    if !center_x.is_finite() || !center_y.is_finite() {
        return None;
    }
    let scale = if width == 0.0 && height == 0.0 {
        view.scale
    } else {
        let padding = 1.1;
        let scale_x = if width > 0.0 {
            view.viewport_width / (width * padding)
        } else {
            f64::INFINITY
        };
        let scale_y = if height > 0.0 {
            view.viewport_height / (height * padding)
        } else {
            f64::INFINITY
        };
        scale_x.min(scale_y).clamp(1e-9, 1e9)
    };
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let next = ViewState {
        center_x,
        center_y,
        scale,
        rotation: view.rotation,
        viewport_width: view.viewport_width,
        viewport_height: view.viewport_height,
    };
    next.validate().ok().map(|()| next)
}

#[cfg(test)]
mod tests;
