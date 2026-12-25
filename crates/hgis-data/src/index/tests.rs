use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hgis_geom::{Extent, GeoArrowType, Geometry, Point};

use super::cache::fnv1a64;
use super::*;
use crate::error::DataError;
use crate::model::{FeatureCollection, FeatureCollectionBuilder, Field, FieldType, Scalar, Schema};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("hgis-index-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("创建临时目录");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn point_collection(points: &[(f64, f64)]) -> FeatureCollection {
    let schema = Schema::new(
        vec![Field::new("id", FieldType::Int64)],
        GeoArrowType::Point,
    )
    .expect("Schema");
    let mut builder = FeatureCollectionBuilder::new(schema).expect("构建器");
    for (index, (x, y)) in points.iter().enumerate() {
        builder
            .push(
                Some(&Geometry::Point(Point::new(*x, *y))),
                &[Scalar::Int64(index as i64)],
            )
            .expect("推入要素");
    }
    builder.finish().expect("完成集合")
}

fn point_collection_with_nulls(points: &[(f64, f64)], null_count: usize) -> FeatureCollection {
    let schema = Schema::new(
        vec![Field::new("id", FieldType::Int64)],
        GeoArrowType::Point,
    )
    .expect("Schema");
    let mut builder = FeatureCollectionBuilder::new(schema).expect("构建器");
    for (index, (x, y)) in points.iter().enumerate() {
        builder
            .push(
                Some(&Geometry::Point(Point::new(*x, *y))),
                &[Scalar::Int64(index as i64)],
            )
            .expect("推入要素");
    }
    for index in 0..null_count {
        builder
            .push(None, &[Scalar::Int64(10_000 + index as i64)])
            .expect("推入空几何");
    }
    builder.finish().expect("完成集合")
}

fn grid_points(cols: u32, rows: u32, step: f64) -> Vec<(f64, f64)> {
    let mut points = Vec::with_capacity((cols * rows) as usize);
    for row in 0..rows {
        for col in 0..cols {
            points.push((f64::from(col) * step, f64::from(row) * step));
        }
    }
    points
}

