//! Session/Project 模型与事件（T0040）：引擎状态的唯一事实来源。
//!
//! 设计要点：
//! - [`Session`] 持有工程元数据（[`Project`]）、图层集合（[`LayerEntry`]）、选择状态（[`Selection`]）与
//!   视图状态（[`ViewState`]）；**所有状态变更都通过 [`EngineEvent`] 驱动**——`apply` 与各变更方法共用同一条
//!   `apply_state` 路径，因此「直接调用变更方法」与「重放事件序列」结果必然一致；
//! - [`StateSnapshot`] 是可序列化（`serde`）的完整状态快照；`snapshot()` + [`Session::replay`] 构成可校验的
//!   往返：同一快照 + 同一事件序列重放结果确定且一致（快照与事件一致）；
//! - 非法事件（引用不存在的图层、重复 ID、越界索引、非有限视图参数等）返回 [`HgisError::InvalidInput`]，
//!   并且**先校验、后修改**——失败时状态保持不变（不留下半成品）；
//! - [`EngineEvent`] 标注 `#[non_exhaustive]`，后续新增事件不破坏下游匹配；事件与快照均可 JSON 序列化，
//!   供 FFI/Swift 侧（T0043）与持久化使用；
//! - 选择集统一规范化：按图层 ID 升序、要素 ID 升序去重、空集合不保留（快照与重放结果可直接比较）。
//!
//! 与后续任务的关系：T0041 命令总线以本模型为状态后端；T0042 Undo 以快照/逆操作回滚；T0043 Swift 侧只持有
//! 本模型的事件投影，不复制业务状态。契约与取舍见 `docs/adr/0001-engine-command-event-undo.md`。

use std::collections::{BTreeMap, BTreeSet};

use hgis_core::{HgisError, Result};
use serde::{Deserialize, Serialize};

/// 图层唯一 ID（会话内稳定，由 `Session` 递增分配）。
pub type LayerId = u64;

/// 工程元数据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// 工程名称（非空）。
    pub name: String,
    /// 工程文件路径（未保存时为 `None`）。
    pub path: Option<String>,
    /// 坐标系标识占位（如 `EPSG:4490`；未定义时为 `None`）。
    pub crs: Option<String>,
}

impl Project {
    /// 创建工程并校验名称非空。
    pub fn new(name: impl Into<String>) -> Result<Self> {
        let project = Self {
            name: name.into(),
            path: None,
            crs: None,
        };
        project.validate()?;
        Ok(project)
    }

    /// 设置工程路径。
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// 设置坐标系标识。
    pub fn with_crs(mut self, crs: impl Into<String>) -> Self {
        self.crs = Some(crs.into());
        self
    }

    /// 校验工程名称非空。
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(HgisError::InvalidInput("工程名称不能为空".to_string()));
        }
        Ok(())
    }
}

/// 图层条目：会话内对图层的引用与显示状态（数据本体由数据层持有）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerEntry {
    /// 稳定图层 ID。
    pub id: LayerId,
    /// 图层显示名（非空）。
    pub name: String,
    /// 数据源引用（路径 / URI；尚未绑定数据时为 `None`）。
    pub source: Option<String>,
    /// 符号引用（符号 ID / 样式名；使用默认符号时为 `None`）。
    pub symbol: Option<String>,
    /// 是否可见。
    pub visible: bool,
}

impl LayerEntry {
    /// 创建可见图层条目（`source`/`symbol` 为空）并校验名称非空。
    pub fn new(id: LayerId, name: impl Into<String>) -> Result<Self> {
        let layer = Self {
            id,
            name: name.into(),
            source: None,
            symbol: None,
            visible: true,
        };
        layer.validate()?;
        Ok(layer)
    }

    /// 设置数据源引用。
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// 设置符号引用。
    pub fn with_symbol(mut self, symbol: impl Into<String>) -> Self {
        self.symbol = Some(symbol.into());
        self
    }

    /// 设置可见性。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 校验图层名称非空。
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "图层 {} 名称不能为空",
                self.id
            )));
        }
        Ok(())
    }
}

/// 选择状态：活动图层 + 各图层选中的要素 ID。
///
/// 规范化约定：`selected` 的键按图层 ID 升序；每个图层的要素 ID 升序去重；空列表不保留。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    /// 活动图层（`None` 表示无活动图层）。
    pub active_layer: Option<LayerId>,
    /// 各图层选中的要素 ID（规范化后）。
    pub selected: BTreeMap<LayerId, Vec<u64>>,
}

