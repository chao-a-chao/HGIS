use super::*;
use crate::canvas::block_on;
use hgis_geom::{MultiLineString, MultiPoint, MultiPolygon, Point};

fn test_camera() -> Camera {
    // 视口 64×64，中心 (0,0)，scale = 1 → 世界 (x,y) 映射到屏幕 (x+32, 32-y)
    Camera::new(0.0, 0.0, 64.0, 64.0).expect("相机")
}

fn point_geom(x: f64, y: f64) -> Geometry {
    Geometry::Point(Point::new(x, y))
}

fn line_geom(points: &[(f64, f64)]) -> Geometry {
    Geometry::LineString(LineString::from_xy(points))
}

fn square_ring(cx: f64, cy: f64, half: f64) -> LineString {
    LineString::from_xy(&[
        (cx - half, cy - half),
        (cx + half, cy - half),
        (cx + half, cy + half),
        (cx - half, cy + half),
    ])
}

fn polygon_geom(exterior: LineString) -> Geometry {
    Geometry::Polygon(Polygon::new(exterior))
}

fn closed_square_ring(cx: f64, cy: f64, half: f64) -> LineString {
    // 首尾重复的闭合环（Shapefile 风格）
    let mut coords = square_ring(cx, cy, half).coords;
    let first = coords[0];
    coords.push(first);
    LineString::new(coords)
}

fn point_layer(id: LayerId, color: [f32; 4], features: Vec<Geometry>) -> Layer {
    Layer::new(
        id,
        format!("points-{id}"),
        LayerSymbol::Point(PointSymbol::new(color, 8.0).expect("点符号")),
        features,
    )
}

fn line_layer(id: LayerId, color: [f32; 4], features: Vec<Geometry>) -> Layer {
    Layer::new(
        id,
        format!("lines-{id}"),
        LayerSymbol::Line(LineSymbol::new(color, 2.0).expect("线符号")),
        features,
    )
}

fn polygon_layer(id: LayerId, color: [f32; 4], features: Vec<Geometry>) -> Layer {
    Layer::new(
        id,
        format!("polygons-{id}"),
        LayerSymbol::Polygon(PolygonSymbol::new(color).expect("面符号")),
        features,
    )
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
    .expect("需要可用的 Metal 适配器运行场景离屏测试");
    block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.scene.test.device"),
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

fn render_compiled(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &CompiledScene,
    width: u32,
    height: u32,
    clear: wgpu::Color,
) -> Pixels {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.scene.test.target"),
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
    let renderer = PrimitiveRenderer::new(device, queue, format);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.scene.test.encoder"),
    });
    renderer.render_compiled(&mut encoder, &view, (width, height), Some(clear), scene);

    let unpadded_bytes_per_row = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.scene.test.readback"),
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

fn assert_color(pixel: [u8; 4], rgb: [u8; 3], what: &str) {
    assert_eq!(pixel[3], 255, "{what}: alpha 应为 255，实际 {pixel:?}");
    for (channel, expected) in rgb.into_iter().enumerate() {
        let actual = pixel[channel];
        assert!(
            actual.abs_diff(expected) <= 6,
            "{what}: 通道 {channel} 应约 {expected}，实际 {pixel:?}"
        );
    }
}

