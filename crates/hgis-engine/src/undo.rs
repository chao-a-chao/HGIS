//! Undo/Redo 事务框架（T0042）：事务边界、逆事件、历史栈、容量/内存上限、合并与事件通知。
//!
//! 设计要点（契约见 `docs/adr/0001-engine-command-event-undo.md`）：
//! - **事务边界**：`begin` / `commit` / `rollback`，支持嵌套（内层回滚不影响外层；内层提交并入外层，
//!   只有最外层提交才产生一条历史记录）；
//! - **逆操作 = 逆事件序列**：对事务的每个 `EngineEvent`，结合「应用该事件前的状态」推导其逆事件
//!   （如 `LayerAdded → LayerRemoved`、`LayerRemoved → LayerAdded{旧条目, 旧索引}`、
//!   `LayerReordered → LayerReordered{旧索引}`、`VisibilityChanged → 旧值`、`SelectionChanged → 旧选择`、
//!   `ViewChanged → 旧视图`、`ProjectLoaded → 旧工程/图层/视图`）；逆事件按逆序应用即撤销。
//!   撤销/重做后仍以事务前/后快照做精确校验，不一致时以快照精确恢复状态（保留事件日志）；
//! - **历史栈**：Undo/Redo 双栈；新提交清空 Redo（标准语义）；容量（条数）与内存（估算字节数）上限可配置，
//!   超限时按「最旧优先」淘汰，且**至少保留最新一条**（保证刚执行的操作可撤销）；
//! - **合并**：带相同非空 `merge_key` 的连续事务合并为一条历史（如连续拖动视图），`before` 取最早一条、
//!   事件拼接、逆事件重算；撤销后（Redo 非空）不合并，避免跨分支合并；
//! - **事件通知**：`rollback` / `undo` / `redo` 返回实际应用的事件（`HistoryOutcome::events`），
//!   与 `CommandBus` 的集成方法会把它们发布给订阅者，UI 据此同步状态；提交时的事件由命令执行路径发布。

use std::collections::VecDeque;

use hgis_core::{HgisError, Result};
use serde::{Deserialize, Serialize};

use crate::session::{
    EngineEvent, LayerEntry, LayerId, Project, Selection, Session, StateSnapshot, ViewState,
};

/// 默认历史条数上限。
pub const DEFAULT_MAX_ENTRIES: usize = 100;
/// 默认历史内存上限（估算字节数，16 MiB）。
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 历史容量上限（条数与估算字节数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryLimits {
    /// 最多保留的历史条数（≥ 1）。
    pub max_entries: usize,
    /// 最多保留的估算字节数（≥ 1）。
    pub max_bytes: usize,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl HistoryLimits {
    /// 创建上限配置（校验在 `UndoStack::with_limits` / `set_limits` 中完成）。
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.max_entries == 0 {
            return Err(HgisError::InvalidInput(
                "历史条数上限 max_entries 必须 ≥ 1".to_string(),
            ));
        }
        if self.max_bytes == 0 {
            return Err(HgisError::InvalidInput(
                "历史内存上限 max_bytes 必须 ≥ 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// 历史动作类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryAction {
    /// 事务提交（产生或合并了一条历史记录）。
    Commit,
    /// 撤销。
    Undo,
    /// 重做。
    Redo,
    /// 事务回滚（嵌套内层或最外层未提交事务被撤回）。
    Rollback,
}

impl HistoryAction {
    /// 稳定短名（日志/FFI 使用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Rollback => "rollback",
        }
    }
}

/// 历史操作结果：动作、标签与实际应用到会话的事件（按应用顺序）。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryOutcome {
    /// 动作类型。
    pub action: HistoryAction,
    /// 事务标签（提交/撤销/重做/回滚对应的标签）。
    pub label: String,
    /// 实际应用的事件序列（提交时为空或命令事件由调用方另行发布；撤销/重做/回滚为逆事件或原事件）。
    pub events: Vec<EngineEvent>,
    /// 提交时是否并入上一条历史（仅 `Commit` 可能为 `true`）。
    pub merged: bool,
}

/// 历史记录摘要（供 UI 展示 Undo/Redo 菜单，可序列化）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistorySummary {
    /// 事务标签。
    pub label: String,
    /// 合并键（可空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_key: Option<String>,
    /// 正向事件数量。
    pub event_count: usize,
    /// 估算字节数。
    pub bytes: usize,
}