impl Selection {
    /// 是否没有任何选中要素。
    pub fn is_empty(&self) -> bool {
        self.selected.values().all(Vec::is_empty)
    }

    /// 选中要素总数。
    pub fn feature_count(&self) -> usize {
        self.selected.values().map(Vec::len).sum()
    }

    /// 指定要素是否被选中。
    pub fn contains(&self, layer_id: LayerId, feature_id: u64) -> bool {
        self.selected
            .get(&layer_id)
            .is_some_and(|features| features.contains(&feature_id))
    }
}

/// 视图状态快照（相机参数；与 `hgis-render` 的 `Camera` 字段一一对应，引擎层不依赖渲染层）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    /// 视口中心的地图 X 坐标。
    pub center_x: f64,
    /// 视口中心的地图 Y 坐标。
    pub center_y: f64,
    /// 每地图单位对应的屏幕像素数（> 0）。
    pub scale: f64,
    /// 地图顺时针旋转角（弧度）。
    pub rotation: f64,
    /// 视口宽度（物理像素，≥ 0）。
    pub viewport_width: f64,
    /// 视口高度（物理像素，≥ 0）。
    pub viewport_height: f64,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_y: 0.0,
            scale: 1.0,
            rotation: 0.0,
            viewport_width: 0.0,
            viewport_height: 0.0,
        }
    }
}

impl ViewState {
    /// 校验视图参数：全部有限、`scale > 0`、视口尺寸非负。
    pub fn validate(&self) -> Result<()> {
        let values = [
            ("center_x", self.center_x),
            ("center_y", self.center_y),
            ("scale", self.scale),
            ("rotation", self.rotation),
            ("viewport_width", self.viewport_width),
            ("viewport_height", self.viewport_height),
        ];
        for (name, value) in values {
            if !value.is_finite() {
                return Err(HgisError::InvalidInput(format!(
                    "视图参数 {name} 必须为有限数，实际 {value}"
                )));
            }
        }
        if self.scale <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "视图缩放必须 > 0，实际 {}",
                self.scale
            )));
        }
        if self.viewport_width < 0.0 || self.viewport_height < 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "视口尺寸不能为负，实际 {}×{}",
                self.viewport_width, self.viewport_height
            )));
        }
        Ok(())
    }
}

/// 会话状态快照（可序列化；与事件重放结果可直接比较）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    /// 工程元数据。
    pub project: Project,
    /// 图层集合（顺序即绘制顺序，索引 0 在最下层）。
    pub layers: Vec<LayerEntry>,
    /// 选择状态（规范化）。
    pub selection: Selection,
    /// 视图状态。
    pub view: ViewState,
    /// 下一个待分配的图层 ID（保证重放后新图层 ID 一致）。
    pub next_layer_id: LayerId,
}

/// 引擎事件：对会话状态的增量变更描述。
///
/// 事件携带「变更后」的最小必要数据（如 `VisibilityChanged { visible }` 为新值），
/// 重放时按顺序应用即可重建状态；`#[non_exhaustive]` 允许后续新增事件类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EngineEvent {
    /// 载入工程：替换工程元数据、图层集合与视图，清空选择，重置图层 ID 分配器。
    ProjectLoaded {
        /// 工程元数据。
        project: Project,
        /// 图层集合。
        layers: Vec<LayerEntry>,
        /// 视图状态。
        view: ViewState,
    },
    /// 新增图层（插入到 `index`，`index == layers.len()` 为追加到末尾）。
    LayerAdded {
        /// 新图层条目（ID 由调用方分配或 `Session::add_layer` 自动分配）。
        layer: LayerEntry,
        /// 插入位置（0 起，须 ≤ 当前图层数）。
        index: usize,
    },
    /// 删除图层（同时清理其选择；若为活动图层则清空活动图层）。
    LayerRemoved {
        /// 待删除图层 ID。
        layer_id: LayerId,
    },
    /// 调整图层顺序：把 `layer_id` 移动到 `index`（移除后插入语义，须 `< layers.len()`）。
    LayerReordered {
        /// 图层 ID。
        layer_id: LayerId,
        /// 目标位置（0 起）。
        index: usize,
    },
    /// 设置图层可见性。
    VisibilityChanged {
        /// 图层 ID。
        layer_id: LayerId,
        /// 新的可见性。
        visible: bool,
    },
    /// 替换选择状态（活动图层 + 各图层选中要素 ID）。
    SelectionChanged {
        /// 活动图层（`None` 为无）。
        active_layer: Option<LayerId>,
        /// 各图层选中要素（按图层 ID 映射；要素 ID 会被排序去重）。
        selected: BTreeMap<LayerId, Vec<u64>>,
    },
    /// 设置视图状态。
    ViewChanged {
        /// 新的视图状态。
        view: ViewState,
    },
    /// 设置工程坐标系标识（打开数据文件自动采用首个可用 CRS 时使用）。
    ProjectCrsChanged {
        /// 新的坐标系标识（`None` 表示清空）。
        crs: Option<String>,
    },
}