fn bbox(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Extent {
    Extent::new(min_x, min_y, max_x, max_y).expect("有效范围")
}

#[test]
fn index_rtree_bulk_build_and_bbox_queries() {
    // 5×4 网格（间距 10）加点几何空值行
    let points = grid_points(5, 4, 10.0);
    let collection = point_collection_with_nulls(&points, 2);
    assert_eq!(collection.len(), 22);
    let tree = RTree::from_geometries(&collection);
    assert_eq!(tree.len(), 20);
    assert!(!tree.is_empty());
    assert_eq!(tree.node_size(), DEFAULT_NODE_SIZE);
    assert!(tree.height() >= 2);
    assert!(tree.node_count() >= 2);
    assert_eq!(
        tree.extent().expect("整体范围").to_array(),
        [0.0, 0.0, 40.0, 30.0]
    );
    assert!(!tree.contains_id(20));
    assert!(!tree.contains_id(21));
    assert!(tree.contains_id(0));

    // [10,20]×[10,20] 含四个角点：ids = row*5+col
    let hits = tree.query(&bbox(10.0, 10.0, 20.0, 20.0));
    assert_eq!(hits, vec![6, 7, 11, 12]);
    // 单点精确查询（退化矩形）
    assert_eq!(tree.query(&bbox(10.0, 20.0, 10.0, 20.0)), vec![11]);
    assert_eq!(tree.query(&bbox(40.0, 30.0, 40.0, 30.0)), vec![19]);
    // 边界接触：仅贴边也命中
    assert_eq!(tree.query(&bbox(10.0, 0.0, 10.0, 0.0)), vec![1]);
    // 不相交
    assert!(tree.query(&bbox(100.0, 100.0, 110.0, 110.0)).is_empty());
    assert!(tree.query(&bbox(41.0, 0.0, 50.0, 30.0)).is_empty());
    // 覆盖全部
    assert_eq!(
        tree.query(&bbox(-10.0, -10.0, 100.0, 100.0)),
        (0..20u32).collect::<Vec<_>>()
    );

    // 不同节点容量结果一致
    let entries: Vec<(u32, Extent)> = (0..20u32)
        .map(|id| {
            let col = id % 5;
            let row = id / 5;
            (
                id,
                bbox(
                    f64::from(col) * 10.0,
                    f64::from(row) * 10.0,
                    f64::from(col) * 10.0,
                    f64::from(row) * 10.0,
                ),
            )
        })
        .collect();
    let queries = [
        bbox(10.0, 10.0, 20.0, 20.0),
        bbox(0.0, 0.0, 15.0, 25.0),
        bbox(25.0, 5.0, 40.0, 30.0),
        bbox(100.0, 100.0, 101.0, 101.0),
    ];
    for node_size in [2usize, 3, 4, 5, 7, 16, 32] {
        let variant = RTree::build_with_node_size(entries.clone(), node_size);
        assert_eq!(variant.node_size(), node_size);
        assert_eq!(variant.len(), 20);
        assert_eq!(variant.extent(), tree.extent());
        for query in &queries {
            assert_eq!(
                variant.query(query),
                tree.query(query),
                "node_size = {node_size}"
            );
        }
    }
    // 小于 2 的节点容量按 2 处理
    let clamped = RTree::build_with_node_size(entries.clone(), 0);
    assert_eq!(clamped.node_size(), 2);
    assert_eq!(clamped.query(&queries[0]), vec![6, 7, 11, 12]);

    // 自定义 id 与自动 id
    let custom = RTree::build([
        (42u32, bbox(0.0, 0.0, 1.0, 1.0)),
        (7u32, bbox(0.5, 0.5, 2.0, 2.0)),
        (99u32, bbox(10.0, 10.0, 11.0, 11.0)),
    ]);
    assert_eq!(custom.query(&bbox(0.4, 0.4, 0.6, 0.6)), vec![7, 42]);
    let extents = [
        bbox(0.0, 0.0, 1.0, 1.0),
        bbox(2.0, 2.0, 3.0, 3.0),
        bbox(0.5, 0.5, 2.5, 2.5),
    ];
    let automatic = RTree::from_extents(&extents);
    assert_eq!(automatic.query(&bbox(2.2, 2.2, 2.4, 2.4)), vec![1, 2]);
}

#[test]
fn index_rtree_empty_duplicates_and_degenerate() {
    // 空树
    let empty = RTree::build(std::iter::empty());
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.height(), 0);
    assert_eq!(empty.node_count(), 0);
    assert_eq!(empty.extent(), None);
    assert!(empty.query(&bbox(-100.0, -100.0, 100.0, 100.0)).is_empty());
    assert!(!empty.contains_id(0));

    // 重复外包框
    let duplicate = bbox(1.0, 2.0, 3.0, 4.0);
    let tree = RTree::build(
        [40u32, 10, 30, 20, 50]
            .into_iter()
            .map(|id| (id, duplicate)),
    );
    assert_eq!(tree.len(), 5);
    assert_eq!(tree.extent(), Some(duplicate));
    assert_eq!(tree.query(&duplicate), vec![10, 20, 30, 40, 50]);
    assert_eq!(tree.query(&bbox(0.0, 0.0, 0.9, 0.9)), Vec::<u32>::new());

    // 负数坐标与退化矩形（点、零宽线）
    let entries = vec![
        (1u32, bbox(-10.0, -20.0, -10.0, -20.0)),
        (2u32, bbox(-10.0, -20.0, -5.0, -20.0)),
        (3u32, bbox(-5.0, -20.0, -5.0, -10.0)),
        (4u32, bbox(0.0, 0.0, 0.0, 0.0)),
    ];
    let tree = RTree::build(entries);
    assert_eq!(tree.query(&bbox(-10.0, -20.0, -10.0, -20.0)), vec![1, 2]);
    assert_eq!(tree.query(&bbox(-6.0, -20.0, -5.0, -15.0)), vec![2, 3]);
    assert_eq!(tree.query(&bbox(0.0, 0.0, 0.0, 0.0)), vec![4]);
    assert_eq!(
        tree.extent().expect("范围").to_array(),
        [-10.0, -20.0, 0.0, 0.0]
    );

    // 单条目树
    let single = RTree::from_extents(&[bbox(5.0, 5.0, 6.0, 6.0)]);
    assert_eq!(single.len(), 1);
    assert_eq!(single.height(), 1);
    assert_eq!(single.query(&bbox(5.5, 5.5, 5.5, 5.5)), vec![0]);

    // 全空几何集合
    let collection = point_collection_with_nulls(&[], 3);
    let tree = RTree::from_geometries(&collection);
    assert!(tree.is_empty());
    assert_eq!(tree.extent(), None);
}

#[test]
fn index_rtree_million_build_and_query_performance() {
    const SIDE: u32 = 1000;
    const N: u32 = SIDE * SIDE;
    let entries = (0..N).map(|id| {
        let x = f64::from(id % SIDE);
        let y = f64::from(id / SIDE);
        (id, bbox(x, y, x, y))
    });
    let start = Instant::now();
    let tree = RTree::build(entries);
    let build_elapsed = start.elapsed();
    assert_eq!(tree.len(), N as usize);
    assert_eq!(tree.node_size(), DEFAULT_NODE_SIZE);
    assert!(tree.height() >= 4, "树高 {}", tree.height());
    assert_eq!(
        tree.extent().expect("整体范围").to_array(),
        [0.0, 0.0, 999.0, 999.0]
    );
    assert!(
        build_elapsed < Duration::from_secs(10),
        "百万条目构建耗时 {build_elapsed:?} 应 < 10s"
    );

    // 精确查询：x∈{101,102}, y∈{201,202}
    let hits = tree.query(&bbox(100.5, 200.5, 102.5, 202.5));
    assert_eq!(hits, vec![201_101, 201_102, 202_101, 202_102]);
    assert!(tree.query(&bbox(-5.0, -5.0, -1.0, -1.0)).is_empty());
    assert_eq!(tree.query(&bbox(499.5, 499.5, 500.5, 500.5)), vec![500_500]);

    // 查询耗时：100 个不同的小范围查询，结果与暴力枚举一致，平均微秒级
    let test_boxes: Vec<Extent> = (0..100u32)
        .map(|index| {
            let x0 = ((index * 37) % 980) as f64;
            let y0 = ((index * 91) % 980) as f64;
            let width = ((index % 4) + 1) as f64;
            let height = ((index % 3) + 1) as f64;
            bbox(x0 + 0.5, y0 + 0.5, x0 + width + 0.5, y0 + height + 0.5)
        })
        .collect();
    // 暴力校验第一次运行的结果
    let first = tree.query(&test_boxes[0]);
    let extent = &test_boxes[0];
    let mut expected = Vec::new();
    for x in (extent.min_x.ceil() as u32)..=(extent.max_x.floor() as u32) {
        for y in (extent.min_y.ceil() as u32)..=(extent.max_y.floor() as u32) {
            expected.push(y * SIDE + x);
        }
    }
    expected.sort_unstable();
    assert_eq!(first, expected);

    let start = Instant::now();
    for query in &test_boxes {
        let found = tree.query(query);
        let mut expected = Vec::new();
        for x in (query.min_x.ceil() as u32)..=(query.max_x.floor() as u32) {
            for y in (query.min_y.ceil() as u32)..=(query.max_y.floor() as u32) {
                expected.push(y * SIDE + x);
            }
        }
        expected.sort_unstable();
        assert_eq!(found, expected);
    }
    let average = start.elapsed() / test_boxes.len() as u32;
    assert!(
        average < Duration::from_millis(1),
        "百万条目平均查询耗时 {average:?} 应为微秒级"
    );
    assert!(
        average < Duration::from_micros(500),
        "百万条目平均查询耗时 {average:?} 应远低于 1ms"
    );
}

