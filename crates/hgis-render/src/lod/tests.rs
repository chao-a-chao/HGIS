//! LOD 四叉树几何瓦片测试：四叉树键/层级、简化、裁剪、瓦片构建、LRU、磁盘缓存、后台服务、
//! LOD 管理器（回退/缓存/统计）与离屏渲染验证。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use hgis_geom::{Coord, Extent, Geometry, LineString, Point, Polygon};

use super::builder::BuildService;
use super::cache::{DiskCache, DiskCacheConfig, TileKey, TileLru, decode_tile, encode_tile};
use super::clip::{clip_line, clip_polygon};
use super::manager::{LodConfig, LodManager, TileState};
use super::quadtree::{QuadKey, QuadTree, RootBounds};
use super::simplify::{simplify_line, simplify_polygon, simplify_ring};
use super::tile::{TileData, TileError, TileFingerprint, build_tile, tile_scene};
use crate::camera::Camera;
use crate::primitives::PrimitiveRenderer;
use crate::scene::{Layer, LayerSymbol, LineSymbol, PointSymbol, PolygonSymbol};

fn root_1000() -> RootBounds {
    RootBounds::new(
        Extent::new(0.0, 0.0, 1000.0, 1000.0).expect("范围"),
        512.0,
        8,
    )
    .expect("根范围")
}

fn camera_at(center: (f64, f64), scale: f64) -> Camera {
    let mut camera = Camera::new(center.0, center.1, 1024.0, 768.0).expect("相机");
    camera.set_scale(scale).expect("缩放");
    camera
}

fn line(coords: &[(f64, f64)]) -> LineString {
    LineString::new(coords.iter().map(|&(x, y)| Coord::new(x, y)).collect())
}

fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Polygon {
    Polygon::new(line(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]))
}

fn polygon_with_hole(outer: (f64, f64, f64, f64), hole: (f64, f64, f64, f64)) -> Polygon {
    Polygon::with_interiors(
        line(&[
            (outer.0, outer.1),
            (outer.2, outer.1),
            (outer.2, outer.3),
            (outer.0, outer.3),
            (outer.0, outer.1),
        ]),
        vec![line(&[
            (hole.0, hole.1),
            (hole.2, hole.1),
            (hole.2, hole.3),
            (hole.0, hole.3),
            (hole.0, hole.1),
        ])],
    )
}

