//! P0 百万要素基准场景（T0060）：生成合成 100 万点 + 100 万面数据集，
//! 用 LOD 管理器在 1080p 下对点图层模拟平移/缩放帧并采集逐帧耗时与内存，
//! 产出可复现的 JSON/Markdown 报告。
//!
//! 口径（见 docs/31-百万要素基准场景口径.md）：
//! - 默认 100 万点 + 100 万面（各 5 顶点），范围 1920×1080，seed 固定；帧率场景渲染点图层
//!   （对齐已通过的 T0034 基线），面数据集参与生成、校验和与内存统计；
//! - 平移/缩放路径复用 LodManager::compile_with_queue，每帧提交空队列并轮询设备回收资源；
//! - 预热轮不计入统计，正式测量多轮合并样本；判定要求平移与缩放均满足
//!   P95 帧耗时 ≤ 16.67ms 且平均帧率 ≥ 60fps；
//! - 无可用 Metal 适配器时仍写出报告（gpu_available = false），由 CLI 以失败状态退出。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use hgis_geom::Extent;
use hgis_render::Camera;
use hgis_render::lod::{CompiledLod, LodConfig, LodManager, RootBounds};
use hgis_render::scene::{Layer, LayerSymbol, PointSymbol};
use serde::{Deserialize, Serialize};

use crate::memory::{cpu_model, current_rss_bytes};
use crate::report::{
    EnvironmentReport, FRAME_BUDGET_MS, IDLE_MEMORY_TARGET_BYTES, LodSummary, MemoryReport,
    P0Report, PhaseReport, REPORT_SCHEMA, RenderReport, ScenarioSummary, TARGET_FPS,
};
use crate::synth::{SynthConfig, SynthDataset};
use crate::{BenchError, BenchResult};

/// 默认视口宽度（1080p）。
pub const DEFAULT_WIDTH: f64 = 1920.0;
/// 默认视口高度（1080p）。
pub const DEFAULT_HEIGHT: f64 = 1080.0;
/// 默认 LOD 瓦片边长（像素）。
pub const DEFAULT_TILE_SIZE: f64 = 512.0;
/// 默认四叉树最大层级。
pub const DEFAULT_MAX_LEVEL: u32 = 12;
/// 默认 LOD 内存缓存预算（512 MiB，与 LOD 基准一致）。
pub const DEFAULT_MEMORY_BUDGET_BYTES: usize = 512 * 1024 * 1024;
/// 默认后台瓦片构建线程数。
pub const DEFAULT_WORKERS: usize = 4;
/// 默认每轮平移帧数。
pub const DEFAULT_PAN_FRAMES: usize = 64;
/// 默认每轮缩放帧数。
pub const DEFAULT_ZOOM_FRAMES: usize = 32;
/// 默认预热轮数（不计入统计）。
pub const DEFAULT_WARMUP_ROUNDS: usize = 1;
/// 默认正式测量轮数。
pub const DEFAULT_MEASURED_ROUNDS: usize = 3;
/// 等待后台瓦片构建完成的超时时间。
const WARM_TIMEOUT: Duration = Duration::from_secs(120);

/// P0 基准场景配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioConfig {
    /// 合成数据集配置（种子、数量、顶点数、范围）。
    pub dataset: SynthConfig,
    /// 视口宽度（像素）。
    pub width: f64,
    /// 视口高度（像素）。
    pub height: f64,
    /// LOD 瓦片边长（像素）。
    pub tile_size: f64,
    /// 四叉树最大层级。
    pub max_level: u32,
    /// LOD 内存缓存预算（字节）。
    pub memory_budget_bytes: usize,
    /// 后台瓦片构建线程数。
    pub workers: usize,
    /// 平移路径帧数（每轮）。
    pub pan_frames: usize,
    /// 缩放路径帧数（每轮）。
    pub zoom_frames: usize,
    /// 预热轮数（不计入统计）。
    pub warmup_rounds: usize,
    /// 正式测量轮数。
    pub measured_rounds: usize,
}