#[test]
fn index_cache_roundtrip_and_fingerprint_invalidation() {
    let dir = TempDir::new("cache");
    let source = dir.path().join("layer.geojson");
    fs::write(&source, b"source-v1-bytes").expect("写入源文件");
    let points = grid_points(5, 5, 1.0);
    let collection = point_collection_with_nulls(&points, 2);
    let options = IndexOptions::new();
    assert!(options.cache_enabled());
    assert_eq!(options.key(), "default");
    assert_eq!(options.node_size(), DEFAULT_NODE_SIZE);
    assert_eq!(IndexOptions::default(), options);

    let expected_cache = cache_path_for_source(&source);
    assert_eq!(expected_cache, dir.path().join("layer.geojson.hgisindex"));
    assert_eq!(index_cache_path(&source, &options), expected_cache);

    // 首次构建：写缓存
    let first = SpatialIndex::open_or_build(&collection, &source, &options).expect("首次构建");
    assert!(!first.from_cache());
    assert_eq!(first.cache_path(), Some(expected_cache.as_path()));
    assert_eq!(first.source(), Some(source.as_path()));
    assert_eq!(first.len(), 25);
    assert!(expected_cache.exists());
    let fingerprint = first.fingerprint().expect("指纹").clone();
    assert_eq!(fingerprint.feature_count(), collection.len() as u64);
    assert_eq!(fingerprint.key(), "default");
    assert_eq!(fingerprint.source_len(), 15);
    assert!(fingerprint.source_sample_hash() != 0);
    let query_box = bbox(1.0, 1.0, 2.0, 2.0);
    let first_hits = first.query(&query_box);
    assert_eq!(first_hits, vec![6, 7, 11, 12]);

    // 第二次：命中缓存（模拟重启后重新打开）
    let second = SpatialIndex::open_or_build(&collection, &source, &options).expect("缓存复用");
    assert!(second.from_cache());
    assert_eq!(second.cache_path(), Some(expected_cache.as_path()));
    assert_eq!(second.len(), 25);
    assert_eq!(second.tree(), first.tree());
    assert_eq!(second.query(&query_box), first_hits);
    assert_eq!(second.fingerprint(), Some(&fingerprint));

    // 源文件内容变化（同长度、不同字节 → 头部哈希变化）：缓存失效并重建
    fs::write(&source, b"source-v2-bytes").expect("改写源文件");
    let third = SpatialIndex::open_or_build(&collection, &source, &options).expect("失效重建");
    assert!(!third.from_cache());
    assert_eq!(third.len(), 25);
    assert_ne!(
        third.fingerprint().expect("指纹").source_sample_hash(),
        fingerprint.source_sample_hash()
    );
    let fourth = SpatialIndex::open_or_build(&collection, &source, &options).expect("重建后复用");
    assert!(fourth.from_cache());

    // 要素总数变化（同一源文件、不同集合大小）：指纹失效并重建
    let smaller = point_collection(&points[..10]);
    let fifth = SpatialIndex::open_or_build(&smaller, &source, &options).expect("要素数变化重建");
    assert!(!fifth.from_cache());
    assert_eq!(fifth.len(), 10);
    let sixth = SpatialIndex::open_or_build(&smaller, &source, &options).expect("小集合复用");
    assert!(sixth.from_cache());
    assert_eq!(sixth.len(), 10);
    let seventh = SpatialIndex::open_or_build(&collection, &source, &options).expect("全量重建");
    assert!(!seventh.from_cache());
    assert_eq!(seventh.len(), 25);

    // 缓存损坏（校验和字节被改写 / 截断 / 垃圾内容）：失效并自动修复
    let mut bytes = fs::read(&expected_cache).expect("读取缓存");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&expected_cache, &bytes).expect("写入损坏缓存");
    let repaired = SpatialIndex::open_or_build(&collection, &source, &options).expect("损坏重建");
    assert!(!repaired.from_cache());
    let after_repair =
        SpatialIndex::open_or_build(&collection, &source, &options).expect("修复后复用");
    assert!(after_repair.from_cache());

    let original = fs::read(&expected_cache).expect("读取缓存");
    fs::write(&expected_cache, &original[..10]).expect("截断缓存");
    assert!(
        !SpatialIndex::open_or_build(&collection, &source, &options)
            .expect("截断重建")
            .from_cache()
    );
    fs::write(&expected_cache, b"garbage").expect("垃圾缓存");
    let rebuilt = SpatialIndex::open_or_build(&collection, &source, &options).expect("垃圾重建");
    assert!(!rebuilt.from_cache());
    assert_eq!(rebuilt.tree(), first.tree());

    // 索引键区分同源不同图层
    let roads = IndexOptions::new().with_key("roads");
    let roads_index =
        SpatialIndex::open_or_build(&collection, &source, &roads).expect("roads 构建");
    assert!(!roads_index.from_cache());
    assert!(
        SpatialIndex::open_or_build(&collection, &source, &roads)
            .expect("roads 复用")
            .from_cache()
    );
    let rivers = IndexOptions::new().with_key("rivers");
    let rivers_index =
        SpatialIndex::open_or_build(&collection, &source, &rivers).expect("rivers 构建");
    assert!(!rivers_index.from_cache());
    assert!(
        !SpatialIndex::open_or_build(&collection, &source, &roads)
            .expect("roads 再次构建")
            .from_cache()
    );

    // 关闭缓存：不读写磁盘
    let source_nocache = dir.path().join("nocache.bin");
    fs::write(&source_nocache, b"nocache-source").expect("写入源文件");
    let no_cache = IndexOptions::new().with_cache_enabled(false);
    let memory_only =
        SpatialIndex::open_or_build(&collection, &source_nocache, &no_cache).expect("无缓存构建");
    assert!(!memory_only.from_cache());
    assert_eq!(memory_only.cache_path(), None);
    assert!(!cache_path_for_source(&source_nocache).exists());
    assert_eq!(memory_only.len(), 25);

    // 自定义缓存路径
    let custom_path = dir.path().join("custom.hgisindex");
    let custom_options = IndexOptions::new().with_cache_path(&custom_path);
    assert_eq!(
        index_cache_path(&source_nocache, &custom_options),
        custom_path
    );
    let custom_first = SpatialIndex::open_or_build(&collection, &source_nocache, &custom_options)
        .expect("自定义路径构建");
    assert!(!custom_first.from_cache());
    assert_eq!(custom_first.cache_path(), Some(custom_path.as_path()));
    assert!(custom_path.exists());
    assert!(!cache_path_for_source(&source_nocache).exists());
    assert!(
        SpatialIndex::open_or_build(&collection, &source_nocache, &custom_options)
            .expect("自定义路径复用")
            .from_cache()
    );

    // 删除缓存与失效
    assert!(SpatialIndex::invalidate_cache(&source).expect("删除默认缓存"));
    assert!(!SpatialIndex::invalidate_cache(&source).expect("重复删除"));
    assert!(remove_index_cache(&custom_path).expect("删除自定义缓存"));
    assert!(!remove_index_cache(&custom_path).expect("重复删除自定义缓存"));
    assert!(
        !SpatialIndex::open_or_build(&collection, &source, &options)
            .expect("删除后重建")
            .from_cache()
    );

    // 指纹访问器与离线构造
    let offline = IndexFingerprint::new(10, 20, 30, 40, "custom");
    assert_eq!(offline.source_len(), 10);
    assert_eq!(offline.source_mtime_nanos(), 20);
    assert_eq!(offline.source_sample_hash(), 30);
    assert_eq!(offline.feature_count(), 40);
    assert_eq!(offline.key(), "custom");
    assert_ne!(offline, fingerprint);
}

