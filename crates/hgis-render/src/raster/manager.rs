//! 栅格图层与渲染管理器（T0035）：按缩放选层、视口瓦片按需加载、每帧上传预算、
//! CPU/GPU 字节预算淘汰、样式切换只重写 LUT。
//!
//! 一帧的流程（[`RasterManager::render_frame`]）：
//! 1. 移除已不在图层列表中的 GPU 运行时；
//! 2. 逐可见图层：校验样式 → 同步 GPU 运行时（波段/值域/数据版本变化失效瓦片；拉伸/色带变化
//!    只重建 LUT；过滤方式变化重建采样器与绑定组）→ 按相机缩放选层级 → 求视口（含预取）瓦片；
//! 3. 逐瓦片：GPU 命中直接加入绘制列表；未命中则在每帧上传预算内从 CPU 缓存取或按需读取窗口 →
//!    归一化为 RGBA8 → 上传纹理并生成 mipmap；
//! 4. 超出 GPU 预算时淘汰本帧未使用的最久瓦片；
//! 5. 写入四边形顶点缓冲，编码一个渲染通道按图层顺序绘制（每瓦片一次 draw）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hgis_core::{HgisError, Result};
use hgis_data::RasterWindow;

use super::RasterStyle;
use super::renderer::{LayerGpu, RasterRenderer, TileVertex};
use super::source::{RasterLevel, RasterTileSource};
use super::stretch::{ColorRamp, Stretch, StretchLut, ValueRange};
use super::tile::{BandCombination, RasterTileKey, TileImage, TileImageLru};
use crate::camera::Camera;
use crate::scene::LayerId;

/// 默认栅格瓦片边长（像素）。
pub const DEFAULT_TILE_SIZE: u32 = 512;
/// 默认 CPU 解码缓存预算（256 MiB）。
pub const DEFAULT_MEMORY_BUDGET: usize = 256 * 1024 * 1024;
/// 默认 GPU 纹理预算（256 MiB，按 mip 链估算）。
pub const DEFAULT_GPU_BUDGET: usize = 256 * 1024 * 1024;
/// 默认视口外扩预取瓦片数（每边）。
pub const DEFAULT_PREFETCH_TILES: u32 = 1;
/// 默认每帧最多上传/解码瓦片数。
pub const DEFAULT_MAX_UPLOADS_PER_FRAME: usize = 4;

/// 栅格图层：数据源 + 显示样式 + 瓦片边长 + 数据版本。
#[derive(Clone)]
pub struct RasterLayer {
    /// 图层 ID（与矢量图层共用 `LayerId` 命名空间）。
    pub id: LayerId,
    /// 图层名称。
    pub name: String,
    /// 是否可见（不可见图层不加载、不绘制）。
    pub visible: bool,
    /// 显示样式。
    pub style: RasterStyle,
    /// 瓦片数据源。
    pub source: Arc<dyn RasterTileSource>,
    /// 瓦片边长（像素，默认 [`DEFAULT_TILE_SIZE`]）。
    pub tile_size: u32,
    /// 数据版本（变化时失效该图层的瓦片缓存；源内容替换时递增）。
    pub data_version: u64,
}

impl RasterLayer {
    /// 新建栅格图层：默认可见、默认样式（数据类型全域线性拉伸 + 灰度色带）、512px 瓦片。
    pub fn new(id: LayerId, name: impl Into<String>, source: Arc<dyn RasterTileSource>) -> Self {
        let style = RasterStyle::new(source.data_type(), ColorRamp::grayscale());
        Self {
            id,
            name: name.into(),
            visible: true,
            style,
            source,
            tile_size: DEFAULT_TILE_SIZE,
            data_version: 0,
        }
    }

    /// 设置可见性。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 设置显示样式。
    pub fn with_style(mut self, style: RasterStyle) -> Self {
        self.style = style;
        self
    }

    /// 设置瓦片边长（像素，1..=4096）。
    pub fn with_tile_size(mut self, tile_size: u32) -> Self {
        self.tile_size = tile_size;
        self
    }

