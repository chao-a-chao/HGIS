//! 图层树模型（T1003）：组图层（可嵌套）、要素图层、底图图层与 [`MapLayers`] 容器。
//!
//! 顺序约定：根列表与组内 `children` 均按**显示顺序自上而下**排列，索引 `0` 为最上层
//! （最后绘制）。移动操作的“上移/置顶”即向索引 `0` 方向移动。
//!
//! 可见性约定（两层含义）：
//! - `visible`：节点自身的可见开关（用户勾选状态，子树不受影响）；
//! - `effective_visible`：有效可见 = 自身 `visible` && 所有祖先组 `visible` && 当前比例下自身与
//!   所有祖先组的 [`ScaleRange`] 都包含当前比例分母；由 [`MapLayers::apply_scale`] 统一维护，
//!   修改可见性/增删/移动节点后也会自动重算；
//! - 每个叶子图层另有 `in_scale`：仅表示当前比例是否落在其自身比例范围内（不含祖先与可见开关）。
//!
//! 比例切换无闪烁：[`MapLayers::apply_scale`] 只改写上述标记并返回发生变化的图层列表，
//! 不改变节点数量、层级、顺序或展开状态；渲染器按返回的变化切换图层即可，无需重建场景。

use std::collections::{BTreeMap, BTreeSet};

use hgis_core::{HgisError, Result};
use hgis_geom::GeoArrowType;
use serde::{Deserialize, Serialize};

use super::lock::LayerLock;
use super::scale::ScaleRange;
use super::selection::{FeatureDisplay, FeatureId, SelectionDisplayMode, SelectionMode};
use crate::SymbolSpec;

/// 图层标识（与 `hgis-render` 的 `LayerId` 同义，稳定 ID 用于渲染缓存键与批次元数据）。
pub type LayerId = u64;

/// 图层节点种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    /// 组图层。
    Group,
    /// 要素（普通矢量/栅格）图层。
    Feature,
    /// 底图图层（走瓦片管线，与普通图层区分）。
    Basemap,
}

fn validate_name(id: LayerId, name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(HgisError::InvalidInput(format!("图层 {id} 名称不能为空")));
    }
    Ok(())
}

fn not_found(id: LayerId) -> HgisError {
    HgisError::InvalidInput(format!("图层 {id} 不存在"))
}

/// 组图层：可嵌套其它图层/组，带展开/折叠状态；自身可见性与比例范围对整棵子树生效。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupLayer {
    /// 稳定图层 ID（整棵图层树内唯一）。
    pub id: LayerId,
    /// 图层显示名（非空）。
    pub name: String,
    /// 自身可见开关（`false` 时整棵子树有效不可见）。
    pub visible: bool,
    /// 是否展开（`true` 展开显示子图层，`false` 折叠；仅影响图层面板显示）。
    pub expanded: bool,
    /// 可见比例范围（对整棵子树生效）。
    pub scale_range: ScaleRange,
    /// 锁定状态（沿子树向下叠加）。
    pub lock: LayerLock,
    /// 组级选择显示模式（组内要素选择展示的缺省设置，供后续向子图层继承/覆盖）。
    #[serde(default)]
    pub selection_display: SelectionDisplayMode,
    /// 子图层（显示顺序自上而下，可包含子组）。
    pub children: Vec<LayerNode>,
    /// 当前比例下的有效可见标记（派生状态，由 [`MapLayers`] 维护）。
    pub effective_visible: bool,
}

impl GroupLayer {
    /// 创建可见、展开、无比例限制、未锁定的空组图层并校验名称。
    pub fn new(id: LayerId, name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        validate_name(id, &name)?;
        Ok(Self {
            id,
            name,
            visible: true,
            expanded: true,
            scale_range: ScaleRange::all(),
            lock: LayerLock::NONE,
            selection_display: SelectionDisplayMode::Highlight,
            children: Vec::new(),
            effective_visible: true,
        })
    }

    /// 设置自身可见开关。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 设置展开状态。
    pub fn with_expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    /// 设置可见比例范围。
    pub fn with_scale_range(mut self, scale_range: ScaleRange) -> Self {
        self.scale_range = scale_range;
        self
    }

    /// 设置锁定状态。
    pub fn with_lock(mut self, lock: LayerLock) -> Self {
        self.lock = lock;
        self
    }

    /// 追加子图层（子图层 ID 唯一性由 [`MapLayers`] 校验）。
    pub fn with_child(mut self, child: LayerNode) -> Self {
        self.children.push(child);
        self
    }

    /// 自身可见开关与比例范围是否允许在该比例下显示（不含祖先）。
    pub fn visible_at_scale(&self, denominator: f64) -> bool {
        self.visible && self.scale_range.contains(denominator)
    }
}

/// 要素图层（普通图层）：带要素选择集与选中要素显示模式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureLayer {
    /// 稳定图层 ID（整棵图层树内唯一）。
    pub id: LayerId,
    /// 图层显示名（非空）。
    pub name: String,
    /// 自身可见开关。
    pub visible: bool,
    /// 可见比例范围。
    pub scale_range: ScaleRange,
    /// 锁定状态。
    pub lock: LayerLock,
    /// 单一符号。旧图层没有该字段，读取时按数据源几何类型使用默认样式。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<SymbolSpec>,
    /// 选中要素显示模式。
    pub selection_display: SelectionDisplayMode,
    /// 已选中的要素 ID（升序去重）。
    pub selected: BTreeSet<FeatureId>,
    /// 当前比例是否落在自身比例范围内（不含祖先与可见开关，派生状态）。
    pub in_scale: bool,
    /// 当前比例下的有效可见标记（派生状态，由 [`MapLayers`] 维护）。
    pub effective_visible: bool,
}