struct OpenFrame {
    label: String,
    merge_key: Option<String>,
    before: StateSnapshot,
    /// 已归集的净事件（本层在子事务开始前的事件 + 已提交子事务的事件）。
    events: Vec<EngineEvent>,
    /// 当前待归集的会话事件日志起点。
    event_start: usize,
}

struct HistoryEntry {
    label: String,
    merge_key: Option<String>,
    before: StateSnapshot,
    /// 撤销时记录的「撤销前快照」（即事务后的状态），用于 Redo 精确校验；未撤销过时为 `None`。
    after: Option<StateSnapshot>,
    events: Vec<EngineEvent>,
    inverse: Vec<EngineEvent>,
    bytes: usize,
}

impl HistoryEntry {
    fn summary(&self) -> HistorySummary {
        HistorySummary {
            label: self.label.clone(),
            merge_key: self.merge_key.clone(),
            event_count: self.events.len(),
            bytes: self.bytes,
        }
    }
}

/// Undo/Redo 历史栈（含嵌套事务栈与合并/淘汰策略）。
pub struct UndoStack {
    limits: HistoryLimits,
    undo: VecDeque<HistoryEntry>,
    redo: VecDeque<HistoryEntry>,
    open: Vec<OpenFrame>,
    undo_bytes: usize,
    redo_bytes: usize,
    evicted: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for UndoStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UndoStack")
            .field("limits", &self.limits)
            .field("undo_depth", &self.undo.len())
            .field("redo_depth", &self.redo.len())
            .field("open_depth", &self.open.len())
            .field("undo_bytes", &self.undo_bytes)
            .field("redo_bytes", &self.redo_bytes)
            .field("evicted", &self.evicted)
            .finish()
    }
}

impl UndoStack {
    /// 创建历史栈（默认上限：100 条 / 16 MiB）。
    pub fn new() -> Self {
        Self {
            limits: HistoryLimits::default(),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            open: Vec::new(),
            undo_bytes: 0,
            redo_bytes: 0,
            evicted: 0,
        }
    }

    /// 创建带自定义上限的历史栈（校验 `max_entries ≥ 1`、`max_bytes ≥ 1`）。
    pub fn with_limits(limits: HistoryLimits) -> Result<Self> {
        limits.validate()?;
        Ok(Self {
            limits,
            ..Self::new()
        })
    }

    /// 当前上限。
    pub fn limits(&self) -> HistoryLimits {
        self.limits
    }

    /// 修改上限并立即按新上限淘汰最旧记录（非法上限返回错误且保持原配置）。
    pub fn set_limits(&mut self, limits: HistoryLimits) -> Result<()> {
        limits.validate()?;
        self.limits = limits;
        self.evict_to_limits();
        Ok(())
    }

    /// 开始一个事务（无合并键）。`label` 为空时使用 `"未命名操作"`。
    pub fn begin(&mut self, session: &Session, label: impl Into<String>) -> Result<()> {
        self.push_frame(session, label.into(), None);
        Ok(())
    }

    /// 开始一个可合并事务：连续相同非空 `merge_key` 的最外层事务合并为一条历史。
    pub fn begin_mergeable(
        &mut self,
        session: &Session,
        label: impl Into<String>,
        merge_key: impl Into<String>,
    ) -> Result<()> {
        let key = merge_key.into();
        if key.trim().is_empty() {
            return Err(HgisError::InvalidInput(
                "合并键 merge_key 不能为空".to_string(),
            ));
        }
        self.push_frame(session, label.into(), Some(key));
        Ok(())
    }

    fn push_frame(&mut self, session: &Session, label: String, merge_key: Option<String>) {
        // 子事务开始前，把父事务当前待归集的事件并入父事务的净事件列表。
        let log_len = session.events().len();
        if let Some(parent) = self.open.last_mut() {
            let pending: Vec<EngineEvent> = session
                .events()
                .get(parent.event_start..log_len)
                .unwrap_or(&[])
                .to_vec();
            parent.events.extend(pending);
            parent.event_start = log_len;
        }
        let label = if label.trim().is_empty() {
            "未命名操作".to_string()
        } else {
            label
        };
        self.open.push(OpenFrame {
            label,
            merge_key,
            before: session.snapshot(),
            events: Vec::new(),
            event_start: log_len,
        });
    }

