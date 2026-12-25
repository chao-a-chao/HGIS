//! L3 · 地图领域层：图层、符号、标注、布局、瓦片。
//!
//! 分层规则：只允许依赖 L0–L2。
//!
//! 当前提供图层领域模型（T1003，见 [`layer`] 模块）：组图层（可嵌套）、要素图层、底图图层、
//! 可见比例范围、锁定、图层顺序与选择显示模式；纯数据模型，不依赖渲染层。

pub mod layer;

pub use layer::{
    BasemapLayer, FeatureDisplay, FeatureId, FeatureLayer, FlatLayer, GroupLayer, LayerId,
    LayerKind, LayerLock, LayerNode, MapLayers, ScaleRange, SelectionDisplayMode, SelectionMode,
    VisibilityChange,
};

/// 本 crate 在分层架构中的层级（L3）。
pub const LAYER: u8 = 3;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_geom::LAYER, hgis_data::LAYER];
