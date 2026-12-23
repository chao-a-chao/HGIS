//! L5 · 引擎层：Session/Project、命令注册表、Undo/Redo、版本化、事件。
//!
//! 分层规则：只允许依赖 L0–L4。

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
