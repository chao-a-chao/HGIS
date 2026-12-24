//! 基础图元绘制（T0032）：实例化点、GPU 线扩展（join/cap/虚线参数占位）、earcut 面带洞、解析 AA。
//!
//! 模块划分：
//! - [`geometry`]：CPU 侧图元模型、面三角化（`earcutr`）与线几何实例构建（纯计算，可单测）；
//! - [`renderer`]：wgpu 管线与 GPU 缓冲准备/绘制（[`PrimitiveRenderer`] / [`PreparedPrimitives`]）；
//! - `shaders.wgsl`：四组 WGSL 入口（点/线段/连接/面），统一以像素坐标输入并在片段着色器做解析 AA。
//!
//! 坐标与颜色约定见 [`geometry`] 模块文档；颜色为非预乘 RGBA（0..=1），使用
//! [`wgpu::BlendState::ALPHA_BLENDING`] 混合。
//!
//! ```no_run
//! use hgis_render::primitives::{LineStyle, PrimitiveScene};
//!
//! # fn demo() -> hgis_core::Result<()> {
//! let mut scene = PrimitiveScene::new();
//! scene.push_point(hgis_render::primitives::PointInstance::new(
//!     [100.0, 80.0],
//!     6.0,
//!     [1.0, 0.0, 0.0, 1.0],
//! )?)?;
//! scene.push_line(
//!     vec![[10.0, 10.0], [100.0, 60.0]],
//!     LineStyle::new(2.0, [0.0, 0.0, 1.0, 1.0])?,
//! )?;
//! # Ok(())
//! # }
//! ```

pub mod geometry;
pub mod renderer;

#[cfg(test)]
mod tests;

pub use geometry::{
    COLLINEAR_EPS, DashPattern, FAR_EDGE_DIST, JoinInstance, LineCap, LineGeometry, LineJoin,
    LineStrip, LineStyle, MIN_SEGMENT_LEN, PointInstance, PolygonMesh, PolygonShape, PolygonVertex,
    PrimitiveScene, SegmentInstance, append_line, build_line_geometry, polygon_vertices,
    triangulate_polygon,
};
pub use renderer::{PreparedPrimitives, PrimitiveRenderer};
