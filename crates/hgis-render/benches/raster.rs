//! T0035 栅格渲染基准：`cargo bench -p hgis-render raster`
//!
//! 覆盖两项验收：
//! 1. **10000×10000 栅格流畅平移缩放**：用 [`SyntheticRasterSource`] 构造 10000×10000 单波段
//!    栅格（7 级金字塔），1920×1080 视口下预热平移/缩放路径涉及的全部瓦片，再逐帧调用
//!    [`RasterManager::render_frame`]（顶点投影 + 瓦片绘制 + 提交/回收），折算帧率
//!    （验收口径 ≥ 60fps，即帧耗时 ≤ 16.7ms）；
//! 2. **拉伸切换无卡顿**：同一相机下每帧交替切换两种拉伸（0..255 ↔ 0..128），瓦片纹理命中
//!    缓存不重传，仅重建 256 级 LUT（1 KiB）并写参数；同时单独测量 [`RasterStyle::build_lut`]
//!    的 CPU 耗时。
//!
//! 无可用 Metal 适配器时跳过并打印提示。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use hgis_data::RasterDataType;
use hgis_geom::Extent;
use hgis_render::Camera;
use hgis_render::raster::{
    ColorRamp, RasterConfig, RasterLayer, RasterManager, RasterRenderer, RasterStyle, Stretch,
    SyntheticRasterSource,
};

const VIEWPORT: (u32, u32) = (1920, 1080);
const RASTER_SIZE: u32 = 10_000;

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
        label: Some("hgis.raster.bench.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some((device, queue))
}

fn camera_at(center: (f64, f64), scale: f64) -> Camera {
    let mut camera = Camera::new(
        center.0,
        center.1,
        f64::from(VIEWPORT.0),
        f64::from(VIEWPORT.1),
    )
    .expect("相机");
    camera.set_scale(scale).expect("缩放");
    camera
}

fn raster_extent() -> Extent {
    let size = f64::from(RASTER_SIZE);
    Extent::new(0.0, 0.0, size, size).expect("范围")
}

fn base_style() -> RasterStyle {
    RasterStyle::new(RasterDataType::UInt8, ColorRamp::elevation())
}

/// 提交一帧（清屏 + 栅格绘制），返回本帧统计。
fn render_one(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut RasterRenderer,
    manager: &mut RasterManager,
    target: &wgpu::TextureView,
    layers: &[RasterLayer],
    camera: &Camera,
) -> hgis_render::raster::RasterStats {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.raster.bench.encoder"),
    });
    let stats = manager
        .render_frame(
            renderer,
            device,
            queue,
            &mut encoder,
            target,
            VIEWPORT,
            Some(wgpu::Color::TRANSPARENT),
            layers,
            camera,
        )
        .expect("渲染栅格帧");
    queue.submit(Some(encoder.finish()));
    // 等待本帧 GPU 完成，使帧耗时包含真实光栅化/采样开销（而非仅 CPU 编码提交）。
    device
        .poll(wgpu::PollType::wait())
        .expect("等待 GPU 帧完成");
    stats
}

/// 预热相机路径：反复渲染直到路径上的瓦片全部上传完成（每帧受上传预算限制）。
fn warm(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut RasterRenderer,
    manager: &mut RasterManager,
    target: &wgpu::TextureView,
    layers: &[RasterLayer],
    cameras: &[Camera],
) {
    for _round in 0..32 {
        let mut pending = 0usize;
        for camera in cameras {
            let stats = render_one(device, queue, renderer, manager, target, layers, camera);
            pending += stats.pending;
        }
        if pending == 0 {
            return;
        }
    }
    panic!("预热 32 轮后仍有待加载瓦片");
}

