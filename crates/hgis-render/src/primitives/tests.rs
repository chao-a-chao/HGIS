use super::*;
use crate::canvas::block_on;
use geometry::{
    DashPattern, LineCap, LineJoin, LineStrip, LineStyle, PointInstance, PolygonShape,
    PrimitiveScene, build_line_geometry, polygon_vertices, triangulate_polygon,
};

fn assert_close(actual: f32, expected: f32, tolerance: f32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "期望 {expected} ± {tolerance}，实际 {actual}"
    );
}

fn square(cx: f32, cy: f32, half: f32) -> Vec<[f32; 2]> {
    vec![
        [cx - half, cy - half],
        [cx + half, cy - half],
        [cx + half, cy + half],
        [cx - half, cy + half],
    ]
}

#[test]
fn point_instance_validation() {
    let point = PointInstance::new([10.0, 20.0], 8.0, [1.0, 0.0, 0.0, 1.0]).expect("有效点");
    assert_eq!(point.radius(), 4.0);
    let rotated = point
        .with_rotation(std::f32::consts::FRAC_PI_4)
        .expect("旋转");
    assert_close(rotated.rotation, std::f32::consts::FRAC_PI_4, 1e-6);

    assert!(PointInstance::new([f32::NAN, 0.0], 4.0, [1.0; 4]).is_err());
    assert!(PointInstance::new([0.0, 0.0], 0.0, [1.0; 4]).is_err());
    assert!(PointInstance::new([0.0, 0.0], -2.0, [1.0; 4]).is_err());
    assert!(PointInstance::new([0.0, 0.0], f32::INFINITY, [1.0; 4]).is_err());
    assert!(PointInstance::new([0.0, 0.0], 4.0, [1.2, 0.0, 0.0, 1.0]).is_err());
    assert!(PointInstance::new([0.0, 0.0], 4.0, [1.0, 0.0, 0.0, -0.1]).is_err());
    assert!(point.with_rotation(f32::NAN).is_err());
}

#[test]
fn line_style_and_strip_validation() {
    let style = LineStyle::new(3.0, [0.0, 1.0, 0.0, 1.0]).expect("有效线样式");
    assert_eq!(style.half_width(), 1.5);
    assert_eq!(style.join, LineJoin::Miter);
    assert_eq!(style.cap, LineCap::Butt);
    assert_close(style.miter_limit, 4.0, 1e-6);

    assert!(LineStyle::new(0.0, [0.0; 4]).is_err());
    assert!(LineStyle::new(-1.0, [0.0; 4]).is_err());
    assert!(LineStyle::new(f32::NAN, [0.0; 4]).is_err());
    assert!(LineStyle::new(1.0, [0.0, 0.0, 0.0, 2.0]).is_err());
    let bad_miter = LineStyle::new(1.0, [0.0; 4])
        .expect("基础样式")
        .with_miter_limit(0.5);
    assert!(bad_miter.validate().is_err());

    assert!(DashPattern::new(0.0, 1.0).is_err());
    assert!(DashPattern::new(1.0, -1.0).is_err());
    assert!(
        DashPattern::new(1.0, 1.0)
            .expect("虚线")
            .with_offset(f32::NAN)
            .is_err()
    );

    let strip = LineStrip::new(vec![[0.0, 0.0], [10.0, 0.0]], style).expect("有效折线");
    assert_eq!(strip.len(), 2);
    assert!(!strip.is_empty());
    assert!(LineStrip::new(vec![[f32::NAN, 0.0], [1.0, 1.0]], style).is_err());
}

#[test]
fn triangulate_polygon_with_holes() {
    let exterior = square(32.0, 32.0, 24.0);
    let mesh = triangulate_polygon(&exterior, &[]).expect("方形三角化");
    assert_eq!(mesh.triangle_count(), 2);
    assert_eq!(mesh.vertices.len(), 4);
    assert_close(mesh.area() as f32, 48.0 * 48.0, 1e-3);
    assert!(
        mesh.indices
            .iter()
            .all(|&i| (i as usize) < mesh.vertices.len())
    );

    let hole = square(32.0, 32.0, 8.0);
    let mesh = triangulate_polygon(&exterior, std::slice::from_ref(&hole)).expect("带洞三角化");
    assert!(mesh.triangle_count() >= 8, "带洞方形至少 8 个三角形");
    assert_eq!(mesh.vertices.len(), 8);
    assert_close(mesh.area() as f32, 48.0 * 48.0 - 16.0 * 16.0, 1e-3);
    for [a, b, c] in mesh.triangles() {
        let ab = (b[0] - a[0], b[1] - a[1]);
        let ac = (c[0] - a[0], c[1] - a[1]);
        let cross = ab.0 * ac.1 - ab.1 * ac.0;
        assert!(cross.abs() > 1e-6, "不应出现退化三角形");
    }

    // 两个洞
    let two_holes = vec![square(20.0, 32.0, 4.0), square(44.0, 32.0, 4.0)];
    let mesh = triangulate_polygon(&exterior, &two_holes).expect("双洞三角化");
    assert_close(mesh.area() as f32, 2304.0 - 2.0 * 64.0, 1e-2);

    // 非法输入
    assert!(triangulate_polygon(&[[0.0, 0.0], [1.0, 1.0]], &[]).is_err());
    assert!(triangulate_polygon(&[[0.0, 0.0], [1.0, 0.0], [f32::NAN, 1.0]], &[]).is_err());
    assert!(triangulate_polygon(&exterior, &[vec![[0.0, 0.0], [1.0, 1.0]]]).is_err());
}

