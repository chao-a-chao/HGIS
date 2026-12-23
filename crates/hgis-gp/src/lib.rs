//! L4 · 地理处理：ToolDef 注册表、参数系统、执行引擎、ModelBuilder。
//!
//! 分层规则：只允许依赖 L0–L3。

/// 本 crate 在分层架构中的层级（L4）。
pub const LAYER: u8 = 4;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
    hgis_analysis::LAYER,
];
