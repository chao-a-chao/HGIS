//! LOD 管理器：四叉树遍历（视口 → 相交瓦片）、按缩放的细节层级、父子回退、后台构建结果接入、
//! LRU 内存缓存 + 磁盘缓存、屏幕空间图元编译（批次合并后上传 GPU）。
//!
//! 典型帧流程（见 [`LodManager::update`] / [`LodManager::compile`]）：
//!
//! 1. `update(layers, camera)`：按相机缩放确定目标层级，查询与视口（外扩 `prefetch` 层）相交的瓦片；
//!    命中内存/磁盘缓存直接使用；未命中则把**祖先链**（最近一级已在缓存/已请求的祖先）排入待绘制队列
//!    并向后台上交构建请求（带代次，重复请求去重）；取走后台已完成结果写入缓存；
//! 2. `compile(device, layers, camera)`：为每个待绘制瓦片按图层符号生成屏幕空间图元，按管线顺序合并批次
//!    上传 GPU（隐藏图层跳过；瓦片缺失时用最近祖先/缓存中的粗级瓦片回退），返回 [`CompiledLod`]。
//!
//! 坐标：瓦片几何为世界坐标 `f64`；投影在编译阶段完成（世界 → 屏幕像素），与 [`crate::scene`] 同一符号口径。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use hgis_core::{HgisError, Result};
use hgis_geom::{Extent, Geometry};

use crate::camera::Camera;
use crate::lod::builder::BuildService;
use crate::lod::cache::{DiskCache, DiskCacheConfig, TileKey, TileLru};
use crate::lod::quadtree::{QuadKey, RootBounds};
use crate::lod::tile::{TileData, TileFingerprint, geometry_bytes, tile_scene};
use crate::primitives::renderer::GpuBuffers;
use crate::primitives::{PreparedPrimitives, PrimitiveScene};
use crate::scene::{Layer, LayerId, LayerSymbol, PrimitiveCounts, SceneBatch, SceneStats};

/// LOD 管理器配置。
#[derive(Debug, Clone)]
pub struct LodConfig {
    /// 根范围（世界范围 + 瓦片边长 + 最大层级）。
    pub root: RootBounds,
    /// 内存 LRU 预算（字节）。
    pub memory_budget_bytes: usize,
    /// 磁盘缓存目录与配额（`None` 不启用磁盘缓存）。
    pub disk: Option<DiskCacheConfig>,
    /// 后台构建线程数。
    pub workers: usize,
    /// 每个瓦片的最大请求数（防止视口极大时请求爆炸；0 不限制）。
    pub max_requests_per_frame: usize,
    /// 屏幕空间简化容差（像素；按当前相机换算为世界单位）。
    pub simplify_pixels: f64,
    /// 视口外扩（以当前层级瓦片为单位，用于预取相邻瓦片；0 不预取）。
    pub prefetch: u32,
}

impl LodConfig {
    /// 以根范围创建默认配置：内存 256MB、无磁盘缓存、4 个后台线程、每帧最多 64 个请求、0.25px 简化。
    pub fn new(root: RootBounds) -> Self {
        Self {
            root,
            memory_budget_bytes: 256 * 1024 * 1024,
            disk: None,
            workers: 4,
            max_requests_per_frame: 64,
            simplify_pixels: crate::lod::simplify::DEFAULT_SIMPLIFY_TOLERANCE,
            prefetch: 0,
        }
    }

    /// 设置内存预算。
    pub fn with_memory_budget(mut self, bytes: usize) -> Self {
        self.memory_budget_bytes = bytes;
        self
    }

    /// 启用磁盘缓存（目录 + 字节配额）。
    pub fn with_disk_cache(mut self, config: DiskCacheConfig) -> Self {
        self.disk = Some(config);
        self
    }

    /// 设置后台线程数。
    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = workers;
        self
    }

    /// 设置每帧最大请求数。
    pub fn with_max_requests_per_frame(mut self, max: usize) -> Self {
        self.max_requests_per_frame = max;
        self
    }

    /// 设置简化容差（像素）。
    pub fn with_simplify_pixels(mut self, pixels: f64) -> Self {
        self.simplify_pixels = pixels;
        self
    }

    /// 设置预取外扩（瓦片数）。
    pub fn with_prefetch(mut self, tiles: u32) -> Self {
        self.prefetch = tiles;
        self
    }
}