#[test]
fn symbols_layers_and_compiler_validation() {
    let red = [1.0, 0.0, 0.0, 1.0];
    assert!(PointSymbol::new(red, 6.0).is_ok());
    assert!(PointSymbol::new(red, 0.0).is_err());
    assert!(PointSymbol::new(red, -1.0).is_err());
    assert!(PointSymbol::new(red, f32::NAN).is_err());
    assert!(PointSymbol::new([1.2, 0.0, 0.0, 1.0], 6.0).is_err());
    assert!(PointSymbol::new([0.0, 0.0, 0.0, -0.1], 6.0).is_err());

    assert!(LineSymbol::new(red, 2.0).is_ok());
    assert!(LineSymbol::new(red, 0.0).is_err());
    assert!(LineSymbol::new([0.0, 0.0, 2.0, 1.0], 2.0).is_err());
    let style = LineSymbol::new(red, 2.0)
        .expect("线符号")
        .style()
        .expect("样式");
    assert_eq!(style.width, 2.0);
    assert_eq!(style.color, red);

    assert!(PolygonSymbol::new([0.0, 0.0, 1.0, 0.5]).is_ok());
    assert!(PolygonSymbol::new([0.0, 0.0, 1.0, 1.5]).is_err());

    let layer = Layer::new(
        7,
        "点层",
        LayerSymbol::Point(PointSymbol::new(red, 4.0).expect("点")),
        vec![point_geom(0.0, 0.0)],
    )
    .with_visible(false)
    .with_z(3)
    .with_data_version(9);
    assert_eq!(layer.id, 7);
    assert_eq!(layer.name, "点层");
    assert!(!layer.visible);
    assert_eq!(layer.z, 3);
    assert_eq!(layer.data_version, 9);
    layer.validate().expect("图层符号合法");

    assert_eq!(SceneCompiler::new().cull_margin(), DEFAULT_CULL_MARGIN);
    assert_eq!(
        SceneCompiler::with_cull_margin(4.0)
            .expect("边距")
            .cull_margin(),
        4.0
    );
    assert!(SceneCompiler::with_cull_margin(-1.0).is_err());
    assert!(SceneCompiler::with_cull_margin(f32::NAN).is_err());
    assert!(SceneCompiler::with_cull_margin(f32::INFINITY).is_err());
}

#[test]
fn projection_follows_camera() {
    let camera = test_camera();
    assert_eq!(
        project_coord(&camera, Coord::new(0.0, 0.0)),
        Some([32.0, 32.0])
    );
    assert_eq!(
        project_coord(&camera, Coord::new(10.0, 0.0)),
        Some([42.0, 32.0])
    );
    // 世界 y 向上、屏幕 y 向下
    assert_eq!(
        project_coord(&camera, Coord::new(0.0, 10.0)),
        Some([32.0, 22.0])
    );
    assert_eq!(project_coord(&camera, Coord::new(f64::NAN, 0.0)), None);
    assert_eq!(project_coord(&camera, Coord::new(0.0, f64::INFINITY)), None);

    // 缩放 2× 后世界 (10,0) 距中心 20px
    let mut zoomed = test_camera();
    zoomed.set_scale(2.0).expect("缩放");
    assert_eq!(
        project_coord(&zoomed, Coord::new(10.0, 0.0)),
        Some([52.0, 32.0])
    );

    // 面环：去掉相邻重复点与闭合重复点
    let ring = LineString::from_xy(&[
        (0.0, 0.0),
        (0.0, 0.0),
        (4.0, 0.0),
        (4.0, 4.0),
        (0.0, 4.0),
        (0.0, 0.0),
    ]);
    let projected = project_ring(&camera, &ring).expect("环投影");
    assert_eq!(projected.len(), 4, "闭合重复点与相邻重复点应被去掉");
}

#[test]
fn compile_points_filters_hidden_and_out_of_range() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();

    let layer = point_layer(
        1,
        [1.0, 0.0, 0.0, 1.0],
        vec![
            point_geom(0.0, 0.0),
            point_geom(10.0, 0.0),
            point_geom(1000.0, 0.0),   // 范围外
            point_geom(f64::NAN, 0.0), // 非法坐标
        ],
    );
    let hidden =
        point_layer(2, [0.0, 1.0, 0.0, 1.0], vec![point_geom(0.0, 0.0)]).with_visible(false);

    let scene = compiler
        .compile(&device, &[layer, hidden], &camera)
        .expect("编译");
    let stats = scene.stats();
    assert_eq!(stats.layers, 2);
    assert_eq!(stats.visible_layers, 1);
    assert_eq!(stats.hidden_layers, 1);
    assert_eq!(stats.features, 2);
    assert_eq!(stats.culled, 1);
    assert_eq!(stats.skipped, 1);
    assert_eq!(stats.batches, 1);
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(stats.counts.points, 2);
    assert_eq!(scene.batches()[0].layer_ids(), &[1]);

    // 只有隐藏图层 → 空场景
    let hidden_only =
        point_layer(3, [0.0, 0.0, 1.0, 1.0], vec![point_geom(0.0, 0.0)]).with_visible(false);
    let empty = compiler
        .compile(&device, &[hidden_only], &camera)
        .expect("编译");
    assert!(empty.is_empty());
    assert_eq!(empty.draw_calls(), 0);
    assert_eq!(empty.stats().visible_layers, 0);
    assert_eq!(empty.stats().hidden_layers, 1);
}