impl FeatureLayer {
    /// 返回显式样式，未设置时按数据源几何类型返回默认符号，不改写图层。
    pub fn symbol_for(&self, geometry: GeoArrowType) -> SymbolSpec {
        self.symbol
            .unwrap_or_else(|| SymbolSpec::default_for(geometry))
    }

    /// 创建可见、无比例限制、未锁定、默认高亮显示的空选择要素图层并校验名称。
    pub fn new(id: LayerId, name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        validate_name(id, &name)?;
        Ok(Self {
            id,
            name,
            visible: true,
            scale_range: ScaleRange::all(),
            lock: LayerLock::NONE,
            selection_display: SelectionDisplayMode::Highlight,
            symbol: None,
            selected: BTreeSet::new(),
            in_scale: true,
            effective_visible: true,
        })
    }

    /// 设置自身可见开关。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 设置可见比例范围。
    pub fn with_scale_range(mut self, scale_range: ScaleRange) -> Self {
        self.scale_range = scale_range;
        self
    }

    /// 设置锁定状态。
    pub fn with_lock(mut self, lock: LayerLock) -> Self {
        self.lock = lock;
        self
    }

    /// 设置选中要素显示模式。
    pub fn with_selection_display(mut self, mode: SelectionDisplayMode) -> Self {
        self.selection_display = mode;
        self
    }

    /// 设置初始选中要素集合（去重排序由 `BTreeSet` 保证）。
    pub fn with_selected(mut self, selected: impl IntoIterator<Item = FeatureId>) -> Self {
        self.selected = selected.into_iter().collect();
        self
    }

    /// 按选择模式把命中要素合并进当前选择集（不检查锁定：锁定只禁止编辑内容/位置，不禁止选择）。
    pub fn apply_selection(&mut self, mode: SelectionMode, hits: &BTreeSet<FeatureId>) {
        mode.apply_into(&mut self.selected, hits);
    }

    /// 清空选择。
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// 要素是否被选中。
    pub fn is_selected(&self, feature_id: FeatureId) -> bool {
        self.selected.contains(&feature_id)
    }

    /// 单个要素的显示状态：图层自身或有效可见标记为不可见时一律隐藏；否则按选择显示模式计算。
    ///
    /// 同时检查 `visible`：单独构造（尚未加入 [`MapLayers`]）的图层没有经过有效可见重算，
    /// 直接调用本方法也应尊重自身可见开关。
    pub fn feature_display(&self, feature_id: FeatureId) -> FeatureDisplay {
        if !self.visible || !self.effective_visible {
            return FeatureDisplay::Hidden;
        }
        self.selection_display
            .feature_display(self.selected.contains(&feature_id))
    }

    /// 自身可见开关与比例范围是否允许在该比例下显示（不含祖先）。
    pub fn visible_at_scale(&self, denominator: f64) -> bool {
        self.visible && self.scale_range.contains(denominator)
    }
}

/// 底图图层：与普通要素图层可区分（[`LayerKind::Basemap`]），走瓦片管线，不参与要素选择。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BasemapLayer {
    /// 稳定图层 ID（整棵图层树内唯一）。
    pub id: LayerId,
    /// 图层显示名（非空）。
    pub name: String,
    /// 自身可见开关。
    pub visible: bool,
    /// 可见比例范围。
    pub scale_range: ScaleRange,
    /// 锁定状态。
    pub lock: LayerLock,
    /// 底图服务地址/数据源引用（如瓦片 URL 模板；可为空字符串表示尚未绑定）。
    pub url: String,
    /// 当前比例是否落在自身比例范围内（不含祖先与可见开关，派生状态）。
    pub in_scale: bool,
    /// 当前比例下的有效可见标记（派生状态，由 [`MapLayers`] 维护）。
    pub effective_visible: bool,
}

impl BasemapLayer {
    /// 创建可见、无比例限制、未锁定的底图图层并校验名称。
    pub fn new(id: LayerId, name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        validate_name(id, &name)?;
        Ok(Self {
            id,
            name,
            visible: true,
            scale_range: ScaleRange::all(),
            lock: LayerLock::NONE,
            url: String::new(),
            in_scale: true,
            effective_visible: true,
        })
    }

    /// 设置底图地址。
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    /// 设置自身可见开关。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 设置可见比例范围。
    pub fn with_scale_range(mut self, scale_range: ScaleRange) -> Self {
        self.scale_range = scale_range;
        self
    }

    /// 设置锁定状态。
    pub fn with_lock(mut self, lock: LayerLock) -> Self {
        self.lock = lock;
        self
    }

    /// 自身可见开关与比例范围是否允许在该比例下显示（不含祖先）。
    pub fn visible_at_scale(&self, denominator: f64) -> bool {
        self.visible && self.scale_range.contains(denominator)
    }
}

/// 图层树节点：组 / 要素 / 底图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayerNode {
    /// 组图层。
    Group(GroupLayer),
    /// 要素图层。
    Feature(FeatureLayer),
    /// 底图图层。
    Basemap(BasemapLayer),
}