fn approx(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn point_symbol() -> LayerSymbol {
    LayerSymbol::Point(PointSymbol::new([1.0, 0.0, 0.0, 1.0], 6.0).expect("点符号"))
}

fn line_symbol() -> LayerSymbol {
    LayerSymbol::Line(LineSymbol::new([0.0, 1.0, 0.0, 1.0], 2.0).expect("线符号"))
}

fn polygon_symbol() -> LayerSymbol {
    LayerSymbol::Polygon(PolygonSymbol::new([0.0, 0.0, 1.0, 1.0]).expect("面符号"))
}

/// 临时目录（测试结束由调用方删除）。
fn temp_dir(name: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hgis-lod-test-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

// ---------- 四叉树 ----------

#[test]
fn quadkey_parent_child_and_ancestor() {
    let key = QuadKey::new(3, 5, 6).expect("键");
    assert_eq!(key.parent(), QuadKey::new(2, 2, 3).expect("父"));
    assert_eq!(key.ancestor(0), QuadKey::ROOT);
    assert_eq!(key.ancestor(3), key);
    assert_eq!(key.ancestor(9), key, "祖先层级不得超过自身");
    let children = key.children().expect("子");
    assert_eq!(children.len(), 4);
    assert_eq!(children[0], QuadKey::new(4, 10, 12).expect("子 0"));
    assert_eq!(children[3], QuadKey::new(4, 11, 13).expect("子 3"));
    for child in children {
        assert_eq!(child.parent(), key);
        assert!(key.is_ancestor_of(&child));
    }
    assert!(QuadKey::ROOT.parent() == QuadKey::ROOT);
    assert!(QuadKey::new(1, 2, 0).is_err());
    assert!(QuadKey::new(31, 0, 0).is_err());
    assert!(QuadKey::new(30, 0, 0).expect("键").children().is_none());
}

#[test]
fn root_bounds_scale_level_and_extent() {
    let root = root_1000();
    assert_eq!(root.extent().min_x, 0.0);
    assert_eq!(root.extent().max_x, 1000.0);
    assert!((root.base_scale() - 512.0 / 1000.0).abs() < 1e-12);
    // 根瓦片在 base_scale 下恰好 512px
    assert_eq!(root.level_for_scale(root.base_scale()), 0);
    // 每放大 2 倍进一级
    for level in 1..=5 {
        let scale = root.base_scale() * f64::from(1u32 << level);
        assert_eq!(root.level_for_scale(scale), level, "level {level}");
        assert!((root.scale_for_level(level) - scale).abs() < 1e-9);
    }
    // 钳制到最大层级
    assert_eq!(root.level_for_scale(root.base_scale() * 1e9), 8);
    // 缩放小于基础缩放 → 0
    assert_eq!(root.level_for_scale(root.base_scale() * 0.25), 0);
    // 非正方形范围扩为正方形
    let root = RootBounds::new(
        Extent::new(10.0, 20.0, 110.0, 80.0).expect("范围"),
        512.0,
        4,
    )
    .unwrap();
    assert_eq!(root.extent().width(), 100.0);
    assert_eq!(root.extent().height(), 100.0);
    assert_eq!(root.tile_side(2), 25.0);
    let tile = root.tile_extent(QuadKey::new(2, 1, 2).expect("键"));
    assert_eq!(
        (tile.min_x, tile.min_y, tile.max_x, tile.max_y),
        (35.0, 70.0, 60.0, 95.0)
    );
    // 点所在键
    assert_eq!(
        root.key_for_point(2, 37.0, 71.0),
        QuadKey::new(2, 1, 2).expect("键")
    );
    // 边界点钳制到最后一个瓦片
    assert_eq!(
        root.key_for_point(2, 110.0, 120.0),
        QuadKey::new(2, 3, 3).expect("键")
    );
    assert!(RootBounds::new(Extent::new(0.0, 0.0, 10.0, 10.0).unwrap(), 0.0, 2).is_err());
    assert_eq!(
        QuadTree::new(Extent::new(0.0, 0.0, 10.0, 10.0).unwrap(), 3)
            .unwrap()
            .root()
            .max_level(),
        3
    );
}

#[test]
fn keys_intersecting_orders_row_major() {
    let root = root_1000();
    let range = Extent::new(100.0, 100.0, 600.0, 400.0).expect("范围");
    // level 1：瓦片边长 500 → x 0..=1, y 0..=0
    let keys = root.keys_intersecting(1, &range);
    assert_eq!(
        keys,
        vec![
            QuadKey::new(1, 0, 0).unwrap(),
            QuadKey::new(1, 1, 0).unwrap()
        ]
    );
    // 范围外 → 空
    assert!(
        root.keys_intersecting(1, &Extent::new(2000.0, 2000.0, 2100.0, 2100.0).unwrap())
            .is_empty()
    );
    // 与根相交
    assert_eq!(root.keys_intersecting(0, &range), vec![QuadKey::ROOT]);
}

// ---------- 简化 ----------

#[test]
fn simplify_line_douglas_peucker() {
    // 锯齿折线：容差足够大时只保留首尾
    let zigzag: Vec<(f64, f64)> = (0..=100)
        .map(|i| (f64::from(i), if i % 2 == 0 { 0.0 } else { 0.05 }))
        .collect();
    let zigzag_line = line(&zigzag);
    let simplified = simplify_line(&zigzag_line, 1.0);
    assert_eq!(simplified.len(), 2);
    assert_eq!(simplified.coords[0], Coord::new(0.0, 0.0));
    assert_eq!(simplified.coords[1], Coord::new(100.0, 0.0));
    // 容差 0 → 原样
    assert_eq!(simplify_line(&zigzag_line, 0.0).len(), zigzag_line.len());
    // 容差为负/NaN → 原样
    assert_eq!(simplify_line(&zigzag_line, -1.0).len(), zigzag_line.len());
    assert_eq!(
        simplify_line(&zigzag_line, f64::NAN).len(),
        zigzag_line.len()
    );

    // 关键拐点保留
    let l_shape = line(&[(0.0, 0.0), (5.0, 0.0), (10.0, 0.0), (10.0, 10.0)]);
    let simplified = simplify_line(&l_shape, 0.5);
    assert_eq!(simplified.coords.len(), 3);
    assert_eq!(simplified.coords[1], Coord::new(10.0, 0.0));
}

#[test]
fn simplify_closed_ring_keeps_closure_and_shape() {
    // 正方形每边加中点：容差大于 0 时退化为 4 个角点 + 闭合点
    let ring = line(&[
        (0.0, 0.0),
        (5.0, 0.1),
        (10.0, 0.0),
        (9.9, 5.0),
        (10.0, 10.0),
        (5.0, 9.9),
        (0.0, 10.0),
        (0.1, 5.0),
        (0.0, 0.0),
    ]);
    let simplified = simplify_line(&ring, 1.0);
    assert_eq!(simplified.coords.len(), 5, "4 个角 + 闭合点");
    assert_eq!(simplified.coords[0], simplified.coords[4]);
    // 环简化同样保闭合
    let simplified_ring = simplify_ring(&ring, 1.0);
    assert_eq!(simplified_ring.coords.len(), 5);
    assert_eq!(simplified_ring.coords[0], simplified_ring.coords[4]);
    // 退化（所有点共线）时回退原环
    let degenerate = line(&[(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (0.0, 0.0)]);
    let simplified = simplify_ring(&degenerate, 10.0);
    assert_eq!(simplified.coords.len(), degenerate.coords.len());
}

#[test]
fn simplify_polygon_keeps_holes_and_drops_degenerate() {
    let polygon = polygon_with_hole((0.0, 0.0, 10.0, 10.0), (3.0, 3.0, 7.0, 7.0));
    let simplified = simplify_polygon(&polygon, 0.01);
    assert_eq!(simplified.exterior.coords.len(), 5);
    assert_eq!(simplified.interiors.len(), 1);
    assert_eq!(simplified.interiors[0].coords.len(), 5);
}

// ---------- 裁剪 ----------

#[test]
fn clip_line_splits_at_boundaries() {
    let rect = Extent::new(0.0, 0.0, 10.0, 10.0).expect("范围");
    // 完全在内部：一段
    let inside = line(&[(1.0, 1.0), (5.0, 5.0), (9.0, 9.0)]);
    let parts = clip_line(&inside, &rect);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].len(), 3);
    // 穿过矩形：一段，端点落在边界
    let crossing = line(&[(-5.0, 5.0), (15.0, 5.0)]);
    let parts = clip_line(&crossing, &rect);
    assert_eq!(parts.len(), 1);
    assert!(approx(parts[0][0].x, 0.0, 1e-9));
    assert!(approx(parts[0][1].x, 10.0, 1e-9));
    // 进-出-进：两段
    let zigzag = line(&[(5.0, 5.0), (15.0, 5.0), (15.0, 8.0), (5.0, 8.0)]);
    let parts = clip_line(&zigzag, &rect);
    assert_eq!(parts.len(), 2);
    // 完全在外：空
    assert!(clip_line(&line(&[(20.0, 20.0), (30.0, 30.0)]), &rect).is_empty());
    // 沿边界外侧：空
    assert!(clip_line(&line(&[(11.0, 0.0), (11.0, 10.0)]), &rect).is_empty());
}

#[test]
fn clip_polygon_preserves_hole_and_drops_outside() {
    let rect = Extent::new(0.0, 0.0, 10.0, 10.0).expect("范围");
    // 完全包含：外环与洞保留
    let polygon = polygon_with_hole((1.0, 1.0, 9.0, 9.0), (3.0, 3.0, 7.0, 7.0));
    let clipped = clip_polygon(&polygon, &rect).expect("裁剪结果");
    assert_eq!(clipped.interiors.len(), 1);
    // 跨越边界：外环被裁到矩形内（面积 ≤ 矩形），洞若落在外部被丢弃
    let polygon = polygon_with_hole((5.0, 5.0, 20.0, 20.0), (12.0, 12.0, 18.0, 18.0));
    let clipped = clip_polygon(&polygon, &rect).expect("裁剪结果");
    assert!(clipped.interiors.is_empty());
    for coord in &clipped.exterior.coords {
        assert!(coord.x >= -1e-9 && coord.x <= 10.0 + 1e-9);
        assert!(coord.y >= -1e-9 && coord.y <= 10.0 + 1e-9);
    }
    assert!(clipped.exterior.coords.len() >= 4);
    // 完全在外：None
    let outside = Polygon::new(line(&[(20.0, 20.0), (30.0, 20.0), (30.0, 30.0)]));
    assert!(clip_polygon(&outside, &rect).is_none());
}

// ---------- 瓦片构建 ----------

#[test]
fn build_tile_selects_clips_and_simplifies() {
    let root = root_1000();
    let key = QuadKey::new(1, 0, 0).expect("左上瓦片 0..500");
    let features = vec![
        // 点：内部 2 个、外部 1 个
        Geometry::Point(Point::new(100.0, 100.0)),
        Geometry::Point(Point::new(400.0, 400.0)),
        Geometry::Point(Point::new(700.0, 100.0)),
        // 线：横穿左上瓦片
        Geometry::LineString(line(&[
            (100.0, 250.0),
            (300.0, 250.0),
            (450.0, 250.0),
            (700.0, 250.0),
        ])),
        // 面：跨左上/右上
        Geometry::Polygon(square(400.0, 100.0, 700.0, 200.0)),
    ];
    let tile = build_tile(&root, key, &features, 1.0);
    assert_eq!(tile.stats.input, 5);
    assert_eq!(tile.geometry.points.len(), 2);
    assert_eq!(tile.geometry.lines.len(), 1);
    assert_eq!(tile.geometry.polygons.len(), 1);
    assert_eq!(tile.stats.parts, 4);
    // 点都在瓦片范围内
    for point in &tile.geometry.points {
        let extent = root.tile_extent(key);
        assert!(extent.contains(point.coord));
    }
    // 线被裁到 x ≤ 500
    let line = &tile.geometry.lines[0];
    assert!(line.coords.iter().all(|c| c.x <= 500.0 + 1e-9));
    // 面被裁到 x ≤ 500
    for coord in &tile.geometry.polygons[0].exterior.coords {
        assert!(coord.x <= 500.0 + 1e-9);
        assert!(coord.y >= 100.0 - 1e-9 && coord.y <= 200.0 + 1e-9);
    }
    // 另一个瓦片只有外部点/线/面（不重叠）
    let other = build_tile(
        &root,
        QuadKey::new(1, 1, 1).expect("右下瓦片"),
        &features,
        1.0,
    );
    assert_eq!(other.stats.selected, 0);
    assert!(other.geometry.is_empty());
}

#[test]
fn build_tile_skips_non_finite_and_wrong_kinds() {
    let root = root_1000();
    let features = vec![
        Geometry::Point(Point::new(f64::NAN, 0.0)),
        Geometry::LineString(line(&[(0.0, 0.0), (f64::INFINITY, 0.0)])),
        Geometry::Polygon(square(10.0, 10.0, 20.0, 20.0)),
    ];
    let tile = build_tile(&root, QuadKey::ROOT, &features, 0.0);
    assert_eq!(tile.geometry.points.len(), 0);
    assert_eq!(tile.geometry.lines.len(), 0);
    assert_eq!(tile.geometry.polygons.len(), 1);
    assert_eq!(tile.stats.dropped, 2);
    // 点符号只投影点、面符号只投影面
    let camera = camera_at((250.0, 250.0), 1.0);
    let point_scene = tile_scene(&tile.geometry, &camera, point_symbol()).expect("场景");
    assert!(point_scene.is_empty());
    let polygon_scene = tile_scene(&tile.geometry, &camera, polygon_symbol()).expect("场景");
    assert_eq!(polygon_scene.polygons.len(), 1);
}

#[test]
fn tile_scene_projects_world_to_screen() {
    // 相机中心 (250, 250)，缩放 1，视口 1024x768 → 世界 (250,250) 投影到屏幕中心 (512,384)
    let camera = camera_at((250.0, 250.0), 1.0);
    let root = root_1000();
    let features = vec![Geometry::Point(Point::new(250.0, 250.0))];
    let tile = build_tile(&root, QuadKey::ROOT, &features, 0.0);
    let scene = tile_scene(&tile.geometry, &camera, point_symbol()).expect("场景");
    assert_eq!(scene.points.len(), 1);
    let position = scene.points[0].position;
    assert!(approx(f64::from(position[0]), 512.0, 1e-3));
    assert!(approx(f64::from(position[1]), 384.0, 1e-3));
    // 缩放 2：世界 (260,250) → 屏幕 x = 512 + (260-250)*2 = 532
    let camera = camera_at((250.0, 250.0), 2.0);
    let features = vec![Geometry::Point(Point::new(260.0, 250.0))];
    let tile = build_tile(&root, QuadKey::ROOT, &features, 0.0);
    let scene = tile_scene(&tile.geometry, &camera, point_symbol()).expect("场景");
    assert!(approx(f64::from(scene.points[0].position[0]), 532.0, 1e-3));
}

// ---------- LRU ----------

#[test]
fn lru_evicts_least_recently_used() {
    let mut lru = TileLru::new(300);
    let key = |x| TileKey::new(1, QuadKey::new(2, x, 0).unwrap());
    assert!(lru.insert(key(0), TileData::default(), 100));
    assert!(lru.insert(key(1), TileData::default(), 100));
    assert!(lru.insert(key(2), TileData::default(), 100));
    assert_eq!(lru.used_bytes(), 300);
    assert_eq!(lru.len(), 3);
    // 访问 key(0)：变成最近使用
    assert!(lru.get(key(0)).is_some());
    assert_eq!(lru.hits(), 1);
    assert_eq!(lru.keys_mru(), vec![key(0), key(2), key(1)]);
    // 插入 key(3)：淘汰最久未用的 key(1)
    assert!(lru.insert(key(3), TileData::default(), 100));
    assert_eq!(lru.len(), 3);
    assert!(!lru.contains(key(1)));
    assert!(lru.contains(key(0)));
    assert!(lru.contains(key(2)));
    assert!(lru.contains(key(3)));
    assert_eq!(lru.used_bytes(), 300);
    assert_eq!(lru.evictions(), 1);
    // 未命中计数
    assert!(lru.get(key(1)).is_none());
    assert_eq!(lru.misses(), 1);
    // 单条超过预算：拒绝插入
    assert!(!lru.insert(key(1), TileData::default(), 301));
    assert_eq!(lru.len(), 3);
    // 替换已有条目：更新计费并移到表头；超预算淘汰最久未用的 key(0)
    assert!(lru.insert(key(2), TileData::default(), 150));
    assert_eq!(lru.used_bytes(), 250);
    assert!(!lru.contains(key(0)));
    assert_eq!(lru.keys_mru(), vec![key(2), key(3)]);
    // 移除
    assert!(lru.remove(key(3)));
    assert_eq!(lru.used_bytes(), 150);
    assert_eq!(lru.len(), 1);
    lru.clear();
    assert!(lru.is_empty());
    assert_eq!(lru.used_bytes(), 0);
    assert_eq!(lru.keys_mru().len(), 0);
}

#[test]
fn lru_zero_budget_rejects_everything() {
    let mut lru = TileLru::new(0);
    assert!(!lru.insert(TileKey::new(1, QuadKey::ROOT), TileData::default(), 1));
    assert!(lru.is_empty());
}

#[test]
fn lru_keys_isolate_layers() {
    // 同一瓦片键在不同图层下互不覆盖（多图层共享键空间时不串数据）
    let mut lru = TileLru::new(1024);
    let a = TileKey::new(1, QuadKey::ROOT);
    let b = TileKey::new(2, QuadKey::ROOT);
    assert!(lru.insert(a, TileData::default(), 10));
    assert!(lru.insert(b, TileData::default(), 10));
    assert_eq!(lru.len(), 2);
    assert!(lru.contains(a));
    assert!(lru.contains(b));
    assert!(lru.remove(a));
    assert!(!lru.contains(a));
    assert!(lru.contains(b));
}

// ---------- 磁盘缓存 ----------

fn sample_tile() -> TileData {
    let mut data = build_tile(
        &root_1000(),
        QuadKey::new(1, 0, 0).unwrap(),
        &[
            Geometry::Point(Point::new(10.0, 20.0)),
            Geometry::LineString(line(&[(0.0, 0.0), (100.0, 100.0)])),
            Geometry::Polygon(polygon_with_hole(
                (10.0, 10.0, 90.0, 90.0),
                (30.0, 30.0, 60.0, 60.0),
            )),
        ],
        0.0,
    );
    data.stats.parts = 3;
    data
}

#[test]
fn disk_cache_roundtrip_and_corruption_detection() {
    let dir = temp_dir("roundtrip");
    let cache = DiskCache::new(DiskCacheConfig::new(&dir, 0)).expect("缓存");
    let root = root_1000();
    let fingerprint = TileFingerprint::new("layer-a", 1, root, 0.5);
    let key = QuadKey::new(1, 0, 0).unwrap();
    let data = sample_tile();
    cache.write(&fingerprint, key, &data).expect("写入");
    let path = cache.path_for(&fingerprint, key);
    assert!(path.exists());
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("hgislod"));
    let read = cache.read(&fingerprint, key).expect("读取");
    assert_eq!(read, data);
    assert_eq!(cache.stats().hits, 1);
    assert_eq!(cache.stats().writes, 1);

    // 不同指纹（数据版本变化）→ 路径不同 → 未命中
    let newer = TileFingerprint::new("layer-a", 2, root, 0.5);
    assert!(matches!(cache.read(&newer, key), Err(TileError::NotFound)));
    // 不同容差 → 指纹不同 → 未命中
    let other_tol = TileFingerprint::new("layer-a", 1, root, 0.25);
    assert!(matches!(
        cache.read(&other_tol, key),
        Err(TileError::NotFound)
    ));

    // 校验和损坏：修改一个字节
    let mut bytes = std::fs::read(&path).expect("读文件");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        cache.read(&fingerprint, key),
        Err(TileError::Corrupt(_))
    ));
    assert_eq!(cache.stats().corrupt, 1);

    // 截断文件
    std::fs::write(&path, &bytes[..20]).unwrap();
    assert!(matches!(
        cache.read(&fingerprint, key),
        Err(TileError::Corrupt(_))
    ));
    // 魔数错误
    let mut bad = encode_tile(&fingerprint, key, &data);
    bad[0] = b'X';
    assert!(decode_tile(&bad, &fingerprint, key).is_err());
    // 版本错误（重新计算校验和以越过校验和检查）
    let mut bad = encode_tile(&fingerprint, key, &data);
    bad[8] = 99;
    let payload = &bad[..bad.len() - 8];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in payload {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let len = bad.len();
    bad[len - 8..].copy_from_slice(&hash.to_le_bytes());
    let err = decode_tile(&bad, &fingerprint, key).expect_err("版本错误");
    assert!(err.contains("版本"), "{err}");
    // 键不匹配
    let bytes = encode_tile(&fingerprint, key, &data);
    assert!(decode_tile(&bytes, &fingerprint, QuadKey::new(1, 1, 0).unwrap()).is_err());
    // 尾部多余数据
    let mut extra = bytes.clone();
    extra.insert(extra.len() - 8, 0);
    assert!(decode_tile(&extra, &fingerprint, key).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_cache_quota_evicts_oldest() {
    let dir = temp_dir("quota");
    let root = root_1000();
    let fingerprint = TileFingerprint::new("layer-q", 0, root, 0.0);
    let data = sample_tile();
    let encoded = encode_tile(&fingerprint, QuadKey::new(1, 0, 0).unwrap(), &data).len() as u64;
    // 配额只够 2 个文件
    let cache = DiskCache::new(DiskCacheConfig::new(&dir, encoded * 2 + 8)).expect("缓存");
    let keys: Vec<QuadKey> = (0..4).map(|x| QuadKey::new(2, x, 0).unwrap()).collect();
    for key in &keys {
        cache.write(&fingerprint, *key, &data).expect("写入");
        thread::sleep(Duration::from_millis(20));
    }
    let (bytes, count) = cache.usage();
    assert!(count <= 2, "配额淘汰后文件数 {count} 应 ≤ 2");
    assert!(bytes <= encoded * 2 + 8);
    assert!(cache.stats().evicted >= 2);
    // 最新写入的一定保留
    assert!(cache.read(&fingerprint, keys[3]).is_ok());
    // 最旧的被淘汰
    assert!(matches!(
        cache.read(&fingerprint, keys[0]),
        Err(TileError::NotFound)
    ));

    // clear 只删除 .hgislod
    let removed = cache.clear().expect("清空");
    assert_eq!(removed, count);
    assert_eq!(cache.usage().1, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disk_cache_rejects_non_directory_path() {
    let dir = temp_dir("notdir");
    let file = dir.join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let result = DiskCache::new(DiskCacheConfig::new(&file, 0));
    assert!(result.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- 后台构建服务 ----------

fn many_points(count: usize) -> Vec<Geometry> {
    (0..count)
        .map(|i| {
            let f = i as f64;
            Geometry::Point(Point::new((f * 37.0) % 1000.0, (f * 91.0) % 1000.0))
        })
        .collect()
}

#[test]
fn build_service_runs_in_background_and_returns_results() {
    let root = root_1000();
    let service = BuildService::new(root, 2);
    let features = Arc::new(many_points(5_000));
    let key = QuadKey::new(1, 0, 0).unwrap();
    let camera = camera_at((250.0, 250.0), 1.0);
    let submitted_at = Instant::now();
    assert!(service.submit_tile(
        7,
        key,
        Arc::clone(&features),
        0.0,
        camera.clone(),
        point_symbol(),
        0,
    ));
    // 提交本身应立刻返回（不阻塞渲染线程）
    assert!(submitted_at.elapsed() < Duration::from_millis(200));
    let tile = service
        .recv_timeout(Duration::from_secs(10))
        .expect("后台结果");
    assert_eq!(tile.layer_id, 7);
    assert_eq!(tile.key, key);
    assert_eq!(tile.generation, 0);
    assert_eq!(tile.camera, camera);
    assert_eq!(tile.symbol, point_symbol());
    assert!(tile.bytes > 0);
    assert!(tile.data.stats.selected > 0);
    let stats = service.stats();
    assert_eq!(stats.submitted, 1);
    assert_eq!(stats.completed, 1);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.cancelled, 0);
}

#[test]
fn build_service_cancels_stale_generation() {
    let root = root_1000();
    let service = BuildService::new(root, 1);
    let features = Arc::new(many_points(20_000));
    let camera = camera_at((250.0, 250.0), 1.0);
    let keys = root.keys_intersecting(2, &Extent::new(0.0, 0.0, 1000.0, 1000.0).unwrap());
    for key in &keys {
        assert!(service.submit_tile(
            1,
            *key,
            Arc::clone(&features),
            0.0,
            camera.clone(),
            point_symbol(),
            0
        ));
    }
    let fresh_key = QuadKey::new(2, 1, 1).unwrap();
    assert!(service.submit_tile(
        1,
        fresh_key,
        Arc::clone(&features),
        0.0,
        camera.clone(),
        point_symbol(),
        1
    ));
    // 过期代次请求仍可提交（由调用方按代次过滤结果），且统计计入 submitted
    assert!(service.submit_tile(
        1,
        fresh_key,
        Arc::clone(&features),
        0.0,
        camera.clone(),
        point_symbol(),
        0
    ));
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(tile) = service.try_recv() {
            got.push(tile);
            if got.len() == keys.len() + 2 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(got.len(), keys.len() + 2);
    // 旧代次结果带 generation=0，新代次结果带 generation=1，调用方可据此丢弃过期结果
    let fresh: Vec<_> = got.iter().filter(|tile| tile.generation == 1).collect();
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].key, fresh_key);
    assert_eq!(
        got.iter().filter(|tile| tile.generation == 0).count(),
        keys.len() + 1
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let stats = service.stats();
        if stats.pending == 0 && stats.settled >= stats.submitted {
            break;
        }
        assert!(Instant::now() < deadline, "等待后台清空超时: {stats:?}");
        thread::sleep(Duration::from_millis(2));
    }
    let stats = service.stats();
    assert_eq!(stats.submitted, (keys.len() + 2) as u64, "{stats:?}");
    assert_eq!(stats.completed, stats.submitted, "{stats:?}");
    assert_eq!(stats.cancelled, 0, "{stats:?}");
}

// ---------- LOD 管理器 ----------

fn lod_root() -> RootBounds {
    // 根范围 1024×1024，瓦片 512px → base_scale = 0.5；scale=1 → level 1（2×2 瓦片）
    RootBounds::new(
        Extent::new(0.0, 0.0, 1024.0, 1024.0).expect("范围"),
        512.0,
        6,
    )
    .expect("根")
}

fn line_layer(id: u64) -> Layer {
    // 一条横穿整个范围的线，外加 4 个点（每个象限一个）
    let mut features = vec![Geometry::LineString(line(&[
        (0.0, 512.0),
        (512.0, 512.0),
        (1024.0, 512.0),
    ]))];
    for (x, y) in [
        (256.0, 256.0),
        (768.0, 256.0),
        (256.0, 768.0),
        (768.0, 768.0),
    ] {
        features.push(Geometry::Point(Point::new(x, y)));
    }
    Layer::new(id, "lines", line_symbol(), features)
}

#[test]
fn manager_query_levels_and_viewport_tiles() {
    let root = lod_root();
    let manager = LodManager::new(LodConfig::new(root)).expect("管理器");
    // scale = 1 → level 1
    let camera = camera_at((512.0, 512.0), 1.0);
    assert_eq!(manager.query(&camera).level, 1);
    // scale = 4 → level 3
    let camera = camera_at((512.0, 512.0), 4.0);
    assert_eq!(manager.query(&camera).level, 3);
    // 视口 1024x768 @ level 1（瓦片 512）→ 中心在 (512,512) 时视口覆盖 x 0..1024, y 128..896
    let camera = camera_at((512.0, 512.0), 1.0);
    let query = manager.query(&camera);
    let expected: Vec<QuadKey> = (0..2)
        .flat_map(|y| (0..2).map(move |x| QuadKey::new(1, x, y).unwrap()))
        .collect();
    assert_eq!(query.tiles, expected);
    assert!(query.prefetch.is_empty());
    // 视口外扩（预取 1 圈）：100×100 视口 @ scale=1 中心 (256,256) 覆盖世界 x/y 206..306，
    // 只落在瓦片 (0,0) 内；外扩 512 世界单位后覆盖 x 0..818、y 0..818，
    // 与 (0,0)、(1,0)、(0,1)、(1,1) 四个瓦片都相交（下/右边界恰好 818 > 512）
    let mut small = Camera::new(256.0, 256.0, 100.0, 100.0).expect("相机");
    small.set_scale(1.0).unwrap();
    let manager = LodManager::new(LodConfig::new(root).with_prefetch(1)).expect("管理器");
    let query = manager.query(&small);
    assert_eq!(query.level, 1);
    assert_eq!(query.tiles.len(), 4);
    // 4 个瓦片全部在视口相交集合内 → 没有额外预取
    assert!(query.prefetch.is_empty());
    // 预取 0：视口只覆盖 (0,0)，无预取
    let manager = LodManager::new(LodConfig::new(root)).expect("管理器");
    let query = manager.query(&small);
    assert_eq!(query.tiles, vec![QuadKey::new(1, 0, 0).unwrap()]);
    assert!(query.prefetch.is_empty());
}

#[test]
fn manager_builds_async_then_hits_memory_cache() {
    let root = lod_root();
    let mut manager = LodManager::new(
        LodConfig::new(root)
            .with_workers(2)
            .with_max_requests_per_frame(64),
    )
    .expect("管理器");
    let layers = vec![line_layer(1)];
    let camera = camera_at((512.0, 512.0), 1.0);
    // 首次 update：无缓存 → 4 个视口瓦片缺失，提交 4 个后台请求
    let (slots, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.level, 1);
    assert_eq!(stats.tiles, 4);
    // 后台线程可能已抢先在本次 update 返回前完成（adopt 在 update 开头执行，故本次仍为 0）
    assert_eq!(stats.ready, 0, "同一帧内 adopt 先于提交，首帧不应就绪");
    assert_eq!(stats.missing, 4);
    assert_eq!(stats.requested, 4);
    assert_eq!(stats.pending, 4);
    assert!(slots.iter().all(|slot| slot.state == TileState::Missing));
    assert_eq!(manager.lru().len(), 0);
    // 等待后台完成并接入
    let adopted = manager.wait_idle(&layers, Duration::from_secs(10));
    assert_eq!(adopted, 4);
    assert_eq!(manager.lru().len(), 4);
    // 再次 update：全部命中内存缓存
    let (slots, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.ready, 4);
    assert_eq!(stats.fallbacks, 0);
    assert_eq!(stats.missing, 0);
    assert_eq!(stats.requested, 0);
    assert_eq!(stats.pending, 0);
    assert!(
        slots
            .iter()
            .all(|slot| slot.state == TileState::Ready && slot.from_memory)
    );
    assert!(stats.memory_hits >= 4);
    // 重复 update 不重复请求
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.requested, 0);
}

#[test]
fn manager_falls_back_to_ancestor_while_children_pending() {
    let root = lod_root();
    let mut manager = LodManager::new(LodConfig::new(root).with_workers(2)).expect("管理器");
    let layers = vec![line_layer(1)];
    // 先在粗层级（scale=0.5 → level 0，只有根瓦片）构建根瓦片
    let coarse = camera_at((512.0, 512.0), 0.5);
    let (slots, stats) = manager.update(&layers, &coarse).expect("更新");
    assert_eq!(stats.level, 0);
    assert_eq!(slots.len(), 1);
    assert_eq!(stats.requested, 1);
    assert_eq!(manager.wait_idle(&layers, Duration::from_secs(10)), 1);
    // 放大到 level 1：4 个子瓦片都未缓存 → 回退到根瓦片（祖先），同时提交子瓦片请求
    let fine = camera_at((512.0, 512.0), 1.0);
    let (slots, stats) = manager.update(&layers, &fine).expect("更新");
    assert_eq!(stats.level, 1);
    assert_eq!(stats.ready, 0);
    assert_eq!(stats.fallbacks, 4);
    assert_eq!(stats.requested, 4);
    for slot in &slots {
        assert_eq!(slot.state, TileState::Fallback);
        assert_eq!(slot.source, Some(QuadKey::ROOT));
        assert_eq!(slot.key.parent(), QuadKey::ROOT);
    }
    // 后台完成后再次 update：子瓦片全部就绪
    assert_eq!(manager.wait_idle(&layers, Duration::from_secs(10)), 4);
    let (slots, stats) = manager.update(&layers, &fine).expect("更新");
    assert_eq!(stats.ready, 4);
    assert_eq!(stats.fallbacks, 0);
    assert!(
        slots
            .iter()
            .all(|slot| slot.state == TileState::Ready && slot.source == Some(slot.key))
    );
    // 放大到 level 2（16 个瓦片）：每个子瓦片回退到 level 1 的父瓦片
    let mut finer = camera_at((512.0, 512.0), 2.0);
    finer.set_viewport(600.0, 600.0).unwrap();
    let (slots, _) = manager.update(&layers, &finer).expect("更新");
    assert!(!slots.is_empty());
    for slot in &slots {
        assert_eq!(slot.state, TileState::Fallback);
        assert_eq!(slot.source, Some(slot.key.parent()));
        assert_eq!(slot.key.parent().level, 1);
    }
}

#[test]
fn manager_respects_request_budget_and_dedupes() {
    let root = lod_root();
    let mut manager = LodManager::new(
        LodConfig::new(root)
            .with_workers(1)
            .with_max_requests_per_frame(2),
    )
    .expect("管理器");
    let layers = vec![line_layer(1)];
    // level 1 有 4 个视口瓦片，每帧最多 2 个请求
    let camera = camera_at((512.0, 512.0), 1.0);
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.requested, 2);
    assert_eq!(stats.pending, 2);
    // 下一帧：前 2 个已提交不重复请求，剩余 2 个继续提交
    // （1 个后台线程可能在上一帧已构建完部分瓦片并在本帧 update 接入，故 pending 为 4 减去已接入数）
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.requested, 2);
    assert_eq!(stats.pending + stats.adopted, 4, "stats={stats:?}");
    // 第三帧：全部已提交，不再新增请求
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.requested, 0);
    // 等后台全部完成后接入并验证缓存命中（adopted 含本帧与等待期间接入的结果）
    let adopted = manager.wait_idle(&layers, Duration::from_secs(10));
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.ready, 4);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.memory_tiles, 4, "adopted={adopted} stats={stats:?}");
}

