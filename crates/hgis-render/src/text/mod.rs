//! 文字 SDF 图集与渲染（T0036）。
//!
//! 流程：`cosmic-text` 整形排版（[`shaper`]）→ `swash` 光栅化字形轮廓（[`raster`]）→
//! 精确欧氏距离变换生成带外扩的 8-bit SDF（[`sdf`]）→ Shelf 打包进固定容量图集并做 LRU 淘汰/
//! 压缩（[`atlas`]）→ 字形缓存协调光栅化与图集（[`cache`]）→ GPU 以 SDF 采样 +
//! `fwidth` 屏幕空间导数抗锯齿绘制任意旋转/缩放的文字（[`renderer`]）。
//!
//! 关键口径：
//! - 字形按固定基础字号（默认 48px）光栅化一次，渲染时缩放/旋转不重光栅化（SDF 分辨率无关）；
//! - SDF 边缘外扩默认 4px，8-bit 编码 `128 + 127 × d / spread`，轮廓边缘为 128；
//! - 图集固定单页（默认 1024×1024 R8 = 1 MiB），不会随字形数无限增长（图集不爆）；
//! - 中英文混排由 `FontSystem` 系统字体 + 平台回退（macOS: PingFang SC 等）完成。

pub mod atlas;
pub mod cache;
pub mod raster;
pub mod renderer;
pub mod sdf;
pub mod shaper;
#[cfg(test)]
mod tests;

pub use atlas::{AtlasConfig, AtlasStats, GlyphAtlas, GlyphKey, GlyphSlot};
pub use cache::{CacheStats, GlyphCache, GlyphEntry};
pub use raster::{GlyphRasterizer, RasterizedGlyph};
pub use renderer::{GlyphInstance, TextPlacement, TextRenderer, TextStats};
pub use sdf::{SdfBitmap, aa_coverage, smoothstep};
pub use shaper::{ShapedGlyph, TextAlign, TextLayout, TextLine, TextShaper, TextStyle, TextWrap};

/// 默认 SDF 基础光栅字号（像素）。
pub const DEFAULT_SDF_BASE_SIZE: f32 = raster::DEFAULT_BASE_SIZE;
/// 默认 SDF 边缘外扩（像素）。
pub const DEFAULT_SPREAD: f32 = sdf::DEFAULT_SPREAD;
/// 默认图集边长（像素）。
pub const DEFAULT_ATLAS_SIZE: u32 = 1024;
