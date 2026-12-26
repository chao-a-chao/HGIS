//! 引擎桥接（T0043）：把 `hgis-engine` 的 Session / 命令总线 / Undo 栈 / 事件流暴露给 Swift。
//!
//! 本模块只做转发与类型转换（不含业务逻辑）：会话状态、命令执行、历史栈与事件顺序均由
//! `hgis-engine` 决定。事件在命令/撤销/重做成功应用后、**释放会话锁之后**通过
//! [`EngineEventListener`] 推送给 Swift（回调线程即调用线程，Swift 侧负责切主线程）。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hgis_engine::command::{CommandBus, CommandId, CommandMetadata, ExecuteOptions, ParamKind};
use hgis_engine::session::{EngineEvent, LayerEntry, Project, Selection, Session, ViewState};
use hgis_engine::undo::{HistoryOutcome, UndoStack};
use serde_json::Value;

use crate::FfiError;

/// 工程元数据（[`Project`] 的 Swift 友好镜像）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProjectDto {
    /// 工程名称。
    pub name: String,
    /// 工程文件路径（未保存时为 `None`）。
    pub path: Option<String>,
    /// 坐标系标识（未设置时为 `None`）。
    pub crs: Option<String>,
}

impl From<&Project> for ProjectDto {
    fn from(value: &Project) -> Self {
        Self {
            name: value.name.clone(),
            path: value.path.clone(),
            crs: value.crs.clone(),
        }
    }
}

/// 图层条目（[`LayerEntry`] 的镜像）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LayerDto {
    /// 稳定图层 ID。
    pub id: u64,
    /// 图层显示名。
    pub name: String,
    /// 数据源引用（未绑定数据时为 `None`）。
    pub source: Option<String>,
    /// 符号引用（默认符号时为 `None`）。
    pub symbol: Option<String>,
    /// 是否可见。
    pub visible: bool,
}

impl From<&LayerEntry> for LayerDto {
    fn from(value: &LayerEntry) -> Self {
        Self {
            id: value.id,
            name: value.name.clone(),
            source: value.source.clone(),
            symbol: value.symbol.clone(),
            visible: value.visible,
        }
    }
}

/// 单个图层的选择集（`selected` 映射的展开形式，保持图层 ID 升序）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LayerSelectionDto {
    /// 图层 ID。
    pub layer_id: u64,
    /// 选中的要素 ID（升序去重）。
    pub feature_ids: Vec<u64>,
}

/// 选择状态（[`Selection`] 的镜像）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SelectionDto {
    /// 活动图层（无活动图层时为 `None`）。
    pub active_layer: Option<u64>,
    /// 各图层选中的要素（按图层 ID 升序）。
    pub selected: Vec<LayerSelectionDto>,
}

impl From<&Selection> for SelectionDto {
    fn from(value: &Selection) -> Self {
        Self {
            active_layer: value.active_layer,
            selected: selection_entries(&value.selected),
        }
    }
}

fn selection_entries(selected: &BTreeMap<u64, Vec<u64>>) -> Vec<LayerSelectionDto> {
    selected
        .iter()
        .map(|(layer_id, feature_ids)| LayerSelectionDto {
            layer_id: *layer_id,
            feature_ids: feature_ids.clone(),
        })
        .collect()
}

/// 视图状态（[`ViewState`] 的镜像，字段与相机一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct ViewDto {
    /// 视口中心的地图 X 坐标。
    pub center_x: f64,
    /// 视口中心的地图 Y 坐标。
    pub center_y: f64,
    /// 每地图单位对应的屏幕像素数。
    pub scale: f64,
    /// 地图顺时针旋转角（弧度）。
    pub rotation: f64,
    /// 视口宽度（物理像素）。
    pub viewport_width: f64,
    /// 视口高度（物理像素）。
    pub viewport_height: f64,
}

impl From<ViewState> for ViewDto {
    fn from(value: ViewState) -> Self {
        Self {
            center_x: value.center_x,
            center_y: value.center_y,
            scale: value.scale,
            rotation: value.rotation,
            viewport_width: value.viewport_width,
            viewport_height: value.viewport_height,
        }
    }
}

