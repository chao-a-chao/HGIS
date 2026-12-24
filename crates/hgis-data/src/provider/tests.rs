//! `provider` 模块测试：过滤下推（bbox / 属性谓词 / 字段裁剪 / limit）、
//! 分批与进度、取消响应、请求校验与空值/NaN 语义。

use std::future::poll_fn;
use std::sync::{Arc, Mutex};

use hgis_core::CancellationToken;
use hgis_geom::{Extent, GeoArrowType, Geometry, Point};

use crate::error::{DataError, Result};
use crate::model::{
    Feature, FeatureCollection, FeatureCollectionBuilder, Field, FieldType, Scalar, Schema,
};
use crate::provider::{
    BoxStream, CompareOp, DataProvider, FeatureBatch, InMemoryProvider, Predicate,
    ProgressCallback, PushdownPlan, ScanFilter, ScanProgress, ScanRequest, ScanStats,
};

fn sample_schema() -> Schema {
    Schema::new(
        vec![
            Field::new("name", FieldType::Utf8),
            Field::new("population", FieldType::Int64),
            Field::new("score", FieldType::Float64),
            Field::new("active", FieldType::Bool),
        ],
        GeoArrowType::Point,
    )
    .unwrap()
}

struct SampleRow {
    fid: i64,
    x: f64,
    y: f64,
    name: &'static str,
    population: Option<i64>,
    score: Option<f64>,
    active: Option<bool>,
}

fn sample_collection() -> FeatureCollection {
    let rows = [
        SampleRow {
            fid: 10,
            x: 116.40,
            y: 39.90,
            name: "alpha",
            population: Some(2154),
            score: Some(9.5),
            active: Some(true),
        },
        SampleRow {
            fid: 11,
            x: 121.47,
            y: 31.23,
            name: "beta",
            population: Some(2487),
            score: Some(8.0),
            active: Some(true),
        },
        SampleRow {
            fid: 12,
            x: 113.26,
            y: 23.13,
            name: "gamma",
            population: Some(1868),
            score: Some(7.5),
            active: Some(false),
        },
        SampleRow {
            fid: 13,
            x: 114.06,
            y: 22.54,
            name: "delta",
            population: Some(1756),
            score: None,
            active: Some(true),
        },
        SampleRow {
            fid: 14,
            x: 104.07,
            y: 30.67,
            name: "epsilon",
            population: Some(2094),
            score: Some(6.0),
            active: Some(true),
        },
        SampleRow {
            fid: 15,
            x: 114.30,
            y: 30.59,
            name: "zeta",
            population: None,
            score: Some(5.5),
            active: Some(false),
        },
    ];
    let mut builder = FeatureCollectionBuilder::new(sample_schema())
        .unwrap()
        .with_fids()
        .with_crs("EPSG:4490");
    for row in rows {
        builder
            .push_feature(&Feature {
                fid: Some(row.fid),
                geometry: Some(Geometry::Point(Point::new(row.x, row.y))),
                attributes: vec![
                    Scalar::Utf8(row.name.to_string()),
                    row.population.map(Scalar::Int64).unwrap_or(Scalar::Null),
                    row.score.map(Scalar::Float64).unwrap_or(Scalar::Null),
                    row.active.map(Scalar::Bool).unwrap_or(Scalar::Null),
                ],
            })
            .unwrap();
    }
    builder.finish().unwrap()
}

