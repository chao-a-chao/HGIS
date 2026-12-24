use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use hgis_core::CancellationToken;
use hgis_geom::{Extent, GeoArrowType};

use crate::csv::{CsvEncoding, CsvOptions, CsvProvider, read_csv, read_csv_with};
use crate::error::DataError;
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
            std::env::temp_dir().join(format!("hgis-csv-{tag}-{}-{nanos}", std::process::id()));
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
fn csv_type_inference_and_leading_zeros() {
    let dir = TempDir::new("infer");
    let path = dir.path().join("data.csv");
    fs::write(
        &path,
        "id,zip,name,score,active,ratio,mixed,empty_col\n\
         1,00123,Alice,10,true,0.5,1,\n\
         2,00456,Bob,9.5,FALSE,1,abc,\n\
         3,007,Carol,-3,True,1e3,2.5,\n",
    )
    .unwrap();

    let layer = read_csv(&path).unwrap();
    assert_eq!(layer.delimiter, b',');
    assert_eq!(layer.encoding, CsvEncoding::Utf8);
    assert!(layer.has_header);
    assert_eq!(layer.sampled_rows, 3);
    assert!(layer.warnings.is_empty(), "警告: {:?}", layer.warnings);
    assert_eq!(layer.schema.geometry_type(), GeoArrowType::Point);
    let types: Vec<FieldType> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.data_type())
        .collect();
    assert_eq!(
        types,
        vec![
            FieldType::Int64,
            FieldType::Utf8,
            FieldType::Utf8,
            FieldType::Float64,
            FieldType::Bool,
            FieldType::Float64,
            FieldType::Utf8,
            FieldType::Utf8,
        ]
    );
    let collection = &layer.collection;
    assert_eq!(collection.len(), 3);
    assert_eq!(collection.fid(0), Some(0));
    assert_eq!(collection.fid(2), Some(2));
    assert_eq!(collection.row(0).unwrap().geometry(), None);
    assert_eq!(collection.row(0).unwrap().get("id"), Some(Scalar::Int64(1)));
    assert_eq!(
        collection.row(0).unwrap().get("zip"),
        Some(Scalar::Utf8("00123".to_string()))
    );
    assert_eq!(
        collection.row(2).unwrap().get("zip"),
        Some(Scalar::Utf8("007".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("score"),
        Some(Scalar::Float64(10.0))
    );
    assert_eq!(
        collection.row(1).unwrap().get("score"),
        Some(Scalar::Float64(9.5))
    );
    assert_eq!(
        collection.row(0).unwrap().get("active"),
        Some(Scalar::Bool(true))
    );
    assert_eq!(
        collection.row(1).unwrap().get("active"),
        Some(Scalar::Bool(false))
    );
    assert_eq!(
        collection.row(2).unwrap().get("active"),
        Some(Scalar::Bool(true))
    );
    assert_eq!(
        collection.row(1).unwrap().get("ratio"),
        Some(Scalar::Float64(1.0))
    );
    assert_eq!(
        collection.row(2).unwrap().get("ratio"),
        Some(Scalar::Float64(1000.0))
    );
    assert_eq!(
        collection.row(0).unwrap().get("mixed"),
        Some(Scalar::Utf8("1".to_string()))
    );
    assert_eq!(
        collection.row(2).unwrap().get("mixed"),
        Some(Scalar::Utf8("2.5".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("empty_col"),
        Some(Scalar::Null)
    );
    assert_eq!(collection.extent(), None);
}

#[test]
fn csv_quotes_newlines_crlf_and_ragged_rows() {
    let dir = TempDir::new("quotes");
    let path = dir.path().join("quoted.csv");
    let content = "name,note,code\r\n\
        \"Smith, John\",\"line1\r\nline2\",00123\r\n\
        \r\n\
        \"He said \"\"hi\"\"\",plain,00456\r\n\
        short\r\n\
        a,b,c,extra\r\n";
    fs::write(&path, content).unwrap();

    let layer = read_csv(&path).unwrap();
    let names: Vec<&str> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(names, vec!["name", "note", "code"]);
    let collection = &layer.collection;
    assert_eq!(collection.len(), 4, "空行跳过，共 4 条数据行");
    assert_eq!(
        collection.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("Smith, John".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("note"),
        Some(Scalar::Utf8("line1\r\nline2".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("code"),
        Some(Scalar::Utf8("00123".to_string()))
    );
    assert_eq!(
        collection.row(1).unwrap().get("name"),
        Some(Scalar::Utf8("He said \"hi\"".to_string()))
    );
    assert_eq!(
        collection.row(2).unwrap().get("name"),
        Some(Scalar::Utf8("short".to_string()))
    );
    assert_eq!(collection.row(2).unwrap().get("note"), Some(Scalar::Null));
    assert_eq!(collection.row(2).unwrap().get("code"), Some(Scalar::Null));
    assert_eq!(
        collection.row(3).unwrap().get("name"),
        Some(Scalar::Utf8("a".to_string()))
    );
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("多于表头"))
    );
}

#[test]
fn csv_delimiters_headers_and_no_header() {
    let dir = TempDir::new("delimiter");
    let path = dir.path().join("semi.csv");
    fs::write(&path, "name;value\nfoo;1\nbar;2\n").unwrap();
    let layer = read_csv(&path).unwrap();
    assert_eq!(layer.delimiter, b';');
    assert_eq!(layer.collection.len(), 2);
    assert_eq!(
        layer.collection.row(1).unwrap().get("value"),
        Some(Scalar::Int64(2))
    );

    // 显式覆盖分隔符
    let path_tab = dir.path().join("tab.tsv");
    fs::write(&path_tab, "name\tvalue\nfoo\t1\n").unwrap();
    let layer = read_csv(&path_tab).unwrap();
    assert_eq!(layer.delimiter, b'\t');
    assert_eq!(layer.collection.len(), 1);

    // 无表头
    let path_no_header = dir.path().join("noheader.csv");
    fs::write(&path_no_header, "1,alpha\n2,beta\n").unwrap();
    let options = CsvOptions::new().with_has_header(false);
    let layer = read_csv_with(&path_no_header, &options).unwrap();
    let names: Vec<&str> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(names, vec!["column_1", "column_2"]);
    assert_eq!(layer.collection.len(), 2);
    assert_eq!(
        layer.collection.row(0).unwrap().get("column_1"),
        Some(Scalar::Int64(1))
    );
    assert_eq!(
        layer.collection.row(0).unwrap().get("column_2"),
        Some(Scalar::Utf8("alpha".to_string()))
    );

    // 表头清洗：空名、geometry 冲突、重复名
    let path_dirty = dir.path().join("dirty.csv");
    fs::write(&path_dirty, "a,,geometry,a,a_2\n1,2,3,4,5\n").unwrap();
    let layer = read_csv(&path_dirty).unwrap();
    let names: Vec<&str> = layer
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(names, vec!["a", "column_2", "geometry_1", "a_2", "a_2_2"]);
    assert_eq!(
        layer.collection.row(0).unwrap().get("column_2"),
        Some(Scalar::Int64(2))
    );
    assert_eq!(layer.warnings.len(), 4, "警告: {:?}", layer.warnings);
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("表头为空"))
    );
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
            .any(|warning| warning.contains("重复"))
    );
}

#[test]
fn csv_encodings_bom_and_gbk() {
    let dir = TempDir::new("encoding");

    // UTF-8 BOM
    let bom_path = dir.path().join("bom.csv");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice("name,value\n北京,1\n".as_bytes());
    fs::write(&bom_path, bytes).unwrap();
    let layer = read_csv(&bom_path).unwrap();
    assert_eq!(layer.encoding, CsvEncoding::Utf8);
    assert_eq!(layer.schema.fields()[0].name(), "name");
    assert_eq!(
        layer.collection.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("北京".to_string()))
    );

    // UTF-16LE BOM
    let utf16_path = dir.path().join("utf16.csv");
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "city,pop\n上海,2487\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&utf16_path, bytes).unwrap();
    let layer = read_csv(&utf16_path).unwrap();
    assert_eq!(layer.encoding, CsvEncoding::Utf16Le);
    assert_eq!(
        layer.collection.row(0).unwrap().get("city"),
        Some(Scalar::Utf8("上海".to_string()))
    );
    assert_eq!(
        layer.collection.row(0).unwrap().get("pop"),
        Some(Scalar::Int64(2487))
    );

    // GBK（显式指定）
    let gbk_path = dir.path().join("gbk.csv");
    let (encoded, _, _) = encoding_rs::GBK.encode("城市,人口\n北京,2154\n");
    fs::write(&gbk_path, encoded.as_ref()).unwrap();
    let options = CsvOptions::new().with_encoding(CsvEncoding::Gbk);
    let layer = read_csv_with(&gbk_path, &options).unwrap();
    assert_eq!(layer.encoding, CsvEncoding::Gbk);
    assert_eq!(
        layer.collection.row(0).unwrap().get("城市"),
        Some(Scalar::Utf8("北京".to_string()))
    );
    assert_eq!(
        layer.collection.row(0).unwrap().get("人口"),
        Some(Scalar::Int64(2154))
    );

    // UTF-8 文件包含非法字节：替换并告警
    let bad_path = dir.path().join("bad-utf8.csv");
    let mut bytes = b"name\n".to_vec();
    bytes.extend_from_slice(&[0xFF, 0xFE, b'x', b'\n']);
    fs::write(&bad_path, bytes).unwrap();
    let layer = read_csv(&bad_path).unwrap();
    assert!(
        layer
            .warnings
            .iter()
            .any(|warning| warning.contains("U+FFFD"))
    );
    assert_eq!(
        layer.collection.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("\u{FFFD}\u{FFFD}x".to_string()))
    );
}