/// 引擎事件（[`EngineEvent`] 的镜像；字段语义与引擎一致，均为「变更后」值）。
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum EngineEventDto {
    /// 载入工程：替换工程元数据、图层集合与视图，清空选择。
    ProjectLoaded {
        /// 工程元数据。
        project: ProjectDto,
        /// 图层集合。
        layers: Vec<LayerDto>,
        /// 视图状态。
        view: ViewDto,
    },
    /// 新增图层（插入到 `index`）。
    LayerAdded {
        /// 新图层条目。
        layer: LayerDto,
        /// 插入位置（0 起）。
        index: u64,
    },
    /// 删除图层（同时清理其选择；若为活动图层则清空活动图层）。
    LayerRemoved {
        /// 被删除的图层 ID。
        layer_id: u64,
    },
    /// 调整图层顺序：把 `layer_id` 移动到 `index`。
    LayerReordered {
        /// 图层 ID。
        layer_id: u64,
        /// 目标位置（0 起）。
        index: u64,
    },
    /// 设置图层可见性。
    VisibilityChanged {
        /// 图层 ID。
        layer_id: u64,
        /// 新的可见性。
        visible: bool,
    },
    /// 替换选择状态。
    SelectionChanged {
        /// 活动图层。
        active_layer: Option<u64>,
        /// 各图层选中要素（按图层 ID 升序）。
        selected: Vec<LayerSelectionDto>,
    },
    /// 设置视图状态。
    ViewChanged {
        /// 新的视图状态。
        view: ViewDto,
    },
    /// 设置工程坐标系标识。
    ProjectCrsChanged {
        /// 新的坐标系标识（`None` 表示清空）。
        crs: Option<String>,
    },
    /// 本桥接层尚未识别的引擎事件（`EngineEvent` 为 `#[non_exhaustive]`，新增事件时不会破坏兼容）。
    Unknown {
        /// 事件调试文本。
        debug: String,
    },
}

/// 把引擎事件转为 FFI 镜像。
fn event_to_dto(event: &EngineEvent) -> EngineEventDto {
    match event {
        EngineEvent::ProjectLoaded {
            project,
            layers,
            view,
        } => EngineEventDto::ProjectLoaded {
            project: project.into(),
            layers: layers.iter().map(LayerDto::from).collect(),
            view: (*view).into(),
        },
        EngineEvent::LayerAdded { layer, index } => EngineEventDto::LayerAdded {
            layer: layer.into(),
            index: *index as u64,
        },
        EngineEvent::LayerRemoved { layer_id } => EngineEventDto::LayerRemoved {
            layer_id: *layer_id,
        },
        EngineEvent::LayerReordered { layer_id, index } => EngineEventDto::LayerReordered {
            layer_id: *layer_id,
            index: *index as u64,
        },
        EngineEvent::VisibilityChanged { layer_id, visible } => EngineEventDto::VisibilityChanged {
            layer_id: *layer_id,
            visible: *visible,
        },
        EngineEvent::SelectionChanged {
            active_layer,
            selected,
        } => EngineEventDto::SelectionChanged {
            active_layer: *active_layer,
            selected: selection_entries(selected),
        },
        EngineEvent::ViewChanged { view } => EngineEventDto::ViewChanged {
            view: (*view).into(),
        },
        EngineEvent::ProjectCrsChanged { crs } => {
            EngineEventDto::ProjectCrsChanged { crs: crs.clone() }
        }
        other => EngineEventDto::Unknown {
            debug: format!("{other:?}"),
        },
    }
}

/// 命令参数字段（[`hgis_engine::command::ParamField`] 的简化镜像，供 Swift 命令面板生成表单）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ParamFieldDto {
    /// 字段名。
    pub name: String,
    /// 类型标签：`string` / `integer` / `number` / `boolean` / `enum` / `array:<元素类型>`。
    pub kind: String,
    /// 是否必填。
    pub required: bool,
    /// 缺省值的 JSON 文本（无缺省为 `None`）。
    pub default_json: Option<String>,
    /// 字段说明（可空）。
    pub description: String,
    /// 枚举允许值（非枚举为空）。
    pub enum_values: Vec<String>,
}