fn names(collection: &FeatureCollection) -> Vec<String> {
    (0..collection.len())
        .map(|index| {
            collection
                .row(index)
                .unwrap()
                .get("name")
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

async fn next_item(stream: &mut BoxStream<Result<FeatureBatch>>) -> Option<Result<FeatureBatch>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn drain(mut stream: BoxStream<Result<FeatureBatch>>) -> Vec<Result<FeatureBatch>> {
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

#[tokio::test]
async fn provider_in_memory_metadata_and_full_scan() {
    let provider = InMemoryProvider::new(sample_collection());
    assert_eq!(provider.schema().fields().len(), 4);
    assert_eq!(provider.crs(), Some("EPSG:4490"));
    assert_eq!(provider.row_count(), Some(6));
    assert_eq!(
        provider.extent(),
        Some(Extent::new(104.07, 22.54, 121.47, 39.90).unwrap())
    );
    let plan = provider.plan(&ScanFilter::new()).unwrap();
    assert_eq!(
        plan,
        PushdownPlan {
            extent_pruned: false,
            bbox_filter: false,
            predicate_filter: false,
            field_pruning: false,
            projected_fields: 4,
            limit: None,
        }
    );

    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.index(), 0);
    assert_eq!(batch.len(), 6);
    assert!(!batch.is_empty());
    assert_eq!(batch.rows_scanned(), 6);
    assert_eq!(batch.total_rows(), Some(6));
    assert_eq!(batch.collection().crs(), Some("EPSG:4490"));
    assert_eq!(batch.collection().fid(0), Some(10));
    assert_eq!(batch.collection().fid(5), Some(15));
    assert_eq!(
        names(batch.collection()),
        vec!["alpha", "beta", "gamma", "delta", "epsilon", "zeta"]
    );
    let stats = provider.last_stats().unwrap();
    assert_eq!(
        stats,
        ScanStats {
            rows_examined: 6,
            rows_matched: 6,
            rows_emitted: 6,
            batches_emitted: 1,
            fields_projected: 4,
            extent_pruned: false,
            cancelled: false,
        }
    );
}

#[tokio::test]
async fn provider_batches_and_progress() {
    let provider = InMemoryProvider::new(sample_collection());
    let (callback, log) = progress_sink();
    let request = ScanRequest::new(ScanFilter::new())
        .with_batch_size(2)
        .with_progress_callback(callback);
    let items = drain(provider.scan(request)).await;
    assert_eq!(items.len(), 3);
    let batches: Vec<FeatureBatch> = items.into_iter().map(|item| item.unwrap()).collect();
    assert_eq!(
        batches.iter().map(FeatureBatch::index).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(
        batches.iter().map(FeatureBatch::len).collect::<Vec<_>>(),
        vec![2, 2, 2]
    );
    assert_eq!(
        batches
            .iter()
            .map(FeatureBatch::rows_scanned)
            .collect::<Vec<_>>(),
        vec![2, 4, 6]
    );
    assert_eq!(names(batches[1].collection()), vec!["gamma", "delta"]);

    let progress = log.lock().unwrap().clone();
    assert_eq!(progress.len(), 3);
    assert_eq!(
        progress.iter().map(|p| p.rows_emitted).collect::<Vec<_>>(),
        vec![2, 4, 6]
    );
    assert_eq!(
        progress
            .iter()
            .map(|p| p.batches_emitted)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        progress.iter().map(|p| p.finished).collect::<Vec<_>>(),
        vec![false, false, true]
    );
    assert!(progress.iter().all(|p| p.total_rows == Some(6)));
    let last = progress.last().unwrap();
    assert_eq!(last.rows_scanned, 6);
    assert_eq!(last.rows_matched, 6);
    assert_eq!(last.fraction(), Some(1.0));
}

#[tokio::test]
async fn provider_bbox_filter_and_extent_pruning() {
    let provider = InMemoryProvider::new(sample_collection());
    let south = Extent::new(112.0, 22.0, 115.0, 24.0).unwrap();
    let filter = ScanFilter::new().with_bbox(south);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.bbox_filter);
    assert!(!plan.extent_pruned);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(names(batch.collection()), vec!["gamma", "delta"]);
    assert_eq!(batch.len(), 2);
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 6);
    assert_eq!(stats.rows_matched, 2);
    assert_eq!(stats.rows_emitted, 2);
    assert!(!stats.extent_pruned);

    // 边界接触算相交（闭区间）
    let point_bbox = Extent::from_point(hgis_geom::Coord::new(116.40, 39.90)).unwrap();
    let items =
        drain(provider.scan(ScanRequest::new(ScanFilter::new().with_bbox(point_bbox)))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["alpha"]
    );

    // 与数据范围不相交 → 整体剪枝，不检查任何行
    let far = Extent::new(-10.0, -10.0, 0.0, 0.0).unwrap();
    let filter = ScanFilter::new().with_bbox(far);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.extent_pruned);
    assert!(plan.bbox_filter);
    let (callback, log) = progress_sink();
    let items =
        drain(provider.scan(ScanRequest::new(filter).with_progress_callback(callback))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 0);
    assert_eq!(stats.rows_matched, 0);
    assert_eq!(stats.rows_emitted, 0);
    assert_eq!(stats.batches_emitted, 0);
    assert!(stats.extent_pruned);
    let progress = log.lock().unwrap();
    assert_eq!(progress.len(), 1);
    assert!(progress[0].finished);
    assert_eq!(progress[0].rows_scanned, 0);
}

#[tokio::test]
async fn provider_predicate_filters_and_null_semantics() {
    let provider = InMemoryProvider::new(sample_collection());
    let predicate = Predicate::and([
        Predicate::ge("population", Scalar::Int64(2000)),
        Predicate::eq("active", Scalar::Bool(true)),
        Predicate::ne("name", Scalar::Utf8("beta".to_string())),
    ]);
    let filter = ScanFilter::new().with_predicate(predicate);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.predicate_filter);
    assert!(!plan.extent_pruned);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["alpha", "epsilon"]
    );
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 6);
    assert_eq!(stats.rows_matched, 2);

    // 空值语义：population <> 2154 不匹配空值行
    let filter = ScanFilter::new().with_predicate(Predicate::ne("population", Scalar::Int64(2154)));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["beta", "gamma", "delta", "epsilon"]
    );

    // IS NULL / IS NOT NULL
    let filter = ScanFilter::new().with_predicate(Predicate::is_null("score"));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["delta"]
    );
    let filter = ScanFilter::new().with_predicate(Predicate::is_not_null("population"));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["alpha", "beta", "gamma", "delta", "epsilon"]
    );

    // OR / NOT：空值比较为 false，取反后为 true（二值逻辑）
    let predicate = Predicate::or([
        Predicate::eq("name", Scalar::Utf8("zeta".to_string())),
        !Predicate::gt("population", Scalar::Int64(2000)),
    ]);
    let filter = ScanFilter::new().with_predicate(predicate);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["gamma", "delta", "zeta"]
    );
}