#[test]
fn polygon_edge_distances_mark_boundary_and_internal_edges() {
    let shape =
        PolygonShape::simple(square(32.0, 32.0, 24.0), [1.0, 0.0, 0.0, 1.0]).expect("方形面");
    let vertices = polygon_vertices(&shape).expect("顶点展开");
    assert_eq!(vertices.len(), 6);

    let mut far_count = 0usize;
    for vertex in &vertices {
        let far = vertex
            .edge_dist
            .iter()
            .filter(|&&d| (d - geometry::FAR_EDGE_DIST).abs() < 1.0)
            .count();
        assert_eq!(far, 1, "每个顶点应恰有一条不参与 AA 的内部对角线距离");
        far_count += far;
        assert!(vertex.edge_dist.iter().all(|&d| d >= 0.0));
        let zeros = vertex.edge_dist.iter().filter(|&&d| d == 0.0).count();
        assert!(zeros >= 1, "顶点至少在一条边界边上距离为 0");
        for &d in &vertex.edge_dist {
            if (d - geometry::FAR_EDGE_DIST).abs() > 1.0 {
                assert!(d <= 60.0, "边界距离不应超过三角形高度");
            }
        }
    }
    assert_eq!(far_count, 6);

    // 带洞面：洞边界同样参与 AA，不应出现越界值
    let shape = PolygonShape::new(
        square(32.0, 32.0, 24.0),
        vec![square(32.0, 32.0, 8.0)],
        [0.0, 0.0, 1.0, 1.0],
    )
    .expect("带洞面");
    let vertices = polygon_vertices(&shape).expect("带洞顶点展开");
    assert_eq!(vertices.len(), shape_vertices_triangles(&shape) * 3);
    let mut any_zero = false;
    for vertex in &vertices {
        assert!(vertex.edge_dist.iter().all(|&d| d >= 0.0));
        if vertex.edge_dist.contains(&0.0) {
            any_zero = true;
        }
        for &d in &vertex.edge_dist {
            assert!(
                (d - geometry::FAR_EDGE_DIST).abs() < 1.0 || d <= 60.0,
                "距离取值应为边界距离或 FAR 哨兵，实际 {d}"
            );
        }
    }
    assert!(any_zero, "带洞面应存在落在边界边上的顶点");
}

fn shape_vertices_triangles(shape: &PolygonShape) -> usize {
    let mesh = triangulate_polygon(&shape.exterior, &shape.holes).expect("三角化");
    mesh.triangle_count()
}