impl LayerNode {
    /// 稳定图层 ID。
    pub fn id(&self) -> LayerId {
        match self {
            Self::Group(group) => group.id,
            Self::Feature(layer) => layer.id,
            Self::Basemap(layer) => layer.id,
        }
    }

    /// 图层名。
    pub fn name(&self) -> &str {
        match self {
            Self::Group(group) => &group.name,
            Self::Feature(layer) => &layer.name,
            Self::Basemap(layer) => &layer.name,
        }
    }

    /// 节点种类。
    pub fn kind(&self) -> LayerKind {
        match self {
            Self::Group(_) => LayerKind::Group,
            Self::Feature(_) => LayerKind::Feature,
            Self::Basemap(_) => LayerKind::Basemap,
        }
    }

    /// 自身可见开关。
    pub fn visible(&self) -> bool {
        match self {
            Self::Group(group) => group.visible,
            Self::Feature(layer) => layer.visible,
            Self::Basemap(layer) => layer.visible,
        }
    }

    /// 当前比例下的有效可见标记。
    pub fn effective_visible(&self) -> bool {
        match self {
            Self::Group(group) => group.effective_visible,
            Self::Feature(layer) => layer.effective_visible,
            Self::Basemap(layer) => layer.effective_visible,
        }
    }

    /// 当前比例是否落在自身比例范围内（仅叶子图层有该标记，组图层返回 `None`）。
    pub fn in_scale(&self) -> Option<bool> {
        match self {
            Self::Group(_) => None,
            Self::Feature(layer) => Some(layer.in_scale),
            Self::Basemap(layer) => Some(layer.in_scale),
        }
    }

    /// 可见比例范围。
    pub fn scale_range(&self) -> ScaleRange {
        match self {
            Self::Group(group) => group.scale_range,
            Self::Feature(layer) => layer.scale_range,
            Self::Basemap(layer) => layer.scale_range,
        }
    }

    /// 节点自身锁定状态（不含祖先）。
    pub fn lock(&self) -> LayerLock {
        match self {
            Self::Group(group) => group.lock,
            Self::Feature(layer) => layer.lock,
            Self::Basemap(layer) => layer.lock,
        }
    }

    /// 选中要素显示模式（底图图层不参与选择，返回 `None`）。
    pub fn selection_display(&self) -> Option<SelectionDisplayMode> {
        match self {
            Self::Group(group) => Some(group.selection_display),
            Self::Feature(layer) => Some(layer.selection_display),
            Self::Basemap(_) => None,
        }
    }

    /// 是否为组图层。
    pub fn is_group(&self) -> bool {
        matches!(self, Self::Group(_))
    }

    /// 子图层（非组图层返回空切片）。
    pub fn children(&self) -> &[LayerNode] {
        match self {
            Self::Group(group) => &group.children,
            _ => &[],
        }
    }

    /// 借用为组图层。
    pub fn as_group(&self) -> Option<&GroupLayer> {
        match self {
            Self::Group(group) => Some(group),
            _ => None,
        }
    }

    /// 可变借用为组图层。
    pub fn as_group_mut(&mut self) -> Option<&mut GroupLayer> {
        match self {
            Self::Group(group) => Some(group),
            _ => None,
        }
    }

    /// 借用为要素图层。
    pub fn as_feature(&self) -> Option<&FeatureLayer> {
        match self {
            Self::Feature(layer) => Some(layer),
            _ => None,
        }
    }

    /// 可变借用为要素图层。
    pub fn as_feature_mut(&mut self) -> Option<&mut FeatureLayer> {
        match self {
            Self::Feature(layer) => Some(layer),
            _ => None,
        }
    }

    /// 借用为底图图层。
    pub fn as_basemap(&self) -> Option<&BasemapLayer> {
        match self {
            Self::Basemap(layer) => Some(layer),
            _ => None,
        }
    }

    /// 可变借用为底图图层。
    pub fn as_basemap_mut(&mut self) -> Option<&mut BasemapLayer> {
        match self {
            Self::Basemap(layer) => Some(layer),
            _ => None,
        }
    }

    /// 设置自身可见开关（不自动重算后代，请优先使用 [`MapLayers::set_visible`]）。
    pub fn set_visible(&mut self, visible: bool) {
        match self {
            Self::Group(group) => group.visible = visible,
            Self::Feature(layer) => layer.visible = visible,
            Self::Basemap(layer) => layer.visible = visible,
        }
    }

    /// 设置自身锁定状态（不校验祖先，请优先使用 [`MapLayers::set_lock`]）。
    pub fn set_lock(&mut self, lock: LayerLock) {
        match self {
            Self::Group(group) => group.lock = lock,
            Self::Feature(layer) => layer.lock = lock,
            Self::Basemap(layer) => layer.lock = lock,
        }
    }

    /// 链式设置自身锁定状态（构建图层树时使用）。
    pub fn with_lock(mut self, lock: LayerLock) -> Self {
        self.set_lock(lock);
        self
    }

    /// 设置可见比例范围（不自动重算，请优先使用 [`MapLayers::set_scale_range`]）。
    pub fn set_scale_range(&mut self, range: ScaleRange) {
        match self {
            Self::Group(group) => group.scale_range = range,
            Self::Feature(layer) => layer.scale_range = range,
            Self::Basemap(layer) => layer.scale_range = range,
        }
    }