#[test]
fn compile_lines_and_polygons_projection() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();

    // 线：跨视口长线（保留）、相邻重复点（去重）、空线（跳过）
    let crossing = line_geom(&[(-1000.0, 0.0), (1000.0, 0.0)]);
    let duplicated = line_geom(&[(-10.0, 0.0), (-10.0, 0.0), (10.0, 0.0)]);
    let empty_line = Geometry::LineString(LineString::default());
    let lines = line_layer(
        1,
        [0.0, 1.0, 0.0, 1.0],
        vec![crossing, duplicated, empty_line],
    );

    // 面：闭合重复点的方形（去重后 4 顶点 → 2 三角形 → 6 顶点）、带洞方形、两点退化面（跳过）
    let closed_square = polygon_geom(closed_square_ring(0.0, 0.0, 12.0));
    let with_hole = Geometry::Polygon(Polygon::with_interiors(
        square_ring(0.0, 0.0, 10.0),
        vec![square_ring(0.0, 0.0, 4.0)],
    ));
    let degenerate = polygon_geom(LineString::from_xy(&[(0.0, 0.0), (5.0, 0.0)]));
    let polygons = polygon_layer(
        2,
        [0.0, 0.0, 1.0, 1.0],
        vec![closed_square, with_hole, degenerate],
    );

    let scene = compiler
        .compile(&device, &[lines, polygons], &camera)
        .expect("编译");
    let stats = scene.stats();
    // 线 3 个要素：跨视口线 + 去重线编译，空线跳过
    // 面 3 个要素：闭合方形 + 带洞面编译，退化面跳过
    assert_eq!(stats.features, 4);
    assert_eq!(stats.skipped, 2);
    assert_eq!(stats.culled, 0);
    assert_eq!(stats.batches, 2, "线 → 面 顺序回退应切分为 2 个批次");
    assert_eq!(stats.counts.segments, 2, "两条有效线各 1 段");
    let hole_vertices = stats.counts.polygon_vertices - 6;
    assert!(
        hole_vertices >= 24 && hole_vertices % 3 == 0,
        "闭合方形 6 顶点 + 带洞面至少 8 个三角形（24 顶点），实际合计 {}",
        stats.counts.polygon_vertices
    );
    assert_eq!(stats.draw_calls, 2, "线批次（线段）+ 面批次（面顶点）");
    assert_eq!(scene.batches().len(), 2);
    assert_eq!(scene.batches()[0].layer_ids(), &[1]);
    assert_eq!(scene.batches()[1].layer_ids(), &[2]);
}

#[test]
fn batch_merging_follows_pipeline_order() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];

    // 3 个点图层 + 2 个线图层（点在前）：点图层合并为 1 批，线图层合并为 1 批 → 2 draw call
    let layers = vec![
        point_layer(1, red, vec![point_geom(0.0, 0.0)]),
        point_layer(2, red, vec![point_geom(4.0, 0.0)]),
        point_layer(3, red, vec![point_geom(-4.0, 0.0)]),
        line_layer(4, green, vec![line_geom(&[(-10.0, 0.0), (10.0, 0.0)])]),
        line_layer(5, green, vec![line_geom(&[(-10.0, 5.0), (10.0, 5.0)])]),
    ];
    let scene = compiler.compile(&device, &layers, &camera).expect("编译");
    assert_eq!(scene.batches().len(), 2);
    assert_eq!(scene.batches()[0].layer_ids(), &[1, 2, 3]);
    assert_eq!(scene.batches()[1].layer_ids(), &[4, 5]);
    assert_eq!(scene.batches()[0].counts().points, 3);
    assert_eq!(scene.batches()[1].counts().segments, 2);
    assert_eq!(scene.draw_calls(), 2, "5 个图层合并为 2 次 draw call");
    assert_eq!(scene.stats().counts.points, 3);
    assert_eq!(scene.stats().counts.segments, 2);

    // 面 → 线 → 点：单调不回退，合并为 1 批 3 draw call
    let monotonic = vec![
        polygon_layer(10, blue, vec![polygon_geom(square_ring(0.0, 0.0, 10.0))]),
        line_layer(11, green, vec![line_geom(&[(-10.0, 0.0), (10.0, 0.0)])]),
        point_layer(12, red, vec![point_geom(0.0, 0.0)]),
    ];
    let scene = compiler
        .compile(&device, &monotonic, &camera)
        .expect("编译");
    assert_eq!(scene.batches().len(), 1);
    assert_eq!(scene.batches()[0].layer_ids(), &[10, 11, 12]);
    assert_eq!(scene.draw_calls(), 3);

    // 点 → 面：顺序回退 → 2 批
    let reversed = vec![
        point_layer(20, red, vec![point_geom(0.0, 0.0)]),
        polygon_layer(21, blue, vec![polygon_geom(square_ring(0.0, 0.0, 10.0))]),
    ];
    let scene = compiler.compile(&device, &reversed, &camera).expect("编译");
    assert_eq!(scene.batches().len(), 2);
    assert_eq!(scene.batches()[0].layer_ids(), &[20]);
    assert_eq!(scene.batches()[1].layer_ids(), &[21]);
    assert_eq!(scene.draw_calls(), 2);
}