#[test]
fn line_geometry_caps_joins_and_dash_placeholder() {
    let red = [1.0, 0.0, 0.0, 1.0];
    let base = LineStyle::new(2.0, red).expect("线样式");
    let points = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];

    let strip = LineStrip::new(points.clone(), base).expect("折线");
    let geo = build_line_geometry(&[strip]).expect("线几何");
    assert_eq!(geo.segments.len(), 2);
    assert_eq!(geo.joins.len(), 1);
    assert!(geo.round_joins.is_empty());
    let first = geo.segments[0];
    let second = geo.segments[1];
    assert_eq!(first.cap_start, 0.0, "首段起点为 Butt");
    assert_eq!(first.cap_end, 3.0, "内部折点端为 Open，不做端边 AA");
    assert_eq!(second.cap_start, 3.0);
    assert_eq!(second.cap_end, 0.0, "末段终点为 Butt");
    assert_close(first.half_width, 1.0, 1e-6);
    assert_eq!(first.dash, [0.0; 4]);

    let join = geo.joins[0];
    assert_eq!(join.prev, [0.0, 0.0]);
    assert_eq!(join.curr, [10.0, 0.0]);
    assert_eq!(join.next, [10.0, 10.0]);
    assert_eq!(join.params, [1.0, 4.0, 1.0, 0.0], "Miter 连接参数");

    // Bevel
    let bevel = LineStrip::new(points.clone(), base.with_join(LineJoin::Bevel)).expect("折线");
    let geo = build_line_geometry(&[bevel]).expect("线几何");
    assert_eq!(geo.joins.len(), 1);
    assert_eq!(geo.joins[0].params[2], 0.0);

    // Round 连接走圆点实例
    let round = LineStrip::new(points.clone(), base.with_join(LineJoin::Round)).expect("折线");
    let geo = build_line_geometry(&[round]).expect("线几何");
    assert!(geo.joins.is_empty());
    assert_eq!(geo.round_joins.len(), 1);
    assert_eq!(geo.round_joins[0].position, [10.0, 0.0]);
    assert_close(geo.round_joins[0].size, 2.0, 1e-6);

    // 端点样式与虚线占位
    let dash = DashPattern::new(4.0, 2.0)
        .expect("虚线")
        .with_offset(1.0)
        .expect("偏移");
    let styled = base.with_cap(LineCap::Round).with_dash(Some(dash));
    let strip = LineStrip::new(points.clone(), styled).expect("折线");
    let geo = build_line_geometry(&[strip]).expect("线几何");
    assert_eq!(geo.segments[0].cap_start, 1.0);
    assert_eq!(geo.segments[1].cap_end, 1.0);
    assert_eq!(geo.segments[0].dash, [4.0, 2.0, 1.0, 0.0]);
    assert_eq!(geo.segments[1].dash, [4.0, 2.0, 1.0, 0.0]);

    // 重复点被忽略；单点/共线/折返不产生连接
    let dup = LineStrip::new(vec![[0.0, 0.0], [0.0, 0.0], [10.0, 0.0]], base).expect("折线");
    let geo = build_line_geometry(&[dup]).expect("线几何");
    assert_eq!(geo.segments.len(), 1);
    assert_eq!(geo.joins.len(), 0);

    let single = LineStrip::new(vec![[0.0, 0.0]], base).expect("折线");
    assert!(build_line_geometry(&[single]).expect("线几何").is_empty());

    let collinear = LineStrip::new(vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]], base).expect("折线");
    let geo = build_line_geometry(&[collinear]).expect("线几何");
    assert_eq!(geo.segments.len(), 2);
    assert!(geo.joins.is_empty());

    let reversal = LineStrip::new(vec![[0.0, 0.0], [10.0, 0.0], [0.0, 0.0]], base).expect("折线");
    let geo = build_line_geometry(&[reversal]).expect("线几何");
    assert_eq!(geo.segments.len(), 2);
    assert!(geo.joins.is_empty());
}

#[test]
fn invalid_scene_and_polygon_rejected() {
    assert!(PolygonShape::simple(vec![[0.0, 0.0], [1.0, 0.0]], [1.0; 4]).is_err());
    assert!(PolygonShape::simple(square(0.0, 0.0, 1.0), [1.0, 0.0, 0.0, 1.5]).is_err());

    let mut scene = PrimitiveScene::new();
    assert!(scene.is_empty());
    assert!(PointInstance::new([0.0, 0.0], 0.0, [1.0; 4]).is_err());
    let mut bad_style = LineStyle::new(1.0, [1.0; 4]).expect("样式");
    bad_style.width = 0.0;
    assert!(scene.push_line(vec![[0.0, 0.0]], bad_style).is_err());
    assert!(
        scene
            .push_polygon(vec![[0.0, 0.0], [1.0, 0.0]], vec![], [1.0; 4])
            .is_err()
    );
    assert!(scene.is_empty());
    scene.validate().expect("空场景合法");
}

fn create_test_device() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..Default::default()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .expect("需要可用的 Metal 适配器运行图元离屏测试");
    block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.primitives.test.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .expect("请求测试设备失败")
}

struct Pixels {
    width: u32,
    data: Vec<[u8; 4]>,
}

impl Pixels {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.data[(y * self.width + x) as usize]
    }
}