#[tokio::test]
async fn provider_field_pruning_pushdown() {
    let provider = InMemoryProvider::new(sample_collection());
    let filter = ScanFilter::new().with_fields(["population", "name"]);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.field_pruning);
    assert_eq!(plan.projected_fields, 2);
    let items = drain(provider.scan(ScanRequest::new(filter).with_batch_size(4))).await;
    assert_eq!(items.len(), 2);
    let batch = items[0].as_ref().unwrap();
    let collection = batch.collection();
    let schema = collection.schema();
    assert_eq!(
        schema
            .fields()
            .iter()
            .map(|field| field.name())
            .collect::<Vec<_>>(),
        vec!["population", "name"]
    );
    assert_eq!(schema.geometry_type(), GeoArrowType::Point);
    assert_eq!(schema.geometry_name(), "geometry");
    assert_eq!(collection.columns().len(), 2);
    assert_eq!(
        collection.column("name").unwrap().scalar(0),
        Scalar::Utf8("alpha".to_string())
    );
    assert_eq!(
        collection.column("population").unwrap().scalar(0),
        Scalar::Int64(2154)
    );
    assert!(collection.column("score").is_none());
    assert_eq!(collection.crs(), Some("EPSG:4490"));
    assert_eq!(collection.fid(0), Some(10));
    assert_eq!(batch.len(), 4);
    assert_eq!(items[1].as_ref().unwrap().len(), 2);
    assert_eq!(provider.last_stats().unwrap().fields_projected, 2);
    // 源集合未被修改
    assert_eq!(provider.schema().fields().len(), 4);

    // 仅几何（空字段列表）
    let filter = ScanFilter::new().with_fields(Vec::<String>::new());
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    let batch = items.into_iter().next().unwrap().unwrap();
    let collection = batch.into_collection();
    assert_eq!(collection.columns().len(), 0);
    assert_eq!(collection.len(), 6);
    assert_eq!(
        collection.geometry().get(0),
        Some(Geometry::Point(Point::new(116.4, 39.9)))
    );
}