fn validate_layers(layers: &[LayerEntry]) -> Result<LayerId> {
    let mut seen = BTreeSet::new();
    let mut max_id = 0;
    for layer in layers {
        layer.validate()?;
        if !seen.insert(layer.id) {
            return Err(HgisError::InvalidInput(format!(
                "图层 ID {} 重复",
                layer.id
            )));
        }
        max_id = max_id.max(layer.id);
    }
    Ok(max_id.saturating_add(1))
}

/// 规范化选择集：要素 ID 排序去重、丢弃空列表（`BTreeMap` 天然按图层 ID 升序）。
fn normalize_selection(
    layers: &[LayerEntry],
    active_layer: Option<LayerId>,
    selected: &BTreeMap<LayerId, Vec<u64>>,
) -> Result<Selection> {
    let has_layer = |layer_id: LayerId| layers.iter().any(|layer| layer.id == layer_id);
    if let Some(active) = active_layer {
        if !has_layer(active) {
            return Err(HgisError::InvalidInput(format!("活动图层 {active} 不存在")));
        }
    }
    let mut normalized = BTreeMap::new();
    for (layer_id, features) in selected {
        if !has_layer(*layer_id) {
            return Err(HgisError::InvalidInput(format!(
                "选择集引用不存在的图层 {layer_id}"
            )));
        }
        let mut ids = features.clone();
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            normalized.insert(*layer_id, ids);
        }
    }
    Ok(Selection {
        active_layer,
        selected: normalized,
    })
}

/// 会话：持有工程状态与事件应用逻辑（引擎状态唯一事实来源）。
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    project: Project,
    layers: Vec<LayerEntry>,
    selection: Selection,
    view: ViewState,
    next_layer_id: LayerId,
    events: Vec<EngineEvent>,
}

impl Session {
    /// 新建空会话（无图层、无选择、默认视图，图层 ID 从 1 开始分配）。
    pub fn new(project: Project) -> Result<Self> {
        project.validate()?;
        Ok(Self {
            project,
            layers: Vec::new(),
            selection: Selection::default(),
            view: ViewState::default(),
            next_layer_id: 1,
            events: Vec::new(),
        })
    }

    /// 从快照恢复会话（校验图层 ID 唯一、名称非空、活动图层/选择集引用的图层存在、ID 分配器一致；
    /// 选择集会被规范化）。
    pub fn from_snapshot(snapshot: &StateSnapshot) -> Result<Self> {
        snapshot.project.validate()?;
        snapshot.view.validate()?;
        let required_next = validate_layers(&snapshot.layers)?;
        if snapshot.next_layer_id < required_next || snapshot.next_layer_id == 0 {
            return Err(HgisError::InvalidInput(format!(
                "快照 next_layer_id 非法：{}（应 ≥ {required_next}）",
                snapshot.next_layer_id
            )));
        }
        let selection = normalize_selection(
            &snapshot.layers,
            snapshot.selection.active_layer,
            &snapshot.selection.selected,
        )?;
        Ok(Self {
            project: snapshot.project.clone(),
            layers: snapshot.layers.clone(),
            selection,
            view: snapshot.view,
            next_layer_id: snapshot.next_layer_id,
            events: Vec::new(),
        })
    }