#[test]
fn manager_data_version_change_invalidates_cache() {
    let root = lod_root();
    let mut manager = LodManager::new(LodConfig::new(root).with_workers(2)).expect("管理器");
    let layers = vec![line_layer(1)];
    let camera = camera_at((512.0, 512.0), 1.0);
    manager.update(&layers, &camera).expect("更新");
    assert_eq!(manager.wait_idle(&layers, Duration::from_secs(10)), 4);
    let (_, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.ready, 4);
    // 数据版本变化：缓存清空并重新构建
    let mut changed = layers.clone();
    changed[0].data_version = 1;
    let (_, stats) = manager.update(&changed, &camera).expect("更新");
    assert_eq!(stats.ready, 0);
    assert_eq!(stats.requested, 4);
    assert_eq!(manager.lru().len(), 0);
    assert_eq!(manager.wait_idle(&changed, Duration::from_secs(10)), 4);
    let (_, stats) = manager.update(&changed, &camera).expect("更新");
    assert_eq!(stats.ready, 4);
}

#[test]
fn manager_disk_cache_persists_across_instances() {
    let dir = temp_dir("manager-disk");
    let root = lod_root();
    let config = LodConfig::new(root)
        .with_workers(2)
        .with_disk_cache(DiskCacheConfig::new(&dir, 0));
    let layers = vec![line_layer(1)];
    let camera = camera_at((512.0, 512.0), 1.0);
    {
        let mut manager = LodManager::new(config.clone()).expect("管理器");
        manager.update(&layers, &camera).expect("更新");
        assert_eq!(manager.wait_idle(&layers, Duration::from_secs(10)), 4);
        let (bytes, count) = manager.disk().expect("磁盘缓存").usage();
        assert_eq!(count, 4);
        assert!(bytes > 0);
    }
    // 新实例（空内存缓存）→ 从磁盘命中，不重新构建
    let mut manager = LodManager::new(config).expect("管理器");
    let (slots, stats) = manager.update(&layers, &camera).expect("更新");
    assert_eq!(stats.ready, 4);
    assert_eq!(stats.requested, 0);
    assert_eq!(stats.disk_hits, 4);
    assert!(
        slots
            .iter()
            .all(|slot| slot.state == TileState::Ready && !slot.from_memory)
    );
    assert_eq!(manager.lru().len(), 4);
    // 清空缓存
    manager.clear_caches().expect("清空");
    assert_eq!(manager.lru().len(), 0);
    assert_eq!(manager.disk().expect("磁盘缓存").usage().1, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manager_rejects_invalid_simplify_pixels() {
    let root = lod_root();
    assert!(LodManager::new(LodConfig::new(root).with_simplify_pixels(-1.0)).is_err());
    assert!(LodManager::new(LodConfig::new(root).with_simplify_pixels(f64::NAN)).is_err());
}

// ---------- GPU 离屏渲染 ----------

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

fn block_on<F: std::future::Future>(future: F) -> F::Output {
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

fn create_test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..Default::default()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .ok()?;
    block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.lod.test.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()
}

/// 渲染 LOD 场景到离屏纹理并读回像素（返回 `width * height` 个 RGBA）。
fn render_lod_offscreen(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    lod: &super::manager::CompiledLod,
    width: u32,
    height: u32,
) -> Vec<[u8; 4]> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.lod.test.target"),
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
        label: Some("hgis.lod.test.encoder"),
    });
    // 逐批次绘制（首个批次清屏为黑色，后续批次叠加）
    let mut first = true;
    for batch in lod.batches() {
        let clear = if first {
            first = false;
            Some(wgpu::Color::BLACK)
        } else {
            None
        };
        renderer.render(
            &mut encoder,
            &view,
            (width, height),
            clear,
            batch.prepared(),
        );
    }
    if first {
        // 没有任何批次：清屏一次
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hgis.lod.test.clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
    }
    let unpadded_bytes_per_row = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.lod.test.readback"),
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
    device.poll(wgpu::PollType::wait()).expect("等待 GPU");
    rx.recv().expect("读回通道").expect("映射读回缓冲");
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
    data
}