    /// 设置选中要素显示模式；底图图层返回错误。
    pub fn set_selection_display(&mut self, mode: SelectionDisplayMode) -> Result<()> {
        match self {
            Self::Group(group) => {
                group.selection_display = mode;
                Ok(())
            }
            Self::Feature(layer) => {
                layer.selection_display = mode;
                Ok(())
            }
            Self::Basemap(layer) => Err(HgisError::InvalidInput(format!(
                "底图图层 {} 不支持选择显示模式",
                layer.id
            ))),
        }
    }

    /// 链式设置组图层的展开状态（非组图层忽略）。
    pub fn with_expanded(mut self, expanded: bool) -> Self {
        if let Self::Group(group) = &mut self {
            group.expanded = expanded;
        }
        self
    }

    /// 链式设置自身可见开关（构建图层树时使用）。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.set_visible(visible);
        self
    }

    /// 链式设置可见比例范围（构建图层树时使用）。
    pub fn with_scale_range(mut self, range: ScaleRange) -> Self {
        self.set_scale_range(range);
        self
    }

    /// 校验节点自身（名称非空、比例范围合法）与整棵子树（含 ID 在子树内唯一）。
    pub fn validate(&self) -> Result<()> {
        let mut ids = BTreeSet::new();
        validate_subtree(self, &mut ids)
    }
}

/// 扁平化后的叶子图层条目（按显示顺序自上而下）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlatLayer {
    /// 图层 ID。
    pub id: LayerId,
    /// 图层名。
    pub name: String,
    /// 图层种类（[`LayerKind::Feature`] 或 [`LayerKind::Basemap`]，不会出现组）。
    pub kind: LayerKind,
    /// 嵌套深度（根级叶子为 0，位于一层组内为 1，依此类推）。
    pub depth: usize,
    /// 从根到父组（不含自身）的组 ID 路径。
    pub group_path: Vec<LayerId>,
    /// 自身可见开关。
    pub visible: bool,
    /// 当前比例下的有效可见标记（自身与所有祖先可见且都处于比例范围内）。
    pub effective_visible: bool,
}

/// 比例切换后有效可见性发生变化的叶子图层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibilityChange {
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 切换后的有效可见状态。
    pub visible: bool,
}

/// 地图图层树：根图层列表 + 当前比例尺分母，提供可见性、扁平化顺序与移动/排序操作。
///
/// 所有修改操作都“先校验、后修改”：校验失败时图层树保持不变。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapLayers {
    /// 根图层（显示顺序自上而下，索引 0 为最上层）。
    #[serde(default)]
    roots: Vec<LayerNode>,
    /// 当前比例尺分母；`None` 表示未知（不做比例过滤，有效可见仅由可见开关与祖先决定）。
    #[serde(default)]
    scale_denominator: Option<f64>,
}

impl Default for MapLayers {
    fn default() -> Self {
        Self::new()
    }
}

impl MapLayers {
    /// 创建空图层树（比例未知）。
    pub fn new() -> Self {
        Self {
            roots: Vec::new(),
            scale_denominator: None,
        }
    }

    /// 用根图层列表创建图层树（校验名称、ID 唯一与比例范围，并计算有效可见标记）。
    pub fn with_roots(roots: Vec<LayerNode>) -> Result<Self> {
        let mut layers = Self {
            roots,
            scale_denominator: None,
        };
        layers.validate()?;
        layers.recompute_effective();
        Ok(layers)
    }

    /// 根图层列表（显示顺序自上而下）。
    pub fn roots(&self) -> &[LayerNode] {
        &self.roots
    }

    /// 当前比例尺分母（`None` 表示未知）。
    pub fn scale_denominator(&self) -> Option<f64> {
        self.scale_denominator
    }

    /// 按 ID 查找节点（含嵌套组内）。
    pub fn find(&self, id: LayerId) -> Option<&LayerNode> {
        find_node(&self.roots, id)
    }

    /// 图层是否存在于树中。
    pub fn contains(&self, id: LayerId) -> bool {
        self.find(id).is_some()
    }

    /// 校验整棵树：当前比例合法、所有节点名称非空、ID 全树唯一（含嵌套）、比例范围合法。
    pub fn validate(&self) -> Result<()> {
        validate_scale(self.scale_denominator)?;
        let mut ids = BTreeSet::new();
        for node in &self.roots {
            validate_subtree(node, &mut ids)?;
        }
        Ok(())
    }

    /// 所有节点 ID（前序遍历，含组图层）。
    pub fn node_ids(&self) -> Vec<LayerId> {
        let mut out = Vec::new();
        collect_all_ids(&self.roots, &mut out);
        out
    }

    /// 按显示顺序（自上而下）扁平化所有叶子图层（不含组本身）。
    pub fn flatten(&self) -> Vec<FlatLayer> {
        let mut out = Vec::new();
        let mut path = Vec::new();
        collect_leaves(&self.roots, &mut path, &mut out);
        out
    }

    /// 当前标记下有效可见的叶子图层 ID（按显示顺序）。
    pub fn visible_order(&self) -> Vec<LayerId> {
        self.flatten()
            .into_iter()
            .filter(|layer| layer.effective_visible)
            .map(|layer| layer.id)
            .collect()
    }

