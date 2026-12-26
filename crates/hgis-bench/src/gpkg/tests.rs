use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use hgis_data::{DataProvider, GeoPackage, ScanFilter, ScanRequest};
use hgis_geom::Extent;

use super::*;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("hgis-bench-gpkg-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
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

fn small_dataset_config() -> GpkgDatasetConfig {
    GpkgDatasetConfig {
        seed: 42,
        feature_count: 600,
        text_bytes: 64,
        extent: DEFAULT_GPKG_EXTENT,
    }
}

fn small_bench_config(dir: &Path) -> GpkgBenchConfig {
    GpkgBenchConfig {
        dataset: small_dataset_config(),
        dataset_dir: dir.to_path_buf(),
        min_size_bytes: 0,
        open_rounds: 2,
        first_screen_rounds: 2,
        first_screen_batch_size: 50,
        viewport: DEFAULT_GPKG_EXTENT,
        pagination_page_size: 40,
        pagination_pages: 3,
        ui_stall_budget_ms: 1000.0,
        ..GpkgBenchConfig::default()
    }
}

#[test]
fn latency_stats_use_nearest_rank_percentiles() {
    let samples: Vec<f64> = (1..=100).map(|value| value as f64).collect();
    let stats = LatencyStats::from_samples(&samples).expect("统计");
    assert_eq!(stats.samples, 100);
    assert_eq!(stats.min_ms, 1.0);
    assert_eq!(stats.max_ms, 100.0);
    assert_eq!(stats.p50_ms, 50.0);
    assert_eq!(stats.p95_ms, 95.0);
    assert_eq!(stats.p99_ms, 99.0);
    assert!((stats.mean_ms - 50.5).abs() < 1e-9);

    // 少量样本时 P95 取最大值
    let stats = LatencyStats::from_samples(&[4.0, 1.0, 3.0, 2.0]).expect("统计");
    assert_eq!(stats.p50_ms, 2.0);
    assert_eq!(stats.p95_ms, 4.0);
    assert_eq!(stats.max_ms, 4.0);

    assert!(LatencyStats::from_samples(&[]).is_none());
    assert!(LatencyStats::from_samples(&[f64::NAN, f64::INFINITY]).is_none());
}

#[test]
fn config_validation_rejects_bad_values() {
    GpkgBenchConfig::default().validate().expect("默认配置合法");

    let bad = [
        GpkgBenchConfig {
            dataset: GpkgDatasetConfig {
                feature_count: 0,
                ..GpkgDatasetConfig::default()
            },
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            dataset: GpkgDatasetConfig {
                text_bytes: 8,
                ..GpkgDatasetConfig::default()
            },
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            dataset: GpkgDatasetConfig {
                extent: [0.0, 0.0, 0.0, 1.0],
                ..GpkgDatasetConfig::default()
            },
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            open_rounds: 0,
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            first_screen_batch_size: 0,
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            pagination_page_size: 0,
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            viewport: [10.0, 10.0, 5.0, 20.0],
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            fields: Vec::new(),
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            first_screen_budget_ms: 0.0,
            ..GpkgBenchConfig::default()
        },
        GpkgBenchConfig {
            ui_stall_budget_ms: f64::NAN,
            ..GpkgBenchConfig::default()
        },
    ];
    for config in bad {
        assert!(config.validate().is_err(), "应拒绝非法配置：{config:?}");
    }
}

#[test]
fn dataset_generation_is_deterministic_and_reusable() {
    let dir_a = TempDir::new("dataset-a");
    let dir_b = TempDir::new("dataset-b");
    let config = small_dataset_config();

    let first = ensure_dataset(&config, dir_a.path()).expect("生成");
    assert!(!first.reused);
    assert!(first.generation_ms.is_some());
    assert_eq!(first.manifest.schema, GPKG_DATASET_SCHEMA);
    assert_eq!(first.manifest.layer, GPKG_LAYER_NAME);
    assert_eq!(first.manifest.config, config);
    assert!(first.manifest.size_bytes > 0);
    assert_eq!(first.manifest.checksum.len(), 16);

    // 再次调用复用已有文件
    let second = ensure_dataset(&config, dir_a.path()).expect("复用");
    assert!(second.reused);
    assert!(second.generation_ms.is_none());
    assert_eq!(second.manifest, first.manifest);

    // 另一目录同配置生成结果一致（校验和与文件大小相同）
    let other = ensure_dataset(&config, dir_b.path()).expect("生成");
    assert!(!other.reused);
    assert_eq!(other.manifest.checksum, first.manifest.checksum);
    assert_eq!(other.manifest.size_bytes, first.manifest.size_bytes);

    // 配置变化触发重新生成
    let mut changed = config.clone();
    changed.feature_count = 650;
    let regenerated = ensure_dataset(&changed, dir_a.path()).expect("重新生成");
    assert!(!regenerated.reused);
    assert_ne!(regenerated.manifest.checksum, first.manifest.checksum);
    assert_eq!(regenerated.manifest.config.feature_count, 650);

    // 文件缺失时重新生成
    let gpkg_path = dir_a.path().join(GPKG_FILE_NAME);
    fs::remove_file(&gpkg_path).unwrap();
    let rebuilt = ensure_dataset(&changed, dir_a.path()).expect("重建");
    assert!(!rebuilt.reused);
    assert!(gpkg_path.is_file());

    // 校验 GeoPackage 元数据与 R-tree
    let gpkg = GeoPackage::open(&gpkg_path).expect("打开");
    let layers = gpkg.layers().expect("图层");
    assert_eq!(layers.len(), 1);
    let info = &layers[0];
    assert_eq!(info.table_name, GPKG_LAYER_NAME);
    assert_eq!(info.geometry_type_name, "POINT");
    assert_eq!(info.crs.as_deref(), Some("EPSG:4326"));
    assert!(info.has_rtree);
    assert_eq!(
        info.extent,
        Some(Extent::new(73.0, 18.0, 135.0, 54.0).unwrap())
    );
    let field_names: Vec<&str> = info
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(
        field_names,
        vec!["name", "category", "value", "description"]
    );

    // 字段裁剪扫描可读取数据
    let provider = GeoPackageProvider::open(&gpkg_path, GPKG_LAYER_NAME).expect("provider");
    let filter = ScanFilter::new().with_fields(["name", "category", "value"]);
    let mut stream = provider.scan(ScanRequest::new(filter).with_batch_size(10));
    let batch = poll_next_batch(&mut stream).expect("扫描").expect("批次");
    assert_eq!(batch.len(), 10);
    let collection = batch.collection();
    let output_fields: Vec<&str> = collection
        .schema()
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(output_fields, vec!["name", "category", "value"]);
    let row = collection.row(0).expect("行");
    assert_eq!(
        row.get("name"),
        Some(hgis_data::Scalar::Utf8("feature-00000001".to_string()))
    );
    assert!(row.geometry().is_some());
}

#[test]
fn first_screen_threshold_is_strict() {
    let fast = LatencyStats::from_samples(&[1900.0, 1999.9]).unwrap();
    assert!(first_screen_meets_target(&fast, 2000.0));
    let edge = LatencyStats::from_samples(&[1999.0, 2000.0]).unwrap();
    assert!(!first_screen_meets_target(&edge, 2000.0));
    let slow = LatencyStats::from_samples(&[100.0, 2100.0]).unwrap();
    assert!(!first_screen_meets_target(&slow, 2000.0));
}

#[test]
fn gpkg_bench_small_dataset_report_roundtrip() {
    let dir = TempDir::new("bench");
    let config = small_bench_config(dir.path());
    config.validate().expect("配置合法");
    let report = run_gpkg_bench(&config).expect("运行基准");

    assert_eq!(report.schema, GPKG_REPORT_SCHEMA);
    assert!(report.meets_target);
    assert_eq!(report.dataset.layer, GPKG_LAYER_NAME);
    assert_eq!(report.dataset.feature_count, 600);
    assert_eq!(report.dataset.min_size_bytes, 0);
    assert!(report.dataset.meets_size_target);
    assert!(!report.dataset.reused);
    assert!(report.dataset.generation_ms.is_some());

    assert_eq!(report.open.rounds, 2);
    assert_eq!(report.open.layer_count, 1);
    assert_eq!(report.open.stats.samples, 2);

    assert_eq!(report.first_screen.rounds, 2);
    assert_eq!(report.first_screen.batch_size, 50);
    assert_eq!(report.first_screen.features_returned, 50);
    assert_eq!(report.first_screen.stats.samples, 2);
    assert!(report.first_screen.meets_target);
    assert_eq!(
        report.first_screen.fields,
        vec!["name", "category", "value"]
    );

    assert_eq!(report.attribute_pagination.page_size, 40);
    assert_eq!(report.attribute_pagination.pages, 3);
    assert_eq!(report.attribute_pagination.rows, 120);
    assert_eq!(report.attribute_pagination.stats.samples, 3);

    assert!(report.ui_blocking.ticks >= 1);
    assert!(!report.ui_blocking.blocked);
    assert!(report.ui_blocking.workload_ms > 0.0);

    // JSON 往返与 Markdown 摘要（浮点耗时允许 1ulp 解析差异，序列化结果稳定）
    let json = report.to_json().expect("JSON");
    let parsed = GpkgReport::from_json(&json).expect("解析");
    assert_eq!(parsed.schema, report.schema);
    assert_eq!(parsed.meets_target, report.meets_target);
    assert_eq!(parsed.dataset, report.dataset);
    assert_eq!(parsed.first_screen.features_returned, 50);
    assert_eq!(parsed.attribute_pagination.pages, 3);
    assert_eq!(parsed.attribute_pagination.rows, 120);
    assert_eq!(
        parsed.attribute_pagination.fields,
        report.attribute_pagination.fields
    );
    assert_eq!(parsed.environment, report.environment);
    let markdown = report.to_markdown();
    assert!(markdown.contains("HGIS GeoPackage 打开基准报告"));
    assert!(markdown.contains("首屏"));
    assert!(markdown.contains("属性分页"));
    assert!(markdown.contains("UI 无阻塞"));
    assert!(markdown.contains("达标"));
    assert!(markdown.contains(&report.dataset.checksum));

    // 写出 JSON 与同名 Markdown
    let report_path = dir.path().join("reports").join("gpkg-report.json");
    let (json_path, md_path) = report.write(&report_path).expect("写报告");
    assert_eq!(json_path, report_path);
    assert_eq!(md_path, dir.path().join("reports").join("gpkg-report.md"));
    let reloaded = GpkgReport::from_json(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(reloaded.dataset, report.dataset);
    assert_eq!(reloaded.open.rounds, report.open.rounds);
    assert_eq!(reloaded.meets_target, report.meets_target);
    assert!(fs::read_to_string(&md_path).unwrap().contains("GeoPackage"));

    // 复用已有数据集；数据集小于 500MiB 时总判定不达标
    let strict = GpkgBenchConfig {
        min_size_bytes: DEFAULT_MIN_DATASET_BYTES,
        ..config.clone()
    };
    let strict_report = run_gpkg_bench(&strict).expect("严格大小判定");
    assert!(strict_report.dataset.reused);
    assert!(strict_report.dataset.generation_ms.is_none());
    assert!(!strict_report.dataset.meets_size_target);
    assert!(!strict_report.meets_target);
    assert!(strict_report.first_screen.meets_target);
}

#[test]
fn ui_heartbeat_detects_responsive_and_blocked_workloads() {
    // 40ms 后台工作：UI 线程持续心跳，不阻塞
    let (value, report) = measure_ui_responsiveness(Duration::from_millis(2), 500.0, || {
        thread::sleep(Duration::from_millis(40));
        Ok(9u32)
    })
    .expect("心跳测量");
    assert_eq!(value, 9);
    assert!(report.ticks >= 2, "心跳次数过少: {}", report.ticks);
    assert!(report.workload_ms >= 30.0);
    assert!(!report.blocked);
    assert!(report.max_stall_ms < 500.0);
    assert_eq!(report.budget_ms, 500.0);

    // 极小预算下必然判定为阻塞
    let (_, blocked) = measure_ui_responsiveness(Duration::from_millis(1), 0.000_001, || {
        thread::sleep(Duration::from_millis(10));
        Ok(())
    })
    .expect("心跳测量");
    assert!(blocked.blocked);
    assert!(blocked.max_stall_ms > blocked.budget_ms);

    // 后台错误正确向上传播
    let error = measure_ui_responsiveness(Duration::from_millis(1), 100.0, || {
        Err::<(), _>(BenchError::Config("模拟失败".to_string()))
    });
    assert!(matches!(error, Err(BenchError::Config(message)) if message == "模拟失败"));
}