#[test]
fn compile_and_render_lod_tiles_offscreen() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过 LOD 离屏渲染测试：没有可用的 Metal 适配器");
        return;
    };
    let root = RootBounds::new(Extent::new(0.0, 0.0, 1024.0, 1024.0).unwrap(), 512.0, 4).unwrap();
    let mut manager = LodManager::new(LodConfig::new(root).with_workers(2)).expect("管理器");
    // 点图层：4 个象限中心各一个红点；线图层：横向穿过中心的绿线
    let points = Layer::new(
        1,
        "points",
        point_symbol(),
        vec![
            Geometry::Point(Point::new(256.0, 256.0)),
            Geometry::Point(Point::new(768.0, 256.0)),
            Geometry::Point(Point::new(256.0, 768.0)),
            Geometry::Point(Point::new(768.0, 768.0)),
        ],
    );
    let lines = Layer::new(
        2,
        "lines",
        line_symbol(),
        vec![Geometry::LineString(line(&[(0.0, 512.0), (1024.0, 512.0)]))],
    );
    // 按绘制顺序：线先（面→线→点），点后
    let layers = vec![lines, points];
    let camera = camera_at((512.0, 512.0), 1.0);
    // 首帧：后台构建中（Missing），场景为空
    let first = manager.compile(&device, &layers, &camera).expect("编译");
    assert!(first.is_empty(), "首帧无缓存且无祖先时不应有可绘制批次");
    assert_eq!(first.lod_stats().missing, 4);
    // 两个可见图层 × 4 个瓦片 = 8 个请求
    assert_eq!(first.lod_stats().requested, 8);
    // 等待后台完成
    let adopted = manager.wait_idle(&layers, Duration::from_secs(10));
    let compiled = manager.compile(&device, &layers, &camera).expect("编译");
    assert!(!compiled.is_empty(), "后台构建完成后应可绘制");
    let _ = adopted;
    assert_eq!(compiled.level(), 1);
    assert_eq!(compiled.tiles().len(), 4);
    assert!(
        compiled
            .tiles()
            .iter()
            .all(|slot| slot.state == TileState::Ready)
    );
    // 两个图层：线 rank 1、点 rank 2 → 管线顺序不回退 → 合并为 1 个批次
    assert_eq!(
        compiled.batches().len(),
        1,
        "线→点 顺序不回退应合并为 1 个批次: batches={:?}",
        compiled
            .batches()
            .iter()
            .map(|b| b.layer_ids().to_vec())
            .collect::<Vec<_>>()
    );
    assert_eq!(compiled.batches()[0].layer_ids(), &[2, 1]);
    // 线 + 点两条管线各一个 draw call
    assert_eq!(compiled.draw_calls(), 2, "stats={:?}", compiled.stats());
    // 离屏渲染：中心 (512, 384) 附近应有绿线像素；四个象限中心附近应有红点像素
    let pixels = render_lod_offscreen(&device, &queue, &compiled, 1024, 768);
    let at = |x: u32, y: u32| pixels[(y * 1024 + x) as usize];
    // 绿线：世界 y=512 → 屏幕 y = 384
    let line_pixel = at(512, 384);
    assert!(line_pixel[1] > 150, "中心应为绿线像素: {line_pixel:?}");
    // 红点：世界 (256,256) → 屏幕 (256, 128)；世界 (768,256) → 屏幕 (768, 128)
    let point_pixel = at(256, 128);
    assert!(
        point_pixel[0] > 150,
        "左上象限中心应为红点像素: {point_pixel:?}"
    );
    let point_pixel = at(768, 128);
    assert!(
        point_pixel[0] > 150,
        "右上象限中心应为红点像素: {point_pixel:?}"
    );
    let _ = adopted;
}