/// 把参数类型转为稳定标签（数组嵌套时写为 `array:integer` 等）。
fn param_kind_label(kind: &ParamKind) -> String {
    match kind {
        ParamKind::String { .. } => "string".to_string(),
        ParamKind::Integer { .. } => "integer".to_string(),
        ParamKind::Number { .. } => "number".to_string(),
        ParamKind::Boolean => "boolean".to_string(),
        ParamKind::Enum { .. } => "enum".to_string(),
        ParamKind::Array { items } => format!("array:{}", param_kind_label(items)),
    }
}

/// 命令元数据（[`CommandMetadata`] 的镜像，供 Swift 生成菜单/命令面板与确认提示）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CommandInfoDto {
    /// 稳定命令 ID。
    pub id: String,
    /// 显示名。
    pub title: String,
    /// 说明（无说明时为空串）。
    pub description: String,
    /// 分组/分类。
    pub category: String,
    /// 图标标识。
    pub icon: Option<String>,
    /// 是否为破坏性操作（执行前需用户确认）。
    pub requires_confirmation: bool,
    /// 是否可撤销。
    pub undoable: bool,
    /// 参数 schema 字段列表（顺序即表单顺序）。
    pub params: Vec<ParamFieldDto>,
}

impl From<&CommandMetadata> for CommandInfoDto {
    fn from(value: &CommandMetadata) -> Self {
        Self {
            id: value.id.as_str().to_string(),
            title: value.title.clone(),
            description: value.description.clone(),
            category: value.category.clone(),
            icon: value.icon.clone(),
            requires_confirmation: value.requires_confirmation,
            undoable: value.undoable,
            params: value
                .params
                .fields
                .iter()
                .map(|field| ParamFieldDto {
                    name: field.name.clone(),
                    kind: param_kind_label(&field.kind),
                    required: field.required,
                    default_json: field.default.as_ref().map(Value::to_string),
                    description: field.description.clone(),
                    enum_values: match &field.kind {
                        ParamKind::Enum { values } => values.clone(),
                        _ => Vec::new(),
                    },
                })
                .collect(),
        }
    }
}

/// 历史栈摘要（供 Swift 展示 Undo/Redo 菜单与按钮状态）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryDto {
    /// 是否可撤销。
    pub can_undo: bool,
    /// 下一次撤销的标签。
    pub undo_label: Option<String>,
    /// 是否可重做。
    pub can_redo: bool,
    /// 下一次重做的标签。
    pub redo_label: Option<String>,
    /// 撤销栈深度。
    pub undo_depth: u32,
    /// 重做栈深度。
    pub redo_depth: u32,
}

fn history_dto(history: &UndoStack) -> HistoryDto {
    HistoryDto {
        can_undo: history.can_undo(),
        undo_label: history.undo_label().map(str::to_string),
        can_redo: history.can_redo(),
        redo_label: history.redo_label().map(str::to_string),
        undo_depth: history.undo_depth() as u32,
        redo_depth: history.redo_depth() as u32,
    }
}

/// 命令执行结果（事件增量 + 可选 JSON 返回值 + 最新历史摘要）。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CommandResultDto {
    /// 执行的命令 ID。
    pub command_id: String,
    /// 本次执行产生的事件（按应用顺序；失败/取消时不会返回结果）。
    pub events: Vec<EngineEventDto>,
    /// 处理器返回的 JSON 值（无返回值时为 `None`）。
    pub value_json: Option<String>,
    /// 执行后的历史栈摘要。
    pub history: HistoryDto,
}