    /// 提交当前事务。
    ///
    /// - 嵌套事务提交：净事件并入父事务，返回 `Ok(None)`（不产生历史记录）；
    /// - 最外层事务提交：产生一条历史记录（或按 `merge_key` 合并进上一条），清空 Redo，返回 `Some(Commit)`；
    /// - 空事务（无事件）：弹出事务栈，不产生历史记录，返回 `Ok(None)`；
    /// - 无进行中的事务：返回 [`HgisError::InvalidInput`]。
    pub fn commit(&mut self, session: &mut Session) -> Result<Option<HistoryOutcome>> {
        let Some(mut frame) = self.open.pop() else {
            return Err(HgisError::InvalidInput(
                "没有进行中的事务，无法提交".to_string(),
            ));
        };
        let log_len = session.events().len();
        let pending: Vec<EngineEvent> = session
            .events()
            .get(frame.event_start..log_len)
            .unwrap_or(&[])
            .to_vec();
        frame.events.extend(pending);
        frame.event_start = log_len;
        if frame.events.is_empty() {
            if let Some(parent) = self.open.last_mut() {
                parent.event_start = log_len;
            }
            return Ok(None);
        }

        // 校验：从 before 模拟应用事件后的状态必须与当前会话一致（防止事务期间绕过事件日志改状态）。
        let inverse = match compute_inverse_and_verify(&frame.before, &frame.events, session) {
            Ok(inverse) => inverse,
            Err(err) => {
                self.open.push(frame);
                return Err(err);
            }
        };

        if let Some(parent) = self.open.last_mut() {
            parent.events.extend(frame.events);
            parent.event_start = log_len;
            return Ok(None);
        }

        Ok(Some(self.record_commit(frame, inverse)))
    }

    /// 校验独立编辑草稿的完整事件链，再调用原子回写函数。
    /// 仅回写成功后才修改历史，避免失败时清空重做分支或淘汰旧记录。
    pub(crate) fn commit_edit(
        &mut self,
        before: StateSnapshot,
        draft: &Session,
        write: impl FnOnce() -> Result<()>,
    ) -> Result<HistoryOutcome> {
        let inverse = compute_inverse_and_verify(&before, draft.events(), draft)?;
        let frame = OpenFrame {
            label: "保存编辑".into(),
            merge_key: None,
            before,
            events: draft.events().to_vec(),
            event_start: 0,
        };
        write()?;
        Ok(self.record_commit(frame, inverse))
    }

    /// 将已校验的外层事务和逆事件写入历史，返回本次提交的净事件。
    fn record_commit(&mut self, frame: OpenFrame, inverse: Vec<EngineEvent>) -> HistoryOutcome {
        let new_events = frame.events.clone();
        let mut entry = HistoryEntry {
            label: frame.label,
            merge_key: frame.merge_key,
            before: frame.before,
            after: None,
            events: frame.events,
            inverse,
            bytes: 0,
        };
        let mut merged = false;

        // 合并规则：Redo 为空，且上一条历史与本条的 merge_key 相同（非空）。
        if self.redo.is_empty()
            && let Some(key) = entry.merge_key.clone()
            && let Some(last) = self.undo.back()
            && last.merge_key.as_deref() == Some(key.as_str())
        {
            let mut combined = last.events.clone();
            combined.extend(entry.events.iter().cloned());
            if let Ok(inverse) = compute_inverse(&last.before, &combined)
                && let Some(last) = self.undo.pop_back()
            {
                self.undo_bytes = self.undo_bytes.saturating_sub(last.bytes);
                entry.before = last.before;
                entry.events = combined;
                entry.inverse = inverse;
                merged = true;
            }
        }

        entry.bytes = estimate_entry_bytes(&entry);
        let summary_label = entry.label.clone();
        self.undo_bytes += entry.bytes;
        self.undo.push_back(entry);
        self.redo.clear();
        self.redo_bytes = 0;
        self.evict_to_limits();
        HistoryOutcome {
            action: HistoryAction::Commit,
            label: summary_label,
            events: new_events,
            merged,
        }
    }