/// 瓦片状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    /// 内存/磁盘缓存命中。
    Ready,
    /// 后台构建中。
    Pending,
    /// 当前帧使用祖先/粗级瓦片回退。
    Fallback,
    /// 暂无数据（连祖先都不可用）。
    Missing,
}

/// 待绘制瓦片槽位。
#[derive(Debug, Clone, PartialEq)]
pub struct TileSlot {
    /// 目标瓦片键。
    pub key: QuadKey,
    /// 状态。
    pub state: TileState,
    /// 实际用于绘制的瓦片键（回退时为祖先键；`Missing` 为 `None`）。
    pub source: Option<QuadKey>,
    /// 是否来自内存 LRU（`false` 表示来自磁盘缓存或本帧新接入）。
    pub from_memory: bool,
}

/// 视口查询结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewportQuery {
    /// 目标层级。
    pub level: u32,
    /// 与视口相交的瓦片（按行优先）。
    pub tiles: Vec<QuadKey>,
    /// 视口外扩预取瓦片（`prefetch > 0` 时非空）。
    pub prefetch: Vec<QuadKey>,
}

/// LOD 统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LodStats {
    /// 本帧目标层级。
    pub level: u32,
    /// 本帧待绘制瓦片数。
    pub tiles: usize,
    /// 其中缓存命中（内存或磁盘）。
    pub ready: usize,
    /// 其中后台构建中（以回退瓦片占位）。
    pub pending: usize,
    /// 其中使用祖先回退的瓦片数（含 `pending` 与 `missing`）。
    pub fallbacks: usize,
    /// 其中完全缺失（无可用祖先）的瓦片数。
    pub missing: usize,
    /// 本帧新接入的后台结果数。
    pub adopted: usize,
    /// 本帧新提交的后台请求数。
    pub requested: usize,
    /// 内存 LRU 占用字节。
    pub memory_bytes: usize,
    /// 内存 LRU 条目数。
    pub memory_tiles: usize,
    /// 内存 LRU 命中次数（累计）。
    pub memory_hits: u64,
    /// 内存 LRU 淘汰次数（累计）。
    pub memory_evictions: u64,
    /// 磁盘缓存命中次数（累计）。
    pub disk_hits: u64,
    /// 磁盘缓存损坏次数（累计）。
    pub disk_corrupt: u64,
}

/// 编译后的 LOD 场景：按图层顺序排列的批次（每批次合并同管线顺序的连续瓦片/图层）。
#[derive(Debug)]
pub struct CompiledLod {
    batches: Vec<SceneBatch>,
    stats: SceneStats,
    tiles: Vec<TileSlot>,
    level: u32,
    lod_stats: LodStats,
}

impl CompiledLod {
    /// 空场景。
    pub fn empty(level: u32, tiles: Vec<TileSlot>) -> Self {
        Self {
            batches: Vec::new(),
            stats: SceneStats::default(),
            tiles,
            level,
            lod_stats: LodStats::default(),
        }
    }

    /// 本帧 LOD 统计（缓存命中/回退/请求/内存与磁盘命中）。
    pub fn lod_stats(&self) -> &LodStats {
        &self.lod_stats
    }

    /// 是否没有任何可绘制批次。
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// 全部批次（按绘制顺序）。
    pub fn batches(&self) -> &[SceneBatch] {
        &self.batches
    }

    /// 编译统计（`features` 为实际绘制的瓦片几何部件数，`counts` 为 GPU 图元数）。
    pub fn stats(&self) -> &SceneStats {
        &self.stats
    }

    /// 总 draw call 数。
    pub fn draw_calls(&self) -> u32 {
        self.stats.draw_calls
    }

    /// 本帧待绘制瓦片槽位（含回退信息）。
    pub fn tiles(&self) -> &[TileSlot] {
        &self.tiles
    }

    /// 本帧目标层级。
    pub fn level(&self) -> u32 {
        self.level
    }

