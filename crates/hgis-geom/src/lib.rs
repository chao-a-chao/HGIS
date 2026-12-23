//! L1 · 几何与坐标：坐标、几何、测地、CRS/投影、空间谓词、简化、三角化。
//!
//! 分层规则：只允许依赖 L0 `hgis-core`。

/// 本 crate 在分层架构中的层级（L1）。
pub const LAYER: u8 = 1;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER];