    /// 用快照精确替换当前状态但保留事件日志（供 Undo/Redo 在逆事件结果与快照不一致时兜底）。
    pub(crate) fn restore_snapshot(&mut self, snapshot: &StateSnapshot) -> Result<()> {
        let mut restored = Self::from_snapshot(snapshot)?;
        restored.events = std::mem::take(&mut self.events);
        *self = restored;
        Ok(())
    }

    /// 接收已验证的草稿状态，将其增量追加到原日志，避免复制全部历史事件。
    pub(crate) fn accept_edit(&mut self, mut draft: Session) {
        self.events.append(&mut draft.events);
        draft.events = std::mem::take(&mut self.events);
        *self = draft;
    }

    /// 当前状态快照。
    pub fn snapshot(&self) -> StateSnapshot {
        StateSnapshot {
            project: self.project.clone(),
            layers: self.layers.clone(),
            selection: self.selection.clone(),
            view: self.view,
            next_layer_id: self.next_layer_id,
        }
    }

    /// 工程元数据。
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// 图层集合（按绘制顺序，索引 0 在最下层）。
    pub fn layers(&self) -> &[LayerEntry] {
        &self.layers
    }

    /// 按 ID 查找图层。
    pub fn layer(&self, layer_id: LayerId) -> Option<&LayerEntry> {
        self.layers.iter().find(|layer| layer.id == layer_id)
    }

    /// 选择状态。
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// 视图状态。
    pub fn view(&self) -> ViewState {
        self.view
    }

    /// 下一个待分配的图层 ID。
    pub fn next_layer_id(&self) -> LayerId {
        self.next_layer_id
    }

    /// 已应用的事件日志（按应用顺序；`replay` 时记录重放的事件）。
    pub fn events(&self) -> &[EngineEvent] {
        &self.events
    }

    /// 载入工程：替换工程元数据、图层与视图，清空选择，重置图层 ID 分配器。
    pub fn load_project(
        &mut self,
        project: Project,
        layers: Vec<LayerEntry>,
        view: ViewState,
    ) -> Result<()> {
        self.apply(EngineEvent::ProjectLoaded {
            project,
            layers,
            view,
        })
    }

    /// 追加图层（自动分配 ID，追加到末尾），返回新图层 ID。
    pub fn add_layer(&mut self, name: impl Into<String>) -> Result<LayerId> {
        let id = self.next_layer_id;
        let layer = LayerEntry::new(id, name)?;
        let index = self.layers.len();
        self.apply(EngineEvent::LayerAdded { layer, index })?;
        Ok(id)
    }

    /// 追加一个已构造的图层条目到末尾（保留其 `id`/`source`/`symbol`/`visible`）。
    pub fn push_layer(&mut self, layer: LayerEntry) -> Result<()> {
        let index = self.layers.len();
        self.apply(EngineEvent::LayerAdded { layer, index })
    }

    /// 删除图层（同时清理其选择；若为活动图层则清空活动图层）。
    pub fn remove_layer(&mut self, layer_id: LayerId) -> Result<()> {
        self.apply(EngineEvent::LayerRemoved { layer_id })
    }

    /// 调整图层顺序：把 `layer_id` 移动到 `index`（移除后插入语义）。
    pub fn reorder_layer(&mut self, layer_id: LayerId, index: usize) -> Result<()> {
        self.apply(EngineEvent::LayerReordered { layer_id, index })
    }

    /// 设置图层可见性。
    pub fn set_visibility(&mut self, layer_id: LayerId, visible: bool) -> Result<()> {
        self.apply(EngineEvent::VisibilityChanged { layer_id, visible })
    }

    /// 替换选择状态（活动图层 + 各图层选中要素；要素 ID 会被规范化）。
    pub fn set_selection(
        &mut self,
        active_layer: Option<LayerId>,
        selected: BTreeMap<LayerId, Vec<u64>>,
    ) -> Result<()> {
        self.apply(EngineEvent::SelectionChanged {
            active_layer,
            selected,
        })
    }

    /// 便捷方法：把指定图层设为活动图层并选中其若干要素（其他图层选择被清空）。
    pub fn select_features(&mut self, layer_id: LayerId, features: Vec<u64>) -> Result<()> {
        let mut selected = BTreeMap::new();
        selected.insert(layer_id, features);
        self.set_selection(Some(layer_id), selected)
    }

    /// 清空选择（保留活动图层为 `None`）。
    pub fn clear_selection(&mut self) -> Result<()> {
        self.set_selection(None, BTreeMap::new())
    }