    /// 在已开启的渲染通道中按批次顺序绘制全部图元（调用方需已设置视口 uniform）。
    pub fn draw<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        renderer: &'a crate::primitives::PrimitiveRenderer,
    ) {
        for batch in &self.batches {
            batch.prepared().draw(pass, renderer);
        }
    }
}

/// 图层运行期状态（缓存代次、请求去重、要素共享）。
struct LayerRuntime {
    generation: u64,
    source: String,
    features: Arc<Vec<Geometry>>,
    /// 已提交后台构建的瓦片 → 请求序号（结果接入或取消后移除）。
    requested: HashMap<QuadKey, u64>,
}

/// LOD 管理器：持有配置、LRU、磁盘缓存、后台构建服务与各图层的运行期状态。
pub struct LodManager {
    config: LodConfig,
    lru: TileLru,
    disk: Option<DiskCache>,
    service: BuildService,
    runtime: HashMap<LayerId, LayerRuntime>,
    /// 后台请求序号（对应 `BuildRequest::generation`；数据版本变化时整体递增以作废旧结果）。
    request_serial: u64,
    /// 跨帧复用的 GPU 顶点缓冲环形池（避免每帧重建百万级实例缓冲）。
    gpu_buffers: GpuBuffers,
}

impl std::fmt::Debug for LodManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LodManager")
            .field("config", &self.config)
            .field("lru", &self.lru)
            .finish_non_exhaustive()
    }
}