#[test]
fn index_cache_preserves_index_semantics_and_checksum() {
    let dir = TempDir::new("checksum");
    let cache_path = dir.path().join("manual.hgisindex");
    let entries = vec![
        (3u32, bbox(0.0, 0.0, 1.0, 1.0)),
        (5u32, bbox(2.0, 2.0, 3.0, 3.0)),
        (9u32, bbox(0.5, 0.5, 2.5, 2.5)),
    ];
    let tree = RTree::build(entries);
    let fingerprint = IndexFingerprint::new(123, 456, 789, 3, "manual");
    write_hgisindex(&cache_path, &fingerprint, &tree).expect("写入缓存");
    assert!(cache_path.exists());
    let loaded = read_hgisindex(&cache_path, &fingerprint).expect("读取缓存");
    assert_eq!(loaded, tree);
    assert_eq!(loaded.query(&bbox(1.0, 1.0, 1.1, 1.1)), vec![3, 9]);

    // 指纹不一致：各字段分别变化
    for mismatched in [
        IndexFingerprint::new(124, 456, 789, 3, "manual"),
        IndexFingerprint::new(123, 457, 789, 3, "manual"),
        IndexFingerprint::new(123, 456, 790, 3, "manual"),
        IndexFingerprint::new(123, 456, 789, 4, "manual"),
        IndexFingerprint::new(123, 456, 789, 3, "other"),
    ] {
        assert_eq!(read_hgisindex(&cache_path, &mismatched), None);
    }

    // 载荷任意字节被篡改：校验和失败
    let bytes = fs::read(&cache_path).expect("读取缓存");
    let mut tampered = bytes.clone();
    tampered[20] ^= 0x01;
    fs::write(&cache_path, &tampered).expect("写入篡改缓存");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 截断：长度不足或校验失败
    fs::write(&cache_path, &bytes[..bytes.len() - 1]).expect("写入截断缓存");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    fs::write(&cache_path, &bytes[..12]).expect("写入过短缓存");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 追加多余字节：校验和失败
    let mut extended = bytes.clone();
    extended.push(0);
    fs::write(&cache_path, &extended).expect("写入额外字节缓存");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 恢复正确文件可读
    fs::write(&cache_path, &bytes).expect("恢复缓存");
    assert_eq!(
        read_hgisindex(&cache_path, &fingerprint),
        Some(tree.clone())
    );

    // 空树缓存往返
    let empty_tree = RTree::build(std::iter::empty());
    let empty_path = dir.path().join("empty.hgisindex");
    write_hgisindex(&empty_path, &fingerprint, &empty_tree).expect("写入空树缓存");
    let loaded_empty = read_hgisindex(&empty_path, &fingerprint).expect("读取空树缓存");
    assert!(loaded_empty.is_empty());
    assert_eq!(loaded_empty.height(), 0);
    assert_eq!(loaded_empty.extent(), None);

    // 内存构造接口与全空几何集合缓存
    let all_null = point_collection_with_nulls(&[], 2);
    let source = dir.path().join("allnull.geojson");
    fs::write(&source, b"all-null-source").expect("写入源文件");
    let index =
        SpatialIndex::open_or_build(&all_null, &source, &IndexOptions::new()).expect("空几何构建");
    assert_eq!(index.len(), 0);
    assert!(index.is_empty());
    assert!(index.query(&bbox(0.0, 0.0, 100.0, 100.0)).is_empty());
    let again =
        SpatialIndex::open_or_build(&all_null, &source, &IndexOptions::new()).expect("空几何复用");
    assert!(again.from_cache());
    assert_eq!(again.len(), 0);

    let memory = SpatialIndex::from_rtree(tree.clone());
    assert_eq!(memory.source(), None);
    assert_eq!(memory.cache_path(), None);
    assert_eq!(memory.fingerprint(), None);
    assert!(!memory.from_cache());
    assert_eq!(memory.tree(), &tree);
    assert_eq!(memory.query(&bbox(2.1, 2.1, 2.2, 2.2)), vec![5, 9]);

    let collection = point_collection(&grid_points(3, 2, 2.0));
    let memory_collection = SpatialIndex::from_collection(&collection);
    assert_eq!(memory_collection.len(), 6);
    assert_eq!(memory_collection.query(&bbox(2.0, 2.0, 2.0, 2.0)), vec![4]);
    // 错误路径：不存在的源文件
    let missing = dir.path().join("missing.geojson");
    assert!(matches!(
        SpatialIndex::open_or_build(&collection, &missing, &IndexOptions::new()),
        Err(DataError::Io(_))
    ));
}

