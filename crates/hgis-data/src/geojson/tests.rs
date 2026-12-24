use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use hgis_core::CancellationToken;
use hgis_geom::{Extent, GeoArrowType, Geometry};
use serde_json::json;

use crate::error::DataError;
use crate::geojson::{GeoJsonOptions, GeoJsonProvider, read_geojson, read_geojson_with};
use crate::model::{FieldType, Scalar};
use crate::provider::{
    BoxStream, DataProvider, FeatureBatch, Predicate, ProgressCallback, ScanFilter, ScanProgress,
    ScanRequest,
};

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
            std::env::temp_dir().join(format!("hgis-geojson-{tag}-{}-{nanos}", std::process::id()));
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

async fn next_item(
    stream: &mut BoxStream<crate::Result<FeatureBatch>>,
) -> Option<crate::Result<FeatureBatch>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn drain(
    mut stream: BoxStream<crate::Result<FeatureBatch>>,
) -> Vec<crate::Result<FeatureBatch>> {
    let mut items = Vec::new();
    while let Some(item) = next_item(&mut stream).await {
        items.push(item);
    }
    items
}

fn progress_sink() -> (ProgressCallback, Arc<Mutex<Vec<ScanProgress>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let callback: ProgressCallback = Arc::new(move |progress| {
        sink.lock().unwrap().push(*progress);
    });
    (callback, log)
}