impl Default for ScenarioConfig {
    fn default() -> Self {
        Self {
            dataset: SynthConfig::default(),
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            tile_size: DEFAULT_TILE_SIZE,
            max_level: DEFAULT_MAX_LEVEL,
            memory_budget_bytes: DEFAULT_MEMORY_BUDGET_BYTES,
            workers: DEFAULT_WORKERS,
            pan_frames: DEFAULT_PAN_FRAMES,
            zoom_frames: DEFAULT_ZOOM_FRAMES,
            warmup_rounds: DEFAULT_WARMUP_ROUNDS,
            measured_rounds: DEFAULT_MEASURED_ROUNDS,
        }
    }
}

impl ScenarioConfig {
    /// 校验场景与数据集配置。
    pub fn validate(&self) -> BenchResult<()> {
        self.dataset.validate()?;
        if ![self.width, self.height, self.tile_size]
            .iter()
            .all(|value| value.is_finite() && *value > 0.0)
        {
            return Err(BenchError::Config(format!(
                "视口宽高与瓦片边长必须为有限正数，实际 {}×{} / {}",
                self.width, self.height, self.tile_size
            )));
        }
        if self.max_level == 0 {
            return Err(BenchError::Config("max_level 必须 ≥ 1".to_string()));
        }
        if self.workers == 0 {
            return Err(BenchError::Config("workers 必须 ≥ 1".to_string()));
        }
        if self.pan_frames == 0 || self.zoom_frames == 0 {
            return Err(BenchError::Config(format!(
                "平移与缩放每轮帧数必须 ≥ 1，实际 {} / {}",
                self.pan_frames, self.zoom_frames
            )));
        }
        if self.measured_rounds == 0 {
            return Err(BenchError::Config("measured_rounds 必须 ≥ 1".to_string()));
        }
        Ok(())
    }

    /// 报告中的场景摘要；帧率场景只渲染点图层，面图层不参与帧率判定。
    pub fn summary(&self) -> ScenarioSummary {
        ScenarioSummary {
            width: self.width,
            height: self.height,
            tile_size: self.tile_size,
            max_level: self.max_level,
            memory_budget_bytes: self.memory_budget_bytes,
            workers: self.workers,
            pan_frames: self.pan_frames,
            zoom_frames: self.zoom_frames,
            warmup_rounds: self.warmup_rounds,
            measured_rounds: self.measured_rounds,
            render_points: self.dataset.point_count,
            render_polygons: 0,
        }
    }
}

/// 阻塞等待 future 完成（仅用于 wgpu 适配器/设备请求）。
struct ThreadWaker {
    thread: Thread,
    notified: AtomicBool,
}

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.notified.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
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
                while !state.notified.swap(false, Ordering::SeqCst) {
                    thread::park();
                }
            }
        }
    }
}

/// 已初始化的 GPU 上下文。
struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter: String,
    backend: String,
}

/// 创建 Metal 高性能适配器与设备；不可用时返回 None。
fn create_gpu() -> Option<GpuContext> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..Default::default()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .ok()?;
    let info = adapter.get_info();
    let limits = adapter.limits();
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.bench.p0.device"),
        required_features: wgpu::Features::empty(),
        // 面图元在 100 万面场景下单个批次可超过默认 256MB 缓冲上限，按适配器实际能力请求。
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some(GpuContext {
        device,
        queue,
        adapter: info.name,
        backend: format!("{:?}", info.backend),
    })
}

/// 构造指定中心与缩放的相机。
fn camera_at(
    center_x: f64,
    center_y: f64,
    width: f64,
    height: f64,
    scale: f64,
) -> BenchResult<Camera> {
    let mut camera = Camera::new(center_x, center_y, width, height)?;
    camera.set_scale(scale)?;
    Ok(camera)
}

/// 把图层错误映射为基准错误。
fn engine_error(error: hgis_core::HgisError) -> BenchError {
    BenchError::Engine(error.to_string())
}