#[test]
fn csv_errors_and_empty_inputs() {
    let dir = TempDir::new("errors");
    let path = dir.path().join("broken.csv");
    fs::write(&path, "a,b\n\"unterminated,1\n").unwrap();
    assert!(matches!(read_csv(&path), Err(DataError::InvalidCsv(_))));

    let empty_path = dir.path().join("empty.csv");
    fs::write(&empty_path, "").unwrap();
    let layer = read_csv(&empty_path).unwrap();
    assert_eq!(layer.collection.len(), 0);
    assert!(layer.schema.fields().is_empty());
    assert_eq!(layer.schema.geometry_type(), GeoArrowType::Point);

    let header_only = dir.path().join("header.csv");
    fs::write(&header_only, "a,b\n").unwrap();
    let layer = read_csv(&header_only).unwrap();
    assert_eq!(layer.collection.len(), 0);
    assert_eq!(layer.schema.fields().len(), 2);

    assert!(matches!(
        read_csv(dir.path().join("missing.csv")),
        Err(DataError::InvalidCsv(_))
    ));
}

fn write_grid_csv(path: &Path, rows: usize) {
    let mut content = String::from("name,category,value\n");
    for row in 0..rows {
        let category = if row % 2 == 0 { "even" } else { "odd" };
        content.push_str(&format!("row-{row},{category},{row}\n"));
    }
    fs::write(path, content).unwrap();
}

