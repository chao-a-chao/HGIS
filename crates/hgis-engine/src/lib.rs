//! L5 · 引擎层：Session/Project、命令注册表、Undo/Redo、版本化、事件。
//!
//! 分层规则：只允许依赖 L0–L4。
//!
//! 模块：
//! - [`session`]：Session/Project 模型与事件（T0040）——工程元数据、图层集合、选择状态、视图状态、
//!   `EngineEvent`、可序列化快照与事件重放（引擎状态唯一事实来源）；
//! - [`command`]：命令注册表与命令总线（T0041）——`CommandId`、参数 schema、`CommandRegistry`、
//!   `CommandBus`（同步/异步执行、取消与进度、确认标记、事件订阅、失败回滚）；
//! - [`undo`]：Undo/Redo 事务框架（T0042）——`begin/commit/rollback` 嵌套事务、逆事件、历史栈、
//!   容量/内存上限淘汰、合并规则、撤销/重做事件通知。

pub mod command;
pub mod edit_session;
pub mod open;
pub mod selection;
pub mod session;
pub mod undo;

pub use command::{
    AsyncCommand, CommandBus, CommandContext, CommandHandler, CommandId, CommandMetadata,
    CommandOutcome, CommandRegistry, CommandSpec, EventListener, ExecuteOptions, ParamField,
    ParamKind, ParamSchema, Progress, ProgressCallback, ProgressReporter,
};
pub use edit_session::{EditSession, WriteTarget};
pub use open::{OpenedLayer, SUPPORTED_EXTENSIONS, open_data};
pub use selection::{
    SelectionIndex, SelectionMode, SelectionSet, SelectionShape, select_by_attributes,
    select_by_geometry, select_by_location, select_by_position,
};
pub use session::{
    EngineEvent, LayerEntry, LayerId, Project, Selection, Session, StateSnapshot, ViewState,
};
pub use undo::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_ENTRIES, HistoryAction, HistoryLimits, HistoryOutcome,
    HistorySummary, UndoStack,
};

/// 本 crate 在分层架构中的层级（L5）。
pub const LAYER: u8 = 5;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
    hgis_analysis::LAYER,
    hgis_gp::LAYER,
];