    /// 设置数据版本。
    pub fn with_data_version(mut self, data_version: u64) -> Self {
        self.data_version = data_version;
        self
    }

    /// 校验图层：瓦片边长、源波段数、样式。
    pub fn validate(&self) -> Result<()> {
        if self.tile_size == 0 || self.tile_size > 4096 {
            return Err(HgisError::InvalidInput(format!(
                "栅格瓦片边长无效: {}（要求 1..=4096）",
                self.tile_size
            )));
        }
        let bands = self.source.bands();
        if bands == 0 {
            return Err(HgisError::InvalidInput(format!(
                "栅格图层 {} 波段数为 0",
                self.id
            )));
        }
        self.style.validate(bands)
    }
}

/// 栅格管理器配置。
#[derive(Debug, Clone)]
pub struct RasterConfig {
    /// CPU 归一化瓦片缓存字节预算。
    pub memory_budget: usize,
    /// GPU 纹理字节预算（按 mip 链估算，约第 0 级的 4/3）。
    pub gpu_budget: usize,
    /// 视口外扩预取瓦片数（每边）。
    pub prefetch_tiles: u32,
    /// 每帧最多上传/解码的瓦片数（超出的留到后续帧，避免单帧卡顿）。
    pub max_uploads_per_frame: usize,
}

impl Default for RasterConfig {
    fn default() -> Self {
        Self {
            memory_budget: DEFAULT_MEMORY_BUDGET,
            gpu_budget: DEFAULT_GPU_BUDGET,
            prefetch_tiles: DEFAULT_PREFETCH_TILES,
            max_uploads_per_frame: DEFAULT_MAX_UPLOADS_PER_FRAME,
        }
    }
}

impl RasterConfig {
    /// 默认配置。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置 CPU 缓存预算（字节）。
    pub fn with_memory_budget(mut self, bytes: usize) -> Self {
        self.memory_budget = bytes;
        self
    }

    /// 设置 GPU 纹理预算（字节）。
    pub fn with_gpu_budget(mut self, bytes: usize) -> Self {
        self.gpu_budget = bytes;
        self
    }

    /// 设置视口外扩预取瓦片数。
    pub fn with_prefetch_tiles(mut self, tiles: u32) -> Self {
        self.prefetch_tiles = tiles;
        self
    }

    /// 设置每帧最多上传瓦片数。
    pub fn with_max_uploads_per_frame(mut self, count: usize) -> Self {
        self.max_uploads_per_frame = count;
        self
    }
}

/// 单图层帧统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterLayerStats {
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 本帧选中的层级下标。
    pub level: usize,
    /// 视口（含预取）相交瓦片数。
    pub tiles: usize,
    /// GPU 已就绪瓦片数。
    pub ready: usize,
    /// 尚未加载/上传的瓦片数（受每帧上传预算限制）。
    pub pending: usize,
    /// 本帧新上传瓦片数。
    pub uploads: usize,
    /// 本帧绘制瓦片数。
    pub drawn: usize,
}

/// 一帧栅格渲染统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RasterStats {
    /// 传入图层数。
    pub layers: usize,
    /// 可见图层数。
    pub visible_layers: usize,
    /// 全部可见图层视口（含预取）相交瓦片数。
    pub tiles: usize,
    /// 已就绪（已绘制）瓦片数。
    pub ready: usize,
    /// 待加载/上传瓦片数。
    pub pending: usize,
    /// 本帧绘制瓦片数。
    pub drawn: usize,
    /// 本帧新上传瓦片数（含 mipmap 生成）。
    pub uploads: usize,
    /// 本帧 draw call 数（每瓦片一次）。
    pub draw_calls: u32,
    /// 累计 LUT 写入次数（初始创建 + 拉伸/色带/值域/波段变化）。
    pub lut_updates: u64,
    /// CPU 缓存条目数。
    pub cpu_cache_tiles: usize,
    /// CPU 缓存已用字节数。
    pub cpu_cache_bytes: usize,
    /// GPU 瓦片数。
    pub gpu_tiles: usize,
    /// GPU 纹理估算字节数（含 mip 链）。
    pub gpu_bytes: usize,
    /// 每图层统计。
    pub per_layer: Vec<RasterLayerStats>,
}