#[test]
fn geojson_feature_collection_and_schema_inference() {
    let dir = TempDir::new("fc");
    let path = dir.path().join("cities.geojson");
    let doc = json!({
        "type": "FeatureCollection",
        "crs": {"type": "name", "properties": {"name": "urn:ogc:def:crs:EPSG::4490"}},
        "features": [
            {
                "type": "Feature",
                "id": 7,
                "geometry": {"type": "Point", "coordinates": [116.4, 39.9]},
                "properties": {
                    "name": "北京",
                    "pop": 2154,
                    "score": 9,
                    "active": true,
                    "code": "00123",
                    "tags": ["首都", "直辖市"],
                    "meta": {"a": 1},
                    "optional": null
                }
            },
            {
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [121.47, 31.23]},
                "properties": {
                    "name": "上海",
                    "pop": 2487.5,
                    "score": 8.5,
                    "active": false,
                    "code": "00456",
                    "tags": [],
                    "optional": "later"
                }
            }
        ]
    });
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();

    let layer = read_geojson(&path).unwrap();
    assert_eq!(layer.crs.as_deref(), Some("EPSG:4490"));
    assert_eq!(layer.feature_count, 2);
    assert_eq!(layer.sampled_features, 2);
    assert!(layer.warnings.is_empty(), "警告: {:?}", layer.warnings);
    let schema = &layer.schema;
    assert_eq!(schema.geometry_type(), GeoArrowType::Point);
    let names: Vec<&str> = schema.fields().iter().map(|field| field.name()).collect();
    assert_eq!(
        names,
        vec![
            "name", "pop", "score", "active", "code", "tags", "meta", "optional"
        ]
    );
    let types: Vec<FieldType> = schema
        .fields()
        .iter()
        .map(|field| field.data_type())
        .collect();
    assert_eq!(
        types,
        vec![
            FieldType::Utf8,
            FieldType::Float64,
            FieldType::Float64,
            FieldType::Bool,
            FieldType::Utf8,
            FieldType::Utf8,
            FieldType::Utf8,
            FieldType::Utf8,
        ]
    );
    let collection = &layer.collection;
    assert_eq!(collection.len(), 2);
    assert_eq!(collection.fid(0), Some(7));
    assert_eq!(collection.fid(1), Some(1), "缺省 id 使用行号");
    assert_eq!(
        collection.row(0).unwrap().geometry(),
        Some(Geometry::Point(hgis_geom::Point::new(116.4, 39.9)))
    );
    assert_eq!(
        collection.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("北京".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("pop"),
        Some(Scalar::Float64(2154.0))
    );
    assert_eq!(
        collection.row(0).unwrap().get("code"),
        Some(Scalar::Utf8("00123".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("tags"),
        Some(Scalar::Utf8("[\"首都\",\"直辖市\"]".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("meta"),
        Some(Scalar::Utf8("{\"a\":1}".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("optional"),
        Some(Scalar::Null)
    );
    assert_eq!(
        collection.row(1).unwrap().get("optional"),
        Some(Scalar::Utf8("later".to_string()))
    );
    assert_eq!(
        collection.row(1).unwrap().get("active"),
        Some(Scalar::Bool(false))
    );
    assert_eq!(
        collection.extent(),
        Some(Extent::new(116.4, 31.23, 121.47, 39.9).unwrap())
    );
}

#[test]
fn geojson_ndjson_geometry_types_and_collections() {
    let dir = TempDir::new("ndjson");
    let path = dir.path().join("lines.ndjson");
    let lines = [
        json!({
            "type": "Feature",
            "geometry": {"type": "LineString", "coordinates": [[0.0, 0.0, 10.0], [1.0, 1.0]]},
            "properties": {"name": "a", "len": 1}
        }),
        json!({
            "type": "Feature",
            "geometry": {"type": "MultiLineString", "coordinates": [[[0.0, 0.0], [2.0, 0.0]], [[3.0, 0.0], [4.0, 0.0]]]},
            "properties": {"name": "b", "len": 2.5}
        }),
        json!({
            "type": "Feature",
            "geometry": null,
            "properties": {"name": "c"}
        }),
        json!({
            "type": "Feature",
            "geometry": {"type": "GeometryCollection", "geometries": [
                {"type": "LineString", "coordinates": [[5.0, 5.0], [6.0, 6.0]]},
                {"type": "MultiLineString", "coordinates": [[[7.0, 7.0], [8.0, 8.0]]]}
            ]},
            "properties": {"name": "d", "len": 3}
        }),
    ];
    let mut content = String::new();
    for line in &lines {
        content.push_str(&serde_json::to_string(line).unwrap());
        content.push('\n');
    }
    fs::write(&path, content).unwrap();

    let layer = read_geojson(&path).unwrap();
    assert_eq!(layer.crs.as_deref(), Some("EPSG:4326"));
    assert_eq!(layer.schema.geometry_type(), GeoArrowType::MultiLineString);
    assert_eq!(
        layer.schema.field("len").unwrap().data_type(),
        FieldType::Float64
    );
    assert!(layer.warnings.is_empty(), "警告: {:?}", layer.warnings);
    let collection = &layer.collection;
    assert_eq!(collection.len(), 4);
    match collection.row(0).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => {
            assert_eq!(multi.lines.len(), 1);
            assert_eq!(multi.lines[0].coords.len(), 2);
            assert_eq!(multi.lines[0].coords[0], hgis_geom::Coord::new(0.0, 0.0));
        }
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    match collection.row(1).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => assert_eq!(multi.lines.len(), 2),
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    assert_eq!(collection.row(2).unwrap().geometry(), None);
    match collection.row(3).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => assert_eq!(multi.lines.len(), 2),
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    assert_eq!(collection.row(2).unwrap().get("len"), Some(Scalar::Null));
}

#[test]
fn geojson_mixed_families_renames_and_bom() {
    let dir = TempDir::new("mixed");
    let path = dir.path().join("mixed.geojson");
    let doc = json!({
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [1.0, 2.0, 99.0]},
                "properties": {"geometry": "first", "": 1, "mixed": 5, "flag": true}
            },
            {
                "type": "Feature",
                "geometry": {"type": "Polygon", "coordinates": [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]]},
                "properties": {"geometry": "second", "": 2, "mixed": "text", "flag": "not-bool"}
            },
            {
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": []},
                "properties": {"geometry": "third", "": 3, "mixed": 7}
            }
        ]
    });
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(&serde_json::to_vec(&doc).unwrap());
    fs::write(&path, bytes).unwrap();

    let layer = read_geojson(&path).unwrap();
    let names: Vec<&str> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(names, vec!["geometry_1", "field_2", "mixed", "flag"]);
    let types: Vec<FieldType> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.data_type())
        .collect();
    assert_eq!(
        types,
        vec![
            FieldType::Utf8,
            FieldType::Int64,
            FieldType::Utf8,
            FieldType::Utf8
        ]
    );
    assert_eq!(layer.schema.geometry_type(), GeoArrowType::Point);
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("几何字段冲突"))
    );
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("属性名为空"))
    );
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("混合几何类型"))
    );
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("不一致"))
    );

    let collection = &layer.collection;
    assert_eq!(collection.len(), 3);
    assert_eq!(
        collection.row(0).unwrap().get("geometry_1"),
        Some(Scalar::Utf8("first".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("field_2"),
        Some(Scalar::Int64(1))
    );
    assert_eq!(
        collection.row(1).unwrap().get("mixed"),
        Some(Scalar::Utf8("text".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("mixed"),
        Some(Scalar::Utf8("5".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("flag"),
        Some(Scalar::Utf8("true".to_string()))
    );
    // 第二行几何族不匹配置空；第三行 Point 空坐标为 None
    assert_eq!(collection.row(1).unwrap().geometry(), None);
    assert_eq!(collection.row(2).unwrap().geometry(), None);
    assert_eq!(
        collection.row(0).unwrap().geometry(),
        Some(Geometry::Point(hgis_geom::Point::new(1.0, 2.0)))
    );
}

#[test]
fn geojson_errors_and_empty_inputs() {
    let dir = TempDir::new("errors");
    let path = dir.path().join("bad.geojson");
    fs::write(&path, b"{\"type\": \"FeatureCollection\", \"features\": [").unwrap();
    assert!(matches!(
        read_geojson(&path),
        Err(DataError::InvalidGeoJson(_))
    ));

    fs::write(&path, b"{\"type\":\"Feature\",\"geometry\":{\"type\":\"Point\",\"coordinates\":[\"x\",1]},\"properties\":{}}").unwrap();
    assert!(matches!(
        read_geojson(&path),
        Err(DataError::InvalidGeoJson(_))
    ));

    fs::write(
        &path,
        b"{\"type\":\"Feature\",\"geometry\":{\"type\":\"GeometryCollection\",\"geometries\":[{\"type\":\"Point\",\"coordinates\":[0,0]},{\"type\":\"LineString\",\"coordinates\":[[0,0],[1,1]]}]},\"properties\":{}}",
    )
    .unwrap();
    assert!(matches!(
        read_geojson(&path),
        Err(DataError::InvalidGeoJson(_))
    ));

    fs::write(&path, b"{\"type\":\"FeatureCollection\",\"features\":[]}").unwrap();
    let empty = read_geojson(&path).unwrap();
    assert_eq!(empty.feature_count, 0);
    assert_eq!(empty.schema.geometry_type(), GeoArrowType::Point);
    assert!(empty.schema.fields().is_empty());
    assert_eq!(empty.crs.as_deref(), Some("EPSG:4326"));

    assert!(matches!(
        read_geojson(dir.path().join("missing.geojson")),
        Err(DataError::InvalidGeoJson(_))
    ));
}

fn write_grid_geojson(path: &Path, columns: usize, rows: usize) {
    let mut features = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let value = (row * columns + column) as i64;
            let category = if (row + column) % 2 == 0 {
                "even"
            } else {
                "odd"
            };
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [column as f64, row as f64]},
                "properties": {
                    "name": format!("pt-{column}-{row}"),
                    "category": category,
                    "value": value
                }
            }));
        }
    }
    let doc = json!({"type": "FeatureCollection", "features": features});
    fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
}

