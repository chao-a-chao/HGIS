use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hgis_geom::{Extent, GeoArrowType, Geometry, Point};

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