/// 按小端字段顺序构造 `.hgisindex` 字节（用于精确篡改某个字段后重算校验和）。
struct CacheBuilder {
    bytes: Vec<u8>,
}

impl CacheBuilder {
    fn new(fingerprint: &IndexFingerprint, node_size: u16, item_count: u64) -> Self {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"HGISIDX1");
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&fingerprint.source_len().to_le_bytes());
        bytes.extend_from_slice(&fingerprint.source_mtime_nanos().to_le_bytes());
        bytes.extend_from_slice(&fingerprint.source_sample_hash().to_le_bytes());
        bytes.extend_from_slice(&fingerprint.feature_count().to_le_bytes());
        let key = fingerprint.key().as_bytes();
        bytes.extend_from_slice(&(key.len() as u32).to_le_bytes());
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&node_size.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&item_count.to_le_bytes());
        Self { bytes }
    }

    fn level_count(&mut self, value: u32) -> &mut Self {
        self.bytes.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn node_count(&mut self, value: u32) -> &mut Self {
        self.bytes.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn raw_box(&mut self, values: [f64; 4]) -> &mut Self {
        for value in values {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        self
    }

    fn item_id(&mut self, id: u32) -> &mut Self {
        self.bytes.extend_from_slice(&id.to_le_bytes());
        self
    }

    /// 追加 FNV-1a 校验和并返回完整文件字节。
    fn finish(&self) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        let checksum = fnv1a64(&bytes);
        bytes.extend_from_slice(&checksum.to_le_bytes());
        bytes
    }
}

/// 改写一个字段后重新计算末尾校验和，使解析器进入字段级校验分支（而非先被校验和拦下）。
fn resign(bytes: &[u8], patch: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut payload = bytes[..bytes.len() - 8].to_vec();
    patch(&mut payload);
    let checksum = fnv1a64(&payload);
    payload.extend_from_slice(&checksum.to_le_bytes());
    payload
}

#[test]
fn index_cache_corrupt_magic_version_and_checksum_branches() {
    let dir = TempDir::new("corrupt-header");
    let cache_path = dir.path().join("header.hgisindex");
    let entries = vec![
        (3u32, bbox(0.0, 0.0, 1.0, 1.0)),
        (5u32, bbox(2.0, 2.0, 3.0, 3.0)),
        (9u32, bbox(0.5, 0.5, 2.5, 2.5)),
    ];
    let tree = RTree::build(entries);
    let fingerprint = IndexFingerprint::new(10, 20, 30, 3, "default");
    write_hgisindex(&cache_path, &fingerprint, &tree).expect("写入缓存");
    let valid = fs::read(&cache_path).expect("读取缓存");
    assert_eq!(
        read_hgisindex(&cache_path, &fingerprint),
        Some(tree.clone())
    );

    // 魔数错误（校验和仍然正确）
    let mut bad_magic = resign(&valid, |payload| payload[0] = b'X');
    fs::write(&cache_path, &bad_magic).expect("写入错误魔数");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 版本错误：0 与 2 均不支持
    for version in [0u16, 2] {
        bad_magic = resign(&valid, |payload| {
            payload[8..10].copy_from_slice(&version.to_le_bytes());
        });
        fs::write(&cache_path, &bad_magic).expect("写入错误版本");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }

    // 校验和本身错误：翻转载荷中一个保留字段（标志位）字节，校验和不再匹配
    let mut flipped = valid.clone();
    flipped[10] ^= 0x80;
    fs::write(&cache_path, &flipped).expect("写入翻转位");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 校验和字段被替换为另一组载荷的校验和
    let mut wrong_checksum = valid.clone();
    let other = resign(&valid, |payload| payload[10] ^= 0x80);
    wrong_checksum[valid.len() - 8..].copy_from_slice(&other[valid.len() - 8..]);
    fs::write(&cache_path, &wrong_checksum).expect("写入错配校验和");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 恢复后仍可正常读取
    fs::write(&cache_path, &valid).expect("恢复缓存");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), Some(tree));
}