/// 样式变化检测键：影响瓦片纹理内容的字段（波段/值域/数据版本）与只影响 LUT 的字段
/// （拉伸/色带/颜色表）分开判断；不透明度与过滤方式不在此列。
#[derive(Debug, Clone, PartialEq)]
struct StyleKey {
    bands: BandCombination,
    value_range: ValueRange,
    stretch: Stretch,
    ramp: ColorRamp,
    color_table: Option<StretchLut>,
    data_version: u64,
}

impl StyleKey {
    fn from_layer(layer: &RasterLayer) -> Self {
        Self {
            bands: layer.style.bands,
            value_range: layer.style.value_range,
            stretch: layer.style.stretch,
            ramp: layer.style.ramp.clone(),
            color_table: layer.style.color_table.clone(),
            data_version: layer.data_version,
        }
    }

    /// 是否改变瓦片纹理内容（需失效瓦片缓存重新归一化/上传）。
    fn affects_tiles(&self, other: &Self) -> bool {
        self.bands != other.bands
            || self.value_range != other.value_range
            || self.data_version != other.data_version
    }

    /// 是否只影响 LUT（拉伸/色带/颜色表变化）。
    fn affects_lut(&self, other: &Self) -> bool {
        self.stretch != other.stretch
            || self.ramp != other.ramp
            || self.color_table != other.color_table
    }
}

/// 单图层 GPU 运行时。
struct LayerRuntime {
    gpu: LayerGpu,
    style_key: StyleKey,
    levels: Vec<RasterLevel>,
    level: usize,
}

/// 栅格渲染管理器：持有 CPU 瓦片缓存与各图层 GPU 运行时，按帧按需加载并绘制。
pub struct RasterManager {
    config: RasterConfig,
    cpu_cache: TileImageLru,
    runtimes: HashMap<LayerId, LayerRuntime>,
    frame: u64,
    lut_updates: u64,
}

impl RasterManager {
    /// 按配置新建管理器。
    pub fn new(config: RasterConfig) -> Self {
        let cpu_cache = TileImageLru::new(config.memory_budget);
        Self {
            config,
            cpu_cache,
            runtimes: HashMap::new(),
            frame: 0,
            lut_updates: 0,
        }
    }

    /// 当前配置。
    pub fn config(&self) -> &RasterConfig {
        &self.config
    }

    /// CPU 归一化瓦片缓存。
    pub fn cpu_cache(&self) -> &TileImageLru {
        &self.cpu_cache
    }

    /// 累计 LUT 写入次数。
    pub fn lut_updates(&self) -> u64 {
        self.lut_updates
    }

    /// 清空 CPU 缓存与全部 GPU 运行时（下一帧重新按需加载）。
    pub fn clear_caches(&mut self) {
        self.cpu_cache.clear();
        self.runtimes.clear();
    }

    /// 失效单个图层：移除其 CPU 缓存条目与 GPU 运行时。
    pub fn invalidate_layer(&mut self, layer_id: LayerId) {
        self.cpu_cache.remove_layer(layer_id);
        self.runtimes.remove(&layer_id);
    }