#[tokio::test]
async fn csv_provider_streaming_pushdown_and_cancel() {
    let dir = TempDir::new("provider");
    let path = dir.path().join("grid.csv");
    write_grid_csv(&path, 100);

    let provider = CsvProvider::open(&path).unwrap();
    assert_eq!(provider.delimiter(), b',');
    assert_eq!(provider.encoding(), CsvEncoding::Utf8);
    assert!(provider.has_header());
    assert_eq!(provider.sampled_rows(), 100);
    assert_eq!(provider.schema().fields().len(), 3);
    assert_eq!(
        provider.schema().field("value").unwrap().data_type(),
        FieldType::Int64
    );
    assert_eq!(provider.crs(), None);
    assert_eq!(provider.extent(), None);
    assert_eq!(provider.row_count(), None);
    assert!(provider.schema_warnings().is_empty());

    // 全量扫描：100 行 / 30 = 4 批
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
    assert_eq!(batches[0].collection().fid(0), Some(0));
    assert_eq!(batches[3].collection().fid(9), Some(99));
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_scanned, 100);
    assert_eq!(stats.rows_matched, 100);
    assert_eq!(stats.rows_emitted, 100);
    assert_eq!(stats.batches_emitted, 4);
    assert!(!stats.cancelled);
    {
        let progress = log.lock().unwrap();
        assert_eq!(progress.len(), 4);
        assert!(!progress[0].finished);
        assert!(progress[3].finished);
        assert_eq!(progress[3].rows_emitted, 100);
        assert_eq!(progress[3].total_rows, None);
    }

    // 谓词 + 字段裁剪 + limit（引用未输出字段）
    let filter = ScanFilter::new()
        .with_predicate(Predicate::and([
            Predicate::ge("value", Scalar::Int64(20)),
            Predicate::eq("category", Scalar::Utf8("even".to_string())),
        ]))
        .with_fields(["name"])
        .with_limit(3);
    let plan = provider.plan(&filter).unwrap();
    assert!(!plan.bbox_filter);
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
    let mut values = Vec::new();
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
            assert!(row.get("category").is_none());
            let name = row.get("name").unwrap().as_str().unwrap().to_string();
            values.push(name);
        }
    }
    assert_eq!(values, vec!["row-20", "row-22", "row-24"]);
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_emitted, 3);
    assert_eq!(stats.batches_emitted, 2);
    assert_eq!(stats.rows_matched, 3);
    assert!(stats.rows_scanned < 100, "limit 达到后应停止读取源");

    // bbox 过滤：CSV 无几何 → 全部不匹配
    let items = drain(
        provider.scan(
            ScanRequest::new(ScanFilter::new().with_bbox(Extent::new(0.0, 0.0, 1.0, 1.0).unwrap()))
                .with_batch_size(10),
        ),
    )
    .await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_emitted, 0);
    assert_eq!(stats.rows_matched, 0);
    assert_eq!(stats.rows_scanned, 100);

    // limit 0
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new().with_limit(0)))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_scanned, 0);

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

    // 非法请求：批次大小 0 / 未知字段
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(0))).await;
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(DataError::InvalidRequest(_))));
    let items =
        drain(provider.scan(ScanRequest::new(ScanFilter::new().with_fields(["missing"])))).await;
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Err(DataError::InvalidFilter(_))));
}