    /// 纯查询：指定比例下有效可见的叶子图层 ID（按显示顺序），不修改模型。
    ///
    /// `None` 表示比例未知（不做比例过滤）。
    pub fn visible_at_scale(&self, scale_denominator: Option<f64>) -> Result<Vec<LayerId>> {
        validate_scale(scale_denominator)?;
        let mut effective = Vec::new();
        collect_effective_leaves(&self.roots, true, scale_denominator, &mut effective);
        Ok(effective
            .into_iter()
            .filter(|(_, visible)| *visible)
            .map(|(id, _)| id)
            .collect())
    }

    /// 切换当前比例：只重新计算 `in_scale` / `effective_visible` 标记，不改变结构、顺序与展开状态。
    ///
    /// 返回有效可见性发生变化的叶子图层列表（按显示顺序）；重复应用同一比例返回空列表。
    /// 非法比例（非有限或 `<= 0`）返回错误且模型不变。
    pub fn apply_scale(&mut self, scale_denominator: Option<f64>) -> Result<Vec<VisibilityChange>> {
        validate_scale(scale_denominator)?;
        let before: BTreeMap<LayerId, bool> = self
            .flatten()
            .into_iter()
            .map(|layer| (layer.id, layer.effective_visible))
            .collect();
        self.scale_denominator = scale_denominator;
        self.recompute_effective();
        let changes = self
            .flatten()
            .into_iter()
            .filter_map(|layer| {
                let previous = before.get(&layer.id).copied().unwrap_or(false);
                (previous != layer.effective_visible).then_some(VisibilityChange {
                    layer_id: layer.id,
                    visible: layer.effective_visible,
                })
            })
            .collect();
        Ok(changes)
    }

    /// 根级插入节点并校验（ID 唯一、名称非空、索引不越界），`None` 追加到最下层。
    pub fn insert_node(&mut self, node: LayerNode, index: Option<usize>) -> Result<()> {
        node.validate()?;
        self.ensure_ids_unique(&node)?;
        let len = self.roots.len();
        let pos = index.unwrap_or(len);
        if pos > len {
            return Err(HgisError::InvalidInput(format!(
                "根图层索引 {pos} 越界（长度 {len}）"
            )));
        }
        self.roots.insert(pos, node);
        self.recompute_effective();
        Ok(())
    }

    /// 根级追加节点到最下层（等价于 `insert_node(node, None)`）。
    pub fn push(&mut self, node: LayerNode) -> Result<()> {
        self.insert_node(node, None)
    }

    /// 向指定组插入子节点（ID 唯一、名称非空、目标必须是组、索引不越界）。
    pub fn insert_into_group(
        &mut self,
        group_id: LayerId,
        index: Option<usize>,
        node: LayerNode,
    ) -> Result<()> {
        node.validate()?;
        self.ensure_ids_unique(&node)?;
        let path = find_path(&self.roots, group_id).ok_or_else(|| not_found(group_id))?;
        if !matches!(node_at(&self.roots, &path), Some(LayerNode::Group(_))) {
            return Err(HgisError::InvalidInput(format!(
                "图层 {group_id} 不是组图层，无法插入子图层"
            )));
        }
        let len = self
            .find(group_id)
            .map(|group| group.children().len())
            .unwrap_or(0);
        let pos = index.unwrap_or(len);
        if pos > len {
            return Err(HgisError::InvalidInput(format!(
                "组 {group_id} 的子图层索引 {pos} 越界（长度 {len}）"
            )));
        }
        let children =
            group_children_mut(&mut self.roots, &path).ok_or_else(|| not_found(group_id))?;
        children.insert(pos, node);
        self.recompute_effective();
        Ok(())
    }

    /// 移除指定节点（组图层连同整棵子树移除），返回被移除的节点；不存在返回错误。
    pub fn remove(&mut self, id: LayerId) -> Result<LayerNode> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let node = remove_at(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        self.recompute_effective();
        Ok(node)
    }

