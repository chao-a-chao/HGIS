//! L6 · Python 绑定：内嵌 CPython、hgis API、arcpy 兼容层（T2070 起实现）。
//!
//! 分层规则：只允许依赖 L0–L5。

/// 本 crate 在分层架构中的层级（L6）。
pub const LAYER: u8 = 6;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_gp::LAYER, hgis_engine::LAYER];