#[test]
fn index_cache_corrupt_counts_and_node_size_branches() {
    let dir = TempDir::new("corrupt-counts");
    let cache_path = dir.path().join("counts.hgisindex");
    let fingerprint = IndexFingerprint::new(1, 2, 3, 1, "default");
    let base = CacheBuilder::new(&fingerprint, 2, 0)
        .level_count(1)
        .node_count(1)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .finish();
    // 基准：空树缓存可读
    fs::write(&cache_path, &base).expect("写入基准缓存");
    let loaded = read_hgisindex(&cache_path, &fingerprint).expect("基准缓存可读");
    assert!(loaded.is_empty());

    // 偏移：node_size 位于 key 之后；item_count 紧随其后 4 字节（node_size + reserved）
    let key_len = fingerprint.key().len();
    let node_size_offset = 48 + key_len;
    let item_count_offset = node_size_offset + 4;
    let level_count_offset = item_count_offset + 8;

    // node_size < 2（0 与 1）
    for node_size in [0u16, 1] {
        let bad = resign(&base, |payload| {
            payload[node_size_offset..node_size_offset + 2]
                .copy_from_slice(&node_size.to_le_bytes());
        });
        fs::write(&cache_path, &bad).expect("写入 node_size");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }

    // level_count 为 0（非空树却没有任何层）
    let with_items = CacheBuilder::new(&fingerprint, 2, 1)
        .level_count(1)
        .node_count(1)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .item_id(7)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .finish();
    fs::write(&cache_path, &with_items).expect("写入单条目缓存");
    assert!(read_hgisindex(&cache_path, &fingerprint).is_some());
    let zero_levels = resign(&with_items, |payload| {
        payload[level_count_offset..level_count_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    });
    fs::write(&cache_path, &zero_levels).expect("写入零层数");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // level_count 超大（64 可解析到层循环并因长度不足失败；65 被 MAX_LEVELS 拒绝）
    for level_count in [65u32, u32::MAX] {
        let bad = resign(&with_items, |payload| {
            payload[level_count_offset..level_count_offset + 4]
                .copy_from_slice(&level_count.to_le_bytes());
        });
        fs::write(&cache_path, &bad).expect("写入超大层数");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }
    let at_limit = resign(&with_items, |payload| {
        payload[level_count_offset..level_count_offset + 4].copy_from_slice(&64u32.to_le_bytes());
    });
    fs::write(&cache_path, &at_limit).expect("写入 64 层");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // item_count 超大（u64::MAX、刚好超过剩余字节 / 4、超出剩余字节）
    for item_count in [u64::MAX, (with_items.len() as u64) / 4, 10_000] {
        let bad = resign(&with_items, |payload| {
            payload[item_count_offset..item_count_offset + 8]
                .copy_from_slice(&item_count.to_le_bytes());
        });
        fs::write(&cache_path, &bad).expect("写入超大条目数");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }

    // item_count 小于实际条目字节数 → 末尾剩余字节，拒绝
    let fewer_items = resign(&with_items, |payload| {
        payload[item_count_offset..item_count_offset + 8].copy_from_slice(&0u64.to_le_bytes());
    });
    fs::write(&cache_path, &fewer_items).expect("写入过小条目数");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 空树带多余字节
    let mut extra = base[..base.len() - 8].to_vec();
    extra.push(0xAA);
    let checksum = fnv1a64(&extra);
    extra.extend_from_slice(&checksum.to_le_bytes());
    fs::write(&cache_path, &extra).expect("写入尾部多余字节");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
}

#[test]
fn index_cache_corrupt_tree_structure_branches() {
    let dir = TempDir::new("corrupt-tree");
    let cache_path = dir.path().join("tree.hgisindex");
    let fingerprint = IndexFingerprint::new(4, 5, 6, 3, "default");

    // node_size = 2、3 个条目 → 叶层 2 个节点、根层 1 个节点
    let valid = CacheBuilder::new(&fingerprint, 2, 3)
        .level_count(2)
        // 叶层 2 个节点：节点 0 覆盖条目 0、1，节点 1 覆盖条目 2
        .node_count(2)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        // 根层 1 个节点
        .node_count(1)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &valid).expect("写入合法树缓存");
    let loaded = read_hgisindex(&cache_path, &fingerprint).expect("合法树缓存可读");
    assert_eq!(loaded.len(), 3);
    // 查询结果与按条目框精确判交一致（节点框只做剪枝）
    for query in [
        bbox(0.6, 0.6, 0.7, 0.7),
        bbox(2.1, 2.1, 2.2, 2.2),
        bbox(2.6, 2.6, 2.7, 2.7),
        bbox(1.5, 1.5, 2.6, 2.6),
        bbox(-1.0, -1.0, 5.0, 5.0),
    ] {
        let expected: Vec<u32> = [
            (0u32, [0.0, 0.0, 1.0, 1.0]),
            (1, [2.0, 2.0, 3.0, 3.0]),
            (2, [0.5, 0.5, 2.5, 2.5]),
        ]
        .into_iter()
        .filter(|(_, b)| {
            b[0] <= query.max_x && b[2] >= query.min_x && b[1] <= query.max_y && b[3] >= query.min_y
        })
        .map(|(id, _)| id)
        .collect();
        assert_eq!(loaded.query(&query), expected, "query = {query:?}");
    }

    // 叶层节点数不满足 ceil(3 / 2) = 2：写 1 或 3（对应 1 / 3 个节点）
    let single_leaf = CacheBuilder::new(&fingerprint, 2, 3)
        .level_count(2)
        .node_count(1)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .node_count(1)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &single_leaf).expect("写入错误叶节点数");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    let three_leaves = CacheBuilder::new(&fingerprint, 2, 3)
        .level_count(2)
        .node_count(3)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .node_count(1)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.2, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &three_leaves).expect("写入多余叶节点");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 中间层节点数不满足 ceil(prev / node_size)：3 层，叶 2 节点 → 中 1 节点 → 根 1 节点；把中层写 2
    let wrong_middle = CacheBuilder::new(&fingerprint, 2, 3)
        .level_count(3)
        .node_count(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .node_count(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .node_count(1)
        .raw_box([0.0, 0.0, 3.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &wrong_middle).expect("写入错误中间层节点数");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 根层节点数不等于 1：单层 2 个节点（各含条目，但根必须唯一）
    let two_roots = CacheBuilder::new(&fingerprint, 4, 3)
        .level_count(1)
        .node_count(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &two_roots).expect("写入双根节点");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);

    // 节点外包框包含 NaN / Inf / -Inf
    for bad_value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_node = CacheBuilder::new(&fingerprint, 4, 3)
            .level_count(1)
            .node_count(1)
            .raw_box([bad_value, 0.0, 3.0, 3.0])
            .item_id(0)
            .item_id(1)
            .item_id(2)
            .raw_box([0.0, 0.0, 1.0, 1.0])
            .raw_box([2.0, 2.0, 3.0, 3.0])
            .raw_box([0.5, 0.5, 2.5, 2.5])
            .finish();
        fs::write(&cache_path, &bad_node).expect("写入非有限节点框");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }

    // 条目外包框包含 NaN / Inf
    for bad_value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_item = CacheBuilder::new(&fingerprint, 4, 3)
            .level_count(1)
            .node_count(1)
            .raw_box([0.0, 0.0, 3.0, 3.0])
            .item_id(0)
            .item_id(1)
            .item_id(2)
            .raw_box([0.0, 0.0, 1.0, 1.0])
            .raw_box([2.0, bad_value, 3.0, 3.0])
            .raw_box([0.5, 0.5, 2.5, 2.5])
            .finish();
        fs::write(&cache_path, &bad_item).expect("写入非有限条目框");
        assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
    }

    // 根节点外包框合法但 min > max（Extent::new 拒绝）
    let inverted = CacheBuilder::new(&fingerprint, 4, 3)
        .level_count(1)
        .node_count(1)
        .raw_box([3.0, 0.0, 0.0, 3.0])
        .item_id(0)
        .item_id(1)
        .item_id(2)
        .raw_box([0.0, 0.0, 1.0, 1.0])
        .raw_box([2.0, 2.0, 3.0, 3.0])
        .raw_box([0.5, 0.5, 2.5, 2.5])
        .finish();
    fs::write(&cache_path, &inverted).expect("写入倒置根框");
    assert_eq!(read_hgisindex(&cache_path, &fingerprint), None);
}