    /// 设置节点自身可见开关（作用于整棵子树的有效可见性）。
    pub fn set_visible(&mut self, id: LayerId, visible: bool) -> Result<()> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        node.set_visible(visible);
        self.recompute_effective();
        Ok(())
    }

    /// 设置组图层的展开/折叠状态；非组图层返回错误。
    pub fn set_expanded(&mut self, id: LayerId, expanded: bool) -> Result<()> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        match node {
            LayerNode::Group(group) => {
                group.expanded = expanded;
                Ok(())
            }
            _ => Err(HgisError::InvalidInput(format!(
                "图层 {id} 不是组图层，没有展开/折叠状态"
            ))),
        }
    }

    /// 反转组图层的展开状态并返回新状态；非组图层返回错误。
    pub fn toggle_expanded(&mut self, id: LayerId) -> Result<bool> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        match node {
            LayerNode::Group(group) => {
                group.expanded = !group.expanded;
                Ok(group.expanded)
            }
            _ => Err(HgisError::InvalidInput(format!(
                "图层 {id} 不是组图层，没有展开/折叠状态"
            ))),
        }
    }

    /// 设置节点自身锁定状态（对子图层的影响通过 [`effective_lock`](Self::effective_lock) 体现）。
    pub fn set_lock(&mut self, id: LayerId, lock: LayerLock) -> Result<()> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        node.set_lock(lock);
        Ok(())
    }

    /// 设置节点的可见比例范围，并按当前比例重算有效可见标记。
    pub fn set_scale_range(&mut self, id: LayerId, range: ScaleRange) -> Result<()> {
        range.validate()?;
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        node.set_scale_range(range);
        self.recompute_effective();
        Ok(())
    }

    /// 设置节点选中要素显示模式（组与要素图层可用，底图返回错误）。
    pub fn set_selection_display(&mut self, id: LayerId, mode: SelectionDisplayMode) -> Result<()> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        node.set_selection_display(mode)
    }

    /// 对要素图层应用选择模式（参考 T1041：新建/添加/移除/交集）；非要素图层返回错误。
    pub fn apply_selection(
        &mut self,
        id: LayerId,
        mode: SelectionMode,
        hits: &BTreeSet<FeatureId>,
    ) -> Result<()> {
        let node = find_node_mut(&mut self.roots, id).ok_or_else(|| not_found(id))?;
        match node {
            LayerNode::Feature(layer) => {
                layer.apply_selection(mode, hits);
                Ok(())
            }
            _ => Err(HgisError::InvalidInput(format!(
                "图层 {id} 不是要素图层，不支持选择"
            ))),
        }
    }

    /// 要素图层中单个要素的显示状态；图层不存在或不是要素图层返回错误。
    pub fn feature_display(&self, id: LayerId, feature_id: FeatureId) -> Result<FeatureDisplay> {
        let node = self.find(id).ok_or_else(|| not_found(id))?;
        match node {
            LayerNode::Feature(layer) => Ok(layer.feature_display(feature_id)),
            _ => Err(HgisError::InvalidInput(format!(
                "图层 {id} 不是要素图层，不支持选择显示"
            ))),
        }
    }

    /// 节点生效的锁定状态：自身锁定并上所有祖先组的锁定；节点不存在返回 `None`。
    pub fn effective_lock(&self, id: LayerId) -> Option<LayerLock> {
        accumulate_lock(&self.roots, id, LayerLock::NONE)
    }

    /// 校验节点内容可编辑（节点自身与所有祖先组均未锁定内容），锁定则返回错误。
    pub fn ensure_editable_content(&self, id: LayerId) -> Result<()> {
        let lock = self.effective_lock(id).ok_or_else(|| not_found(id))?;
        if !lock.can_edit_content() {
            return Err(HgisError::InvalidInput(format!(
                "图层 {id} 已锁定内容，不可编辑"
            )));
        }
        Ok(())
    }

    /// 校验节点位置可编辑（节点自身与所有祖先组均未锁定位置），锁定则返回错误。
    pub fn ensure_editable_position(&self, id: LayerId) -> Result<()> {
        let lock = self.effective_lock(id).ok_or_else(|| not_found(id))?;
        if !lock.can_edit_position() {
            return Err(HgisError::InvalidInput(format!(
                "图层 {id} 已锁定位置，不可移动"
            )));
        }
        Ok(())
    }

    /// 在同级内移动到指定索引（0 为最上层）；越界返回错误且不修改。
    pub fn move_to_index(&mut self, id: LayerId, index: usize) -> Result<()> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let siblings = siblings_mut(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        let len = siblings.len();
        if index >= len {
            return Err(HgisError::InvalidInput(format!(
                "图层 {id} 的目标索引 {index} 越界（同级长度 {len}）"
            )));
        }
        let current = *path.last().expect("路径非空");
        let node = siblings.remove(current);
        siblings.insert(index, node);
        Ok(())
    }

    /// 在同级内上移一位（向索引 0 方向）；已在最上层返回 `Ok(false)`（无变化）。
    pub fn move_up(&mut self, id: LayerId) -> Result<bool> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let current = *path.last().expect("路径非空");
        if current == 0 {
            return Ok(false);
        }
        let siblings = siblings_mut(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        siblings.swap(current, current - 1);
        Ok(true)
    }

    /// 在同级内下移一位；已在最下层返回 `Ok(false)`（无变化）。
    pub fn move_down(&mut self, id: LayerId) -> Result<bool> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let current = *path.last().expect("路径非空");
        let siblings = siblings_mut(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        if current + 1 >= siblings.len() {
            return Ok(false);
        }
        siblings.swap(current, current + 1);
        Ok(true)
    }

    /// 在同级内置顶（索引 0）；已在最上层返回 `Ok(false)`。
    pub fn move_to_top(&mut self, id: LayerId) -> Result<bool> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let current = *path.last().expect("路径非空");
        if current == 0 {
            return Ok(false);
        }
        let siblings = siblings_mut(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        let node = siblings.remove(current);
        siblings.insert(0, node);
        Ok(true)
    }

    /// 在同级内置底（最下层）；已在最下层返回 `Ok(false)`。
    pub fn move_to_bottom(&mut self, id: LayerId) -> Result<bool> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let current = *path.last().expect("路径非空");
        let siblings = siblings_mut(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        if current + 1 == siblings.len() {
            return Ok(false);
        }
        let node = siblings.remove(current);
        siblings.push(node);
        Ok(true)
    }

    /// 把图层移动到目标组内（`index` 为移入后的子图层索引，`None` 追加到组末尾）。
    ///
    /// 校验：源与目标都存在、目标是组图层、不能移入自身或子孙组（避免成环）、索引不越界；
    /// 任一校验失败都不修改图层树。
    pub fn move_into_group(
        &mut self,
        id: LayerId,
        group_id: LayerId,
        index: Option<usize>,
    ) -> Result<()> {
        if id == group_id {
            return Err(HgisError::InvalidInput(format!(
                "不能把组图层 {id} 移动到自身内部"
            )));
        }
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        let group_path = find_path(&self.roots, group_id).ok_or_else(|| not_found(group_id))?;
        if !matches!(node_at(&self.roots, &group_path), Some(LayerNode::Group(_))) {
            return Err(HgisError::InvalidInput(format!(
                "图层 {group_id} 不是组图层，无法作为目标组"
            )));
        }
        if group_path.len() > path.len() && group_path[..path.len()] == path[..] {
            return Err(HgisError::InvalidInput(format!(
                "不能把图层 {id} 移动到其子孙组 {group_id} 内"
            )));
        }
        let same_parent = path[..path.len() - 1] == group_path[..];
        let group_len = self
            .find(group_id)
            .map(|group| group.children().len())
            .unwrap_or(0);
        let capacity = if same_parent {
            group_len.saturating_sub(1)
        } else {
            group_len
        };
        if let Some(i) = index
            && i > capacity
        {
            return Err(HgisError::InvalidInput(format!(
                "目标组 {group_id} 内的索引 {i} 越界（可用长度 {capacity}）"
            )));
        }
        let node = remove_at(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        // 移除源节点后，兄弟列表的索引可能前移，必须重新定位目标组路径。
        let target_path = find_path(&self.roots, group_id).ok_or_else(|| not_found(group_id))?;
        let children =
            group_children_mut(&mut self.roots, &target_path).ok_or_else(|| not_found(group_id))?;
        let pos = index.unwrap_or(children.len());
        children.insert(pos, node);
        self.recompute_effective();
        Ok(())
    }

    /// 把组内图层移出到根级（`index` 为根级索引，`None` 追加到根级末尾）。
    ///
    /// 已在根级返回错误；索引越界返回错误且不修改。
    pub fn move_out_of_group(&mut self, id: LayerId, index: Option<usize>) -> Result<()> {
        let path = find_path(&self.roots, id).ok_or_else(|| not_found(id))?;
        if path.len() <= 1 {
            return Err(HgisError::InvalidInput(format!(
                "图层 {id} 已在根级，无法移出组"
            )));
        }
        let len = self.roots.len();
        if let Some(i) = index
            && i > len
        {
            return Err(HgisError::InvalidInput(format!(
                "根图层索引 {i} 越界（长度 {len}）"
            )));
        }
        let node = remove_at(&mut self.roots, &path).ok_or_else(|| not_found(id))?;
        let pos = index.unwrap_or(self.roots.len());
        self.roots.insert(pos, node);
        self.recompute_effective();
        Ok(())
    }

    /// 校验待插入节点与现有树无重复 ID。
    fn ensure_ids_unique(&self, node: &LayerNode) -> Result<()> {
        let mut existing = BTreeSet::new();
        collect_ids(&self.roots, &mut existing);
        let mut incoming = BTreeSet::new();
        collect_ids(std::slice::from_ref(node), &mut incoming);
        for id in incoming {
            if existing.contains(&id) {
                return Err(HgisError::InvalidInput(format!("图层 ID {id} 已存在")));
            }
        }
        Ok(())
    }

    /// 按当前比例重算所有节点的 `in_scale` 与 `effective_visible`。
    fn recompute_effective(&mut self) {
        let scale = self.scale_denominator;
        for node in &mut self.roots {
            recompute_node(node, true, scale);
        }
    }
}

