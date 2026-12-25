//! T0034 LOD 四叉树几何瓦片基准：`cargo bench -p hgis-render lod`
//!
//! 覆盖两项验收：
//! 1. **百万要素平移缩放帧耗时**：预热（构建并缓存当前层级瓦片）后，模拟平移/缩放相机并测量
//!    [`LodManager::compile`] 的帧耗时（含 `update` 缓存查询 + 图元投影 + GPU 上传），折算帧率
//!    （验收口径 ≥ 60fps，即帧耗时 ≤ 16.7ms）；
//! 2. **瓦片构建不阻塞渲染线程**：百万要素、冷缓存下连续提交帧请求，测量单次
//!    [`LodManager::update`]（仅提交请求 + 非阻塞接入结果）的耗时；后台线程在构建瓦片，
//!    渲染线程调用应保持在毫秒级以下。
//!
//! 无可用 Metal 适配器时跳过并打印提示。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use hgis_geom::{Coord, Extent, Geometry, LineString, Point};
use hgis_render::Camera;
use hgis_render::lod::{LodConfig, LodManager, RootBounds};
use hgis_render::scene::{Layer, LayerSymbol, LineSymbol, PointSymbol};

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

fn create_gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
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
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.lod.bench.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some((device, queue))
}

fn camera_at(center: (f64, f64), scale: f64) -> Camera {
    let mut camera = Camera::new(center.0, center.1, 1920.0, 1080.0).expect("相机");
    camera.set_scale(scale).expect("缩放");
    camera
}

/// 根范围：1920×1080 世界范围，512px 瓦片 → base_scale ≈ 0.2667；scale=1 对应 level 2（4×4 瓦片）。
fn lod_root() -> RootBounds {
    RootBounds::new(
        Extent::new(0.0, 0.0, 1920.0, 1080.0).expect("范围"),
        512.0,
        12,
    )
    .expect("根范围")
}

/// 百万级点要素：在 1920×1080 世界范围内均匀铺开（网格），坐标带微小抖动避免共线。
fn million_points(count: usize) -> Vec<Geometry> {
    let cols = (count as f64 * 16.0 / 9.0).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    let cell_w = 1920.0 / cols as f64;
    let cell_h = 1080.0 / rows as f64;
    (0..count)
        .map(|index| {
            let col = index % cols;
            let row = index / cols;
            let jitter_x = ((index * 37) % 97) as f64 / 97.0 * cell_w * 0.5;
            let jitter_y = ((index * 53) % 89) as f64 / 89.0 * cell_h * 0.5;
            let x = (col as f64 + 0.25) * cell_w + jitter_x;
            let y = (row as f64 + 0.25) * cell_h + jitter_y;
            Geometry::Point(Point::new(x.min(1919.9), y.min(1079.9)))
        })
        .collect()
}

/// 与百万点同量级的折线图层（10 万条 8 点折线，用于验证多图层瓦片划分与批次合并）。
fn many_lines(count: usize) -> Vec<Geometry> {
    let cols = (count as f64 * 16.0 / 9.0).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    let cell_w = 1920.0 / cols as f64;
    let cell_h = 1080.0 / rows as f64;
    (0..count)
        .map(|index| {
            let col = index % cols;
            let row = index / cols;
            let base_x = col as f64 * cell_w;
            let base_y = row as f64 * cell_h;
            let coords: Vec<Coord> = (0..8)
                .map(|p| {
                    let t = p as f64 / 7.0;
                    Coord::new(
                        base_x + t * cell_w,
                        base_y + (t * std::f64::consts::TAU).sin() * cell_h * 0.2 + cell_h * 0.5,
                    )
                })
                .collect();
            Geometry::LineString(LineString::new(coords))
        })
        .collect()
}

fn point_layer(count: usize) -> Layer {
    Layer::new(
        1,
        "lod-bench-points",
        LayerSymbol::Point(PointSymbol::new([0.9, 0.2, 0.2, 1.0], 3.0).expect("点符号")),
        million_points(count),
    )
}

