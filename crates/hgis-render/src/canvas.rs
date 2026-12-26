//! wgpu 画布：设备/队列/表面初始化、CAMetalLayer 嵌入、清屏呈现、尺寸/DPI 变化与帧率统计（T0030）。
//!
//! - 表面来源：`NSView` 托管的 `CAMetalLayer` 裸指针（`SurfaceTargetUnsafe::CoreAnimationLayer`），
//!   由 wgpu 在 Metal 后端创建并配置 `Surface`；Swift 侧仅负责创建并持有层，不参与 GPU 资源；
//! - Retina：物理像素尺寸 = `round(points × scale_factor)`，`scale_factor` 取窗口 `backingScaleFactor`；
//!   表面按物理像素配置（`CAMetalLayer` 的 `drawableSize` 由 wgpu 设置），保证 Retina 下 1:1 清晰；
//! - 呈现：`get_current_texture` → 清屏 RenderPass（`LoadOp::Clear`）→ 提交 → `present`；
//!   表面 `Outdated/Lost` 时自动重建表面配置并重试一次（窗口缩放/屏幕切换无崩溃）；
//! - 帧率统计：[`crate::stats::FpsMeter`] 以帧起始时间计算滚动窗口 FPS（瞬时/平均/最小/最大）与 CPU 耗时，
//!   并计数已呈现帧、表面过期与重建次数。

use std::ffi::c_void;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Instant;

use hgis_core::{HgisError, Result};

use crate::camera::Camera;
use crate::primitives::PrimitiveRenderer;
use crate::scene::{Layer, SceneCache, SceneCacheStats, SceneCompiler, SceneStats};
use crate::schedule::{
    DEFAULT_VRAM_BUDGET, DirtyFlags, DirtyReason, FrameDecision, FrameOutcome, HudInputs,
    HudSnapshot, RenderMode, RenderScheduler, SchedulerStats,
};
use crate::stats::{FpsMeter, FrameStats, FrameTiming};

/// 按需渲染缓存的上一次场景输入（图层与相机）；仅在 [`CanvasRenderer::render_scene_if_needed`]
/// 检测到变化时更新。
struct CachedScene {
    layers: Vec<Layer>,
    camera: Camera,
}

/// 默认清屏颜色（深蓝灰，不透明）。
pub const DEFAULT_CLEAR_COLOR: [f64; 4] = [0.075, 0.11, 0.16, 1.0];

/// 画布表面信息快照。
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceInfo {
    /// 适配器名称（如 `Apple M3 Pro`）。
    pub adapter_name: String,
    /// 后端名称（macOS 下为 `Metal`）。
    pub backend: String,
    /// 表面纹理格式（优先 sRGB，如 `Bgra8UnormSrgb`）。
    pub format: String,
    /// 呈现模式（`Fifo` 垂直同步）。
    pub present_mode: String,
    /// Alpha 合成模式（如 `Opaque`）。
    pub alpha_mode: String,
    /// 表面物理宽度（像素）。
    pub width: u32,
    /// 表面物理高度（像素）。
    pub height: u32,
    /// 当前 DPI 缩放因子（Retina 为 2.0）。
    pub scale_factor: f64,
    /// 设备最大 2D 纹理边长。
    pub max_texture_dimension_2d: u32,
}

/// 计算表面物理像素尺寸：`round(points × scale_factor)`，最小 1 像素，上界饱和到 `u32::MAX`。
///
/// `scale_factor` 必须为有限正数；`points` 必须为有限非负数（0 尺寸被钳制为 1 像素，避免表面配置失败）。
pub fn physical_size(
    width_points: f64,
    height_points: f64,
    scale_factor: f64,
) -> Result<(u32, u32)> {
    if !width_points.is_finite()
        || !height_points.is_finite()
        || !scale_factor.is_finite()
        || width_points < 0.0
        || height_points < 0.0
        || scale_factor <= 0.0
    {
        return Err(HgisError::InvalidInput(format!(
            "画布尺寸或缩放因子无效: {width_points}×{height_points} @{scale_factor}"
        )));
    }
    let convert = |points: f64| -> u32 {
        let physical = (points * scale_factor).round();
        if !physical.is_finite() || physical < 1.0 {
            1
        } else if physical > f64::from(u32::MAX) {
            u32::MAX
        } else {
            physical as u32
        }
    };
    Ok((convert(width_points), convert(height_points)))
}

