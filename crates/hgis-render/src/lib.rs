//! L3 · 渲染领域层：场景编译、LOD 瓦片、wgpu/Metal 渲染、DisplayList。
//!
//! 分层规则：只允许依赖 L0–L3（同层仅允许 `hgis-render -> hgis-map`）。
//!
//! 模块：
//! - [`canvas`]：wgpu/Metal 画布（`CAMetalLayer` 表面、清屏呈现、尺寸/DPI 变化、帧统计、场景帧渲染）；
//! - [`stats`]：不依赖 GPU 的帧率计时器与统计快照；
//! - [`camera`]：地图相机（平移/缩放/旋转、坐标变换、origin rebasing、视口范围与比例尺）；
//! - [`primitives`]：基础图元绘制（实例化点、GPU 线扩展、earcut 面带洞、解析 AA）；
//! - [`scene`]：场景编译（图层 → 符号 → 绘制批次，可见性/范围过滤、批次合并与编译缓存）。
//! - [`lod`]：LOD 四叉树几何瓦片（划分/裁剪/简化、后台构建、父子回退、LRU 与磁盘缓存）；
//! - [`raster`]：栅格渲染（瓦片纹理上传与 mipmap、拉伸 LUT、波段组合占位、按需加载与缓存预算）；
//! - [`text`]：文字 SDF 图集（cosmic-text 整形、swash 光栅化、SDF 生成、字形图集缓存与旋转/缩放渲染）；
//! - [`schedule`]：渲染调度（脏标记、按需渲染、帧预算/降级、后台预取预测与队列、性能 HUD 数据）。

pub mod camera;
pub mod canvas;
pub mod lod;
pub mod primitives;
pub mod raster;
pub mod scene;
pub mod schedule;
pub mod stats;
pub mod text;

pub use camera::{Camera, MAX_SCALE, METERS_PER_INCH, MIN_SCALE};
pub use canvas::{
    CanvasRenderer, DEFAULT_CLEAR_COLOR, SurfaceInfo, physical_size, validate_clear_color,
};
pub use primitives::{PreparedPrimitives, PrimitiveRenderer, PrimitiveScene};
pub use scene::{
    CompiledScene, DEFAULT_CULL_MARGIN, DataVersion, Layer, LayerId, LayerSymbol, LineSymbol,
    PointSymbol, PolygonSymbol, PrimitiveCounts, SceneBatch, SceneCache, SceneCacheStats,
    SceneCompiler, SceneStats,
};
pub use schedule::{
    DegradeAction, DirtyFlags, DirtyReason, FrameBudget, FrameBudgetState, FrameDecision,
    FrameOutcome, HudInputs, HudSnapshot, PrefetchPlan, PrefetchQueue, PrefetchResult,
    PrefetchStats, RenderMode, RenderScheduler, SchedulerConfig, SchedulerStats, ViewportPredictor,
    VramCategory, VramTracker, VramUsage,
};
pub use stats::{FPS_WINDOW, FpsMeter, FrameStats, FrameTiming};
pub use text::{
    GlyphAtlas, GlyphCache, GlyphKey, TextLayout, TextPlacement, TextRenderer, TextShaper,
    TextStyle,
};

/// 本 crate 在分层架构中的层级（L3）。
pub const LAYER: u8 = 3;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
];
