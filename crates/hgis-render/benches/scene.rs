//! T0033 场景编译基准：`cargo bench -p hgis-render scene`
//!
//! 覆盖编译路径（图层 → 符号 → 批次 → GPU 上传）与缓存命中路径（[`SceneCache::update`] 键未变），
//! 用于验证「缓存命中不重新编译/上传」。无可用 Metal 适配器时跳过并打印提示。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use hgis_geom::{Geometry, LineString, Point, Polygon};
use hgis_render::Camera;
use hgis_render::scene::{
    Layer, LayerSymbol, LineSymbol, PointSymbol, PolygonSymbol, SceneCache, SceneCompiler,
};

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

struct Gpu {
    device: wgpu::Device,
}

fn create_gpu() -> Option<Gpu> {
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
    let (device, _queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.scene.bench.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some(Gpu { device })
}

fn bench_camera() -> Camera {
    Camera::new(0.0, 0.0, 1920.0, 1080.0).expect("相机")
}

/// `count` 个均匀分布在视口世界范围内的点要素。
fn point_features(count: usize) -> Vec<Geometry> {
    let cols = (count as f64).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    (0..count)
        .map(|index| {
            let col = index % cols;
            let row = index / cols;
            let x = -960.0 + (col as f64 + 0.5) / cols as f64 * 1920.0;
            let y = -540.0 + (row as f64 + 0.5) / rows as f64 * 1080.0;
            Geometry::Point(Point::new(x, y))
        })
        .collect()
}

/// `count` 条 10 点折线，横向跨越视口。
fn line_features(count: usize) -> Vec<Geometry> {
    (0..count)
        .map(|index| {
            let base_y = -540.0 + (index as f64 + 0.5) / count as f64 * 1080.0;
            let coords: Vec<(f64, f64)> = (0..10)
                .map(|p| {
                    let x = -960.0 + (p as f64 + 0.5) / 10.0 * 1920.0;
                    let y = base_y + if p % 2 == 0 { -6.0 } else { 6.0 };
                    (x, y)
                })
                .collect();
            Geometry::LineString(LineString::from_xy(&coords))
        })
        .collect()
}

/// `count` 个 40×40 方形面，均匀铺在视口内。
fn polygon_features(count: usize) -> Vec<Geometry> {
    let cols = (count as f64).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    let cell_w = 1920.0 / cols as f64;
    let cell_h = 1080.0 / rows as f64;
    (0..count)
        .map(|index| {
            let col = index % cols;
            let row = index / cols;
            let cx = -960.0 + (col as f64 + 0.5) * cell_w;
            let cy = -540.0 + (row as f64 + 0.5) * cell_h;
            let half = (cell_w.min(cell_h) * 0.3).max(1.0);
            Geometry::Polygon(Polygon::new(LineString::from_xy(&[
                (cx - half, cy - half),
                (cx + half, cy - half),
                (cx + half, cy + half),
                (cx - half, cy + half),
            ])))
        })
        .collect()
}

fn point_layer(count: usize) -> Layer {
    Layer::new(
        1,
        "bench-points",
        LayerSymbol::Point(PointSymbol::new([0.9, 0.2, 0.2, 1.0], 4.0).expect("点符号")),
        point_features(count),
    )
}

fn bench_scene(c: &mut Criterion) {
    let Some(gpu) = create_gpu() else {
        eprintln!("跳过场景编译基准：没有可用的 Metal 适配器");
        return;
    };
    let compiler = SceneCompiler::new();
    let camera = bench_camera();

    let points = point_layer(100_000);
    let mut group = c.benchmark_group("scene_compile");
    group.throughput(Throughput::Elements(100_000));
    group.bench_function("points_100k_1080p", |b| {
        b.iter(|| {
            let scene = compiler
                .compile(&gpu.device, std::slice::from_ref(&points), &camera)
                .expect("编译点图层");
            std::hint::black_box(scene.draw_calls())
        });
    });
    group.finish();

    let lines = Layer::new(
        2,
        "bench-lines",
        LayerSymbol::Line(LineSymbol::new([0.2, 0.8, 0.2, 1.0], 1.5).expect("线符号")),
        line_features(5_000),
    );
    let mut group = c.benchmark_group("scene_compile");
    group.throughput(Throughput::Elements(5_000));
    group.bench_function("lines_5k_1080p", |b| {
        b.iter(|| {
            let scene = compiler
                .compile(&gpu.device, std::slice::from_ref(&lines), &camera)
                .expect("编译线图层");
            std::hint::black_box(scene.draw_calls())
        });
    });
    group.finish();

    let polygons = Layer::new(
        3,
        "bench-polygons",
        LayerSymbol::Polygon(PolygonSymbol::new([0.2, 0.4, 0.9, 0.8]).expect("面符号")),
        polygon_features(1_000),
    );
    let mut group = c.benchmark_group("scene_compile");
    group.throughput(Throughput::Elements(1_000));
    group.bench_function("polygons_1k_1080p", |b| {
        b.iter(|| {
            let scene = compiler
                .compile(&gpu.device, std::slice::from_ref(&polygons), &camera)
                .expect("编译面图层");
            std::hint::black_box(scene.draw_calls())
        });
    });
    group.finish();

    // 缓存命中：同一相机与图层重复 update 不应重新编译/上传
    let layers = vec![points.clone(), lines, polygons];
    let mut cache = SceneCache::new();
    cache
        .update(&gpu.device, &compiler, &layers, &camera)
        .expect("预热缓存");
    let mut group = c.benchmark_group("scene_cache");
    group.bench_function("hit_100k_points_plus_lines_polygons", |b| {
        b.iter(|| {
            let scene = cache
                .update(&gpu.device, &compiler, &layers, &camera)
                .expect("缓存命中");
            std::hint::black_box(scene.draw_calls())
        });
    });
    group.finish();
}

criterion_group!(benches, bench_scene);
criterion_main!(benches);