#[test]
fn z_order_and_insertion_order() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();
    let red = [1.0, 0.0, 0.0, 1.0];

    let layers = vec![
        point_layer(1, red, vec![point_geom(0.0, 0.0)]).with_z(2),
        point_layer(2, red, vec![point_geom(1.0, 0.0)]).with_z(0),
        point_layer(3, red, vec![point_geom(2.0, 0.0)]).with_z(1),
        point_layer(4, red, vec![point_geom(3.0, 0.0)]).with_z(1),
    ];
    let scene = compiler.compile(&device, &layers, &camera).expect("编译");
    assert_eq!(scene.batches().len(), 1);
    // z 升序，相同 z 保持输入顺序
    assert_eq!(scene.batches()[0].layer_ids(), &[2, 3, 4, 1]);
    assert_eq!(scene.stats().counts.points, 4);
}

#[test]
fn cull_skip_and_mismatch_counters() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();

    // 线图层：空线跳过、完全在视口外剔除、跨视口保留
    let lines = line_layer(
        1,
        [0.0, 1.0, 0.0, 1.0],
        vec![
            Geometry::LineString(LineString::default()),
            line_geom(&[(100.0, 100.0), (110.0, 100.0)]),
            line_geom(&[(-1000.0, 0.0), (1000.0, 0.0)]),
        ],
    );
    let scene = compiler.compile(&device, &[lines], &camera).expect("编译");
    assert_eq!(scene.stats().features, 1);
    assert_eq!(scene.stats().culled, 1);
    assert_eq!(scene.stats().skipped, 1);

    // 面图层：退化面（<3 顶点）跳过、视口外剔除、非有限坐标跳过
    let polygons = polygon_layer(
        2,
        [0.0, 0.0, 1.0, 1.0],
        vec![
            polygon_geom(LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0)])),
            polygon_geom(square_ring(100.0, 100.0, 5.0)),
            polygon_geom(LineString::from_xy(&[
                (0.0, 0.0),
                (1.0, 0.0),
                (f64::NAN, 1.0),
            ])),
        ],
    );
    let scene = compiler
        .compile(&device, &[polygons], &camera)
        .expect("编译");
    assert_eq!(scene.stats().features, 0);
    assert_eq!(scene.stats().culled, 1);
    assert_eq!(scene.stats().skipped, 2);
    assert!(scene.is_empty());

    // 符号与几何类型不匹配 → 跳过（不报错）
    let mismatch = point_layer(
        3,
        [1.0, 0.0, 0.0, 1.0],
        vec![polygon_geom(square_ring(0.0, 0.0, 10.0))],
    );
    let scene = compiler
        .compile(&device, &[mismatch], &camera)
        .expect("编译");
    assert_eq!(scene.stats().skipped, 1);
    assert_eq!(scene.stats().features, 0);
    assert!(scene.is_empty());

    // 非法符号 → 报错
    let mut bad = point_layer(4, [1.0, 0.0, 0.0, 1.0], vec![point_geom(0.0, 0.0)]);
    bad.symbol = LayerSymbol::Point(PointSymbol {
        color: [2.0, 0.0, 0.0, 1.0],
        size: 8.0,
    });
    assert!(compiler.compile(&device, &[bad], &camera).is_err());
}