    /// 设置视图状态。
    pub fn set_view(&mut self, view: ViewState) -> Result<()> {
        self.apply(EngineEvent::ViewChanged { view })
    }

    /// 设置工程坐标系标识（`Some` 须为非空字符串；`None` 清空）。
    pub fn set_project_crs(&mut self, crs: Option<String>) -> Result<()> {
        self.apply(EngineEvent::ProjectCrsChanged { crs })
    }

    /// 应用一个事件：先校验并修改状态，成功后追加到事件日志。
    ///
    /// 事件非法时返回 [`HgisError::InvalidInput`]，且**不改变任何状态、不记录事件**。
    pub fn apply(&mut self, event: EngineEvent) -> Result<()> {
        self.apply_state(&event)?;
        self.events.push(event);
        Ok(())
    }

    /// 按顺序重放事件（等价于逐个 [`Self::apply`]）。
    pub fn replay_events(&mut self, events: &[EngineEvent]) -> Result<()> {
        for event in events {
            self.apply(event.clone())?;
        }
        Ok(())
    }

    /// 从快照 + 事件序列重建会话（快照本身校验失败或任一事件非法均返回错误）。
    pub fn replay(snapshot: &StateSnapshot, events: &[EngineEvent]) -> Result<Self> {
        let mut session = Self::from_snapshot(snapshot)?;
        session.replay_events(events)?;
        Ok(session)
    }

    fn layer_index(&self, layer_id: LayerId) -> Result<usize> {
        self.layers
            .iter()
            .position(|layer| layer.id == layer_id)
            .ok_or_else(|| HgisError::InvalidInput(format!("图层 {layer_id} 不存在")))
    }

    /// 事件的状态变更实现（先校验、后修改；失败时不留下半成品状态）。
    fn apply_state(&mut self, event: &EngineEvent) -> Result<()> {
        match event {
            EngineEvent::ProjectLoaded {
                project,
                layers,
                view,
            } => {
                project.validate()?;
                view.validate()?;
                let next_layer_id = validate_layers(layers)?;
                self.project = project.clone();
                self.layers = layers.clone();
                self.view = *view;
                self.selection = Selection::default();
                self.next_layer_id = next_layer_id;
            }
            EngineEvent::LayerAdded { layer, index } => {
                layer.validate()?;
                if *index > self.layers.len() {
                    return Err(HgisError::InvalidInput(format!(
                        "图层插入位置越界：{index} > 图层数 {}",
                        self.layers.len()
                    )));
                }
                if self.layers.iter().any(|existing| existing.id == layer.id) {
                    return Err(HgisError::InvalidInput(format!(
                        "图层 ID {} 已存在",
                        layer.id
                    )));
                }
                self.layers.insert(*index, layer.clone());
                self.next_layer_id = self.next_layer_id.max(layer.id.saturating_add(1));
            }
            EngineEvent::LayerRemoved { layer_id } => {
                let index = self.layer_index(*layer_id)?;
                self.layers.remove(index);
                self.selection.selected.remove(layer_id);
                if self.selection.active_layer == Some(*layer_id) {
                    self.selection.active_layer = None;
                }
            }
            EngineEvent::LayerReordered { layer_id, index } => {
                let from = self.layer_index(*layer_id)?;
                if *index >= self.layers.len() {
                    return Err(HgisError::InvalidInput(format!(
                        "图层重排位置越界：{index} ≥ 图层数 {}",
                        self.layers.len()
                    )));
                }
                let layer = self.layers.remove(from);
                self.layers.insert(*index, layer);
            }
            EngineEvent::VisibilityChanged { layer_id, visible } => {
                let index = self.layer_index(*layer_id)?;
                self.layers[index].visible = *visible;
            }
            EngineEvent::SelectionChanged {
                active_layer,
                selected,
            } => {
                let selection = normalize_selection(&self.layers, *active_layer, selected)?;
                self.selection = selection;
            }
            EngineEvent::ViewChanged { view } => {
                view.validate()?;
                self.view = *view;
            }
            EngineEvent::ProjectCrsChanged { crs } => {
                if let Some(crs) = crs
                    && crs.trim().is_empty()
                {
                    return Err(HgisError::InvalidInput("坐标系标识不能为空".to_string()));
                }
                self.project.crs = crs.clone();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
