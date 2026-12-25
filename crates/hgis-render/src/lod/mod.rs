//! LOD 四叉树几何瓦片（T0034）：瓦片划分、裁剪、简化、后台构建、父子 LOD 回退、LRU 与磁盘缓存。
//!
//! 设计口径见 `docs/24-LOD四叉树几何瓦片口径.md`：
//!
//! - [`quadtree`]：世界范围归一化的四叉树坐标（[`QuadKey`]）、根范围与 `512px` 逻辑瓦片层级；
//! - [`simplify`]：Douglas-Peucker 折线简化与环简化（保形、保闭合）；
//! - [`clip`]：包围盒裁剪折线（Liang-Barsky）与多边形（Sutherland-Hodgman 逐边裁剪，保留洞）；
//! - [`tile`]：单瓦片构建（按瓦片范围筛选要素 → 裁剪 → 简化 → 生成 [`PrimitiveScene`]）；
//! - [`builder`]：后台瓦片构建服务（工作线程池、请求队列、按代次取消过期请求、结果回传）；
//! - [`cache`]：LRU 内存瓦片缓存（按字节计费）与 `.hgislod` 磁盘缓存（魔数/版本/校验和/源指纹失效）；
//! - [`manager`]：LOD 管理器（四叉树遍历、按缩放的细节层级、父子回退、异步构建结果接入、统计）。
//!
//! 坐标约定：瓦片几何在**世界坐标（f64）**中保存（保持精度，不依赖相机缩放），渲染时由
//! [`LodManager::compile`] 投影到屏幕像素并上传 GPU（复用 [`crate::scene::SceneCompiler`] 的符号映射与
//! 批次合并规则）。

pub mod builder;
pub mod cache;
pub mod clip;
pub mod manager;
pub mod quadtree;
pub mod simplify;
pub mod tile;

#[cfg(test)]
mod tests;

pub use builder::{BuildRequest, BuildService, BuildStats, BuiltTile, TileBuilder};
pub use cache::{CachedTile, DiskCache, DiskCacheConfig, DiskCacheStats, TileKey, TileLru};
pub use clip::{clip_line, clip_polygon, clip_ring};
pub use manager::{
    CompiledLod, LodConfig, LodManager, LodStats, TileSlot, TileState, ViewportQuery,
};
pub use quadtree::{DEFAULT_TILE_SIZE, QuadKey, QuadTree, RootBounds};
pub use simplify::{DEFAULT_SIMPLIFY_TOLERANCE, simplify_line, simplify_polygon, simplify_ring};
pub use tile::{
    TileBuildStats, TileError, TileFingerprint, TileGeometry, TileStats, build_tile,
    build_tile_scene,
};

/// 磁盘缓存魔数（`.hgislod`）。
pub const CACHE_MAGIC: [u8; 8] = *b"HGSLOD01";
/// 磁盘缓存格式版本。
pub const CACHE_VERSION: u16 = 1;
