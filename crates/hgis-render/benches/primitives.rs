//! T0032 基础图元基准：`cargo bench -p hgis-render primitives`
//!
//! 覆盖 CPU 构建（100 万点场景、5 万线段折线、带洞圆面三角化）与 GPU 渲染（离屏 1920×1080，
//! 1 百万实例化点 / 5 万线段），用于观察批次构建、上传与单帧耗时量级。
//! 无可用 Metal 适配器时跳过 GPU 组并打印提示。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use hgis_render::primitives::{
    LineJoin, LineStrip, LineStyle, PointInstance, PreparedPrimitives, PrimitiveRenderer,
    PrimitiveScene, build_line_geometry, triangulate_polygon,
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
    queue: wgpu::Queue,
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
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.primitives.bench.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some(Gpu { device, queue })
}

fn point_scene(count: usize, width: f32, height: f32, size: f32) -> PrimitiveScene {
    let mut scene = PrimitiveScene::new();
    scene.points.reserve(count);
    let cols = (count as f32).sqrt().ceil() as usize;
    for index in 0..count {
        let col = (index % cols) as f32;
        let row = (index / cols) as f32;
        let x = (col + 0.5) / cols as f32 * width;
        let y = (row + 0.5) / (count.div_ceil(cols) as f32) * height;
        let shade = (index % 251) as f32 / 251.0;
        scene.points.push(PointInstance {
            color: [shade, 0.5, 1.0 - shade, 1.0],
            position: [x, y],
            size,
            rotation: 0.0,
        });
    }
    scene
}

fn line_strips(count: usize, points_per_line: usize, width: f32, height: f32) -> Vec<LineStrip> {
    let style = LineStyle::new(1.5, [0.9, 0.3, 0.2, 1.0])
        .expect("线样式")
        .with_join(LineJoin::Miter);
    let mut strips = Vec::with_capacity(count);
    for index in 0..count {
        let base_y = (index as f32 + 0.5) / count as f32 * height;
        let mut points = Vec::with_capacity(points_per_line);
        for p in 0..points_per_line {
            let x = (p as f32 + 0.5) / points_per_line as f32 * width;
            let y = base_y + ((p % 2) as f32 - 0.5) * 6.0;
            points.push([x, y]);
        }
        strips.push(LineStrip::new(points, style).expect("折线"));
    }
    strips
}

fn circle(cx: f32, cy: f32, radius: f32, segments: usize) -> Vec<[f32; 2]> {
    (0..segments)
        .map(|i| {
            let angle = std::f32::consts::TAU * i as f32 / segments as f32;
            [cx + radius * angle.cos(), cy + radius * angle.sin()]
        })
        .collect()
}

fn bench_cpu(c: &mut Criterion) {
    let mut group = c.benchmark_group("primitives_cpu");
    group.throughput(Throughput::Elements(1_000_000));
    group.bench_function("points_build_1m", |b| {
        b.iter(|| {
            let scene = point_scene(1_000_000, 1920.0, 1080.0, 2.0);
            std::hint::black_box(scene.points.len())
        });
    });
    group.finish();

    let mut group = c.benchmark_group("primitives_cpu");
    group.throughput(Throughput::Elements(50_000));
    let strips = line_strips(5_000, 10, 1920.0, 1080.0);
    group.bench_function("lines_build_50k_segments", |b| {
        b.iter(|| {
            let geometry = build_line_geometry(&strips).expect("线几何");
            std::hint::black_box(geometry.segments.len() + geometry.joins.len())
        });
    });
    group.finish();

    let outer = circle(960.0, 540.0, 480.0, 256);
    let holes: Vec<Vec<[f32; 2]>> = (0..8)
        .map(|i| {
            let angle = std::f32::consts::TAU * i as f32 / 8.0;
            circle(
                960.0 + 260.0 * angle.cos(),
                540.0 + 260.0 * angle.sin(),
                36.0,
                32,
            )
        })
        .collect();
    let mut group = c.benchmark_group("primitives_cpu");
    group.bench_function("polygon_triangulate_256_with_8_holes", |b| {
        b.iter(|| {
            let mesh = triangulate_polygon(&outer, &holes).expect("三角化");
            std::hint::black_box(mesh.triangle_count())
        });
    });
    group.finish();
}

fn create_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.primitives.bench.target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn bench_gpu(c: &mut Criterion) {
    let Some(gpu) = create_gpu() else {
        eprintln!("跳过 GPU 基准：没有可用的 Metal 适配器");
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let (width, height) = (1920u32, 1080u32);
    let (_texture, view) = create_target(&gpu.device, width, height);
    let renderer = PrimitiveRenderer::new(&gpu.device, &gpu.queue, format);

    // 100 万实例化点（直径 2px）
    let points = point_scene(1_000_000, width as f32, height as f32, 2.0);
    let prepared_points = PreparedPrimitives::prepare(&gpu.device, &points).expect("准备点");
    let mut group = c.benchmark_group("primitives_gpu");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(1_000_000));
    group.bench_function("points_render_1m_1080p", |b| {
        b.iter(|| {
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            renderer.render(
                &mut encoder,
                &view,
                (width, height),
                Some(wgpu::Color::TRANSPARENT),
                &prepared_points,
            );
            gpu.queue.submit(Some(encoder.finish()));
            gpu.device
                .poll(wgpu::PollType::wait())
                .expect("等待 GPU 完成失败");
        });
    });
    group.bench_function("points_prepare_upload_1m", |b| {
        b.iter(|| {
            let prepared = PreparedPrimitives::prepare(&gpu.device, &points).expect("准备点");
            std::hint::black_box(prepared.counts())
        });
    });
    group.finish();

    // 5 万线段（5000 条 10 点折线）
    let strips = line_strips(5_000, 10, width as f32, height as f32);
    let mut line_scene = PrimitiveScene::new();
    line_scene.lines = strips;
    let prepared_lines = PreparedPrimitives::prepare(&gpu.device, &line_scene).expect("准备线");
    let mut group = c.benchmark_group("primitives_gpu");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(50_000));
    group.bench_function("lines_render_50k_1080p", |b| {
        b.iter(|| {
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            renderer.render(
                &mut encoder,
                &view,
                (width, height),
                Some(wgpu::Color::TRANSPARENT),
                &prepared_lines,
            );
            gpu.queue.submit(Some(encoder.finish()));
            gpu.device
                .poll(wgpu::PollType::wait())
                .expect("等待 GPU 完成失败");
        });
    });
    group.finish();
}

criterion_group!(benches, bench_cpu, bench_gpu);
criterion_main!(benches);