#[tokio::test]
async fn provider_limit_pushdown() {
    let provider = InMemoryProvider::new(sample_collection());
    let filter = ScanFilter::new().with_limit(3);
    let plan = provider.plan(&filter).unwrap();
    assert_eq!(plan.limit, Some(3));
    let items = drain(provider.scan(ScanRequest::new(filter).with_batch_size(2))).await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_ref().unwrap().len(), 2);
    assert_eq!(items[1].as_ref().unwrap().len(), 1);
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 3);
    assert_eq!(stats.rows_matched, 3);
    assert_eq!(stats.rows_emitted, 3);
    assert_eq!(stats.batches_emitted, 2);

    // 过滤后取前 2 条（limit 在过滤之后生效，达到上限即停止扫描）
    let filter = ScanFilter::new()
        .with_predicate(Predicate::eq("active", Scalar::Bool(true)))
        .with_limit(2);
    let items = drain(provider.scan(ScanRequest::new(filter).with_batch_size(10))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["alpha", "beta"]
    );
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 2);
    assert_eq!(stats.rows_matched, 2);
    assert_eq!(stats.rows_emitted, 2);

    // limit 0 → 不产出任何批次
    let filter = ScanFilter::new().with_limit(0);
    let (callback, log) = progress_sink();
    let items =
        drain(provider.scan(ScanRequest::new(filter).with_progress_callback(callback))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 0);
    assert_eq!(stats.rows_emitted, 0);
    assert_eq!(stats.batches_emitted, 0);
    {
        let progress = log.lock().unwrap();
        assert_eq!(progress.len(), 1);
        assert!(progress[0].finished);
    }

    // limit 大于总行数 → 全部返回
    let filter = ScanFilter::new().with_limit(100);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(items[0].as_ref().unwrap().len(), 6);
}

#[tokio::test]
async fn provider_cancel_before_scan() {
    let provider = InMemoryProvider::new(sample_collection());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (callback, log) = progress_sink();
    let items = drain(
        provider.scan(
            ScanRequest::new(ScanFilter::new())
                .with_cancel(cancel)
                .with_progress_callback(callback),
        ),
    )
    .await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap_err(), &DataError::Cancelled);
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_examined, 0);
    assert_eq!(stats.rows_emitted, 0);
    assert_eq!(stats.batches_emitted, 0);
    let progress = log.lock().unwrap();
    assert_eq!(progress.len(), 1);
    assert!(progress[0].finished);
}

#[tokio::test]
async fn provider_cancel_between_batches() {
    let provider = InMemoryProvider::new(sample_collection());
    let cancel = CancellationToken::new();
    let mut stream = provider.scan(
        ScanRequest::new(ScanFilter::new())
            .with_cancel(cancel.clone())
            .with_batch_size(2),
    );
    let first = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(names(first.collection()), vec!["alpha", "beta"]);
    cancel.cancel();
    let second = next_item(&mut stream).await.unwrap();
    assert_eq!(second.unwrap_err(), DataError::Cancelled);
    assert!(next_item(&mut stream).await.is_none());
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_examined, 2);
    assert_eq!(stats.rows_emitted, 2);
    assert_eq!(stats.batches_emitted, 1);

    // 进度回调中取消：首批完成后立即取消，下一批返回 Cancelled
    let provider = InMemoryProvider::new(sample_collection());
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let request = ScanRequest::new(ScanFilter::new())
        .with_cancel(cancel)
        .with_batch_size(2)
        .with_progress(move |progress| {
            if progress.rows_emitted >= 2 {
                trigger.cancel();
            }
        });
    let items = drain(provider.scan(request)).await;
    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    assert_eq!(items[1].as_ref().unwrap_err(), &DataError::Cancelled);
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_emitted, 2);
}

