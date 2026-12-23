//! L6 · 桥接层：UniFFI 导出（Swift 绑定）、命令总线适配、事件流。
//!
//! 分层规则：只允许依赖 L0–L5；不做业务逻辑。

/// 本 crate 在分层架构中的层级（L6）。
pub const LAYER: u8 = 6;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
    hgis_render::LAYER,
    hgis_engine::LAYER,
];