    /// 回滚当前事务：应用逆事件把会话恢复到事务开始前（嵌套时外层事务保持打开），返回应用的逆事件。
    ///
    /// 回滚不产生历史记录；无进行中的事务返回 [`HgisError::InvalidInput`]。
    pub fn rollback(&mut self, session: &mut Session) -> Result<HistoryOutcome> {
        let Some(frame) = self.open.pop() else {
            return Err(HgisError::InvalidInput(
                "没有进行中的事务，无法回滚".to_string(),
            ));
        };
        let log_len = session.events().len();
        let mut events = frame.events.clone();
        events.extend(
            session
                .events()
                .get(frame.event_start..log_len)
                .unwrap_or(&[])
                .iter()
                .cloned(),
        );
        let inverse = match compute_inverse(&frame.before, &events) {
            Ok(inverse) => inverse,
            Err(err) => {
                self.open.push(frame);
                return Err(err);
            }
        };
        let saved = session.clone();
        let result = apply_events(session, &inverse).and_then(|()| {
            if session.snapshot() == frame.before {
                Ok(())
            } else {
                session.restore_snapshot(&frame.before)
            }
        });
        match result {
            Ok(()) => {
                if let Some(parent) = self.open.last_mut() {
                    parent.event_start = session.events().len();
                }
                Ok(HistoryOutcome {
                    action: HistoryAction::Rollback,
                    label: frame.label,
                    events: inverse,
                    merged: false,
                })
            }
            Err(err) => {
                *session = saved;
                self.open.push(frame);
                Err(err)
            }
        }
    }

    /// 撤销最近一条历史：应用其逆事件；成功则移入 Redo 栈并返回应用的逆事件。
    ///
    /// 无可撤销记录时返回 `Ok(None)`。
    pub fn undo(&mut self, session: &mut Session) -> Result<Option<HistoryOutcome>> {
        let Some(mut entry) = self.undo.pop_back() else {
            return Ok(None);
        };
        self.undo_bytes = self.undo_bytes.saturating_sub(entry.bytes);
        let saved = session.clone();
        let current = session.snapshot();
        let result = apply_events(session, &entry.inverse).and_then(|()| {
            if session.snapshot() == entry.before {
                Ok(())
            } else {
                session.restore_snapshot(&entry.before)
            }
        });
        match result {
            Ok(()) => {
                entry.after = Some(current);
                let events = entry.inverse.clone();
                let label = entry.label.clone();
                self.redo_bytes += entry.bytes;
                self.redo.push_back(entry);
                Ok(Some(HistoryOutcome {
                    action: HistoryAction::Undo,
                    label,
                    events,
                    merged: false,
                }))
            }
            Err(err) => {
                *session = saved;
                self.undo_bytes += entry.bytes;
                self.undo.push_back(entry);
                Err(err)
            }
        }
    }