fn bench_raster(c: &mut Criterion) {
    let Some((device, queue)) = create_gpu() else {
        eprintln!("跳过栅格基准：没有可用的 Metal 适配器");
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = RasterRenderer::new(&device, format);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.raster.bench.target"),
        size: wgpu::Extent3d {
            width: VIEWPORT.0,
            height: VIEWPORT.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let source = Arc::new(
        SyntheticRasterSource::new(raster_extent(), RASTER_SIZE, RASTER_SIZE, 1)
            .expect("合成栅格源"),
    );
    let layers = vec![RasterLayer::new(1, "dem", source).with_style(base_style())];
    let mut manager = RasterManager::new(RasterConfig::new());

    // 平移：scale=1.0（level 0），中心在 (5000,5000) 附近小幅环形移动（覆盖相邻瓦片边界）
    let pan_steps: Vec<Camera> = (0..64)
        .map(|i| {
            let angle = i as f64 / 64.0 * std::f64::consts::TAU;
            camera_at(
                (5000.0 + angle.cos() * 64.0, 5000.0 + angle.sin() * 64.0),
                1.0,
            )
        })
        .collect();
    // 缩放：scale 0.5 → 1.0 往返（跨 level 1 / level 0 切换）
    let zoom_steps: Vec<Camera> = (0..32)
        .map(|i| {
            let t = (i as f64 / 31.0 * std::f64::consts::PI).sin();
            camera_at((5000.0, 5000.0), 0.5 + 0.5 * t)
        })
        .collect();

    // 预热平移与缩放路径涉及的全部瓦片（两层级）
    warm(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        &target_view,
        &layers,
        &pan_steps,
    );
    warm(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        &target_view,
        &layers,
        &zoom_steps,
    );
    let (_, warm_stats) = {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let stats = manager
            .render_frame(
                &mut renderer,
                &device,
                &queue,
                &mut encoder,
                &target_view,
                VIEWPORT,
                Some(wgpu::Color::TRANSPARENT),
                &layers,
                &pan_steps[0],
            )
            .expect("预热后帧");
        queue.submit(Some(encoder.finish()));
        let _ = device.poll(wgpu::PollType::Poll);
        ((), stats)
    };
    eprintln!(
        "栅格基准：10000×10000 单波段，视口 {}×{}，瓦片 {}px；预热后 level={} tiles={} ready={} gpu_tiles={} \
         gpu={:.1}MB cpu_cache={} ({:.1}MB)",
        VIEWPORT.0,
        VIEWPORT.1,
        hgis_render::raster::DEFAULT_TILE_SIZE,
        warm_stats.per_layer[0].level,
        warm_stats.tiles,
        warm_stats.ready,
        warm_stats.gpu_tiles,
        warm_stats.gpu_bytes as f64 / (1024.0 * 1024.0),
        warm_stats.cpu_cache_tiles,
        warm_stats.cpu_cache_bytes as f64 / (1024.0 * 1024.0)
    );

    // ---------- 1. 10000×10000 平移缩放帧耗时 ----------
    let mut group = c.benchmark_group("raster_frame");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(10));
    group.throughput(Throughput::Elements(1));
    group.bench_function("pan_10k_1080p", |b| {
        let mut frame = 0usize;
        b.iter(|| {
            let camera = &pan_steps[frame % pan_steps.len()];
            frame += 1;
            let stats = render_one(
                &device,
                &queue,
                &mut renderer,
                &mut manager,
                &target_view,
                &layers,
                camera,
            );
            std::hint::black_box((stats.draw_calls, stats.uploads));
        });
    });
    group.bench_function("zoom_10k_1080p", |b| {
        let mut frame = 0usize;
        b.iter(|| {
            let camera = &zoom_steps[frame % zoom_steps.len()];
            frame += 1;
            let stats = render_one(
                &device,
                &queue,
                &mut renderer,
                &mut manager,
                &target_view,
                &layers,
                camera,
            );
            std::hint::black_box((stats.draw_calls, stats.uploads, stats.per_layer[0].level));
        });
    });
    group.finish();

    // 帧率汇总（单帧平均耗时 → fps）：预热后取多轮中位数/最小值，避免首次扩容/调度抖动
    let mut measure_avg = |manager: &mut RasterManager, cameras: &[Camera], label: &str| -> f64 {
        let mut best: Option<f64> = None;
        for _round in 0..3 {
            let started = Instant::now();
            for camera in cameras {
                let stats = render_one(
                    &device,
                    &queue,
                    &mut renderer,
                    manager,
                    &target_view,
                    &layers,
                    camera,
                );
                std::hint::black_box((stats.draw_calls, stats.uploads));
            }
            let avg_ms = started.elapsed().as_secs_f64() * 1000.0 / cameras.len() as f64;
            best = Some(best.map_or(avg_ms, |value| value.min(avg_ms)));
        }
        let avg_ms = best.expect("至少一轮");
        eprintln!(
            "栅格基准：{label} {} 帧平均 {avg_ms:.2}ms/帧（{:.1} fps）",
            cameras.len(),
            1000.0 / avg_ms
        );
        avg_ms
    };
    let _ = measure_avg(&mut manager, &pan_steps, "平移（level 0）");
    let _ = measure_avg(&mut manager, &zoom_steps, "缩放（level 0/1）");

    // ---------- 2. 拉伸切换无卡顿 ----------
    // 同一图层同一相机，每帧交替切换拉伸：瓦片命中 GPU 缓存（uploads=0），仅重写 1 KiB LUT。
    let style_a = base_style().with_stretch(Stretch::linear(0.0, 255.0).expect("拉伸"));
    let style_b = base_style().with_stretch(Stretch::linear(0.0, 128.0).expect("拉伸"));
    let layer_a = layers[0].clone().with_style(style_a.clone());
    let layer_b = layers[0].clone().with_style(style_b.clone());
    let camera = &pan_steps[0];
    let before = render_one(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        &target_view,
        std::slice::from_ref(&layer_a),
        camera,
    );
    let switched = render_one(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        &target_view,
        std::slice::from_ref(&layer_b),
        camera,
    );
    assert_eq!(switched.uploads, 0, "拉伸切换不应重传瓦片（仅重写 LUT）");
    assert_eq!(
        switched.lut_updates,
        before.lut_updates + 1,
        "拉伸切换应重建 1 次 LUT"
    );

    let mut stretch_group = c.benchmark_group("raster_stretch");
    stretch_group.sample_size(20);
    stretch_group.measurement_time(Duration::from_secs(10));
    stretch_group.bench_function("stretch_switch_10k_1080p", |b| {
        let mut flip = false;
        b.iter(|| {
            flip = !flip;
            let layer = if flip { &layer_b } else { &layer_a };
            let stats = render_one(
                &device,
                &queue,
                &mut renderer,
                &mut manager,
                &target_view,
                std::slice::from_ref(layer),
                camera,
            );
            std::hint::black_box((stats.draw_calls, stats.uploads, stats.lut_updates));
        });
    });
    stretch_group.bench_function("lut_build_256", |b| {
        b.iter(|| {
            let lut = std::hint::black_box(&style_b).build_lut();
            std::hint::black_box(lut.bytes()[0]);
        });
    });
    stretch_group.finish();

    // 拉伸切换帧耗时汇总（交替切换，统计 uploads 与 lut_updates）
    let mut best: Option<f64> = None;
    let mut last_uploads = 0usize;
    let mut lut_delta = 0u64;
    let frames = 64usize;
    for _round in 0..3 {
        let started = Instant::now();
        let base_lut = manager.lut_updates();
        for i in 0..frames {
            let layer = if i % 2 == 0 { &layer_a } else { &layer_b };
            let stats = render_one(
                &device,
                &queue,
                &mut renderer,
                &mut manager,
                &target_view,
                std::slice::from_ref(layer),
                camera,
            );
            last_uploads = last_uploads.max(stats.uploads);
            std::hint::black_box(stats.draw_calls);
        }
        lut_delta = manager.lut_updates() - base_lut;
        let avg_ms = started.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        best = Some(best.map_or(avg_ms, |value| value.min(avg_ms)));
    }
    let avg_ms = best.expect("至少一轮");
    eprintln!(
        "栅格基准：拉伸切换 {frames} 帧交替平均 {avg_ms:.2}ms/帧（{:.1} fps），瓦片重传 {last_uploads} 次，\
         LUT 重建 {lut_delta} 次（每帧 1 次，1 KiB）",
        1000.0 / avg_ms
    );
}

criterion_group!(benches, bench_raster);
criterion_main!(benches);