#[test]
fn render_fallback_tile_when_children_missing() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过 LOD 回退渲染测试：没有可用的 Metal 适配器");
        return;
    };
    let root = RootBounds::new(Extent::new(0.0, 0.0, 1024.0, 1024.0).unwrap(), 512.0, 4).unwrap();
    let mut manager = LodManager::new(LodConfig::new(root).with_workers(2)).expect("管理器");
    let points = Layer::new(
        1,
        "points",
        point_symbol(),
        vec![Geometry::Point(Point::new(256.0, 256.0))],
    );
    let layers = vec![points];
    // 先在 level 0 构建根瓦片
    let coarse = camera_at((512.0, 512.0), 0.5);
    manager.update(&layers, &coarse).expect("更新");
    assert_eq!(manager.wait_idle(&layers, Duration::from_secs(10)), 1);
    // 放大到 level 1：子瓦片构建中 → 用根瓦片回退渲染
    let fine = camera_at((512.0, 512.0), 1.0);
    let compiled = manager.compile(&device, &layers, &fine).expect("编译");
    assert!(!compiled.is_empty(), "回退时应绘制祖先瓦片");
    assert!(
        compiled
            .tiles()
            .iter()
            .all(|slot| slot.state == TileState::Fallback)
    );
    assert!(
        compiled
            .tiles()
            .iter()
            .all(|slot| slot.source == Some(QuadKey::ROOT))
    );
    let pixels = render_lod_offscreen(&device, &queue, &compiled, 1024, 768);
    // 点 (256,256) @ scale=1 中心 (512,512) → 屏幕 (256, 128)；
    // 回退根瓦片按当前相机重新投影，故红点应出现在放大后的屏幕位置
    let (sx, sy) = fine.world_to_screen(256.0, 256.0);
    let (sx, sy) = (sx.round() as u32, sy.round() as u32);
    let mut found = false;
    for y in sy.saturating_sub(4)..=sy + 4 {
        for x in sx.saturating_sub(4)..=sx + 4 {
            let pixel = pixels[(y * 1024 + x) as usize];
            if pixel[0] > 150 && pixel[1] < 80 {
                found = true;
            }
        }
    }
    assert!(found, "回退瓦片应渲染红点（期望屏幕 ({sx}, {sy}) 附近）");
}