#[test]
fn multi_geometries_compile() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();

    let multi_point = Geometry::MultiPoint(MultiPoint::new(vec![
        Point::new(0.0, 0.0),
        Point::new(1000.0, 0.0), // 范围外，但要素内仍有点在视口内 → 编译成功
    ]));
    let points = point_layer(1, [1.0, 0.0, 0.0, 1.0], vec![multi_point]);
    let scene = compiler.compile(&device, &[points], &camera).expect("编译");
    assert_eq!(scene.stats().features, 1);
    assert_eq!(scene.stats().counts.points, 1, "仅视口内的点产生实例");

    let multi_line = Geometry::MultiLineString(MultiLineString::new(vec![
        LineString::from_xy(&[(-10.0, 0.0), (10.0, 0.0)]),
        LineString::from_xy(&[(-10.0, 5.0), (10.0, 5.0)]),
    ]));
    let lines = line_layer(2, [0.0, 1.0, 0.0, 1.0], vec![multi_line]);
    let scene = compiler.compile(&device, &[lines], &camera).expect("编译");
    assert_eq!(scene.stats().features, 1);
    assert_eq!(scene.stats().counts.segments, 2);

    let multi_polygon = Geometry::MultiPolygon(MultiPolygon::new(vec![
        Polygon::new(square_ring(-15.0, 0.0, 4.0)),
        Polygon::new(square_ring(15.0, 0.0, 4.0)),
    ]));
    let polygons = polygon_layer(3, [0.0, 0.0, 1.0, 1.0], vec![multi_polygon]);
    let scene = compiler
        .compile(&device, &[polygons], &camera)
        .expect("编译");
    assert_eq!(scene.stats().features, 1);
    assert_eq!(
        scene.stats().counts.polygon_vertices,
        12,
        "两个方形各 2 个三角形"
    );

    // 全部部件都在视口外 → 计为剔除
    let far_points = point_layer(
        4,
        [1.0, 0.0, 0.0, 1.0],
        vec![Geometry::MultiPoint(MultiPoint::new(vec![
            Point::new(1000.0, 0.0),
            Point::new(-1000.0, 0.0),
        ]))],
    );
    let scene = compiler
        .compile(&device, &[far_points], &camera)
        .expect("编译");
    assert_eq!(scene.stats().culled, 1);
    assert!(scene.is_empty());
}

#[test]
fn scene_cache_reuses_and_invalidates() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();
    let mut cache = SceneCache::new();
    assert!(cache.scene().is_none());

    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let mut layers = vec![point_layer(1, red, vec![point_geom(0.0, 0.0)])];

    // 首次编译
    let batches = {
        let scene = cache
            .update(&device, &compiler, &layers, &camera)
            .expect("首次编译");
        assert_eq!(scene.batches().len(), 1);
        scene.batches().len()
    };
    assert_eq!(batches, 1);
    let stats = cache.stats();
    assert_eq!(stats.compiles, 1);
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.batches, 1);
    assert_eq!(stats.draw_calls, 1);

    // 相同输入 → 命中缓存，返回同一场景
    let first_ptr = cache.scene().map(|scene| scene as *const CompiledScene);
    let second_ptr = {
        let scene = cache
            .update(&device, &compiler, &layers, &camera)
            .expect("命中");
        scene as *const CompiledScene
    };
    assert_eq!(first_ptr, Some(second_ptr), "命中时应复用同一编译结果");
    assert_eq!(cache.stats().compiles, 1);
    assert_eq!(cache.stats().hits, 1);

    // 相机平移 → 重新编译
    let mut moved_camera = test_camera();
    moved_camera.pan_by_pixels(10.0, 0.0).expect("平移");
    cache
        .update(&device, &compiler, &layers, &moved_camera)
        .expect("平移后编译");
    assert_eq!(cache.stats().compiles, 2);
    assert_eq!(cache.stats().hits, 1);

    // 数据版本变化 → 重新编译
    layers[0].data_version = 1;
    cache
        .update(&device, &compiler, &layers, &moved_camera)
        .expect("数据更新后编译");
    assert_eq!(cache.stats().compiles, 3);

    // 符号变化 → 重新编译
    layers[0].symbol = LayerSymbol::Point(PointSymbol::new(green, 8.0).expect("点符号"));
    cache
        .update(&device, &compiler, &layers, &moved_camera)
        .expect("符号变更后编译");
    assert_eq!(cache.stats().compiles, 4);

    // 可见性变化 → 重新编译（结果为空场景）
    layers[0].visible = false;
    let is_empty = {
        let scene = cache
            .update(&device, &compiler, &layers, &moved_camera)
            .expect("隐藏后编译");
        scene.is_empty()
    };
    assert!(is_empty);
    assert_eq!(cache.stats().compiles, 5);
    assert_eq!(cache.stats().draw_calls, 0);

    // 新增图层 → 重新编译
    layers.push(point_layer(2, red, vec![point_geom(2.0, 0.0)]));
    cache
        .update(&device, &compiler, &layers, &moved_camera)
        .expect("新增图层后编译");
    assert_eq!(cache.stats().compiles, 6);

    // 编译器边距变化 → 重新编译
    let wide = SceneCompiler::with_cull_margin(16.0).expect("边距");
    cache
        .update(&device, &wide, &layers, &moved_camera)
        .expect("边距变更后编译");
    assert_eq!(cache.stats().compiles, 7);

    // 主动失效 → 重新编译
    cache.invalidate();
    assert!(cache.scene().is_none());
    cache
        .update(&device, &wide, &layers, &moved_camera)
        .expect("失效后编译");
    assert_eq!(cache.stats().compiles, 8);
    assert_eq!(cache.stats().hits, 1);
}