#[tokio::test]
async fn provider_request_and_filter_validation() {
    let provider = InMemoryProvider::new(sample_collection());

    // batch_size = 0
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(0))).await;
    assert_eq!(items.len(), 1);
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidRequest(_)
    ));

    // 未知字段谓词
    let filter = ScanFilter::new().with_predicate(Predicate::eq("missing", Scalar::Int64(1)));
    let items = drain(provider.scan(ScanRequest::new(filter.clone()))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(message) if message.contains("missing")
    ));
    assert!(matches!(
        provider.plan(&filter),
        Err(DataError::InvalidFilter(_))
    ));

    // 类型不兼容
    let filter = ScanFilter::new().with_predicate(Predicate::eq("name", Scalar::Int64(1)));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(message) if message.contains("不兼容")
    ));

    // 比较值为空值
    let filter = ScanFilter::new().with_predicate(Predicate::eq("name", Scalar::Null));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(message) if message.contains("空值")
    ));

    // 未知裁剪字段 / 重复字段 / 与几何字段冲突
    for filter in [
        ScanFilter::new().with_fields(["missing"]),
        ScanFilter::new().with_fields(["name", "name"]),
        ScanFilter::new().with_fields(["geometry"]),
    ] {
        let items = drain(provider.scan(ScanRequest::new(filter))).await;
        assert!(matches!(
            items[0].as_ref().unwrap_err(),
            DataError::InvalidFilter(_)
        ));
    }

    // bbox 非法（min > max，绕过构造器直接构造）
    let invalid_bbox = Extent {
        min_x: 10.0,
        min_y: 0.0,
        max_x: 0.0,
        max_y: 10.0,
    };
    let filter = ScanFilter::new().with_bbox(invalid_bbox);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(message) if message.contains("bbox")
    ));
    // 非有限 bbox
    let filter = ScanFilter::new().with_bbox(Extent {
        min_x: f64::NAN,
        min_y: 0.0,
        max_x: 1.0,
        max_y: 1.0,
    });
    assert!(matches!(
        provider.plan(&filter),
        Err(DataError::InvalidFilter(_))
    ));
}

#[tokio::test]
async fn provider_compare_semantics_across_types() {
    let provider = InMemoryProvider::new(sample_collection());

    // 混合数值：Int64 字段与 Float64 目标值
    let filter =
        ScanFilter::new().with_predicate(Predicate::ge("population", Scalar::Float64(2094.5)));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["alpha", "beta"]
    );

    // 布尔比较：false < true
    let filter = ScanFilter::new().with_predicate(Predicate::lt("active", Scalar::Bool(true)));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["gamma", "zeta"]
    );

    // 字符串比较（字典序）：>= "delta"
    let filter =
        ScanFilter::new().with_predicate(Predicate::ge("name", Scalar::Utf8("delta".to_string())));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(
        names(items[0].as_ref().unwrap().collection()),
        vec!["gamma", "delta", "epsilon", "zeta"]
    );

    // 空 AND 恒真、空 OR 恒假
    let filter = ScanFilter::new().with_predicate(Predicate::and(Vec::<Predicate>::new()));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(items[0].as_ref().unwrap().len(), 6);
    let filter = ScanFilter::new().with_predicate(Predicate::or(Vec::<Predicate>::new()));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert!(items.is_empty());

    // 运算符名称
    assert_eq!(CompareOp::Eq.name(), "=");
    assert_eq!(CompareOp::Ne.name(), "<>");
    assert_eq!(CompareOp::Lt.name(), "<");
    assert_eq!(CompareOp::Le.name(), "<=");
    assert_eq!(CompareOp::Gt.name(), ">");
    assert_eq!(CompareOp::Ge.name(), ">=");
}