    /// 渲染一帧：按需加载瓦片、生成 mipmap 并编码绘制到 `target`。
    ///
    /// - `clear` 为 `Some` 时在渲染通道开头清屏，`None` 时保留目标已有内容（用于与矢量叠加）；
    /// - 新上传瓦片的 mipmap 生成通道编码在同一个 `encoder` 中、位于主通道之前；
    /// - 返回本帧 [`RasterStats`]（含按需加载/上传/绘制计数）。
    #[allow(clippy::too_many_arguments)]
    pub fn render_frame(
        &mut self,
        renderer: &mut RasterRenderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        viewport: (u32, u32),
        clear: Option<wgpu::Color>,
        layers: &[RasterLayer],
        camera: &Camera,
    ) -> Result<RasterStats> {
        self.frame += 1;
        let frame = self.frame;
        let Self {
            config,
            cpu_cache,
            runtimes,
            lut_updates,
            ..
        } = self;

        let present: HashSet<LayerId> = layers.iter().map(|layer| layer.id).collect();
        runtimes.retain(|layer_id, _| present.contains(layer_id));

        let mut stats = RasterStats {
            layers: layers.len(),
            ..RasterStats::default()
        };
        let mut per_layer: Vec<RasterLayerStats> = Vec::new();
        let mut uploads_left = config.max_uploads_per_frame;
        let mut vertices: Vec<TileVertex> = Vec::new();
        let mut draws: Vec<(LayerId, RasterTileKey, u32)> = Vec::new();

        for layer in layers {
            if !layer.visible {
                continue;
            }
            layer.validate()?;
            let new_key = StyleKey::from_layer(layer);

            let runtime = match runtimes.get_mut(&layer.id) {
                Some(runtime) => {
                    if runtime.style_key.affects_tiles(&new_key) {
                        runtime.gpu.tiles.clear();
                        cpu_cache.remove_layer(layer.id);
                        let lut = layer.style.build_lut();
                        renderer.write_lut(queue, &mut runtime.gpu, &lut);
                        *lut_updates += 1;
                    } else if runtime.style_key.affects_lut(&new_key) {
                        let lut = layer.style.build_lut();
                        renderer.write_lut(queue, &mut runtime.gpu, &lut);
                        *lut_updates += 1;
                    }
                    renderer.rebuild_sampler(device, &mut runtime.gpu, &layer.style);
                    runtime.style_key = new_key;
                    runtime
                }
                None => {
                    let levels = collect_levels(layer.source.as_ref())?;
                    let lut = layer.style.build_lut();
                    let gpu = renderer.create_layer(device, queue, &layer.style, &lut);
                    *lut_updates += 1;
                    runtimes.insert(
                        layer.id,
                        LayerRuntime {
                            gpu,
                            style_key: new_key,
                            levels,
                            level: 0,
                        },
                    );
                    runtimes.get_mut(&layer.id).expect("刚插入的运行时")
                }
            };

            let level_index = select_level(&runtime.levels, camera.scale());
            runtime.level = level_index;
            let level = runtime.levels[level_index].clone();
            let tile_size = layer.tile_size;
            let cols = level.width.div_ceil(tile_size).max(1);
            let rows = level.height.div_ceil(tile_size).max(1);
            let (tx_start, tx_end, ty_start, ty_end) =
                visible_tile_range(&level, tile_size, cols, rows, camera, config.prefetch_tiles);

            // 每帧写入图层参数（视口尺寸/模式/不透明度）。
            renderer.write_params(queue, &runtime.gpu, viewport, &layer.style);

            let mut layer_stats = RasterLayerStats {
                layer_id: layer.id,
                level: level_index,
                tiles: 0,
                ready: 0,
                pending: 0,
                uploads: 0,
                drawn: 0,
            };
            stats.visible_layers += 1;

            for ty in ty_start..ty_end {
                for tx in tx_start..tx_end {
                    let key = RasterTileKey::new(layer.id, level_index, tx, ty);
                    layer_stats.tiles += 1;
                    stats.tiles += 1;

                    if let Some(tile) = runtime.gpu.tiles.get_mut(&key) {
                        tile.last_used = frame;
                        layer_stats.ready += 1;
                        stats.ready += 1;
                    } else if uploads_left > 0 {
                        let px0 = tx * tile_size;
                        let py0 = ty * tile_size;
                        let width = tile_size.min(level.width - px0);
                        let height = tile_size.min(level.height - py0);
                        let image = match cpu_cache.get(key) {
                            Some(image) => image,
                            None => {
                                let tile = layer.source.read_window(
                                    level_index,
                                    RasterWindow::new(px0, py0, width, height),
                                )?;
                                if tile.is_empty() {
                                    layer_stats.pending += 1;
                                    stats.pending += 1;
                                    continue;
                                }
                                let image = Arc::new(TileImage::from_raster_tile(
                                    &tile,
                                    layer.style.bands,
                                    layer.style.value_range,
                                )?);
                                cpu_cache.insert(key, Arc::clone(&image));
                                image
                            }
                        };
                        let mut gpu_tile =
                            renderer.upload_tile(device, queue, encoder, &runtime.gpu, &image)?;
                        gpu_tile.last_used = frame;
                        runtime.gpu.tiles.insert(key, gpu_tile);
                        uploads_left -= 1;
                        layer_stats.uploads += 1;
                        stats.uploads += 1;
                        layer_stats.ready += 1;
                        stats.ready += 1;
                    } else {
                        layer_stats.pending += 1;
                        stats.pending += 1;
                        continue;
                    }

                    let px0 = f64::from(tx * tile_size);
                    let py0 = f64::from(ty * tile_size);
                    let width = f64::from(tile_size.min(level.width - tx * tile_size));
                    let height = f64::from(tile_size.min(level.height - ty * tile_size));
                    push_tile_quad(&level, px0, py0, width, height, camera, &mut vertices);
                    let first_vertex = (vertices.len() - 4) as u32;
                    draws.push((layer.id, key, first_vertex));
                    layer_stats.drawn += 1;
                    stats.drawn += 1;
                }
            }
            per_layer.push(layer_stats);
        }

        // GPU 预算淘汰：淘汰本帧未使用的最久瓦片（本帧已绘制瓦片受保护）。
        let mut gpu_bytes: usize = runtimes
            .values()
            .flat_map(|runtime| runtime.gpu.tiles.values())
            .map(|tile| tile.bytes)
            .sum();
        while gpu_bytes > config.gpu_budget {
            let victim = runtimes
                .iter()
                .flat_map(|(layer_id, runtime)| {
                    runtime
                        .gpu
                        .tiles
                        .iter()
                        .filter(|(_, tile)| tile.last_used < frame)
                        .map(move |(key, tile)| (*layer_id, *key, tile.last_used, tile.bytes))
                })
                .min_by_key(|(_, _, last_used, _)| *last_used);
            let Some((layer_id, key, _, bytes)) = victim else {
                break;
            };
            let Some(runtime) = runtimes.get_mut(&layer_id) else {
                break;
            };
            if runtime.gpu.tiles.remove(&key).is_some() {
                gpu_bytes = gpu_bytes.saturating_sub(bytes);
            }
        }

        renderer.write_vertices(device, queue, &vertices);
        let renderer_ref: &RasterRenderer = renderer;
        let mut pass = renderer_ref.begin_pass(encoder, target, clear);
        for (layer_id, key, first_vertex) in &draws {
            let Some(runtime) = runtimes.get(layer_id) else {
                continue;
            };
            let Some(tile) = runtime.gpu.tiles.get(key) else {
                continue;
            };
            renderer_ref.draw_tile(&mut pass, tile, *first_vertex);
        }
        drop(pass);

        stats.draw_calls = draws.len() as u32;
        stats.lut_updates = *lut_updates;
        stats.cpu_cache_tiles = cpu_cache.len();
        stats.cpu_cache_bytes = cpu_cache.used_bytes();
        stats.gpu_tiles = runtimes
            .values()
            .map(|runtime| runtime.gpu.tiles.len())
            .sum();
        stats.gpu_bytes = gpu_bytes;
        stats.per_layer = per_layer;
        Ok(stats)
    }
}