/// 预热：提交当前相机请求、等待后台瓦片构建完成并接入结果。
fn warm(manager: &mut LodManager, layers: &[Layer], camera: &Camera) -> BenchResult<()> {
    let _ = manager.update(layers, camera)?;
    manager.wait_idle(layers, WARM_TIMEOUT);
    let _ = manager.update(layers, camera)?;
    Ok(())
}

/// 由编译后的 LOD 场景提取最后一帧摘要。
fn lod_summary(compiled: &CompiledLod) -> LodSummary {
    let stats = compiled.lod_stats();
    let scene = compiled.stats();
    LodSummary {
        level: stats.level,
        tiles: stats.tiles,
        ready: stats.ready,
        pending: stats.pending,
        fallbacks: stats.fallbacks,
        memory_tiles: stats.memory_tiles,
        memory_bytes: stats.memory_bytes,
        batches: scene.batches,
        draw_calls: compiled.draw_calls(),
        features: scene.features,
    }
}

/// 执行一轮帧测量：逐相机编译 LOD 帧、提交并轮询设备，返回逐帧耗时（毫秒）与最后一帧摘要。
fn run_round(
    manager: &mut LodManager,
    gpu: &GpuContext,
    layers: &[Layer],
    cameras: &[Camera],
) -> BenchResult<(Vec<f64>, Option<LodSummary>)> {
    let mut samples = Vec::with_capacity(cameras.len());
    let mut last_summary = None;
    for (index, camera) in cameras.iter().enumerate() {
        let started = Instant::now();
        let compiled = manager.compile_with_queue(&gpu.device, Some(&gpu.queue), layers, camera)?;
        // 与真实帧一致：提交（清空 queue.write_buffer 的暂存拷贝）并回收已完成提交，
        // 否则暂存内存只在「下一次提交完成」后才释放，多轮测量会持续累积。
        gpu.queue.submit(std::iter::empty());
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        samples.push(elapsed_ms);
        let _ = std::hint::black_box((compiled.draw_calls(), compiled.stats().features));
        if index + 1 == cameras.len() {
            last_summary = Some(lod_summary(&compiled));
        }
    }
    Ok((samples, last_summary))
}

/// 峰值 RSS：采样点最大值与数据集估算的较大值；全部采样不可用时返回 None。
fn peak_rss(samples: &[Option<u64>], dataset_estimated_bytes: usize) -> Option<u64> {
    samples
        .iter()
        .flatten()
        .copied()
        .max()
        .map(|peak| peak.max(dataset_estimated_bytes as u64))
}