/// 递归校验子树：名称非空、比例范围合法、ID 唯一（含子树内部重复）。
fn validate_subtree(node: &LayerNode, ids: &mut BTreeSet<LayerId>) -> Result<()> {
    validate_name(node.id(), node.name())?;
    node.scale_range().validate()?;
    if !ids.insert(node.id()) {
        return Err(HgisError::InvalidInput(format!(
            "图层 ID {} 重复",
            node.id()
        )));
    }
    for child in node.children() {
        validate_subtree(child, ids)?;
    }
    Ok(())
}

/// 校验比例分母：`None` 合法；`Some` 必须有限且 `> 0`。
fn validate_scale(scale_denominator: Option<f64>) -> Result<()> {
    if let Some(value) = scale_denominator
        && (!value.is_finite() || value <= 0.0)
    {
        return Err(HgisError::InvalidInput(format!(
            "比例分母必须为有限正数，实际 {value}"
        )));
    }
    Ok(())
}

fn find_node(nodes: &[LayerNode], id: LayerId) -> Option<&LayerNode> {
    for node in nodes {
        if node.id() == id {
            return Some(node);
        }
        if let Some(found) = find_node(node.children(), id) {
            return Some(found);
        }
    }
    None
}

fn find_node_mut(nodes: &mut [LayerNode], id: LayerId) -> Option<&mut LayerNode> {
    for node in nodes {
        if node.id() == id {
            return Some(node);
        }
        if let LayerNode::Group(group) = node
            && let Some(found) = find_node_mut(&mut group.children, id)
        {
            return Some(found);
        }
    }
    None
}

/// 查找节点路径：返回从根列表到该节点各级索引（最后一项为节点在兄弟列表中的索引）。
fn find_path(nodes: &[LayerNode], id: LayerId) -> Option<Vec<usize>> {
    for (index, node) in nodes.iter().enumerate() {
        if node.id() == id {
            return Some(vec![index]);
        }
        if let LayerNode::Group(group) = node
            && let Some(mut sub) = find_path(&group.children, id)
        {
            let mut path = vec![index];
            path.append(&mut sub);
            return Some(path);
        }
    }
    None
}