#[test]
fn render_compiled_scene_offscreen() {
    let camera = test_camera();
    let compiler = SceneCompiler::new();
    let (device, queue) = create_test_device();
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];

    // 面 → 线 → 点：单调合并为 1 批；面蓝、线绿、点红
    let layers = vec![
        polygon_layer(1, blue, vec![polygon_geom(square_ring(0.0, 0.0, 12.0))]),
        Layer::new(
            2,
            "线层",
            LayerSymbol::Line(LineSymbol::new(green, 4.0).expect("线符号")),
            vec![line_geom(&[(-30.0, -20.0), (30.0, -20.0)])],
        ),
        Layer::new(
            3,
            "点层",
            LayerSymbol::Point(PointSymbol::new(red, 12.0).expect("点符号")),
            vec![point_geom(0.0, 0.0)],
        ),
    ];
    let scene = compiler.compile(&device, &layers, &camera).expect("编译");
    assert_eq!(scene.batches().len(), 1);
    assert_eq!(scene.draw_calls(), 3);
    let pixels = render_compiled(&device, &queue, &scene, 64, 64, wgpu::Color::TRANSPARENT);

    // 点圆心 (32,32)：红点覆盖在蓝面之上
    assert_color(pixels.at(32, 32), [255, 0, 0], "点（最上层）");
    // 面内部但不在点/线范围内：蓝色
    assert_color(pixels.at(22, 22), [0, 0, 255], "面内部");
    // 线中心：世界 y=-20 → 屏幕 y=52，绿线宽 4 覆盖 y∈[50,54]
    assert_color(pixels.at(32, 52), [0, 255, 0], "线中心");
    assert_color(pixels.at(60, 52), [0, 255, 0], "线右侧");
    // 面外、线外：透明
    assert_eq!(pixels.at(2, 2)[3], 0, "左上角应透明");
    assert_eq!(pixels.at(32, 46)[3], 0, "面与线之间应透明");
    assert_eq!(pixels.at(32, 58)[3], 0, "线下方应透明");
}

