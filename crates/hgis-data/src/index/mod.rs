//! 空间索引：静态批量 R-tree、bbox 查询、`.hgisindex` 磁盘缓存与指纹失效（T0028）。
//!
//! 读取口径详见 `docs/11-空间索引与磁盘缓存口径.md`：
//! - [`RTree`] 采用 Sort-Tile-Recursive 批量装载（`node_size = 16`），扁平连续节点数组，自顶向下查询；
//! - 构建可由 `(id, Extent)` 条目、`Extent` 数组或 [`FeatureCollection`] 几何外包框完成（跳过空几何）；
//! - `.hgisindex` 缓存由 [`SpatialIndex::open_or_build`] 自动复用/重建，指纹覆盖源文件长度、修改时间、
//!   头部 4 KiB 哈希、要素总数与索引键；任何魔数/版本/校验和/指纹/结构/长度不一致均视为失效并重建。

pub mod cache;
pub mod rtree;
#[cfg(test)]
mod tests;

pub use cache::{
    IndexFingerprint, IndexOptions, SpatialIndex, cache_path_for_source, index_cache_path,
    read_hgisindex, remove_index_cache, write_hgisindex,
};
pub use rtree::{DEFAULT_NODE_SIZE, RTree};