/// 校验并转换清屏颜色（四个分量须为 0..=1 的有限数）。
pub fn validate_clear_color(r: f64, g: f64, b: f64, a: f64) -> Result<wgpu::Color> {
    for (name, value) in [("r", r), ("g", g), ("b", b), ("a", a)] {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(HgisError::InvalidInput(format!(
                "清屏颜色分量 {name} 必须在 0..=1 之间且有限，实际 {value}"
            )));
        }
    }
    Ok(wgpu::Color { r, g, b, a })
}

/// 向命令编码器追加一次清屏 RenderPass（`LoadOp::Clear`），供表面呈现与离屏测试共用。
fn encode_clear_pass(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    color: wgpu::Color,
) {
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("hgis.canvas.clear-pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(color),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
    });
}

fn map_surface_error(err: wgpu::SurfaceError) -> HgisError {
    match err {
        wgpu::SurfaceError::Timeout => {
            HgisError::Internal("获取表面纹理超时（Timeout）".to_string())
        }
        wgpu::SurfaceError::Outdated => HgisError::Internal("表面已过期（Outdated）".to_string()),
        wgpu::SurfaceError::Lost => HgisError::Internal("表面已丢失（Lost）".to_string()),
        wgpu::SurfaceError::OutOfMemory => {
            HgisError::Internal("表面内存不足（OutOfMemory）".to_string())
        }
        other => HgisError::Internal(format!("表面错误: {other:?}")),
    }
}

struct ThreadWaker {
    thread: Thread,
    notified: AtomicBool,
}

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.notified.store(true, AtomicOrdering::SeqCst);
        self.thread.unpark();
    }
}

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let state = Arc::new(ThreadWaker {
        thread: thread::current(),
        notified: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&state));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => {
                while !state.notified.swap(false, AtomicOrdering::SeqCst) {
                    thread::park();
                }
            }
        }
    }
}

/// wgpu 画布渲染器（持有实例、表面、适配器、设备、队列与配置）。
pub struct CanvasRenderer {
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    clear_color: wgpu::Color,
    scale_factor: f64,
    meter: FpsMeter,
    last_stats: FrameStats,
    adapter_name: String,
    backend: String,
    max_texture_dimension_2d: u32,
    primitives: Option<PrimitiveRenderer>,
    scene_compiler: SceneCompiler,
    scene_cache: SceneCache,
    scheduler: RenderScheduler,
    hud_inputs: HudInputs,
    last_scene: Option<CachedScene>,
}

impl std::fmt::Debug for CanvasRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasRenderer")
            .field("adapter", &self.adapter_name)
            .field("backend", &self.backend)
            .field("format", &self.config.format)
            .field("size", &(self.config.width, self.config.height))
            .field("scale_factor", &self.scale_factor)
            .finish()
    }
}

