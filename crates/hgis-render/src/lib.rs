//! L3 · 渲染领域层：场景编译、LOD 瓦片、wgpu/Metal 渲染、DisplayList。
//!
//! 分层规则：只允许依赖 L0–L3（同层仅允许 `hgis-render -> hgis-map`）。

/// 本 crate 在分层架构中的层级（L3）。
pub const LAYER: u8 = 3;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
];