/// 撤销/重做结果。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct HistoryResultDto {
    /// 动作类型（`commit` / `undo` / `redo` / `rollback`）。
    pub action: String,
    /// 事务标签。
    pub label: String,
    /// 实际应用的事件序列（撤销为逆事件，重做为原事件）。
    pub events: Vec<EngineEventDto>,
    /// 应用后的历史栈摘要。
    pub history: HistoryDto,
}

fn history_result_dto(outcome: &HistoryOutcome, history: HistoryDto) -> HistoryResultDto {
    HistoryResultDto {
        action: outcome.action.as_str().to_string(),
        label: outcome.label.clone(),
        events: outcome.events.iter().map(event_to_dto).collect(),
        history,
    }
}

/// 引擎事件监听器（由 Swift 实现；`on_events` 在触发操作所在的线程被调用）。
///
/// 回调期间桥接层不持有任何内部锁，Swift 侧可在回调里安全地再次调用 [`Engine`] 的只读方法
/// （但不要在同一线程里同步执行新命令，以免事件乱序；推荐投递到主线程合并后投影）。
#[uniffi::export(foreign)]
pub trait EngineEventListener: Send + Sync {
    /// 接收一批按顺序排列的引擎事件（一次命令/撤销/重做产生的全部事件）。
    fn on_events(&self, events: Vec<EngineEventDto>);
}

/// 引擎桥接对象：持有会话、命令总线、历史栈与事件订阅。
///
/// 所有变更都必须经 [`Engine::execute`] / [`Engine::undo`] / [`Engine::redo`]（单向数据流），
/// 读方法只做状态镜像；`Session` 写模型为单线程互斥保护。
#[derive(uniffi::Object)]
pub struct Engine {
    inner: Mutex<EngineInner>,
    bus: CommandBus,
    listeners: Mutex<Vec<(u64, Arc<dyn EngineEventListener>)>>,
    next_listener_id: AtomicU64,
}

struct EngineInner {
    session: Session,
    history: UndoStack,
}

#[uniffi::export]
impl Engine {
    /// 创建默认引擎：名为「未命名工程」的空工程 + 7 个内置命令 + 空历史栈。
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, FfiError> {
        let project = Project::new("未命名工程")?;
        let session = Session::new(project)?;
        let history = UndoStack::new();
        let bus = CommandBus::with_builtins()?;
        Ok(Arc::new(Self {
            inner: Mutex::new(EngineInner { session, history }),
            bus,
            listeners: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(1),
        }))
    }

    /// 工程元数据。
    pub fn project(&self) -> Result<ProjectDto, FfiError> {
        let guard = self.lock_inner()?;
        Ok(guard.session.project().into())
    }

    /// 图层列表（顺序即绘制顺序，索引 0 在最下层）。
    pub fn layers(&self) -> Result<Vec<LayerDto>, FfiError> {
        let guard = self.lock_inner()?;
        Ok(guard.session.layers().iter().map(LayerDto::from).collect())
    }

    /// 选择状态。
    pub fn selection(&self) -> Result<SelectionDto, FfiError> {
        let guard = self.lock_inner()?;
        Ok(guard.session.selection().into())
    }

    /// 视图状态。
    pub fn view(&self) -> Result<ViewDto, FfiError> {
        let guard = self.lock_inner()?;
        Ok(guard.session.view().into())
    }

    /// 历史栈摘要。
    pub fn history(&self) -> Result<HistoryDto, FfiError> {
        let guard = self.lock_inner()?;
        Ok(history_dto(&guard.history))
    }

    /// 已注册命令的元数据（含 7 个内置命令）。
    pub fn commands(&self) -> Vec<CommandInfoDto> {
        self.bus
            .registry()
            .metadata()
            .iter()
            .map(CommandInfoDto::from)
            .collect()
    }