/// 收集并校验数据源层级元数据。
fn collect_levels(source: &dyn RasterTileSource) -> Result<Vec<RasterLevel>> {
    let count = source.level_count();
    if count == 0 {
        return Err(HgisError::InvalidInput("栅格源层级数为 0".to_string()));
    }
    let mut levels = Vec::with_capacity(count);
    for index in 0..count {
        let Some(level) = source.level(index) else {
            return Err(HgisError::InvalidInput(format!(
                "栅格层级 {index} 缺少元数据"
            )));
        };
        if level.width == 0
            || level.height == 0
            || level.extent.width() <= 0.0
            || level.extent.height() <= 0.0
            || !level.scale.is_finite()
            || level.scale <= 0.0
        {
            return Err(HgisError::InvalidInput(format!(
                "栅格层级 {index} 元数据无效: {}×{}",
                level.width, level.height
            )));
        }
        levels.push(level);
    }
    Ok(levels)
}

/// 按相机缩放选择层级：在 `scale >= need`（分辨率足够）的层级中取 `scale` 最小者（最粗但够用）；
/// 都不满足（放大超过基础层）时取 `scale` 最大者（基础层）。
pub(crate) fn select_level(levels: &[RasterLevel], camera_scale: f64) -> usize {
    let Some(base) = levels.first() else {
        return 0;
    };
    let (extent_w, extent_h) = (base.extent.width(), base.extent.height());
    if extent_w <= 0.0 || extent_h <= 0.0 {
        return 0;
    }
    let base_px_per_world =
        (f64::from(base.width) / extent_w).max(f64::from(base.height) / extent_h);
    let need = base_px_per_world * camera_scale;
    let mut best: Option<(usize, f64)> = None;
    for (index, level) in levels.iter().enumerate() {
        if level.scale + 1e-9 >= need && best.is_none_or(|(_, scale)| level.scale < scale) {
            best = Some((index, level.scale));
        }
    }
    best.map(|(index, _)| index).unwrap_or_else(|| {
        levels
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1.scale
                    .partial_cmp(&b.1.scale)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(index, _)| index)
            .unwrap_or(0)
    })
}