#[tokio::test]
async fn csv_provider_is_lazy_and_handles_lossy_values() {
    let dir = TempDir::new("lazy");
    let path = dir.path().join("big.csv");
    let mut content = String::from("id,value\n");
    for index in 0..2000 {
        content.push_str(&format!("{index},{index}\n"));
    }
    fs::write(&path, content).unwrap();

    let options = CsvOptions::new().with_sample_size(5);
    let provider = CsvProvider::open_with(&path, &options).unwrap();
    assert_eq!(provider.sampled_rows(), 5);
    assert_eq!(
        provider.schema().field("id").unwrap().data_type(),
        FieldType::Int64
    );

    // 惰性：只取一批后丢弃
    let mut stream = provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(4));
    let batch = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(batch.len(), 4);
    assert_eq!(batch.collection().fid(0), Some(0));
    assert!(provider.last_stats().is_none());
    drop(stream);

    // 后续行出现非整数值：按推断类型 Int64 转换失败置空，计入 lossy_rows
    let dirty = dir.path().join("dirty.csv");
    fs::write(&dirty, "id,value\n1,10\n2,oops\n3,30\n").unwrap();
    let options = CsvOptions::new().with_sample_size(1);
    let provider = CsvProvider::open_with(&dirty, &options).unwrap();
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()))).await;
    assert_eq!(items.len(), 1);
    let collection = items[0].as_ref().unwrap().collection();
    assert_eq!(collection.row(1).unwrap().get("value"), Some(Scalar::Null));
    assert_eq!(
        collection.row(2).unwrap().get("value"),
        Some(Scalar::Int64(30))
    );
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.lossy_rows, 1);
    assert_eq!(stats.rows_emitted, 3);
}