    /// 执行命令（同步）：参数以 JSON 对象传入；破坏性命令需 `confirm = true`。
    ///
    /// 命令在事务中执行（成功入历史栈、失败回滚），成功后在释放会话锁之后把事件推送给订阅者。
    pub fn execute(
        &self,
        command_id: String,
        params_json: String,
        confirm: bool,
    ) -> Result<CommandResultDto, FfiError> {
        let command = CommandId::new(command_id)?;
        let params = parse_params(&params_json)?;
        let options = ExecuteOptions::new().with_confirm(confirm);
        let (outcome, history) = {
            let mut guard = self.lock_inner()?;
            let inner = &mut *guard;
            let outcome = self.bus.execute_in_transaction(
                &mut inner.session,
                &mut inner.history,
                &command,
                params,
                &options,
            )?;
            let history = history_dto(&inner.history);
            (outcome, history)
        };
        self.publish_events(&outcome.events);
        Ok(CommandResultDto {
            command_id: outcome.command_id.as_str().to_string(),
            events: outcome.events.iter().map(event_to_dto).collect(),
            value_json: outcome.value.as_ref().map(Value::to_string),
            history,
        })
    }

    /// 撤销最近一条历史（无可撤销记录时返回 `None`），成功后推送逆事件。
    pub fn undo(&self) -> Result<Option<HistoryResultDto>, FfiError> {
        let (outcome, history) = {
            let mut guard = self.lock_inner()?;
            let inner = &mut *guard;
            let outcome = self.bus.undo(&mut inner.session, &mut inner.history)?;
            let history = history_dto(&inner.history);
            (outcome, history)
        };
        Ok(self.finish_history(outcome, history))
    }

    /// 重做最近一次撤销（无可重做记录时返回 `None`），成功后推送原事件。
    pub fn redo(&self) -> Result<Option<HistoryResultDto>, FfiError> {
        let (outcome, history) = {
            let mut guard = self.lock_inner()?;
            let inner = &mut *guard;
            let outcome = self.bus.redo(&mut inner.session, &mut inner.history)?;
            let history = history_dto(&inner.history);
            (outcome, history)
        };
        Ok(self.finish_history(outcome, history))
    }

    /// 订阅引擎事件，返回订阅 ID（事件在触发操作所在的线程按顺序回调）。
    pub fn subscribe(&self, listener: Arc<dyn EngineEventListener>) -> u64 {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push((id, listener));
        id
    }

    /// 取消订阅；返回是否存在该订阅。
    pub fn unsubscribe(&self, subscription_id: u64) -> bool {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|(id, _)| *id != subscription_id);
        guard.len() != before
    }

    /// 当前订阅者数量。
    pub fn listener_count(&self) -> u32 {
        let guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.len() as u32
    }
}

impl Engine {
    fn lock_inner(&self) -> Result<MutexGuard<'_, EngineInner>, FfiError> {
        self.inner
            .lock()
            .map_err(|_| FfiError::Internal("引擎状态锁已损坏".to_string()))
    }

    fn finish_history(
        &self,
        outcome: Option<HistoryOutcome>,
        history: HistoryDto,
    ) -> Option<HistoryResultDto> {
        let outcome = outcome?;
        self.publish_events(&outcome.events);
        Some(history_result_dto(&outcome, history))
    }

    /// 把事件推送给订阅者（调用方必须已释放会话锁）。
    fn publish_events(&self, events: &[EngineEvent]) {
        if events.is_empty() {
            return;
        }
        let listeners: Vec<Arc<dyn EngineEventListener>> = {
            let guard = self
                .listeners
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .iter()
                .map(|(_, listener)| Arc::clone(listener))
                .collect()
        };
        if listeners.is_empty() {
            return;
        }
        let dtos: Vec<EngineEventDto> = events.iter().map(event_to_dto).collect();
        for listener in listeners {
            listener.on_events(dtos.clone());
        }
    }
}

/// 解析参数 JSON：空串视为空对象；必须是 JSON 对象。
fn parse_params(params_json: &str) -> Result<Value, FfiError> {
    let trimmed = params_json.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| FfiError::InvalidInput(format!("参数不是合法 JSON：{err}")))?;
    if !value.is_object() {
        return Err(FfiError::InvalidInput(
            "参数必须是 JSON 对象（如 {\"name\": \"道路\"}）".to_string(),
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