#[tokio::test]
async fn geojson_provider_streaming_pushdown_and_cancel() {
    let dir = TempDir::new("provider");
    let path = dir.path().join("grid.geojson");
    write_grid_geojson(&path, 10, 10);

    let provider = GeoJsonProvider::open(&path).unwrap();
    assert_eq!(provider.sampled_features(), 100);
    assert_eq!(provider.schema().fields().len(), 3);
    assert_eq!(
        provider.schema().field("value").unwrap().data_type(),
        FieldType::Int64
    );
    assert_eq!(provider.crs(), Some("EPSG:4326"));
    assert_eq!(provider.extent(), None);
    assert_eq!(provider.row_count(), None);
    assert!(provider.schema_warnings().is_empty());

    // 全量流式扫描：100 行 / 30 = 4 批
    let (callback, log) = progress_sink();
    let items = drain(
        provider.scan(
            ScanRequest::new(ScanFilter::new())
                .with_batch_size(30)
                .with_progress_callback(callback),
        ),
    )
    .await;
    assert_eq!(items.len(), 4);
    let batches: Vec<FeatureBatch> = items.into_iter().map(|item| item.unwrap()).collect();
    assert_eq!(
        batches.iter().map(FeatureBatch::index).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        batches.iter().map(FeatureBatch::len).collect::<Vec<_>>(),
        vec![30, 30, 30, 10]
    );
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_scanned, 100);
    assert_eq!(stats.rows_matched, 100);
    assert_eq!(stats.rows_emitted, 100);
    assert_eq!(stats.batches_emitted, 4);
    assert_eq!(stats.invalid_geometries, 0);
    assert_eq!(stats.lossy_rows, 0);
    assert!(!stats.cancelled);
    {
        let progress = log.lock().unwrap();
        assert_eq!(progress.len(), 4);
        assert!(!progress[0].finished && !progress[1].finished && !progress[2].finished);
        assert!(progress[3].finished);
        assert_eq!(progress[3].rows_emitted, 100);
    }

    // bbox + 谓词 + 字段裁剪 + limit
    let filter = ScanFilter::new()
        .with_bbox(Extent::new(0.0, 0.0, 2.0, 9.0).unwrap())
        .with_predicate(Predicate::and([
            Predicate::ge("value", Scalar::Int64(20)),
            Predicate::eq("category", Scalar::Utf8("even".to_string())),
        ]))
        .with_fields(["name"])
        .with_limit(3);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.bbox_filter);
    assert!(plan.predicate_filter);
    assert!(plan.field_pruning);
    assert_eq!(plan.projected_fields, 1);
    assert_eq!(plan.limit, Some(3));

    let items = drain(provider.scan(ScanRequest::new(filter).with_batch_size(2))).await;
    let sizes: Vec<usize> = items
        .iter()
        .map(|item| item.as_ref().unwrap().len())
        .collect();
    assert_eq!(sizes, vec![2, 1]);
    for item in &items {
        let batch = item.as_ref().unwrap();
        let collection = batch.collection();
        assert_eq!(
            collection
                .schema()
                .fields()
                .iter()
                .map(|field| field.name())
                .collect::<Vec<_>>(),
            vec!["name"]
        );
        for row in collection.rows() {
            let Geometry::Point(point) = row.geometry().unwrap() else {
                panic!("期望 Point");
            };
            assert!(point.x() >= 0.0 && point.x() <= 2.0);
            let value = point.y() as i64 * 10 + point.x() as i64;
            assert!(value >= 20);
            assert_eq!((point.x() as i64 + point.y() as i64) % 2, 0);
            assert!(
                row.get("name")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .starts_with("pt-")
            );
        }
    }
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_emitted, 3);
    assert_eq!(stats.batches_emitted, 2);
    assert!(stats.rows_scanned < 100, "limit 达到后应停止读取源");
    assert!(stats.rows_matched >= 3);

    // limit 0：不读取源
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new().with_limit(0)))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_scanned, 0);
    assert_eq!(stats.batches_emitted, 0);

    // 取消：扫描前
    let cancel = CancellationToken::new();
    cancel.cancel();
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_cancel(cancel))).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap_err(), &DataError::Cancelled);
    assert!(provider.last_stats().unwrap().cancelled);

    // 取消：批次间
    let cancel = CancellationToken::new();
    let mut stream = provider.scan(
        ScanRequest::new(ScanFilter::new())
            .with_cancel(cancel.clone())
            .with_batch_size(10),
    );
    let first = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(first.len(), 10);
    cancel.cancel();
    let second = next_item(&mut stream).await.unwrap();
    assert_eq!(second.unwrap_err(), DataError::Cancelled);
    assert!(next_item(&mut stream).await.is_none());
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_emitted, 10);

    // 非法过滤条件：单个错误
    let items =
        drain(provider.scan(ScanRequest::new(ScanFilter::new().with_fields(["missing"])))).await;
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(DataError::InvalidFilter(_))));
}

