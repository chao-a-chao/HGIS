//! L3 · 地图领域层：图层、符号、标注、布局、瓦片。
//!
//! 分层规则：只允许依赖 L0–L2。

/// 本 crate 在分层架构中的层级（L3）。
pub const LAYER: u8 = 3;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_geom::LAYER, hgis_data::LAYER];