/// 运行 P0 百万要素基准并返回完整报告（不写文件）。
pub fn run_p0(config: &ScenarioConfig) -> BenchResult<P0Report> {
    config.validate()?;
    let baseline_rss = current_rss_bytes();
    let dataset = SynthDataset::generate(config.dataset.clone())?;
    let after_generate_rss = current_rss_bytes();
    let (points, polygons, manifest) = dataset.into_parts();
    let dataset_estimated_bytes = manifest.estimated_bytes;

    let environment = EnvironmentReport {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu: cpu_model(),
        logical_cpus: thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get),
    };

    let mut memory = MemoryReport {
        baseline_rss_bytes: baseline_rss,
        after_generate_rss_bytes: after_generate_rss,
        after_warm_rss_bytes: after_generate_rss,
        after_bench_rss_bytes: after_generate_rss,
        peak_rss_bytes: None,
        dataset_estimated_bytes,
        lod_cache_bytes: 0,
        idle_target_bytes: IDLE_MEMORY_TARGET_BYTES,
        note: "RSS 为进程内采样（macOS ps -o rss= -p <pid> / Linux /proc/self/status 的 VmRSS）；峰值取采样点与合成数据集估算的较大值；不含 SwiftUI 应用壳与 Metal 显存。".to_string(),
    };

    let Some(gpu) = create_gpu() else {
        memory.peak_rss_bytes = peak_rss(
            &[memory.baseline_rss_bytes, memory.after_generate_rss_bytes],
            dataset_estimated_bytes,
        );
        return Ok(P0Report {
            schema: REPORT_SCHEMA.to_string(),
            dataset: manifest,
            scenario: config.summary(),
            target_fps: TARGET_FPS,
            frame_budget_ms: FRAME_BUDGET_MS,
            meets_target: false,
            render: RenderReport {
                gpu_available: false,
                adapter: None,
                backend: None,
                skipped_reason: Some(
                    "没有可用的 Metal 适配器，或 wgpu 设备创建失败；跳过帧率测量".to_string(),
                ),
                pan: None,
                zoom: None,
                lod: None,
            },
            memory,
            environment,
        });
    };

    let [min_x, min_y, max_x, max_y] = config.dataset.extent;
    let center_x = (min_x + max_x) * 0.5;
    let center_y = (min_y + max_y) * 0.5;
    let extent = Extent::new(min_x, min_y, max_x, max_y)
        .map_err(|error| BenchError::Engine(error.to_string()))?;
    let root = RootBounds::new(extent, config.tile_size, config.max_level).map_err(engine_error)?;
    let lod_config = LodConfig::new(root)
        .with_workers(config.workers)
        .with_memory_budget(config.memory_budget_bytes);
    let mut manager = LodManager::new(lod_config)?;

    // 帧率场景只渲染点图层（对齐 T0034 已通过的百万要素基线）；
    // 面数据集已参与生成、校验和与生成后内存统计，但不进入逐帧投影/三角化路径。
    drop(polygons);
    let point_symbol = PointSymbol::new([0.9, 0.2, 0.2, 1.0], 3.0).map_err(engine_error)?;
    let layers = vec![Layer::new(
        1,
        "bench-points",
        LayerSymbol::Point(point_symbol),
        points,
    )];

    // 平移：中心沿椭圆轨迹移动（覆盖相邻瓦片切换），保持 scale=1。
    let pan_dx = config.width * (40.0 / DEFAULT_WIDTH);
    let pan_dy = config.height * (24.0 / DEFAULT_HEIGHT);
    let pan_cameras = (0..config.pan_frames)
        .map(|index| {
            let angle = index as f64 / config.pan_frames as f64 * std::f64::consts::TAU;
            camera_at(
                center_x + angle.cos() * pan_dx,
                center_y + angle.sin() * pan_dy,
                config.width,
                config.height,
                1.0,
            )
        })
        .collect::<BenchResult<Vec<_>>>()?;
    // 缩放：scale 1.0 → 2.0 → 1.0 往返（跨过 level 2 → 3 阈值）。
    let zoom_cameras = (0..config.zoom_frames)
        .map(|index| {
            let t = if config.zoom_frames == 1 {
                0.0
            } else {
                (index as f64 / (config.zoom_frames - 1) as f64 * std::f64::consts::PI).sin()
            };
            camera_at(center_x, center_y, config.width, config.height, 1.0 + t)
        })
        .collect::<BenchResult<Vec<_>>>()?;

    // 初始相机与路径涉及层级的瓦片全部预热（构建并接入 LRU）。
    let center_camera = camera_at(center_x, center_y, config.width, config.height, 1.0)?;
    warm(&mut manager, &layers, &center_camera)?;
    for camera in pan_cameras.iter().chain(zoom_cameras.iter()) {
        warm(&mut manager, &layers, camera)?;
    }
    memory.after_warm_rss_bytes = current_rss_bytes();

    // 预热轮：完整执行平移/缩放但不记录样本。
    for _ in 0..config.warmup_rounds {
        let _ = run_round(&mut manager, &gpu, &layers, &pan_cameras)?;
        let _ = run_round(&mut manager, &gpu, &layers, &zoom_cameras)?;
    }

    let mut pan_rounds = Vec::with_capacity(config.measured_rounds);
    let mut zoom_rounds = Vec::with_capacity(config.measured_rounds);
    let mut last_lod = None;
    for _ in 0..config.measured_rounds {
        let (pan_samples, _) = run_round(&mut manager, &gpu, &layers, &pan_cameras)?;
        pan_rounds.push(pan_samples);
        let (zoom_samples, lod) = run_round(&mut manager, &gpu, &layers, &zoom_cameras)?;
        zoom_rounds.push(zoom_samples);
        last_lod = lod;
    }
    memory.after_bench_rss_bytes = current_rss_bytes();
    memory.lod_cache_bytes = last_lod.as_ref().map_or(0, |lod| lod.memory_bytes);
    memory.peak_rss_bytes = peak_rss(
        &[
            memory.baseline_rss_bytes,
            memory.after_generate_rss_bytes,
            memory.after_warm_rss_bytes,
            memory.after_bench_rss_bytes,
        ],
        dataset_estimated_bytes,
    );

    let pan = PhaseReport::from_rounds(&pan_rounds, TARGET_FPS)
        .ok_or_else(|| BenchError::Config("平移路径没有帧样本".to_string()))?;
    let zoom = PhaseReport::from_rounds(&zoom_rounds, TARGET_FPS)
        .ok_or_else(|| BenchError::Config("缩放路径没有帧样本".to_string()))?;
    let meets_target = pan.meets_target && zoom.meets_target;

    Ok(P0Report {
        schema: REPORT_SCHEMA.to_string(),
        dataset: manifest,
        scenario: config.summary(),
        target_fps: TARGET_FPS,
        frame_budget_ms: FRAME_BUDGET_MS,
        meets_target,
        render: RenderReport {
            gpu_available: true,
            adapter: Some(gpu.adapter),
            backend: Some(gpu.backend),
            skipped_reason: None,
            pan: Some(pan),
            zoom: Some(zoom),
            lod: last_lod,
        },
        memory,
        environment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_sized_for_p0() {
        let config = ScenarioConfig::default();
        config.validate().expect("默认配置合法");
        assert_eq!(config.dataset.point_count, 1_000_000);
        assert_eq!(config.dataset.polygon_count, 1_000_000);
        assert_eq!(config.dataset.polygon_vertices, 5);
        assert_eq!(config.width, 1920.0);
        assert_eq!(config.height, 1080.0);
        assert_eq!(config.tile_size, 512.0);
        let summary = config.summary();
        assert_eq!(summary.render_points, 1_000_000);
        assert_eq!(summary.render_polygons, 0);
        assert_eq!(summary.pan_frames, config.pan_frames);
        assert_eq!(summary.zoom_frames, config.zoom_frames);
        assert_eq!(summary.measured_rounds, config.measured_rounds);
    }

    #[test]
    fn invalid_scenario_fields_are_rejected() {
        let config = ScenarioConfig {
            width: 0.0,
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ScenarioConfig {
            workers: 0,
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ScenarioConfig {
            max_level: 0,
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ScenarioConfig {
            pan_frames: 0,
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ScenarioConfig {
            measured_rounds: 0,
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ScenarioConfig {
            dataset: SynthConfig {
                polygon_vertices: 2,
                ..SynthConfig::default()
            },
            ..ScenarioConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn peak_rss_uses_dataset_estimate_as_floor() {
        assert_eq!(peak_rss(&[None, None], 100), None);
        assert_eq!(peak_rss(&[Some(50), None], 100), Some(100));
        assert_eq!(peak_rss(&[Some(50), Some(200)], 100), Some(200));
    }

    #[test]
    fn camera_paths_are_deterministic() {
        let config = ScenarioConfig::default();
        let extent = config.dataset.extent;
        let center_x = (extent[0] + extent[2]) * 0.5;
        let center_y = (extent[1] + extent[3]) * 0.5;
        let a = camera_at(center_x, center_y, config.width, config.height, 1.0).expect("相机");
        let b = camera_at(center_x, center_y, config.width, config.height, 1.0).expect("相机");
        assert_eq!(a.center(), b.center());
        assert_eq!(a.scale(), b.scale());
    }
}