#[test]
fn index_cache_corrupt_cache_is_rebuilt_by_open_or_build() {
    let dir = TempDir::new("corrupt-rebuild");
    let source = dir.path().join("layer.geojson");
    fs::write(&source, b"rebuild-source").expect("写入源文件");
    let collection = point_collection(&grid_points(5, 4, 1.0));
    let options = IndexOptions::new();
    let cache_path = cache_path_for_source(&source);

    let original = SpatialIndex::open_or_build(&collection, &source, &options).expect("首次构建");
    assert!(!original.from_cache());
    let fingerprint = original.fingerprint().expect("指纹").clone();
    let valid_bytes = fs::read(&cache_path).expect("读取缓存");
    let query_box = bbox(1.0, 1.0, 2.0, 2.0);
    let expected_hits = original.query(&query_box);

    // 多种“校验和正确但结构非法”的损坏形态：都应触发自动重建
    let key_len = fingerprint.key().len();
    let node_size_offset = 48 + key_len;
    let mut corruptions: Vec<(&str, Vec<u8>)> = Vec::new();
    corruptions.push((
        "bad magic",
        resign(&valid_bytes, |payload| payload[0] = b'Z'),
    ));
    corruptions.push((
        "bad version",
        resign(&valid_bytes, |payload| {
            payload[8..10].copy_from_slice(&9u16.to_le_bytes());
        }),
    ));
    corruptions.push((
        "bad node_size",
        resign(&valid_bytes, |payload| {
            payload[node_size_offset..node_size_offset + 2].copy_from_slice(&1u16.to_le_bytes());
        }),
    ));
    // 尾部多余字节（校验和覆盖新的载荷）
    let mut trailing = valid_bytes[..valid_bytes.len() - 8].to_vec();
    trailing.extend_from_slice(&[0xDE, 0xAD]);
    let checksum = fnv1a64(&trailing);
    trailing.extend_from_slice(&checksum.to_le_bytes());
    corruptions.push(("trailing bytes", trailing));
    // 首个节点外包框 min_x 写 NaN（偏移：item_count 8 字节 + level_count 4 字节 + 首层 node_count 4 字节）
    corruptions.push((
        "nan node box",
        resign(&valid_bytes, |payload| {
            let first_node_offset = node_size_offset + 4 + 8 + 4 + 4;
            payload[first_node_offset..first_node_offset + 8]
                .copy_from_slice(&f64::NAN.to_le_bytes());
        }),
    ));
    // 首个条目外包框 min_y 写 +Inf（位于节点层与 id 数组之后）
    corruptions.push((
        "inf item box",
        resign(&valid_bytes, |payload| {
            let item_count_offset = node_size_offset + 4;
            let item_count = u64::from_le_bytes(
                payload[item_count_offset..item_count_offset + 8]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let level_count_offset = item_count_offset + 8;
            let mut cursor = level_count_offset + 4;
            let level_count =
                u32::from_le_bytes(payload[level_count_offset..cursor].try_into().unwrap())
                    as usize;
            for _ in 0..level_count {
                let node_count =
                    u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
                cursor += 4 + node_count * 32;
            }
            cursor += item_count * 4;
            payload[cursor + 8..cursor + 16].copy_from_slice(&f64::INFINITY.to_le_bytes());
        }),
    ));
    // 在合法缓存末尾（校验和之前）插入多余字节并重算校验和
    let mut trailing = valid_bytes[..valid_bytes.len() - 8].to_vec();
    trailing.push(0x00);
    let checksum = fnv1a64(&trailing);
    trailing.extend_from_slice(&checksum.to_le_bytes());
    corruptions.push(("trailing bytes", trailing));

    for (name, bytes) in corruptions {
        fs::write(&cache_path, &bytes).expect("写入损坏缓存");
        assert_eq!(
            read_hgisindex(&cache_path, &fingerprint),
            None,
            "损坏形态 {name} 应被拒绝"
        );

        let rebuilt = SpatialIndex::open_or_build(&collection, &source, &options)
            .unwrap_or_else(|err| panic!("损坏形态 {name} 重建失败: {err}"));
        assert!(!rebuilt.from_cache(), "损坏形态 {name} 应重建而非复用");
        assert_eq!(rebuilt.len(), 20, "损坏形态 {name}");
        assert_eq!(rebuilt.query(&query_box), expected_hits, "损坏形态 {name}");
        assert_eq!(
            read_hgisindex(&cache_path, &fingerprint).as_ref(),
            Some(rebuilt.tree()),
            "损坏形态 {name} 应写出可读缓存"
        );

        let cached = SpatialIndex::open_or_build(&collection, &source, &options)
            .unwrap_or_else(|err| panic!("损坏形态 {name} 二次打开失败: {err}"));
        assert!(cached.from_cache(), "损坏形态 {name} 重建后应命中缓存");
        assert_eq!(cached.tree(), rebuilt.tree(), "损坏形态 {name}");
    }
}