#[tokio::test]
async fn provider_nan_and_empty_collection() {
    // 含 NaN 的浮点字段：所有比较（含 <>）都不匹配
    let schema = Schema::new(
        vec![Field::new("v", FieldType::Float64)],
        GeoArrowType::Point,
    )
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema).unwrap();
    builder
        .push(
            Some(&Geometry::Point(Point::new(0.0, 0.0))),
            &[Scalar::Float64(f64::NAN)],
        )
        .unwrap();
    builder
        .push(
            Some(&Geometry::Point(Point::new(1.0, 1.0))),
            &[Scalar::Float64(1.5)],
        )
        .unwrap();
    let provider = InMemoryProvider::new(builder.finish().unwrap());
    let filter = ScanFilter::new().with_predicate(Predicate::ne("v", Scalar::Float64(0.0)));
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        batch.collection().column("v").unwrap().scalar(0),
        Scalar::Float64(1.5)
    );

    // 空集合：无范围、无批次
    let empty_schema = Schema::new(
        vec![Field::new("name", FieldType::Utf8)],
        GeoArrowType::Point,
    )
    .unwrap();
    let provider = InMemoryProvider::new(FeatureCollection::empty(empty_schema).unwrap());
    assert_eq!(provider.extent(), None);
    assert_eq!(provider.row_count(), Some(0));
    assert!(!provider.plan(&ScanFilter::new()).unwrap().extent_pruned);
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_examined, 0);
    assert_eq!(stats.batches_emitted, 0);
    let filter = ScanFilter::new().with_bbox(Extent::new(0.0, 0.0, 1.0, 1.0).unwrap());
    assert!(provider.plan(&filter).unwrap().extent_pruned);
}

#[tokio::test]
async fn provider_null_geometry_trait_object_and_lazy_polling() {
    let schema = Schema::new(
        vec![Field::new("name", FieldType::Utf8)],
        GeoArrowType::Point,
    )
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema).unwrap();
    builder
        .push(
            Some(&Geometry::Point(Point::new(5.0, 5.0))),
            &[Scalar::Utf8("with".to_string())],
        )
        .unwrap();
    builder
        .push(None, &[Scalar::Utf8("without".to_string())])
        .unwrap();
    let provider: Arc<dyn DataProvider> =
        Arc::new(InMemoryProvider::new(builder.finish().unwrap()));
    assert_eq!(provider.row_count(), Some(2));
    let bbox = Extent::new(0.0, 0.0, 10.0, 10.0).unwrap();
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new().with_bbox(bbox)))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        batch.collection().row(0).unwrap().get("name"),
        Some(Scalar::Utf8("with".to_string()))
    );
    // 无 bbox 时空值几何行保留
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()))).await;
    assert_eq!(items[0].as_ref().unwrap().len(), 2);

    // 惰性：单次轮询只产出一个批次，扫描未结束时不写入统计
    let provider = InMemoryProvider::new(sample_collection());
    let mut stream = provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(2));
    let first = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(first.index(), 0);
    assert!(provider.last_stats().is_none());
    let second = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(second.index(), 1);
    assert!(provider.last_stats().is_none());
    let last = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(last.index(), 2);
    assert!(provider.last_stats().is_some());
    assert!(next_item(&mut stream).await.is_none());
}

#[test]
fn provider_filter_and_request_accessors() {
    let filter = ScanFilter::new();
    assert!(filter.is_empty());
    let bbox = Extent::new(0.0, 0.0, 1.0, 1.0).unwrap();
    let filter = ScanFilter::new()
        .with_bbox(bbox)
        .with_predicate(Predicate::is_null("x"))
        .with_fields(["a", "b"])
        .with_limit(10);
    assert!(!filter.is_empty());
    assert_eq!(filter.bbox(), Some(bbox));
    assert_eq!(filter.predicate(), Some(&Predicate::is_null("x")));
    assert_eq!(
        filter.fields(),
        Some(&["a".to_string(), "b".to_string()][..])
    );
    assert_eq!(filter.limit(), Some(10));

    let request = ScanRequest::new(filter.clone()).with_batch_size(16);
    assert_eq!(request.filter(), &filter);
    assert_eq!(request.batch_size(), 16);
    assert!(!request.cancel().is_cancelled());
    assert!(request.progress().is_none());
    assert!(format!("{request:?}").contains("ScanRequest"));

    let progress = ScanProgress {
        rows_scanned: 5,
        rows_matched: 3,
        rows_emitted: 2,
        batches_emitted: 1,
        total_rows: Some(4),
        finished: false,
    };
    assert_eq!(progress.fraction(), Some(0.5));
    let unknown = ScanProgress {
        total_rows: None,
        ..progress
    };
    assert_eq!(unknown.fraction(), None);
}