fn node_at<'a>(nodes: &'a [LayerNode], path: &[usize]) -> Option<&'a LayerNode> {
    let (&first, rest) = path.split_first()?;
    let node = nodes.get(first)?;
    if rest.is_empty() {
        Some(node)
    } else {
        node_at(node.children(), rest)
    }
}

/// 移除路径上的节点并返回它（路径无效返回 `None`）。
fn remove_at(nodes: &mut Vec<LayerNode>, path: &[usize]) -> Option<LayerNode> {
    let (&first, rest) = path.split_first()?;
    if rest.is_empty() {
        return if first < nodes.len() {
            Some(nodes.remove(first))
        } else {
            None
        };
    }
    let LayerNode::Group(group) = nodes.get_mut(first)? else {
        return None;
    };
    remove_at(&mut group.children, rest)
}

/// 取路径所指节点的兄弟列表（根列表或父组的 `children`）。
fn siblings_mut<'a>(
    roots: &'a mut Vec<LayerNode>,
    path: &[usize],
) -> Option<&'a mut Vec<LayerNode>> {
    if path.len() <= 1 {
        return Some(roots);
    }
    let parent_path = &path[..path.len() - 1];

    fn descend<'a>(nodes: &'a mut [LayerNode], path: &[usize]) -> Option<&'a mut Vec<LayerNode>> {
        let (&first, rest) = path.split_first()?;
        let LayerNode::Group(group) = nodes.get_mut(first)? else {
            return None;
        };
        if rest.is_empty() {
            Some(&mut group.children)
        } else {
            descend(&mut group.children, rest)
        }
    }

    descend(roots, parent_path)
}

/// 取路径所指组图层的子图层列表。
fn group_children_mut<'a>(
    nodes: &'a mut [LayerNode],
    path: &[usize],
) -> Option<&'a mut Vec<LayerNode>> {
    let (&first, rest) = path.split_first()?;
    let LayerNode::Group(group) = nodes.get_mut(first)? else {
        return None;
    };
    if rest.is_empty() {
        Some(&mut group.children)
    } else {
        group_children_mut(&mut group.children, rest)
    }
}

fn collect_ids(nodes: &[LayerNode], out: &mut BTreeSet<LayerId>) {
    for node in nodes {
        out.insert(node.id());
        collect_ids(node.children(), out);
    }
}

fn collect_all_ids(nodes: &[LayerNode], out: &mut Vec<LayerId>) {
    for node in nodes {
        out.push(node.id());
        collect_all_ids(node.children(), out);
    }
}

fn collect_leaves(nodes: &[LayerNode], path: &mut Vec<LayerId>, out: &mut Vec<FlatLayer>) {
    for node in nodes {
        match node {
            LayerNode::Group(group) => {
                path.push(group.id);
                collect_leaves(&group.children, path, out);
                path.pop();
            }
            LayerNode::Feature(layer) => out.push(FlatLayer {
                id: layer.id,
                name: layer.name.clone(),
                kind: LayerKind::Feature,
                depth: path.len(),
                group_path: path.clone(),
                visible: layer.visible,
                effective_visible: layer.effective_visible,
            }),
            LayerNode::Basemap(layer) => out.push(FlatLayer {
                id: layer.id,
                name: layer.name.clone(),
                kind: LayerKind::Basemap,
                depth: path.len(),
                group_path: path.clone(),
                visible: layer.visible,
                effective_visible: layer.effective_visible,
            }),
        }
    }
}

fn collect_effective_leaves(
    nodes: &[LayerNode],
    ancestor_ok: bool,
    scale: Option<f64>,
    out: &mut Vec<(LayerId, bool)>,
) {
    for node in nodes {
        let own_ok = ancestor_ok
            && node.visible()
            && scale.is_none_or(|denominator| node.scale_range().contains(denominator));
        match node {
            LayerNode::Group(group) => {
                collect_effective_leaves(&group.children, own_ok, scale, out)
            }
            _ => out.push((node.id(), own_ok)),
        }
    }
}

/// 重算单个节点的派生标记；`ancestor_ok` 表示所有祖先是否有效可见。
fn recompute_node(node: &mut LayerNode, ancestor_ok: bool, scale: Option<f64>) {
    let own_visible = node.visible();
    let in_scale = scale.is_none_or(|denominator| node.scale_range().contains(denominator));
    let effective = ancestor_ok && own_visible && in_scale;
    match node {
        LayerNode::Group(group) => {
            group.effective_visible = effective;
            for child in &mut group.children {
                recompute_node(child, effective, scale);
            }
        }
        LayerNode::Feature(layer) => {
            layer.in_scale = in_scale;
            layer.effective_visible = effective;
        }
        LayerNode::Basemap(layer) => {
            layer.in_scale = in_scale;
            layer.effective_visible = effective;
        }
    }
}

fn accumulate_lock(nodes: &[LayerNode], id: LayerId, acc: LayerLock) -> Option<LayerLock> {
    for node in nodes {
        let next = acc.union(node.lock());
        if node.id() == id {
            return Some(next);
        }
        if let Some(found) = accumulate_lock(node.children(), id, next) {
            return Some(found);
        }
    }
    None
}