#[tokio::test]
async fn geojson_provider_is_lazy_for_large_files() {
    let dir = TempDir::new("lazy");
    let path = dir.path().join("big.ndjson");
    let mut file = String::new();
    for index in 0..5000 {
        let feature = json!({
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": [index as f64, (index % 100) as f64]},
            "properties": {"value": index}
        });
        file.push_str(&serde_json::to_string(&feature).unwrap());
        file.push('\n');
    }
    fs::write(&path, file).unwrap();

    let options = GeoJsonOptions::new().with_sample_size(50);
    let provider = GeoJsonProvider::open_with(&path, &options).unwrap();
    assert_eq!(provider.sampled_features(), 50);
    let mut stream = provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(10));
    let batch = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(batch.len(), 10);
    assert_eq!(batch.collection().fid(0), Some(0));
    // 未消费完就丢弃：扫描未结束，统计未写入
    assert!(provider.last_stats().is_none());
    drop(stream);

    // 按 bbox 过滤读取部分数据
    let items = drain(
        provider.scan(
            ScanRequest::new(
                ScanFilter::new()
                    .with_bbox(Extent::new(10.0, 0.0, 13.0, 99.0).unwrap())
                    .with_limit(4),
            )
            .with_batch_size(2),
        ),
    )
    .await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_ref().unwrap().len(), 2);
    assert_eq!(items[1].as_ref().unwrap().len(), 2);
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_emitted, 4);
    assert_eq!(stats.rows_matched, 4);
}

#[test]
fn geojson_options_and_read_with() {
    let dir = TempDir::new("options");
    let path = dir.path().join("sample.json");
    fs::write(
        &path,
        r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]},"properties":{"a":1}},
            {"type":"Feature","geometry":{"type":"Point","coordinates":[1,1]},"properties":{"a":"x","b":true}}
        ]}"#,
    )
    .unwrap();
    let options = GeoJsonOptions::new().with_sample_size(1);
    assert_eq!(options.sample_size(), 1);
    let layer = read_geojson_with(&path, &options).unwrap();
    // 仅抽样 1 个要素：字段只有 a，类型 Int64；第二行 a 无法转换置空并告警
    assert_eq!(layer.schema.fields().len(), 1);
    assert_eq!(
        layer.schema.field("a").unwrap().data_type(),
        FieldType::Int64
    );
    assert_eq!(layer.sampled_features, 1);
    assert_eq!(
        layer.collection.row(1).unwrap().get("a"),
        Some(Scalar::Null)
    );
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("无法转换"))
    );
}