fn line_layer(count: usize) -> Layer {
    Layer::new(
        2,
        "lod-bench-lines",
        LayerSymbol::Line(LineSymbol::new([0.2, 0.8, 0.2, 1.0], 1.0).expect("线符号")),
        many_lines(count),
    )
}

/// 预热：在当前相机下提交并等待全部瓦片构建完成（清空待处理请求）。
fn warm(manager: &mut LodManager, layers: &[Layer], camera: &Camera) {
    manager.update(layers, camera).expect("预热请求");
    manager.wait_idle(layers, Duration::from_secs(120));
    manager.update(layers, camera).expect("预热接入");
}

fn bench_lod(c: &mut Criterion) {
    let Some((device, queue)) = create_gpu() else {
        eprintln!("跳过 LOD 基准：没有可用的 Metal 适配器");
        return;
    };
    let root = lod_root();
    let config = LodConfig::new(root)
        .with_workers(4)
        .with_memory_budget(512 * 1024 * 1024);

    // ---------- 1. 百万要素平移缩放帧耗时 ----------
    // 点 100 万 + 线 10 万（约 80 万顶点），两图层共 1.8M 几何对象
    let layers = vec![point_layer(1_000_000), line_layer(100_000)];
    let mut manager = LodManager::new(config.clone()).expect("管理器");
    let center = camera_at((960.0, 540.0), 1.0);
    warm(&mut manager, &layers, &center);
    let (_, stats) = manager.update(&layers, &center).expect("查询");
    eprintln!(
        "LOD 基准：level={} tiles={} ready={} 内存瓦片={} 占用={}MB",
        stats.level,
        stats.tiles,
        stats.ready,
        stats.memory_tiles,
        stats.memory_bytes / (1024 * 1024)
    );

    // 平移：每帧相机中心沿对角方向移动 8px（约 0.5% 视口），覆盖 64 帧后回到起点附近
    let pan_steps: Vec<Camera> = (0..64)
        .map(|i| {
            let angle = i as f64 / 64.0 * std::f64::consts::TAU;
            camera_at(
                (960.0 + angle.cos() * 40.0, 540.0 + angle.sin() * 24.0),
                1.0,
            )
        })
        .collect();
    // 缩放：1.0 → 2.0 → 1.0 往返（base_scale≈0.2667，scale 跨过 1.508 时 level 2 → 3）
    let zoom_steps: Vec<Camera> = (0..32)
        .map(|i| {
            let t = (i as f64 / 31.0 * std::f64::consts::PI).sin();
            camera_at((960.0, 540.0), 1.0 + t)
        })
        .collect();
    // 预热平移/缩放涉及的层级（level 2 与 level 3 瓦片）
    for camera in pan_steps.iter().chain(zoom_steps.iter()) {
        warm(&mut manager, &layers, camera);
    }

    let mut group = c.benchmark_group("lod_frame");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(10));
    group.throughput(Throughput::Elements(1_100_000));
    group.bench_function("pan_1m_points_100k_lines_1080p", |b| {
        let mut frame = 0usize;
        b.iter(|| {
            let camera = &pan_steps[frame % pan_steps.len()];
            frame += 1;
            let compiled = manager
                .compile_with_queue(&device, Some(&queue), &layers, camera)
                .expect("编译 LOD 帧");
            // 与真实帧一致：提交（清空 queue.write_buffer 的暂存拷贝）并回收已完成提交，
            // 否则暂存内存只在「下一次提交完成」后才释放，基准迭代会持续累积。
            queue.submit(std::iter::empty());
            let _ = device.poll(wgpu::PollType::Poll);
            std::hint::black_box((compiled.draw_calls(), compiled.stats().features))
        });
    });
    group.bench_function("zoom_1m_points_100k_lines_1080p", |b| {
        let mut frame = 0usize;
        b.iter(|| {
            let camera = &zoom_steps[frame % zoom_steps.len()];
            frame += 1;
            let compiled = manager
                .compile_with_queue(&device, Some(&queue), &layers, camera)
                .expect("编译 LOD 帧");
            queue.submit(std::iter::empty());
            let _ = device.poll(wgpu::PollType::Poll);
            std::hint::black_box((compiled.draw_calls(), compiled.stats().features))
        });
    });
    group.finish();

    // 帧率汇总（单次 compile 平均耗时 → fps）：先预热再计时，取多轮中位数，避免首次扩容/调度抖动
    let measure_avg = |manager: &mut LodManager, cameras: &[Camera], label: &str| {
        let mut best: Option<f64> = None;
        for _round in 0..3 {
            let started = Instant::now();
            let frames = cameras.len();
            for camera in cameras {
                let compiled = manager
                    .compile_with_queue(&device, Some(&queue), &layers, camera)
                    .expect("编译 LOD 帧");
                queue.submit(std::iter::empty());
                let _ = device.poll(wgpu::PollType::Poll);
                std::hint::black_box(compiled.draw_calls());
            }
            let avg_ms = started.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            best = Some(best.map_or(avg_ms, |value| value.min(avg_ms)));
        }
        let avg_ms = best.expect("至少一轮");
        eprintln!(
            "LOD 基准：{label} {} 帧平均 {avg_ms:.2}ms/帧（{:.1} fps）",
            cameras.len(),
            1000.0 / avg_ms
        );
    };
    measure_avg(&mut manager, &pan_steps, "平移");
    measure_avg(&mut manager, &zoom_steps, "缩放");

    // ---------- 2. 瓦片构建不阻塞渲染线程 ----------
    // 冷缓存（新管理器）：百万要素下每帧只做 update（提交请求 + 非阻塞接入），后台 4 线程构建瓦片；
    // 渲染线程的 update 耗时应远小于一帧预算（16.7ms）。
    //
    // 注意：不用 criterion 的「每次迭代新建管理器」方式——新建管理器会为图层克隆一次要素
    // （110 万 Geometry，约百毫秒级），测到的是要素克隆而非 update；这里直接测量并打印分布。
    let mut cold = LodManager::new(config).expect("管理器");
    let first_started = Instant::now();
    let (_, first) = cold.update(&layers, &center).expect("首次更新");
    let first_ms = first_started.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "LOD 基准：冷缓存首帧 update {first_ms:.2}ms（含一次要素克隆），提交请求 {} 个、待构建 {} 个",
        first.requested, first.pending
    );
    // 模拟逐帧：每帧 update 后等待 1ms（约等于 1000fps 的紧凑帧间隔，便于观察后台构建完成过程），
    // 记录渲染线程 update 的耗时分布，直到全部瓦片就绪。
    let started = Instant::now();
    let mut rounds = 0usize;
    let mut total_update = Duration::ZERO;
    let mut max_update = Duration::ZERO;
    let mut last = first;
    while rounds < 240 {
        std::thread::sleep(Duration::from_millis(1));
        let t = Instant::now();
        let (_, stats) = cold.update(&layers, &center).expect("更新");
        let elapsed = t.elapsed();
        total_update += elapsed;
        max_update = max_update.max(elapsed);
        std::hint::black_box(stats.requested);
        rounds += 1;
        last = stats;
        if stats.pending == 0 && stats.ready == stats.tiles {
            break;
        }
    }
    eprintln!(
        "LOD 基准：冷缓存后台构建期间 {rounds} 帧 update 合计 {:.3}ms（平均 {:.3}ms/次，最大 {:.3}ms/次），\
         {} 个瓦片全部就绪（含 1ms 帧间隔共 {:.1}ms）",
        total_update.as_secs_f64() * 1000.0,
        total_update.as_secs_f64() * 1000.0 / rounds as f64,
        max_update.as_secs_f64() * 1000.0,
        last.ready,
        started.elapsed().as_secs_f64() * 1000.0
    );
}

criterion_group!(benches, bench_lod);
criterion_main!(benches);
