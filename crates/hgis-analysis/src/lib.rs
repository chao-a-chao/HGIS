//! L3 · 分析领域层：矢量、栅格、网络、3D、地统计与空间统计算法。
//!
//! 分层规则：只允许依赖 L0–L2。

/// 本 crate 在分层架构中的层级（L3）。
pub const LAYER: u8 = 3;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_geom::LAYER, hgis_data::LAYER];