/// 视口（外扩 `prefetch` 个瓦片）相交的瓦片范围 `(tx_start, tx_end, ty_start, ty_end)`（右/下开区间）。
pub(crate) fn visible_tile_range(
    level: &RasterLevel,
    tile_size: u32,
    cols: u32,
    rows: u32,
    camera: &Camera,
    prefetch: u32,
) -> (u32, u32, u32, u32) {
    let Some(extent) = camera.visible_extent() else {
        return (0, 0, 0, 0);
    };
    let (left, top) = level.world_to_pixel(extent.min_x, extent.max_y);
    let (right, bottom) = level.world_to_pixel(extent.max_x, extent.min_y);
    let tile = f64::from(tile_size);
    let margin = f64::from(prefetch) * tile;
    let clamp = |value: f64, max: u32| -> u32 { value.clamp(0.0, f64::from(max)) as u32 };
    let tx_start = clamp(((left - margin) / tile).floor(), cols);
    let tx_end = clamp(((right + margin) / tile).ceil(), cols);
    let ty_start = clamp(((top - margin) / tile).floor(), rows);
    let ty_end = clamp(((bottom + margin) / tile).ceil(), rows);
    if tx_start >= tx_end || ty_start >= ty_end {
        return (0, 0, 0, 0);
    }
    (tx_start, tx_end, ty_start, ty_end)
}

/// 追加一个瓦片四边形（左上/右上/左下/右下，三角带；UV 对应纹理 0/1）。
pub(crate) fn push_tile_quad(
    level: &RasterLevel,
    px0: f64,
    py0: f64,
    width: f64,
    height: f64,
    camera: &Camera,
    out: &mut Vec<TileVertex>,
) {
    let world = level.pixel_rect_extent(px0, py0, px0 + width, py0 + height);
    let corners = [
        (world.min_x, world.max_y),
        (world.max_x, world.max_y),
        (world.min_x, world.min_y),
        (world.max_x, world.min_y),
    ];
    let uvs = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    for ((world_x, world_y), uv) in corners.into_iter().zip(uvs) {
        let (screen_x, screen_y) = camera.world_to_screen(world_x, world_y);
        out.push(TileVertex {
            position: [screen_x as f32, screen_y as f32],
            uv,
        });
    }
}