fn render_offscreen(scene: &PrimitiveScene, width: u32, height: u32, clear: wgpu::Color) -> Pixels {
    let (device, queue) = create_test_device();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.primitives.test.target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let renderer = PrimitiveRenderer::new(&device, &queue, format);
    let prepared = PreparedPrimitives::prepare(&device, scene).expect("准备图元");
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.primitives.test.encoder"),
    });
    renderer.render(&mut encoder, &view, (width, height), Some(clear), &prepared);

    let unpadded_bytes_per_row = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.primitives.test.readback"),
        size: u64::from(bytes_per_row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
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
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::wait())
        .expect("等待 GPU 完成失败");
    rx.recv().expect("读回通道关闭").expect("映射读回缓冲失败");
    let mapped = slice.get_mapped_range();
    let mut data = vec![[0u8; 4]; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let offset = (y * bytes_per_row + x * 4) as usize;
            data[(y * width + x) as usize] = [
                mapped[offset],
                mapped[offset + 1],
                mapped[offset + 2],
                mapped[offset + 3],
            ];
        }
    }
    drop(mapped);
    readback.unmap();
    Pixels { width, data }
}

fn assert_solid(pixel: [u8; 4], channel: usize, what: &str) {
    assert_eq!(pixel[3], 255, "{what}: alpha 应为 255，实际 {pixel:?}");
    assert!(
        pixel[channel] >= 250,
        "{what}: 目标通道应接近 255，实际 {pixel:?}"
    );
}

#[test]
fn render_points_with_analytic_aa() {
    let mut scene = PrimitiveScene::new();
    // 圆心位于像素 (32,32) 的中心 (32.5,32.5)，半径 8 → 像素中心到圆心距离恰为 8 的像素覆盖 50%
    let point = PointInstance::new([32.5, 32.5], 16.0, [1.0, 0.0, 0.0, 1.0])
        .expect("点")
        .with_rotation(0.7)
        .expect("旋转");
    scene.push_point(point).expect("追加点");

    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_solid(pixels.at(32, 32), 0, "圆心像素");
    assert_eq!(pixels.at(32, 32)[1], 0);
    assert_eq!(pixels.at(0, 0)[3], 0, "角落应透明");
    assert_eq!(pixels.at(32, 41)[3], 0, "圆外（偏移 9px）应透明");
    let edge = pixels.at(32, 40)[3];
    assert!(
        (110..=145).contains(&edge),
        "圆边像素应约 50% 覆盖，实际 {edge}"
    );
    assert_eq!(pixels.at(32, 39)[3], 255, "圆内（偏移 7px）应不透明");
}

#[test]
fn render_line_caps_and_joins() {
    let green = [0.0, 1.0, 0.0, 1.0];
    let red = [1.0, 0.0, 0.0, 1.0];

    // 平头线段：中心线 y=20.5，宽 6 → 上边界 17.5，像素 (32,17) 中心恰在边界 → 50% 覆盖
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            vec![[8.0, 20.5], [56.0, 20.5]],
            LineStyle::new(6.0, green).expect("样式"),
        )
        .expect("线段");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_solid(pixels.at(32, 20), 1, "线中心");
    assert_solid(pixels.at(32, 18), 1, "线内");
    assert_eq!(pixels.at(32, 16)[3], 0, "线外应透明");
    let edge = pixels.at(32, 17)[3];
    assert!(
        (110..=145).contains(&edge),
        "线边缘应约 50% 覆盖，实际 {edge}"
    );
    assert_solid(pixels.at(8, 20), 1, "平头端内侧");
    assert_eq!(pixels.at(7, 20)[3], 0, "平头端外侧应透明");

    // 方头：端点外延伸半宽 3 → x∈[5,8] 被覆盖
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            vec![[8.0, 20.5], [56.0, 20.5]],
            LineStyle::new(6.0, green)
                .expect("样式")
                .with_cap(LineCap::Square),
        )
        .expect("线段");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_solid(pixels.at(6, 20), 1, "方头延伸区");
    assert_eq!(pixels.at(4, 20)[3], 0, "方头外侧应透明");

    // 圆头：端点半圆，半径 3
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            vec![[8.0, 20.5], [56.0, 20.5]],
            LineStyle::new(6.0, green)
                .expect("样式")
                .with_cap(LineCap::Round),
        )
        .expect("线段");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_solid(pixels.at(5, 20), 1, "圆头内侧");
    assert_eq!(pixels.at(4, 20)[3], 0, "圆头外侧应透明");

    // 折线 Miter 连接：外角 (35,29)，像素 (34,30) 中心 (34.5,30.5) 在尖角方形区域内
    let polyline = vec![[10.0, 32.0], [32.0, 32.0], [32.0, 54.0]];
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            polyline.clone(),
            LineStyle::new(6.0, red)
                .expect("样式")
                .with_join(LineJoin::Miter),
        )
        .expect("折线");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_solid(pixels.at(34, 30), 0, "Miter 外角");
    assert_solid(pixels.at(20, 32), 0, "水平段");
    assert_solid(pixels.at(32, 45), 0, "垂直段");

    // Bevel 连接：外角被斜切，像素 (34,30) 距斜边约 0.707px → 覆盖 0
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            polyline.clone(),
            LineStyle::new(6.0, red)
                .expect("样式")
                .with_join(LineJoin::Bevel),
        )
        .expect("折线");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_eq!(pixels.at(34, 30)[3], 0, "Bevel 应切掉外角");
    assert_solid(pixels.at(20, 32), 0, "Bevel 折线水平段");
    assert_solid(pixels.at(32, 45), 0, "Bevel 折线垂直段");

    // Miter 限制为 1.0：90° 转角需要 √2 倍半宽 > 限制 → 退化为 Bevel
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            polyline.clone(),
            LineStyle::new(6.0, red)
                .expect("样式")
                .with_join(LineJoin::Miter)
                .with_miter_limit(1.0),
        )
        .expect("折线");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_eq!(pixels.at(34, 30)[3], 0, "超过 miter 限制应退化为 Bevel");
    assert_solid(pixels.at(20, 32), 0, "限制折线水平段");

    // 圆角连接：圆点填充外角
    let mut scene = PrimitiveScene::new();
    scene
        .push_line(
            polyline,
            LineStyle::new(6.0, red)
                .expect("样式")
                .with_join(LineJoin::Round),
        )
        .expect("折线");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);
    // 圆心 (32,32)，半径 3；像素 (33,31) 中心 (33.5,31.5) 距圆心 √(1.5²+0.5²)=1.581 → 覆盖 1
    assert_solid(pixels.at(33, 31), 0, "Round 连接外角");
    // 像素 (35,30) 中心 (35.5,30.5) 距圆心 3.808 → 覆盖 0
    assert_eq!(pixels.at(35, 30)[3], 0, "Round 连接圆外应透明");
}