impl LodManager {
    /// 创建 LOD 管理器（启动后台构建线程；启用磁盘缓存时校验目录）。
    pub fn new(config: LodConfig) -> Result<Self> {
        if !config.simplify_pixels.is_finite() || config.simplify_pixels < 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "简化容差必须有限且 ≥ 0，实际 {}",
                config.simplify_pixels
            )));
        }
        let disk = match &config.disk {
            Some(disk_config) => Some(DiskCache::new(disk_config.clone())?),
            None => None,
        };
        let lru = TileLru::new(config.memory_budget_bytes);
        let service = BuildService::new(config.root, config.workers);
        Ok(Self {
            config,
            lru,
            disk,
            service,
            runtime: HashMap::new(),
            request_serial: 0,
            gpu_buffers: GpuBuffers::new(),
        })
    }

    /// 配置。
    pub fn config(&self) -> &LodConfig {
        &self.config
    }

    /// 根范围。
    pub fn root(&self) -> &RootBounds {
        &self.config.root
    }

    /// 内存 LRU 只读访问。
    pub fn lru(&self) -> &TileLru {
        &self.lru
    }

    /// 磁盘缓存只读访问。
    pub fn disk(&self) -> Option<&DiskCache> {
        self.disk.as_ref()
    }

    /// 后台构建服务统计。
    pub fn service_stats(&self) -> crate::lod::builder::BuildStats {
        self.service.stats()
    }

    /// 清空内存与磁盘缓存。
    pub fn clear_caches(&mut self) -> Result<()> {
        self.lru.clear();
        if let Some(disk) = &self.disk {
            disk.clear()?;
        }
        Ok(())
    }

    /// 计算当前相机的目标层级、视口相交瓦片与预取瓦片。
    pub fn query(&self, camera: &Camera) -> ViewportQuery {
        let root = &self.config.root;
        let level = root.level_for_camera(camera);
        let Some(visible) = camera.visible_extent() else {
            return ViewportQuery {
                level,
                ..ViewportQuery::default()
            };
        };
        // 视口外扩（世界单位）= 预取瓦片数 × 当前层级瓦片边长
        let tile_side = root.tile_side(level);
        let pad = f64::from(self.config.prefetch) * tile_side;
        let visible_tiles = root.keys_intersecting(
            level,
            &Extent::new(
                visible.min_x - pad,
                visible.min_y - pad,
                visible.max_x + pad,
                visible.max_y + pad,
            )
            .expect("外扩范围有限"),
        );
        // 预取：视口相交瓦片的相邻一圈（不重复）
        let mut prefetch = Vec::new();
        if self.config.prefetch > 0 {
            let n = 1u32 << level;
            let visible_set: HashSet<QuadKey> = visible_tiles.iter().copied().collect();
            let mut seen = HashSet::new();
            for key in &visible_tiles {
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let nx = key.x as i64 + dx;
                        let ny = key.y as i64 + dy;
                        if nx < 0 || ny < 0 || nx >= i64::from(n) || ny >= i64::from(n) {
                            continue;
                        }
                        let neighbor = QuadKey {
                            level,
                            x: nx as u32,
                            y: ny as u32,
                        };
                        if visible_set.contains(&neighbor) || !seen.insert(neighbor) {
                            continue;
                        }
                        prefetch.push(neighbor);
                    }
                }
            }
        }
        ViewportQuery {
            level,
            tiles: visible_tiles,
            prefetch,
        }
    }

    /// 从内存 LRU 或磁盘读取瓦片；`None` 表示未命中（磁盘损坏也会回退为未命中）。
    ///
    /// 返回 `Arc<TileData>`（LRU 命中直接共享，不复制瓦片几何）；第二项表示是否命中内存 LRU
    /// （`false` 表示来自磁盘缓存）。
    fn read_cached(
        &mut self,
        layer_id: LayerId,
        fingerprint: &TileFingerprint,
        key: QuadKey,
    ) -> Option<(Arc<TileData>, bool)> {
        if let Some(data) = self.lru.get(TileKey::new(layer_id, key)) {
            return Some((data, true));
        }
        let disk = self.disk.as_ref()?;
        match disk.read(fingerprint, key) {
            Ok(data) => {
                let bytes = geometry_bytes(&data.geometry);
                let data = Arc::new(data);
                self.lru
                    .insert(TileKey::new(layer_id, key), (*data).clone(), bytes);
                Some((data, false))
            }
            Err(_) => None,
        }
    }

    /// 把后台已完成的结果接入缓存（返回接入数量）。过期代次/未知图层的结果丢弃。
    fn adopt_results(&mut self, layers: &[Layer]) -> usize {
        let mut adopted = 0;
        while let Some(tile) = self.service.try_recv() {
            let Some(runtime) = self.runtime.get_mut(&tile.layer_id) else {
                self.service.note_cancelled();
                continue;
            };
            // 只有与当前数据版本及最近一次请求序号一致的结果才接入
            let Some(&serial) = runtime.requested.get(&tile.key) else {
                self.service.note_cancelled();
                continue;
            };
            if serial != tile.generation || !layers.iter().any(|layer| layer.id == tile.layer_id) {
                self.service.note_cancelled();
                continue;
            }
            runtime.requested.remove(&tile.key);
            let fingerprint = TileFingerprint::new(
                runtime.source.clone(),
                runtime.generation,
                self.config.root,
                tile.simplify_tolerance,
            );
            self.lru.insert(
                TileKey::new(tile.layer_id, tile.key),
                tile.data.clone(),
                tile.bytes,
            );
            if let Some(disk) = &self.disk {
                // 磁盘写入失败不致命：下一次读取会重新构建
                let _ = disk.write(&fingerprint, tile.key, &tile.data);
            }
            adopted += 1;
        }
        adopted
    }

    /// 作废所有后台请求（递增请求序号并清空已请求表；旧代次结果接入时被丢弃）。
    fn invalidate_requests(&mut self) {
        self.request_serial = self.request_serial.wrapping_add(1);
        for runtime in self.runtime.values_mut() {
            runtime.requested.clear();
        }
    }

    /// 同步运行期状态（图层增删/数据版本变化 → 清理缓存、作废旧请求并递增请求序号）。
    fn sync_runtime(&mut self, layers: &[Layer]) {
        let active: HashSet<LayerId> = layers.iter().map(|layer| layer.id).collect();
        let removed = self.runtime.keys().any(|id| !active.contains(id));
        self.runtime.retain(|id, _| active.contains(id));
        if removed {
            // 图层被移除：旧代次结果全部作废
            self.invalidate_requests();
            self.lru.clear();
        }
        for layer in layers {
            let changed = match self.runtime.get(&layer.id) {
                Some(runtime) => runtime.generation != layer.data_version,
                None => true,
            };
            if changed {
                // 数据版本变化/新图层：清空内存缓存并作废旧请求，递增请求序号（后台旧结果不再接入）
                self.invalidate_requests();
                self.lru.clear();
                self.runtime.insert(
                    layer.id,
                    LayerRuntime {
                        generation: layer.data_version,
                        source: layer.name.clone(),
                        features: Arc::new(layer.features.clone()),
                        requested: HashMap::new(),
                    },
                );
            }
        }
    }

    /// 找到某瓦片在缓存中最近的祖先（含自身）；返回 `(祖先键, 数据)`。
    fn nearest_cached(
        &mut self,
        layer_id: LayerId,
        fingerprint: &TileFingerprint,
        key: QuadKey,
    ) -> Option<(QuadKey, Arc<TileData>)> {
        let mut current = key;
        loop {
            if let Some((data, _)) = self.read_cached(layer_id, fingerprint, current) {
                return Some((current, data));
            }
            if current.level == 0 {
                return None;
            }
            current = current.parent();
        }
    }

    /// 解析单个视口瓦片：目标命中 → `Ready`；否则查找最近祖先回退（`Fallback`/`Missing`），
    /// 并在帧请求预算内把目标瓦片提交后台构建（同一图层同一瓦片不重复提交）。
    ///
    /// 返回值：`(状态, 回退源瓦片, 是否命中内存 LRU, 是否新提交请求, 命中来源)`，
    /// 其中 `命中来源` 为 `Some(true)` 表示内存 LRU、`Some(false)` 表示磁盘缓存、`None` 表示未命中。
    #[allow(clippy::type_complexity)]
    fn resolve_tile(
        &mut self,
        layer: &Layer,
        features: &Arc<Vec<Geometry>>,
        fingerprint: &TileFingerprint,
        key: QuadKey,
        camera: &Camera,
        budget: &mut usize,
    ) -> (TileState, Option<QuadKey>, bool, bool, Option<bool>) {
        // 1) 目标瓦片缓存命中（内存 LRU 或磁盘）
        if let Some((_, from_memory)) = self.read_cached(layer.id, fingerprint, key) {
            return (
                TileState::Ready,
                Some(key),
                from_memory,
                false,
                Some(from_memory),
            );
        }
        // 2) 未命中：查找最近可用祖先（回退显示）
        let fallback = self.nearest_cached(layer.id, fingerprint, key.parent());
        let state = if fallback.is_some() {
            TileState::Fallback
        } else {
            TileState::Missing
        };
        // 3) 提交构建：目标瓦片（后台构建，带请求序号）；预算用尽则延后到下一帧
        let already_requested = self
            .runtime
            .get(&layer.id)
            .is_some_and(|runtime| runtime.requested.contains_key(&key));
        let mut requested = false;
        if *budget > 0 && !already_requested {
            let tolerance = self.config.simplify_pixels / camera.scale();
            let serial = self.request_serial;
            let submitted = self.service.submit_tile(
                layer.id,
                key,
                Arc::clone(features),
                tolerance,
                camera.clone(),
                layer.symbol,
                serial,
            );
            if submitted {
                if let Some(runtime) = self.runtime.get_mut(&layer.id) {
                    runtime.requested.insert(key, serial);
                }
                *budget -= 1;
                requested = true;
            }
        }
        let source = fallback.map(|(ancestor, _)| ancestor);
        (state, source, false, requested, None)
    }

    /// 更新 LOD 状态：接入后台结果 → 解析视口瓦片（缓存/回退/请求）→ 返回槽位与统计。
    ///
    /// 本方法不触碰 GPU；槽位顺序与 [`LodManager::query`] 的视口瓦片一致（行优先）。
    pub fn update(
        &mut self,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<(Vec<TileSlot>, LodStats)> {
        self.sync_runtime(layers);
        let adopted = self.adopt_results(layers);
        let query = self.query(camera);
        let tolerance = self.config.simplify_pixels / camera.scale();
        let mut stats = LodStats {
            level: query.level,
            adopted,
            ..LodStats::default()
        };
        let mut budget = self.config.max_requests_per_frame;
        let mut requested_total = 0usize;
        let mut slots = Vec::with_capacity(query.tiles.len());
        for key in &query.tiles {
            let mut all_ready = true;
            let mut source: Option<QuadKey> = None;
            let mut from_memory = false;
            let mut any_layer = false;
            for layer in layers {
                if !layer.visible {
                    continue;
                }
                layer.symbol.validate()?;
                let Some(runtime) = self.runtime.get(&layer.id) else {
                    continue;
                };
                any_layer = true;
                let fingerprint = TileFingerprint::new(
                    runtime.source.clone(),
                    runtime.generation,
                    self.config.root,
                    tolerance,
                );
                let features = Arc::clone(&runtime.features);
                let (tile_state, tile_source, memory, requested, _hit) =
                    self.resolve_tile(layer, &features, &fingerprint, *key, camera, &mut budget);
                if requested {
                    requested_total += 1;
                }
                match tile_state {
                    TileState::Ready => {
                        from_memory = memory;
                        if source.is_none() {
                            source = Some(*key);
                        }
                    }
                    TileState::Fallback => {
                        all_ready = false;
                        if source.is_none() {
                            source = tile_source;
                        }
                    }
                    TileState::Missing => {
                        all_ready = false;
                    }
                    TileState::Pending => {
                        all_ready = false;
                    }
                }
            }
            let state = if all_ready && any_layer {
                TileState::Ready
            } else if source.is_some() {
                TileState::Fallback
            } else {
                TileState::Missing
            };
            slots.push(TileSlot {
                key: *key,
                state,
                source,
                from_memory,
            });
        }
        for slot in &slots {
            match slot.state {
                TileState::Ready => stats.ready += 1,
                TileState::Fallback => stats.fallbacks += 1,
                TileState::Missing => stats.missing += 1,
                TileState::Pending => stats.pending += 1,
            }
        }
        // 后台仍在构建的请求计入 pending（已提交未接入的瓦片数）
        stats.pending = self
            .runtime
            .values()
            .map(|runtime| runtime.requested.len())
            .sum();
        stats.requested = requested_total;
        stats.tiles = query.tiles.len();
        stats.memory_bytes = self.lru.used_bytes();
        stats.memory_tiles = self.lru.len();
        stats.memory_hits = self.lru.hits();
        stats.memory_evictions = self.lru.evictions();
        if let Some(disk) = &self.disk {
            let disk_stats = disk.stats();
            stats.disk_hits = disk_stats.hits;
            stats.disk_corrupt = disk_stats.corrupt;
        }
        Ok((slots, stats))
    }

    /// 编译当前视口的 LOD 场景为可绘制批次（上传 GPU）。
    ///
    /// 先 `update`（接入后台结果、缓存/回退/请求），再对每个待绘制瓦片按图层符号投影为屏幕空间
    /// 图元，按「图层顺序 + 管线顺序（面→线→点）」合并为批次上传 GPU。
    ///
    /// 每次调用都会执行一次 `update`（接入新完成的后台结果并刷新缓存状态），因此不会复用
    /// 过期的槽位；同一帧内若想避免重复 `update`，请直接使用 [`LodManager::update`] 的返回值。
    pub fn compile(
        &mut self,
        device: &wgpu::Device,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<CompiledLod> {
        self.compile_with_queue(device, None, layers, camera)
    }

    /// 同 [`LodManager::compile`]，但提供 `queue` 时把图元数据写入跨帧复用的 GPU 缓冲
    /// （`queue.write_buffer`），避免每帧销毁/重建百万级顶点缓冲。
    ///
    /// 复用缓冲按 3 槽位环形切换（与 wgpu 队列最多 2 帧在途匹配），因此本方法应在每帧调用一次；
    /// 不提供 `queue` 时退化为一次性缓冲，语义与 [`LodManager::compile`] 相同。
    pub fn compile_with_queue(
        &mut self,
        device: &wgpu::Device,
        queue: Option<&wgpu::Queue>,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<CompiledLod> {
        let (slots, stats) = self.update(layers, camera)?;
        // 逐帧路径（提供 queue）：本帧所有批次写入同一环形槽位的复用缓冲。
        if queue.is_some() {
            self.gpu_buffers.begin_frame();
        }
        let compiled = self.compile_slots(device, queue, layers, camera, &slots, stats.level);
        if queue.is_some() {
            self.gpu_buffers.end_frame();
        }
        let mut compiled = compiled?;
        compiled.lod_stats = stats;
        Ok(compiled)
    }

    fn compile_slots(
        &mut self,
        device: &wgpu::Device,
        queue: Option<&wgpu::Queue>,
        layers: &[Layer],
        camera: &Camera,
        slots: &[TileSlot],
        level: u32,
    ) -> Result<CompiledLod> {
        let tolerance = self.config.simplify_pixels / camera.scale();

        // 每个可见图层收集待绘制瓦片（缓存命中直接用目标瓦片；否则用回退源瓦片，去重后只画一次）
        struct LayerDraw {
            layer_id: LayerId,
            kind_rank: u8,
            symbol: LayerSymbol,
            tiles: Vec<(QuadKey, Arc<TileData>)>,
        }
        let mut draws: Vec<LayerDraw> = Vec::new();
        for layer in layers {
            layer.symbol.validate()?;
            if !layer.visible {
                continue;
            }
            let Some(runtime) = self.runtime.get(&layer.id) else {
                continue;
            };
            let fingerprint = TileFingerprint::new(
                runtime.source.clone(),
                runtime.generation,
                self.config.root,
                tolerance,
            );
            let mut tiles = Vec::new();
            let mut seen_sources: BTreeSet<QuadKey> = BTreeSet::new();
            for slot in slots {
                let target_key = if slot.state == TileState::Ready {
                    Some(slot.key)
                } else {
                    slot.source
                };
                let Some(target_key) = target_key else {
                    continue;
                };
                if !seen_sources.insert(target_key) {
                    continue;
                }
                if let Some((data, _)) = self.read_cached(layer.id, &fingerprint, target_key) {
                    tiles.push((target_key, data));
                }
            }
            draws.push(LayerDraw {
                layer_id: layer.id,
                kind_rank: layer.symbol.kind().rank(),
                symbol: layer.symbol,
                tiles,
            });
        }

        // 逐图层逐瓦片投影为屏幕空间图元 → 按图层顺序 + 管线顺序（面→线→点）合并批次。
        // 连续且管线顺序不回退的图层共享同一批次；顺序回退时切分新批次（与 `SceneCompiler::compile` 一致）。
        let mut batches: Vec<SceneBatch> = Vec::new();
        let mut stats = SceneStats {
            layers: layers.len(),
            hidden_layers: layers.iter().filter(|layer| !layer.visible).count(),
            ..SceneStats::default()
        };
        let mut current: Option<(u8, PrimitiveScene, Vec<LayerId>)> = None;
        for draw in &draws {
            // 图层顺序 + 管线顺序：只有当新图层的管线顺序不小于当前批次最后一个图层的
            // 管线顺序（面 0 → 线 1 → 点 2 不回退）时才可并入当前批次；否则切分新批次。
            let can_merge = current
                .as_ref()
                .is_some_and(|(last_rank, _, _)| *last_rank <= draw.kind_rank);
            if !can_merge {
                if let Some((_, scene, layer_ids)) = current.take() {
                    flush_lod_batch(
                        device,
                        queue,
                        &mut self.gpu_buffers,
                        scene,
                        layer_ids,
                        &mut batches,
                        &mut stats,
                    )?;
                }
                current = Some((draw.kind_rank, PrimitiveScene::new(), Vec::new()));
            }
            let Some((last_rank, scene, layer_ids)) = current.as_mut() else {
                continue;
            };
            *last_rank = draw.kind_rank;
            layer_ids.push(draw.layer_id);
            stats.visible_layers += 1;
            let mut drawn_parts = 0usize;
            for (tile, parts) in project_tiles(&draw.tiles, camera, draw.symbol)? {
                scene.points.extend(tile.points);
                scene.lines.extend(tile.lines);
                scene.polygons.extend(tile.polygons);
                drawn_parts += parts;
            }
            stats.features += drawn_parts;
        }
        if let Some((_, scene, layer_ids)) = current.take() {
            flush_lod_batch(
                device,
                queue,
                &mut self.gpu_buffers,
                scene,
                layer_ids,
                &mut batches,
                &mut stats,
            )?;
        }
        stats.batches = batches.len();
        Ok(CompiledLod {
            batches,
            stats,
            tiles: slots.to_vec(),
            level,
            lod_stats: LodStats::default(),
        })
    }

    /// 等待后台构建队列清空并接入全部结果（测试/同步预热用；超时返回已接入数量）。
    ///
    /// 判定条件：队列无待处理请求、服务统计 `settled >= submitted`，且结果通道已排空
    /// （先排空再判断，避免「结果已发送但 `settled` 尚未累加」或「`settled` 已累加但结果尚未接入」的竞态）。
    pub fn wait_idle(&mut self, layers: &[Layer], timeout: std::time::Duration) -> usize {
        let deadline = Instant::now() + timeout;
        let mut adopted = 0;
        loop {
            adopted += self.adopt_results(layers);
            let stats = self.service.stats();
            let drained = stats.pending == 0
                && stats.settled >= stats.submitted
                && self
                    .runtime
                    .values()
                    .all(|runtime| runtime.requested.is_empty());
            if drained {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        adopted
    }
}

/// 把一个合并后的图元场景上传为 GPU 批次并累计统计（空场景丢弃）。
/// 瓦片投影并行阈值：瓦片数达到该值时用工作线程并行投影（结果顺序与输入一致）。
const PARALLEL_TILE_THRESHOLD: usize = 4;
/// 单次投影最多使用的工作线程数（过多线程的创建开销会抵消收益）。
const PARALLEL_MAX_WORKERS: usize = 6;

/// 把同一图层的各瓦片按符号投影为屏幕空间图元（含要素部件数）。
///
/// 瓦片数 ≥ [`PARALLEL_TILE_THRESHOLD`] 且可用并行度 > 1 时用 `std::thread::scope` 分块并行投影，
/// 按输入顺序合并结果（确定性）；否则在当前线程串行投影。
fn project_tiles(
    tiles: &[(QuadKey, Arc<TileData>)],
    camera: &Camera,
    symbol: LayerSymbol,
) -> Result<Vec<(PrimitiveScene, usize)>> {
    let project = |(_, data): &(QuadKey, Arc<TileData>)| -> Result<(PrimitiveScene, usize)> {
        let tile = tile_scene(&data.geometry, camera, symbol)?;
        Ok((tile, data.stats.parts))
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(PARALLEL_MAX_WORKERS);
    if tiles.len() < PARALLEL_TILE_THRESHOLD || workers <= 1 {
        return tiles.iter().map(project).collect();
    }
    let chunk = tiles.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = tiles
            .chunks(chunk)
            .map(|chunk| scope.spawn(move || chunk.iter().map(project).collect::<Result<Vec<_>>>()))
            .collect();
        let mut results = Vec::with_capacity(tiles.len());
        for handle in handles {
            match handle.join() {
                Ok(chunk) => results.extend(chunk?),
                Err(_) => {
                    return Err(HgisError::InvalidInput(
                        "LOD 瓦片投影线程异常退出".to_string(),
                    ));
                }
            }
        }
        Ok(results)
    })
}

fn flush_lod_batch(
    device: &wgpu::Device,
    queue: Option<&wgpu::Queue>,
    buffers: &mut GpuBuffers,
    scene: PrimitiveScene,
    layer_ids: Vec<LayerId>,
    batches: &mut Vec<SceneBatch>,
    stats: &mut SceneStats,
) -> Result<()> {
    if scene.is_empty() {
        return Ok(());
    }
    // 瓦片几何在构建时已校验（坐标有限、裁剪/简化后合法），投影函数过滤非有限坐标，
    // 符号在 `compile_slots` 开头校验；面三角化失败仍会返回错误，因此跳过整体 validate。
    let prepared =
        PreparedPrimitives::prepare_validated_with_buffers(device, queue, buffers, &scene)?;
    if prepared.is_empty() {
        return Ok(());
    }
    let counts = PrimitiveCounts::from_counts(prepared.counts());
    stats.draw_calls += counts.draw_calls();
    stats.counts.add(&counts);
    batches.push(SceneBatch::new(prepared, layer_ids, counts));
    Ok(())
}