#[test]
fn render_respects_batch_order_across_pipeline_groups() {
    let camera = test_camera();
    let compiler = SceneCompiler::new();
    let (device, queue) = create_test_device();
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];

    // 点(z=0) 在下、面(z=1) 在上：顺序回退 → 2 个批次；面批次后绘制，覆盖点
    let point_first = vec![
        Layer::new(
            1,
            "点层",
            LayerSymbol::Point(PointSymbol::new(red, 12.0).expect("点符号")),
            vec![point_geom(0.0, 0.0)],
        )
        .with_z(0),
        polygon_layer(2, blue, vec![polygon_geom(square_ring(0.0, 0.0, 12.0))]).with_z(1),
    ];
    let scene = compiler
        .compile(&device, &point_first, &camera)
        .expect("编译");
    assert_eq!(scene.batches().len(), 2);
    assert_eq!(scene.draw_calls(), 2);
    let pixels = render_compiled(&device, &queue, &scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_color(pixels.at(32, 32), [0, 0, 255], "面批次后绘制，覆盖点");
    assert_color(pixels.at(22, 22), [0, 0, 255], "面内部");

    // 面(z=0) 在下、点(z=1) 在上：单调合并为 1 个批次；点覆盖面
    let polygon_first = vec![
        polygon_layer(1, blue, vec![polygon_geom(square_ring(0.0, 0.0, 12.0))]).with_z(0),
        Layer::new(
            2,
            "点层",
            LayerSymbol::Point(PointSymbol::new(red, 12.0).expect("点符号")),
            vec![point_geom(0.0, 0.0)],
        )
        .with_z(1),
    ];
    let scene = compiler
        .compile(&device, &polygon_first, &camera)
        .expect("编译");
    assert_eq!(scene.batches().len(), 1);
    assert_eq!(scene.draw_calls(), 2);
    let pixels = render_compiled(&device, &queue, &scene, 64, 64, wgpu::Color::TRANSPARENT);
    assert_color(pixels.at(32, 32), [255, 0, 0], "点覆盖面");
    assert_color(pixels.at(22, 22), [0, 0, 255], "面内部");
}

#[test]
fn scene_stats_empty_scene_and_batch_accessors() {
    let (device, _queue) = create_test_device();
    let camera = test_camera();
    let compiler = SceneCompiler::new();

    let empty = compiler.compile(&device, &[], &camera).expect("空图层");
    assert!(empty.is_empty());
    assert_eq!(empty.batches().len(), 0);
    assert_eq!(empty.draw_calls(), 0);
    assert_eq!(empty.stats().layers, 0);
    assert_eq!(empty.stats().counts, PrimitiveCounts::default());

    let no_features = point_layer(1, [1.0, 0.0, 0.0, 1.0], vec![]);
    let scene = compiler
        .compile(&device, &[no_features], &camera)
        .expect("无要素图层");
    assert!(scene.is_empty());
    assert_eq!(scene.stats().visible_layers, 1);
    assert_eq!(scene.stats().features, 0);
    assert_eq!(scene.stats().batches, 0);

    let scene = compiler
        .compile(
            &device,
            &[point_layer(
                1,
                [1.0, 0.0, 0.0, 1.0],
                vec![point_geom(0.0, 0.0)],
            )],
            &camera,
        )
        .expect("单点");
    let batch = &scene.batches()[0];
    assert_eq!(batch.layer_ids(), &[1]);
    assert_eq!(batch.draw_calls(), 1);
    assert_eq!(batch.counts().points, 1);
    assert_eq!(batch.counts().total(), 1);
    assert!(!batch.prepared().is_empty());
    assert_eq!(batch.prepared().counts(), (0, 0, 0, 0, 1));

    // draw_calls 只统计非空管线组
    let counts = PrimitiveCounts {
        polygon_vertices: 6,
        round_joins: 0,
        joins: 0,
        segments: 2,
        points: 1,
    };
    assert_eq!(counts.draw_calls(), 3);
    assert_eq!(counts.total(), 9);
    assert_eq!(PrimitiveCounts::default().draw_calls(), 0);
}