#[test]
fn render_polygon_with_hole() {
    let mut scene = PrimitiveScene::new();
    // 洞边界 x=24.75：像素 (24,32) 中心 (24.5,32.5) 位于环内距边界 0.25px → 覆盖 0.75（解析 AA）
    let exterior = vec![[8.5, 8.5], [56.5, 8.5], [56.5, 56.5], [8.5, 56.5]];
    let hole = vec![
        [24.75, 24.75],
        [40.75, 24.75],
        [40.75, 40.75],
        [24.75, 40.75],
    ];
    scene
        .push_polygon(exterior, vec![hole], [0.0, 0.0, 1.0, 1.0])
        .expect("面带洞");
    let pixels = render_offscreen(&scene, 64, 64, wgpu::Color::TRANSPARENT);

    assert_solid(pixels.at(12, 12), 2, "环内像素");
    assert_solid(pixels.at(20, 20), 2, "环内像素（近洞）");
    assert_eq!(pixels.at(32, 32)[3], 0, "洞内应透明");
    assert_eq!(pixels.at(2, 2)[3], 0, "面外应透明");
    assert_eq!(pixels.at(56, 32)[3], 0, "外环外应透明");
    let hole_edge = pixels.at(24, 32)[3];
    assert!(
        (180..=200).contains(&hole_edge),
        "洞边界内 0.25px 像素应约 75% 覆盖，实际 {hole_edge}"
    );
    assert_eq!(
        pixels.at(25, 32)[3],
        0,
        "洞内紧邻边界像素（中心在洞内）不绘制"
    );
    assert_solid(pixels.at(23, 32), 2, "洞边界内侧");
}

#[test]
fn prepared_primitives_counts() {
    let (device, _queue) = create_test_device();
    let empty = PrimitiveScene::new();
    let prepared = PreparedPrimitives::prepare(&device, &empty).expect("空场景");
    assert!(prepared.is_empty());
    assert_eq!(prepared.counts(), (0, 0, 0, 0, 0));

    let mut scene = PrimitiveScene::new();
    scene
        .push_point(PointInstance::new([1.0, 1.0], 2.0, [1.0; 4]).expect("点"))
        .expect("点");
    scene
        .push_line(
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]],
            LineStyle::new(2.0, [1.0; 4])
                .expect("样式")
                .with_join(LineJoin::Round),
        )
        .expect("线");
    scene
        .push_polygon(square(10.0, 10.0, 4.0), vec![], [1.0; 4])
        .expect("面");
    let prepared = PreparedPrimitives::prepare(&device, &scene).expect("准备");
    let (polygon_vertices, round_joins, joins, segments, points) = prepared.counts();
    assert_eq!(polygon_vertices, 6);
    assert_eq!(round_joins, 1);
    assert_eq!(joins, 0);
    assert_eq!(segments, 2);
    assert_eq!(points, 1);
    assert!(!prepared.is_empty());
}