    /// 重做最近一次被撤销的历史：重放其正向事件；成功则压回 Undo 栈（按上限淘汰）并返回应用的事件。
    ///
    /// 无可重做记录时返回 `Ok(None)`。
    pub fn redo(&mut self, session: &mut Session) -> Result<Option<HistoryOutcome>> {
        let Some(mut entry) = self.redo.pop_back() else {
            return Ok(None);
        };
        self.redo_bytes = self.redo_bytes.saturating_sub(entry.bytes);
        let saved = session.clone();
        let result = apply_events(session, &entry.events).and_then(|()| {
            if let Some(after) = &entry.after
                && session.snapshot() != *after
            {
                session.restore_snapshot(after)?;
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                let events = entry.events.clone();
                let label = entry.label.clone();
                entry.after = None;
                self.undo_bytes += entry.bytes;
                self.undo.push_back(entry);
                self.evict_to_limits();
                Ok(Some(HistoryOutcome {
                    action: HistoryAction::Redo,
                    label,
                    events,
                    merged: false,
                }))
            }
            Err(err) => {
                *session = saved;
                self.redo_bytes += entry.bytes;
                self.redo.push_back(entry);
                Err(err)
            }
        }
    }

    /// 是否可撤销。
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// 是否可重做。
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// 下一条将被撤销的标签。
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|entry| entry.label.as_str())
    }

    /// 下一条将被重做的标签。
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.back().map(|entry| entry.label.as_str())
    }

    /// Undo 栈深度（可撤销次数）。
    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    /// Redo 栈深度（可重做次数）。
    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    /// Undo 栈估算字节数。
    pub fn history_bytes(&self) -> usize {
        self.undo_bytes
    }

    /// Redo 栈估算字节数。
    pub fn redo_bytes(&self) -> usize {
        self.redo_bytes
    }

    /// 累计被淘汰的历史条数（超过上限时最旧记录被丢弃）。
    pub fn evicted_count(&self) -> usize {
        self.evicted
    }

    /// 是否有进行中的事务（含嵌套）。
    pub fn is_in_transaction(&self) -> bool {
        !self.open.is_empty()
    }

    /// 进行中的事务嵌套深度（0 表示不在事务中）。
    pub fn open_depth(&self) -> usize {
        self.open.len()
    }

    /// Undo 栈摘要（从最旧到最新，供菜单展示）。
    pub fn undo_entries(&self) -> Vec<HistorySummary> {
        self.undo.iter().map(HistoryEntry::summary).collect()
    }

    /// Redo 栈摘要（从最早被撤销到最近被撤销）。
    pub fn redo_entries(&self) -> Vec<HistorySummary> {
        self.redo.iter().map(HistoryEntry::summary).collect()
    }

    /// 清空 Undo/Redo 历史（不影响进行中的事务）。
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.undo_bytes = 0;
        self.redo_bytes = 0;
    }

    /// 超过上限时淘汰最旧记录；至少保留最新一条（即使其单独超过 `max_bytes`）。
    fn evict_to_limits(&mut self) {
        while self.undo.len() > 1
            && (self.undo.len() > self.limits.max_entries
                || self.undo_bytes > self.limits.max_bytes)
        {
            if let Some(removed) = self.undo.pop_front() {
                self.undo_bytes = self.undo_bytes.saturating_sub(removed.bytes);
                self.evicted += 1;
            }
        }
    }
}

fn apply_events(session: &mut Session, events: &[EngineEvent]) -> Result<()> {
    for event in events {
        session.apply(event.clone())?;
    }
    Ok(())
}

/// 从 `before` 快照模拟应用 `events`，得到「应用每个事件前状态」对应的逆事件（逆序排列）。
fn compute_inverse(before: &StateSnapshot, events: &[EngineEvent]) -> Result<Vec<EngineEvent>> {
    let mut cursor = Session::from_snapshot(before)?;
    let mut inverse = Vec::with_capacity(events.len());
    for event in events {
        inverse.push(invert_event(&cursor, event)?);
        cursor.apply(event.clone())?;
    }
    inverse.reverse();
    Ok(inverse)
}

/// 同 [`compute_inverse`]，并校验模拟终点与当前会话快照一致。
fn compute_inverse_and_verify(
    before: &StateSnapshot,
    events: &[EngineEvent],
    session: &Session,
) -> Result<Vec<EngineEvent>> {
    let mut cursor = Session::from_snapshot(before)?;
    let mut inverse = Vec::with_capacity(events.len());
    for event in events {
        inverse.push(invert_event(&cursor, event)?);
        cursor.apply(event.clone())?;
    }
    if cursor.snapshot() != session.snapshot() {
        return Err(HgisError::Internal(
            "事务期间会话状态与事件日志不一致（事件无法撤销）".to_string(),
        ));
    }
    inverse.reverse();
    Ok(inverse)
}