/// 将读回的单一符号编译为图元，核对每个要素的像素尺寸及非预乘颜色。
#[test]
fn symbol_spec_compiles_to_matching_primitives() {
    let mut scene = PrimitiveScene::new();
    for (json, features) in [
        (
            r#"{"type":"point","color":[1,0,0,0.5],"size":7.5}"#,
            vec![point_geom(0., 0.), point_geom(4., 4.)],
        ),
        (
            r#"{"type":"line","color":[0,1,0,0.75],"width":3.25}"#,
            vec![line_geom(&[(0., 0.), (8., 8.)])],
        ),
        (
            r#"{"type":"polygon","fill":[0,0,1,0.25]}"#,
            vec![polygon_geom(square_ring(0., 0., 5.))],
        ),
    ] {
        let spec: hgis_map::SymbolSpec = serde_json::from_str(json).unwrap();
        let layer = Layer::new(1, "测试", spec.into(), features);
        compile_layer(
            layer.symbol,
            layer.features.iter(),
            &test_camera(),
            (64., 64.),
            DEFAULT_CULL_MARGIN,
            &mut scene,
            &mut FeatureCounters::default(),
        )
        .unwrap();
    }
    assert_eq!(scene.points.len(), 2);
    for point in scene.points {
        assert_eq!(point.size, 7.5);
        assert_eq!(point.color, [1., 0., 0., 0.5]);
    }
    assert_eq!(scene.lines[0].style.width, 3.25);
    assert_eq!(scene.lines[0].style.color, [0., 1., 0., 0.75]);
    assert_eq!(scene.polygons[0].color, [0., 0., 1., 0.25]);
}

/// 选择跨缓存命中、重编译与平移保持可见，清空后恢复上层底色。
#[test]
fn highlight_survives_redraw_and_camera_change() {
    let (device, queue) = create_test_device();
    let red = [1., 0., 0., 1.];
    let layers = [
        point_layer(1, red, vec![point_geom(0., 0.), point_geom(20., 0.)]),
        polygon_layer(2, red, vec![polygon_geom(square_ring(0., 0., 30.))]),
    ];
    let mut cache = SceneCache::new();
    let compiler = SceneCompiler::new();
    let mut camera = test_camera();
    assert!(cache.set_highlight(&BTreeMap::from([(1, vec![0, 0])])));
    assert!(!cache.set_highlight(&BTreeMap::from([(1, vec![0])])));
    for x in [32, 32, 24] {
        camera.set_center(f64::from(32 - x), 0.).unwrap();
        let scene = cache.update(&device, &compiler, &layers, &camera).unwrap();
        assert_eq!(scene.batches().last().unwrap().layer_ids(), &[1]);
        let pixels = render_compiled(&device, &queue, scene, 64, 64, wgpu::Color::BLACK);
        assert_eq!(pixels.at(x, 32), [0, 255, 255, 255]);
        assert_eq!(pixels.at(x + 20, 32), [255, 0, 0, 255]);
    }
    assert_eq!(cache.stats().hits, 1);
    assert_eq!(cache.stats().compiles, 2);
    cache.invalidate();
    assert_eq!(
        cache
            .update(&device, &compiler, &layers, &camera)
            .unwrap()
            .batches()
            .len(),
        3
    );
    assert!(cache.set_highlight(&BTreeMap::new()));
    let scene = cache.update(&device, &compiler, &layers, &camera).unwrap();
    assert_eq!(
        render_compiled(&device, &queue, scene, 64, 64, wgpu::Color::BLACK).at(24, 32),
        [255, 0, 0, 255]
    );
}

/// 线面高亮共用末尾批次，隐藏、越界和视口外要素不生成叠加图元。
#[test]
fn highlight_line_polygon_and_visibility() {
    let (device, queue) = create_test_device();
    let red = [1., 0., 0., 1.];
    let layers = [
        polygon_layer(1, red, vec![polygon_geom(square_ring(0., 0., 20.))]),
        line_layer(2, red, vec![line_geom(&[(-16., 0.), (16., 0.)])]),
        point_layer(3, red, vec![point_geom(0., 10.)]).with_visible(false),
        point_layer(4, red, vec![point_geom(500., 0.)]),
    ];
    let mut cache = SceneCache::new();
    cache.set_highlight(&BTreeMap::from([
        (1, vec![0]),
        (2, vec![0]),
        (3, vec![0]),
        (4, vec![0, 99]),
    ]));
    let scene = cache
        .update(&device, &SceneCompiler::new(), &layers, &test_camera())
        .unwrap();
    assert_eq!(scene.batches().last().unwrap().layer_ids(), &[1, 2]);
    let pixels = render_compiled(&device, &queue, scene, 64, 64, wgpu::Color::BLACK);
    assert_eq!(pixels.at(32, 32), [0, 255, 255, 255]);
    let [r, g, b, _] = pixels.at(32, 22);
    assert!(r > 0 && g > 0 && g == b && g < 255);
}