impl CanvasRenderer {
    /// 由 `CAMetalLayer` 裸指针初始化 wgpu 画布。
    ///
    /// `layer` 必须指向有效的 `CAMetalLayer` 且在 [`CanvasRenderer`] 生命周期内保持存活；
    /// `width_points`/`height_points` 为视图点尺寸，`scale_factor` 为 Retina 缩放因子。
    ///
    /// # Safety
    ///
    /// 调用方需保证 `layer` 为有效的 `CAMetalLayer` 对象指针。
    pub unsafe fn new(
        layer: *mut c_void,
        width_points: f64,
        height_points: f64,
        scale_factor: f64,
    ) -> Result<Self> {
        if layer.is_null() {
            return Err(HgisError::InvalidInput("CAMetalLayer 句柄为空".to_string()));
        }
        let (mut width, mut height) = physical_size(width_points, height_points, scale_factor)?;
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..Default::default()
        });
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
        }
        .map_err(|err| {
            HgisError::Unsupported(format!("无法从 CAMetalLayer 创建 wgpu 表面: {err}"))
        })?;
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
        }))
        .map_err(|err| {
            HgisError::Unsupported(format!("没有可用于画布表面的 Metal 适配器: {err}"))
        })?;
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("hgis.canvas.device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|err| HgisError::Internal(format!("请求 wgpu 设备失败: {err}")))?;

        let limits = adapter.limits();
        let max_dimension = limits.max_texture_dimension_2d.max(1);
        width = width.min(max_dimension);
        height = height.min(max_dimension);

        let capabilities = surface.get_capabilities(&adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .ok_or_else(|| HgisError::Unsupported("画布表面不支持任何纹理格式".to_string()))?;
        let present_mode = if capabilities
            .present_modes
            .contains(&wgpu::PresentMode::Fifo)
        {
            wgpu::PresentMode::Fifo
        } else {
            capabilities
                .present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        };
        let alpha_mode = if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::Opaque)
        {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            capabilities
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto)
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: Vec::new(),
        };
        surface.configure(&device, &config);
        let adapter_info = adapter.get_info();
        let clear_color = validate_clear_color(
            DEFAULT_CLEAR_COLOR[0],
            DEFAULT_CLEAR_COLOR[1],
            DEFAULT_CLEAR_COLOR[2],
            DEFAULT_CLEAR_COLOR[3],
        )?;
        let last_stats = FrameStats {
            frame_index: 0,
            frame_time_ms: 0.0,
            frame_interval_ms: 0.0,
            instant_fps: 0.0,
            average_fps: 0.0,
            min_fps: 0.0,
            max_fps: 0.0,
            frames_presented: 0,
            surface_outdated: 0,
            size_reconfigures: 0,
            width,
            height,
            scale_factor,
        };
        Ok(Self {
            surface,
            adapter,
            device,
            queue,
            config,
            clear_color,
            scale_factor,
            meter: FpsMeter::new(),
            last_stats,
            adapter_name: adapter_info.name,
            backend: format!("{:?}", adapter_info.backend),
            max_texture_dimension_2d: max_dimension,
            primitives: None,
            scene_compiler: SceneCompiler::default(),
            scene_cache: SceneCache::new(),
            // 首帧标记显式脏：创建后的第一帧按需渲染必定执行一次（之后无变化即空闲跳过）
            scheduler: {
                let mut scheduler = RenderScheduler::default();
                scheduler.request_redraw();
                scheduler
            },
            hud_inputs: HudInputs::default(),
            last_scene: None,
        })
    }

    fn reconfigure(&mut self) {
        self.surface.configure(&self.device, &self.config);
        self.meter.note_reconfigure();
    }

    /// 更新视图点尺寸或 DPI 缩放因子；物理尺寸变化时重新配置表面（尺寸不变时仅更新缩放因子）。
    pub fn resize(
        &mut self,
        width_points: f64,
        height_points: f64,
        scale_factor: f64,
    ) -> Result<SurfaceInfo> {
        let previous_scale = self.scale_factor;
        let (width, height) = physical_size(width_points, height_points, scale_factor)?;
        let width = width.min(self.max_texture_dimension_2d);
        let height = height.min(self.max_texture_dimension_2d);
        let changed = width != self.config.width
            || height != self.config.height
            || scale_factor != previous_scale;
        self.scale_factor = scale_factor;
        if width != self.config.width || height != self.config.height {
            self.config.width = width;
            self.config.height = height;
            self.reconfigure();
        }
        if changed {
            self.scheduler.mark_reason(DirtyReason::Resize);
        }
        Ok(self.surface_info())
    }

    /// 设置清屏颜色（RGBA，各分量 0..=1）。
    pub fn set_clear_color(&mut self, r: f64, g: f64, b: f64, a: f64) -> Result<()> {
        self.clear_color = validate_clear_color(r, g, b, a)?;
        self.scheduler.mark_reason(DirtyReason::Explicit);
        Ok(())
    }

    /// 清屏颜色（RGBA）。
    pub fn clear_color(&self) -> [f64; 4] {
        [
            self.clear_color.r,
            self.clear_color.g,
            self.clear_color.b,
            self.clear_color.a,
        ]
    }

    /// 强制渲染并呈现一帧（清屏），返回本帧统计。
    ///
    /// 不经过按需调度（即使空闲也渲染），但会计入调度统计（`frames_rendered`）。
    pub fn render_frame(&mut self) -> Result<FrameStats> {
        let stats = self.render_clear()?;
        self.note_forced_frame(&stats);
        Ok(stats)
    }

    /// 清屏渲染实现（强制路径与按需路径共用）。
    fn render_clear(&mut self) -> Result<FrameStats> {
        let start = Instant::now();
        let frame = self.acquire_frame()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("hgis.canvas.clear"),
            });
        encode_clear_pass(&mut encoder, &view, self.clear_color);
        Ok(self.finish_frame(frame, encoder, start))
    }

    /// 强制编译（或复用缓存的）图层场景并渲染呈现一帧（清屏 + 场景绘制），返回本帧统计。
    ///
    /// 场景缓存按 [`SceneCache`] 的键（相机 + 各图层数据版本/可见性/顺序/符号）复用：
    /// 相机或图层未变化时不重新编译、不重新上传 GPU 缓冲（见 [`Self::scene_cache_stats`]）。
    /// 本方法为立即渲染路径，不更新按需调度的缓存场景；按需渲染请使用
    /// [`Self::render_scene_if_needed`]。
    pub fn render_scene_frame(&mut self, layers: &[Layer], camera: &Camera) -> Result<FrameStats> {
        let stats = self.render_scene_impl(layers, camera)?;
        self.note_forced_frame(&stats);
        Ok(stats)
    }

    /// 场景渲染实现（强制路径与按需路径共用）。
    fn render_scene_impl(&mut self, layers: &[Layer], camera: &Camera) -> Result<FrameStats> {
        let start = Instant::now();
        let frame = self.acquire_frame()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        if self.primitives.is_none() {
            self.primitives = Some(PrimitiveRenderer::new(
                &self.device,
                &self.queue,
                self.config.format,
            ));
        }
        let (width, height) = (self.config.width, self.config.height);
        let clear = self.clear_color;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("hgis.canvas.scene"),
            });
        {
            let scene =
                self.scene_cache
                    .update(&self.device, &self.scene_compiler, layers, camera)?;
            let Some(renderer) = self.primitives.as_ref() else {
                return Err(HgisError::Internal("图元渲染器未初始化".to_string()));
            };
            renderer.render_compiled(&mut encoder, &view, (width, height), Some(clear), scene);
        }
        Ok(self.finish_frame(frame, encoder, start))
    }

    /// 按需渲染一帧：按调度器的脏标记决定渲染或跳过。
    ///
    /// - 跳过（空闲）时返回 `Ok(None)`：不获取表面、不提交 GPU、不呈现；
    /// - 渲染时若此前通过 [`Self::render_scene_if_needed`] 缓存了场景则重绘该场景，否则清屏；
    /// - 帧结束后把 CPU 耗时与 draw call 数报告给调度器（用于帧预算与降级）。
    pub fn render_if_needed(&mut self) -> Result<Option<FrameStats>> {
        let now = Instant::now();
        let FrameDecision::Render { .. } = self.scheduler.begin_frame(now) else {
            return Ok(None);
        };
        let stats = if let Some(scene) = self.last_scene.take() {
            let result = self.render_scene_impl(&scene.layers, &scene.camera);
            self.last_scene = Some(scene);
            result?
        } else {
            self.render_clear()?
        };
        let draw_calls = self
            .scene_cache
            .scene()
            .map_or(0, |scene| scene.draw_calls());
        self.scheduler.end_frame(FrameOutcome {
            cpu_ms: stats.frame_time_ms,
            uploads: 0,
            requests: 0,
            draw_calls,
            presented: true,
        });
        Ok(Some(stats))
    }

    /// 按需渲染场景：缓存图层与相机，仅在变化时标脏并触发渲染。
    ///
    /// 与 [`Self::render_scene_frame`]（强制每帧渲染）不同，本方法在相机与图层未变化且无其他脏标记时
    /// 直接跳过（返回 `Ok(None)`）；变化判定为轻量比较（相机、图层数量、ID/可见性/顺序/数据版本/符号/要素数），
    /// 不逐要素比较几何。
    pub fn render_scene_if_needed(
        &mut self,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<Option<FrameStats>> {
        if !self.scene_matches_cached(layers, camera) {
            self.last_scene = Some(CachedScene {
                layers: layers.to_vec(),
                camera: camera.clone(),
            });
            self.scheduler
                .mark_dirty(DirtyFlags::CAMERA | DirtyFlags::LAYERS);
        }
        self.render_if_needed()
    }

    fn scene_matches_cached(&self, layers: &[Layer], camera: &Camera) -> bool {
        let Some(cached) = &self.last_scene else {
            return false;
        };
        cached.camera == *camera
            && cached.layers.len() == layers.len()
            && cached.layers.iter().zip(layers).all(|(cached, current)| {
                cached.id == current.id
                    && cached.visible == current.visible
                    && cached.z == current.z
                    && cached.data_version == current.data_version
                    && cached.symbol == current.symbol
                    && cached.features.len() == current.features.len()
            })
    }

    /// 以强制渲染的帧统计更新调度器（计入已渲染帧、预算与降级，不清除已有脏标记）。
    fn note_forced_frame(&mut self, stats: &FrameStats) {
        let draw_calls = self
            .scene_cache
            .scene()
            .map_or(0, |scene| scene.draw_calls());
        self.scheduler.note_forced_frame(
            Instant::now(),
            FrameOutcome {
                cpu_ms: stats.frame_time_ms,
                uploads: 0,
                requests: 0,
                draw_calls,
                presented: true,
            },
        );
    }

    /// 调度器只读访问。
    pub fn scheduler(&self) -> &RenderScheduler {
        &self.scheduler
    }

    /// 调度统计快照（模式、空闲、降级、渲染/跳过帧数、最近脏原因、当前预算消耗）。
    pub fn scheduler_stats(&self) -> SchedulerStats {
        self.scheduler.stats()
    }

    /// 切换渲染模式（默认按需；切到按需时标记显式脏以重绘一次）。
    pub fn set_render_mode(&mut self, mode: RenderMode) {
        self.scheduler.set_mode(mode);
    }

    /// 当前渲染模式。
    pub fn render_mode(&self) -> RenderMode {
        self.scheduler.mode()
    }

    /// 显式请求重绘（下一帧按需渲染将执行）。
    pub fn request_redraw(&mut self) {
        self.scheduler.request_redraw();
    }

    /// 接收会话 selection().selected 的图层与行号映射，仅在选择改变时请求重绘。
    /// 强制帧和按需帧共用场景缓存，清空选择时传入空映射。
    pub fn set_highlight(
        &mut self,
        selected: &std::collections::BTreeMap<crate::LayerId, Vec<u64>>,
    ) {
        if self.scene_cache.set_highlight(selected) {
            self.request_redraw();
        }
    }

    /// 是否需要下一帧（连续模式、有脏标记或待接入后台资源）。
    pub fn needs_frame(&self) -> bool {
        self.scheduler.needs_frame()
    }

    /// 注入外部 HUD 统计（栅格/LOD/文字/预取/额外显存/显存预算）。
    pub fn set_hud_inputs(&mut self, inputs: HudInputs) {
        self.hud_inputs = inputs;
    }

    /// 当前外部 HUD 统计。
    pub fn hud_inputs(&self) -> &HudInputs {
        &self.hud_inputs
    }

    /// 性能 HUD 快照：帧率/帧时间（与 [`Self::stats`] 同源）、场景批次/draw call/图元、
    /// 显存估算（场景 GPU 缓冲 + 外部注入）与调度/预取状态。
    pub fn hud(&self) -> HudSnapshot {
        let stats = self.stats();
        let scheduler = self.scheduler.stats();
        let scene_stats = self.scene_cache.scene().map(|scene| *scene.stats());
        let scene_gpu_bytes = self
            .scene_cache
            .scene()
            .map_or(0, |scene| scene.gpu_bytes() as usize);
        let inputs = &self.hud_inputs;
        let mut vram = inputs.extra_vram;
        vram.buffers_bytes = vram.buffers_bytes.saturating_add(scene_gpu_bytes);
        let vram_budget_bytes = if inputs.vram_budget_bytes == 0 {
            DEFAULT_VRAM_BUDGET
        } else {
            inputs.vram_budget_bytes
        };
        HudSnapshot {
            mode: scheduler.mode,
            idle: scheduler.idle,
            fps_instant: stats.instant_fps,
            fps_average: stats.average_fps,
            fps_min: stats.min_fps,
            fps_max: stats.max_fps,
            frame_time_ms: stats.frame_time_ms,
            frame_interval_ms: stats.frame_interval_ms,
            frames_rendered: scheduler.frames_rendered,
            frames_skipped: scheduler.frames_skipped,
            frames_presented: stats.frames_presented,
            dirty_reasons: scheduler.last_reasons,
            batches: scene_stats.map_or(0, |scene| scene.batches),
            draw_calls: scene_stats.map_or(0, |scene| scene.draw_calls),
            primitives: scene_stats.map_or_else(Default::default, |scene| scene.counts),
            raster_tiles: inputs.raster_tiles,
            raster_draw_calls: inputs.raster_draw_calls,
            raster_gpu_bytes: inputs.raster_gpu_bytes,
            raster_cpu_cache_bytes: inputs.raster_cpu_cache_bytes,
            lod_tiles: inputs.lod_tiles,
            lod_pending: inputs.lod_pending,
            lod_fallbacks: inputs.lod_fallbacks,
            lod_memory_bytes: inputs.lod_memory_bytes,
            glyph_count: inputs.glyph_count,
            glyph_atlas_bytes: inputs.glyph_atlas_bytes,
            glyph_used_ratio: inputs.glyph_used_ratio,
            vram,
            vram_budget_bytes,
            prefetch: inputs.prefetch,
            degrade: scheduler.degrade,
            over_budget_frames: scheduler.over_budget_frames,
            degrade_events: scheduler.degrade_events,
            recover_events: scheduler.recover_events,
            target_frame_ms: self.scheduler.budget().target_frame_ms,
            cpu_budget_ms: self.scheduler.budget().cpu_budget_ms,
        }
    }

    /// 场景缓存统计（编译/命中次数、当前批次数与 draw call 数）。
    pub fn scene_cache_stats(&self) -> SceneCacheStats {
        self.scene_cache.stats()
    }

    /// 最近一次成功编译的场景统计（尚未编译场景时为 `None`）。
    pub fn last_scene_stats(&self) -> Option<&SceneStats> {
        self.scene_cache.scene().map(|scene| scene.stats())
    }

    /// 获取下一帧表面纹理；`Outdated/Lost` 时重建表面配置并重试（最多两次）。
    fn acquire_frame(&mut self) -> Result<wgpu::SurfaceTexture> {
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                // 窗口缩放/屏幕切换后旧交换链可能过期：重建配置并重试一次
                self.meter.note_outdated();
                self.reconfigure();
                match self.surface.get_current_texture() {
                    Ok(frame) => frame,
                    Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                        self.meter.note_outdated();
                        self.reconfigure();
                        self.surface
                            .get_current_texture()
                            .map_err(map_surface_error)?
                    }
                    Err(err) => return Err(map_surface_error(err)),
                }
            }
            Err(err) => return Err(map_surface_error(err)),
        };
        Ok(frame)
    }

    /// 提交命令、呈现并记录帧统计。
    fn finish_frame(
        &mut self,
        frame: wgpu::SurfaceTexture,
        encoder: wgpu::CommandEncoder,
        start: Instant,
    ) -> FrameStats {
        self.queue.submit(Some(encoder.finish()));
        frame.present();

        let cpu_time = start.elapsed();
        self.meter.note_presented();
        let timing = self.meter.record_frame(start, cpu_time);
        let stats = self.frame_stats(timing);
        self.last_stats = stats;
        stats
    }

    fn frame_stats(&self, timing: FrameTiming) -> FrameStats {
        FrameStats {
            frame_index: timing.frame_index,
            frame_time_ms: timing.frame_time_ms,
            frame_interval_ms: timing.frame_interval_ms,
            instant_fps: timing.instant_fps,
            average_fps: timing.average_fps,
            min_fps: timing.min_fps,
            max_fps: timing.max_fps,
            frames_presented: self.meter.frames_presented(),
            surface_outdated: self.meter.surface_outdated(),
            size_reconfigures: self.meter.size_reconfigures(),
            width: self.config.width,
            height: self.config.height,
            scale_factor: self.scale_factor,
        }
    }

    /// 最近一次成功呈现的帧统计（尚未渲染时为零值统计）。
    pub fn stats(&self) -> FrameStats {
        let mut stats = self.last_stats;
        stats.width = self.config.width;
        stats.height = self.config.height;
        stats.scale_factor = self.scale_factor;
        stats
    }

    /// 表面与设备信息。
    pub fn surface_info(&self) -> SurfaceInfo {
        SurfaceInfo {
            adapter_name: self.adapter_name.clone(),
            backend: self.backend.clone(),
            format: format!("{:?}", self.config.format),
            present_mode: format!("{:?}", self.config.present_mode),
            alpha_mode: format!("{:?}", self.config.alpha_mode),
            width: self.config.width,
            height: self.config.height,
            scale_factor: self.scale_factor,
            max_texture_dimension_2d: self.max_texture_dimension_2d,
        }
    }

    /// 当前表面物理尺寸（像素）。
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// 当前 DPI 缩放因子。
    pub fn scale_factor(&self) -> f64 {
        self.scale_factor
    }

    /// 适配器引用（供后续渲染管线使用）。
    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// 设备引用。
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// 队列引用。
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_physical_size_retina_and_validation() {
        assert_eq!(physical_size(800.0, 600.0, 1.0).expect("1x"), (800, 600));
        assert_eq!(
            physical_size(800.0, 600.0, 2.0).expect("2x Retina"),
            (1600, 1200)
        );
        assert_eq!(physical_size(101.0, 50.5, 1.5).expect("1.5x"), (152, 76));
        // 0 尺寸被钳制为 1 像素
        assert_eq!(physical_size(0.0, 0.0, 2.0).expect("零尺寸"), (1, 1));
        assert_eq!(physical_size(0.2, 0.2, 1.0).expect("亚像素"), (1, 1));
        // 极大值饱和
        assert_eq!(
            physical_size(1.0e20, 1.0, 1.0).expect("极大值"),
            (u32::MAX, 1)
        );

        assert!(physical_size(f64::NAN, 1.0, 1.0).is_err());
        assert!(physical_size(1.0, f64::INFINITY, 1.0).is_err());
        assert!(physical_size(-1.0, 1.0, 1.0).is_err());
        assert!(physical_size(1.0, 1.0, 0.0).is_err());
        assert!(physical_size(1.0, 1.0, -2.0).is_err());
        assert!(physical_size(1.0, 1.0, f64::NAN).is_err());
    }

    #[test]
    fn canvas_clear_color_validation() {
        let color = validate_clear_color(0.1, 0.2, 0.3, 1.0).expect("有效颜色");
        assert!((color.r - 0.1).abs() < 1e-12);
        assert!((color.g - 0.2).abs() < 1e-12);
        assert!((color.b - 0.3).abs() < 1e-12);
        assert!((color.a - 1.0).abs() < 1e-12);
        let default_color = validate_clear_color(
            DEFAULT_CLEAR_COLOR[0],
            DEFAULT_CLEAR_COLOR[1],
            DEFAULT_CLEAR_COLOR[2],
            DEFAULT_CLEAR_COLOR[3],
        )
        .expect("默认颜色有效");
        assert_eq!(default_color.a, 1.0);

        for (r, g, b, a) in [
            (-0.1, 0.0, 0.0, 1.0),
            (1.1, 0.0, 0.0, 1.0),
            (0.0, f64::NAN, 0.0, 1.0),
            (0.0, 0.0, f64::INFINITY, 1.0),
            (0.0, 0.0, 0.0, -1.0),
        ] {
            assert!(
                validate_clear_color(r, g, b, a).is_err(),
                "应拒绝 {r},{g},{b},{a}"
            );
        }
    }

    #[test]
    fn canvas_offscreen_clear_writes_expected_pixels() {
        const WIDTH: u32 = 4;
        const HEIGHT: u32 = 4;
        // copy_texture_to_buffer 要求 bytes_per_row 为 256 的倍数
        const ALIGNED_ROW_BYTES: u32 = 256;

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..Default::default()
        });
        let adapter = match block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        })) {
            Ok(adapter) => adapter,
            Err(err) => {
                // 无 Metal 适配器的环境（如非 macOS CI）优雅跳过，避免误报
                eprintln!("跳过离屏清屏测试：没有可用的 Metal 适配器（{err}）");
                return;
            }
        };
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("hgis.canvas.test.device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .expect("请求 wgpu 设备失败");

        // 用 64/255 等可被 unorm8 精确表示的分量，避开舍入歧义；颜色不同于 DEFAULT_CLEAR_COLOR
        let color = validate_clear_color(64.0 / 255.0, 128.0 / 255.0, 192.0 / 255.0, 1.0)
            .expect("清屏颜色有效");
        let expected = [64u8, 128, 192, 255];

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hgis.canvas.test.target"),
            size: wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.canvas.test.readback"),
            size: u64::from(ALIGNED_ROW_BYTES) * u64::from(HEIGHT),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hgis.canvas.test.encoder"),
        });
        encode_clear_pass(&mut encoder, &view, color);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(ALIGNED_ROW_BYTES),
                    rows_per_image: Some(HEIGHT),
                },
            },
            wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        device
            .poll(wgpu::PollType::wait())
            .expect("等待 GPU 完成清屏与拷贝");
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("等待读回缓冲映射超时")
            .expect("映射读回缓冲失败");

        {
            let data = slice.get_mapped_range();
            assert_eq!(data.len(), (ALIGNED_ROW_BYTES * HEIGHT) as usize);
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let offset = (y * ALIGNED_ROW_BYTES + x * 4) as usize;
                    assert_eq!(
                        &data[offset..offset + 4],
                        &expected,
                        "像素 ({x},{y}) 应为 RGBA {expected:?}，实际 {:?}",
                        &data[offset..offset + 4]
                    );
                }
            }
        }
        readback.unmap();
    }
}