/// 推导单个事件的逆事件（`before` 为应用该事件前的会话状态）。
fn invert_event(before: &Session, event: &EngineEvent) -> Result<EngineEvent> {
    match event {
        EngineEvent::ProjectLoaded { .. } => Ok(EngineEvent::ProjectLoaded {
            project: before.project().clone(),
            layers: before.layers().to_vec(),
            view: before.view(),
        }),
        EngineEvent::LayerAdded { layer, .. } => {
            Ok(EngineEvent::LayerRemoved { layer_id: layer.id })
        }
        EngineEvent::LayerRemoved { layer_id } => {
            let index = before
                .layers()
                .iter()
                .position(|layer| layer.id == *layer_id)
                .ok_or_else(|| {
                    HgisError::InvalidInput(format!("逆操作失败：图层 {layer_id} 不存在"))
                })?;
            let layer = before.layers()[index].clone();
            Ok(EngineEvent::LayerAdded { layer, index })
        }
        EngineEvent::LayerReordered { layer_id, .. } => {
            let index = before
                .layers()
                .iter()
                .position(|layer| layer.id == *layer_id)
                .ok_or_else(|| {
                    HgisError::InvalidInput(format!("逆操作失败：图层 {layer_id} 不存在"))
                })?;
            Ok(EngineEvent::LayerReordered {
                layer_id: *layer_id,
                index,
            })
        }
        EngineEvent::VisibilityChanged { layer_id, .. } => {
            let layer = before.layer(*layer_id).ok_or_else(|| {
                HgisError::InvalidInput(format!("逆操作失败：图层 {layer_id} 不存在"))
            })?;
            Ok(EngineEvent::VisibilityChanged {
                layer_id: *layer_id,
                visible: layer.visible,
            })
        }
        EngineEvent::SelectionChanged { .. } => Ok(EngineEvent::SelectionChanged {
            active_layer: before.selection().active_layer,
            selected: before.selection().selected.clone(),
        }),
        EngineEvent::ViewChanged { .. } => Ok(EngineEvent::ViewChanged {
            view: before.view(),
        }),
        EngineEvent::ProjectCrsChanged { .. } => Ok(EngineEvent::ProjectCrsChanged {
            crs: before.project().crs.clone(),
        }),
    }
}

// ---------------------------------------------------------------------------
// 内存估算（近似值，用于上限淘汰；不追求与真实分配字节完全一致）
// ---------------------------------------------------------------------------

fn str_bytes(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

fn estimate_layer_bytes(layer: &LayerEntry) -> usize {
    std::mem::size_of::<LayerEntry>()
        + layer.name.len()
        + str_bytes(&layer.source)
        + str_bytes(&layer.symbol)
}

fn estimate_project_bytes(project: &Project) -> usize {
    std::mem::size_of::<Project>()
        + project.name.len()
        + str_bytes(&project.path)
        + str_bytes(&project.crs)
}

fn estimate_selection_bytes(selection: &Selection) -> usize {
    std::mem::size_of::<Selection>()
        + selection
            .selected
            .values()
            .map(|features| {
                features.len() * std::mem::size_of::<u64>() + std::mem::size_of::<LayerId>() + 16
            })
            .sum::<usize>()
}

fn estimate_snapshot_bytes(snapshot: &StateSnapshot) -> usize {
    estimate_project_bytes(&snapshot.project)
        + snapshot
            .layers
            .iter()
            .map(estimate_layer_bytes)
            .sum::<usize>()
        + estimate_selection_bytes(&snapshot.selection)
        + std::mem::size_of::<ViewState>()
        + 64
}

fn estimate_event_bytes(event: &EngineEvent) -> usize {
    let base = std::mem::size_of::<EngineEvent>();
    base + match event {
        EngineEvent::ProjectLoaded {
            project,
            layers,
            view: _,
        } => {
            estimate_project_bytes(project)
                + layers.iter().map(estimate_layer_bytes).sum::<usize>()
                + std::mem::size_of::<ViewState>()
        }
        EngineEvent::LayerAdded { layer, .. } => estimate_layer_bytes(layer),
        EngineEvent::LayerRemoved { .. }
        | EngineEvent::LayerReordered { .. }
        | EngineEvent::VisibilityChanged { .. } => 32,
        EngineEvent::SelectionChanged { selected, .. } => {
            selected
                .values()
                .map(|features| features.len() * std::mem::size_of::<u64>() + 24)
                .sum::<usize>()
                + 32
        }
        EngineEvent::ViewChanged { .. } => std::mem::size_of::<ViewState>(),
        EngineEvent::ProjectCrsChanged { crs } => str_bytes(crs),
    }
}

fn estimate_entry_bytes(entry: &HistoryEntry) -> usize {
    std::mem::size_of::<HistoryEntry>()
        + entry.label.len()
        + str_bytes(&entry.merge_key)
        + estimate_snapshot_bytes(&entry.before)
        + entry.events.iter().map(estimate_event_bytes).sum::<usize>()
        + entry
            .inverse
            .iter()
            .map(estimate_event_bytes)
            .sum::<usize>()
}

#[cfg(test)]
mod tests;
