//! T0061 500MB GeoPackage 打开基准：确定性合成、打开/首屏/属性分页测量与报告。
//!
//! 口径见 `docs/36-GeoPackage打开基准口径.md`：
//! - 数据集：约 100 万点要素（GPB 点几何 + R-tree + 384B 描述文本），目标文件 ≥ 500MiB，
//!   固定种子时内容与内容校验和逐位一致；已有且配置匹配的数据集直接复用；
//! - 打开：`GeoPackage::open` + `layers()` 元数据快路径；
//! - 首屏：打开 + 图层元数据 + 视口 bbox 的 R-tree 下推扫描首屏批次，判定 P95 < 2s；
//! - 属性分页：字段裁剪 + 键集分页连续读取若干页，逐页耗时；
//! - UI 无阻塞：所有 I/O 在后台线程执行，UI 线程按固定间隔心跳并测量最大停顿（≤ 100ms）。

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use hgis_data::{
    BoxStream, DataError, DataProvider, FeatureBatch, GeoPackage, GeoPackageProvider, ScanFilter,
    ScanRequest,
};
use hgis_geom::Extent;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::memory::cpu_model;
use crate::report::EnvironmentReport;
use crate::{BenchError, BenchResult};

/// 报告结构标识（字段变更时递增）。
pub const GPKG_REPORT_SCHEMA: &str = "hgis.gpkg-bench.v1";
/// 数据集元数据（metadata.json）结构标识。
pub const GPKG_DATASET_SCHEMA: &str = "hgis.gpkg-bench.dataset.v1";
/// 默认图层/要素表名。
pub const GPKG_LAYER_NAME: &str = "points";
/// 默认 GeoPackage 文件名。
pub const GPKG_FILE_NAME: &str = "points.gpkg";
/// 默认数据集元数据文件名。
pub const GPKG_MANIFEST_FILE_NAME: &str = "metadata.json";
/// 默认合成种子（"HGIS" + GPKG 标记，固定值保证可复现）。
pub const DEFAULT_GPKG_SEED: u64 = 0x4847_4953_5047_0001;
/// 默认要素数量（100 万点，配合 384B 文本与 R-tree 使文件 ≥ 500MiB）。
pub const DEFAULT_GPKG_FEATURE_COUNT: usize = 1_000_000;
/// 默认描述文本字节数。
pub const DEFAULT_GPKG_TEXT_BYTES: usize = 384;
/// 默认合成范围（经纬度，EPSG:4326）。
pub const DEFAULT_GPKG_EXTENT: [f64; 4] = [73.0, 18.0, 135.0, 54.0];
/// 默认首屏视口（数据范围内约 4.3% 面积）。
pub const DEFAULT_GPKG_VIEWPORT: [f64; 4] = [110.0, 32.0, 122.0, 40.0];
/// 数据集大小目标（500MiB）。
pub const DEFAULT_MIN_DATASET_BYTES: u64 = 500 * 1024 * 1024;
/// 首屏耗时预算（毫秒，验收硬阈值：P95 < 2s）。
pub const FIRST_SCREEN_BUDGET_MS: f64 = 2000.0;
/// UI 心跳最大停顿预算（毫秒）。
pub const UI_STALL_BUDGET_MS: f64 = 100.0;
/// 默认打开测量轮数。
pub const DEFAULT_OPEN_ROUNDS: usize = 7;
/// 默认首屏测量轮数。
pub const DEFAULT_FIRST_SCREEN_ROUNDS: usize = 5;
/// 默认首屏批次大小。
pub const DEFAULT_FIRST_SCREEN_BATCH_SIZE: usize = 200;
/// 默认属性分页页大小。
pub const DEFAULT_PAGINATION_PAGE_SIZE: usize = 200;
/// 默认属性分页页数。
pub const DEFAULT_PAGINATION_PAGES: usize = 10;
/// 默认 UI 心跳间隔（毫秒）。
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: f64 = 2.0;
/// 默认报告路径（CLI 使用）。
pub const GPKG_DEFAULT_REPORT_PATH: &str = "target/bench-results/gpkg-report.json";
/// 默认数据集目录（CLI 使用）。
pub const GPKG_DEFAULT_DATASET_DIR: &str = "target/bench-results/gpkg-dataset";

/// 首屏与属性分页使用的字段（裁剪掉 384B 描述列）。
pub const DEFAULT_PROJECTED_FIELDS: [&str; 3] = ["name", "category", "value"];

const CATEGORIES: [&str; 6] = [
    "road",
    "water",
    "building",
    "forest",
    "farmland",
    "industrial",
];

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// 合成 GeoPackage 配置（可序列化，写入 metadata.json）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgDatasetConfig {
    /// 随机种子（SplitMix64）。
    pub seed: u64,
    /// 点要素数量。
    pub feature_count: usize,
    /// 描述文本 `description` 的字节数（ASCII）。
    pub text_bytes: usize,
    /// 数据范围 `[min_x, min_y, max_x, max_y]`。
    pub extent: [f64; 4],
}

impl Default for GpkgDatasetConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_GPKG_SEED,
            feature_count: DEFAULT_GPKG_FEATURE_COUNT,
            text_bytes: DEFAULT_GPKG_TEXT_BYTES,
            extent: DEFAULT_GPKG_EXTENT,
        }
    }
}

impl GpkgDatasetConfig {
    /// 校验配置合法性。
    pub fn validate(&self) -> BenchResult<()> {
        if self.feature_count == 0 {
            return Err(BenchError::Config("feature_count 必须 ≥ 1".to_string()));
        }
        if !(16..=4096).contains(&self.text_bytes) {
            return Err(BenchError::Config(format!(
                "text_bytes 必须在 16..=4096，实际 {}",
                self.text_bytes
            )));
        }
        validate_extent(self.extent)
    }
}

/// 基准配置（数据集、测量轮次、分页与判定阈值）。
#[derive(Debug, Clone, PartialEq)]
pub struct GpkgBenchConfig {
    /// 数据集配置。
    pub dataset: GpkgDatasetConfig,
    /// 数据集目录（`points.gpkg` 与 `metadata.json`）。
    pub dataset_dir: PathBuf,
    /// 数据集大小目标（字节）；报告据此给出 `meets_size_target`。
    pub min_size_bytes: u64,
    /// 打开测量轮数。
    pub open_rounds: usize,
    /// 首屏测量轮数。
    pub first_screen_rounds: usize,
    /// 首屏批次大小。
    pub first_screen_batch_size: usize,
    /// 首屏视口 bbox。
    pub viewport: [f64; 4],
    /// 首屏/属性分页字段裁剪列表。
    pub fields: Vec<String>,
    /// 属性分页页大小。
    pub pagination_page_size: usize,
    /// 属性分页页数。
    pub pagination_pages: usize,
    /// 首屏耗时预算（毫秒）。
    pub first_screen_budget_ms: f64,
    /// UI 心跳最大停顿预算（毫秒）。
    pub ui_stall_budget_ms: f64,
    /// UI 心跳间隔（毫秒）。
    pub heartbeat_interval_ms: f64,
}

impl Default for GpkgBenchConfig {
    fn default() -> Self {
        Self {
            dataset: GpkgDatasetConfig::default(),
            dataset_dir: PathBuf::from(GPKG_DEFAULT_DATASET_DIR),
            min_size_bytes: DEFAULT_MIN_DATASET_BYTES,
            open_rounds: DEFAULT_OPEN_ROUNDS,
            first_screen_rounds: DEFAULT_FIRST_SCREEN_ROUNDS,
            first_screen_batch_size: DEFAULT_FIRST_SCREEN_BATCH_SIZE,
            viewport: DEFAULT_GPKG_VIEWPORT,
            fields: DEFAULT_PROJECTED_FIELDS
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            pagination_page_size: DEFAULT_PAGINATION_PAGE_SIZE,
            pagination_pages: DEFAULT_PAGINATION_PAGES,
            first_screen_budget_ms: FIRST_SCREEN_BUDGET_MS,
            ui_stall_budget_ms: UI_STALL_BUDGET_MS,
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
        }
    }
}

impl GpkgBenchConfig {
    /// 校验配置合法性。
    pub fn validate(&self) -> BenchResult<()> {
        self.dataset.validate()?;
        if self.open_rounds == 0 {
            return Err(BenchError::Config("open_rounds 必须 ≥ 1".to_string()));
        }
        if self.first_screen_rounds == 0 {
            return Err(BenchError::Config(
                "first_screen_rounds 必须 ≥ 1".to_string(),
            ));
        }
        if self.first_screen_batch_size == 0 {
            return Err(BenchError::Config(
                "first_screen_batch_size 必须 ≥ 1".to_string(),
            ));
        }
        if self.pagination_page_size == 0 {
            return Err(BenchError::Config(
                "pagination_page_size 必须 ≥ 1".to_string(),
            ));
        }
        if self.pagination_pages == 0 {
            return Err(BenchError::Config("pagination_pages 必须 ≥ 1".to_string()));
        }
        if self.fields.is_empty() {
            return Err(BenchError::Config("fields 不能为空".to_string()));
        }
        validate_extent(self.viewport)?;
        for (name, value) in [
            ("first_screen_budget_ms", self.first_screen_budget_ms),
            ("ui_stall_budget_ms", self.ui_stall_budget_ms),
            ("heartbeat_interval_ms", self.heartbeat_interval_ms),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(BenchError::Config(format!(
                    "{name} 必须为有限正数，实际 {value}"
                )));
            }
        }
        if self.dataset_dir.as_os_str().is_empty() {
            return Err(BenchError::Config("dataset_dir 不能为空".to_string()));
        }
        Ok(())
    }
}

fn validate_extent(extent: [f64; 4]) -> BenchResult<()> {
    let [min_x, min_y, max_x, max_y] = extent;
    if ![min_x, min_y, max_x, max_y]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(BenchError::Config("extent 不能包含非有限数值".to_string()));
    }
    if min_x >= max_x || min_y >= max_y {
        return Err(BenchError::Config(format!(
            "extent 必须满足 min < max，实际 [{min_x}, {min_y}, {max_x}, {max_y}]"
        )));
    }
    Ok(())
}

/// 毫秒耗时统计（分位数为 nearest-rank，确定性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    /// 样本数。
    pub samples: usize,
    /// 平均耗时（毫秒）。
    pub mean_ms: f64,
    /// 最小耗时（毫秒）。
    pub min_ms: f64,
    /// P50 耗时（毫秒）。
    pub p50_ms: f64,
    /// P95 耗时（毫秒）。
    pub p95_ms: f64,
    /// P99 耗时（毫秒）。
    pub p99_ms: f64,
    /// 最大耗时（毫秒）。
    pub max_ms: f64,
}

impl LatencyStats {
    /// 由耗时样本（毫秒）计算统计；空样本或全非有限返回 `None`。
    pub fn from_samples(samples_ms: &[f64]) -> Option<Self> {
        let mut sorted: Vec<f64> = samples_ms
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        let count = sorted.len();
        let mean_ms = sorted.iter().sum::<f64>() / count as f64;
        let percentile = |percent: f64| -> f64 {
            let rank = ((percent / 100.0) * count as f64).ceil() as usize;
            let index = rank.saturating_sub(1).min(count - 1);
            sorted[index]
        };
        Some(Self {
            samples: count,
            mean_ms,
            min_ms: sorted[0],
            p50_ms: percentile(50.0),
            p95_ms: percentile(95.0),
            p99_ms: percentile(99.0),
            max_ms: sorted[count - 1],
        })
    }
}

/// 数据集元数据（写入 `metadata.json`，用于复用校验）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetManifest {
    /// 结构标识。
    pub schema: String,
    /// 生成配置。
    pub config: GpkgDatasetConfig,
    /// 内容校验和（FNV-1a 64，十六进制）。
    pub checksum: String,
    /// 文件字节数。
    pub size_bytes: u64,
    /// 图层/表名。
    pub layer: String,
}

/// 数据集文件准备结果。
#[derive(Debug, Clone)]
pub struct DatasetArtifact {
    /// GeoPackage 路径。
    pub path: PathBuf,
    /// 元数据。
    pub manifest: DatasetManifest,
    /// 是否复用了已有文件。
    pub reused: bool,
    /// 新生成耗时（毫秒；复用时为 `None`）。
    pub generation_ms: Option<f64>,
}

impl DatasetManifest {
    fn layout_matches(&self, config: &GpkgDatasetConfig) -> bool {
        self.config == *config && self.layer == GPKG_LAYER_NAME
    }
}

/// 报告中的数据集摘要。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgDatasetReport {
    /// GeoPackage 路径。
    pub path: String,
    /// 图层/表名。
    pub layer: String,
    /// 随机种子。
    pub seed: u64,
    /// 要素数量。
    pub feature_count: usize,
    /// 描述文本字节数。
    pub text_bytes: usize,
    /// 数据范围 `[min_x, min_y, max_x, max_y]`。
    pub extent: [f64; 4],
    /// 内容校验和。
    pub checksum: String,
    /// 文件大小（字节）。
    pub size_bytes: u64,
    /// 大小目标（字节）。
    pub min_size_bytes: u64,
    /// 是否达到大小目标。
    pub meets_size_target: bool,
    /// 是否复用了已有数据集。
    pub reused: bool,
    /// 新生成耗时（毫秒；复用时为 `None`）。
    pub generation_ms: Option<f64>,
}

/// 打开（元数据）测量报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgOpenReport {
    /// 测量轮数。
    pub rounds: usize,
    /// 枚举到的图层数。
    pub layer_count: usize,
    /// 首轮（冷启动）耗时（毫秒）。
    pub cold_ms: f64,
    /// 全部轮次耗时统计。
    pub stats: LatencyStats,
}

/// 首屏测量报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgFirstScreenReport {
    /// 测量轮数。
    pub rounds: usize,
    /// 首屏批次大小。
    pub batch_size: usize,
    /// 使用的字段。
    pub fields: Vec<String>,
    /// 视口 bbox `[min_x, min_y, max_x, max_y]`。
    pub viewport: [f64; 4],
    /// 每轮返回的要素数。
    pub features_returned: usize,
    /// 耗时统计（毫秒）。
    pub stats: LatencyStats,
    /// 耗时预算（毫秒）。
    pub budget_ms: f64,
    /// 是否达标（P95 < 预算）。
    pub meets_target: bool,
}

/// 属性分页测量报告（键集分页 + 字段裁剪，逐页耗时）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgAttributePaginationReport {
    /// 页大小。
    pub page_size: usize,
    /// 实际测量的页数。
    pub pages: usize,
    /// 读取的总行数。
    pub rows: usize,
    /// 使用的字段。
    pub fields: Vec<String>,
    /// 逐页耗时统计（毫秒）。
    pub stats: LatencyStats,
}

/// UI 无阻塞（心跳）测量报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiBlockingReport {
    /// 心跳间隔（毫秒）。
    pub heartbeat_interval_ms: f64,
    /// 心跳次数。
    pub ticks: u64,
    /// 后台测量总耗时（毫秒）。
    pub workload_ms: f64,
    /// 心跳最大停顿（毫秒）。
    pub max_stall_ms: f64,
    /// 停顿预算（毫秒）。
    pub budget_ms: f64,
    /// 是否发生超预算停顿（UI 阻塞）。
    pub blocked: bool,
}

/// T0061 GeoPackage 打开基准完整报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpkgReport {
    /// 报告结构标识。
    pub schema: String,
    /// 总体是否达标（数据集大小达标、首屏 < 2s、UI 无阻塞）。
    pub meets_target: bool,
    /// 数据集摘要。
    pub dataset: GpkgDatasetReport,
    /// 打开（元数据）耗时。
    pub open: GpkgOpenReport,
    /// 首屏耗时。
    pub first_screen: GpkgFirstScreenReport,
    /// 属性分页耗时。
    pub attribute_pagination: GpkgAttributePaginationReport,
    /// UI 心跳/阻塞测量。
    pub ui_blocking: UiBlockingReport,
    /// 运行环境。
    pub environment: EnvironmentReport,
}

impl GpkgReport {
    /// 序列化为格式化的 JSON 文本（字段顺序固定）。
    pub fn to_json(&self) -> BenchResult<String> {
        serde_json::to_string_pretty(self)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| BenchError::Config(format!("序列化 GeoPackage 报告失败：{error}")))
    }

    /// 从 JSON 文本还原报告。
    pub fn from_json(text: &str) -> BenchResult<Self> {
        serde_json::from_str(text)
            .map_err(|error| BenchError::Config(format!("解析 GeoPackage 报告失败：{error}")))
    }

    /// 生成人类可读的 Markdown 报告。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# HGIS GeoPackage 打开基准报告（T0061）\n\n");
        out.push_str(&format!("- 结构：`{}`\n", self.schema));
        out.push_str(&format!(
            "- 判定：{}（首屏 P95 < {:.0}ms、UI 心跳最大停顿 ≤ {:.0}ms、数据集 ≥ {:.1} MiB）\n\n",
            if self.meets_target {
                "达标"
            } else {
                "未达标"
            },
            self.first_screen.budget_ms,
            self.ui_blocking.budget_ms,
            self.dataset.min_size_bytes as f64 / (1024.0 * 1024.0)
        ));

        out.push_str("## 数据集\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        out.push_str(&format!("| 路径 | `{}` |\n", self.dataset.path));
        out.push_str(&format!("| 图层 | `{}` |\n", self.dataset.layer));
        out.push_str(&format!("| 种子 | `{:#x}` |\n", self.dataset.seed));
        out.push_str(&format!("| 要素数 | {} |\n", self.dataset.feature_count));
        out.push_str(&format!(
            "| 描述文本 | {} B/要素 |\n",
            self.dataset.text_bytes
        ));
        out.push_str(&format!(
            "| 范围 | [{:.1}, {:.1}, {:.1}, {:.1}] |\n",
            self.dataset.extent[0],
            self.dataset.extent[1],
            self.dataset.extent[2],
            self.dataset.extent[3]
        ));
        out.push_str(&format!("| 校验和 | `{}` |\n", self.dataset.checksum));
        out.push_str(&format!(
            "| 文件大小 | {:.1} MiB（目标 ≥ {:.1} MiB，{}） |\n",
            self.dataset.size_bytes as f64 / (1024.0 * 1024.0),
            self.dataset.min_size_bytes as f64 / (1024.0 * 1024.0),
            if self.dataset.meets_size_target {
                "达标"
            } else {
                "未达标"
            }
        ));
        out.push_str(&format!(
            "| 复用/生成 | {} |\n\n",
            if self.dataset.reused {
                "复用已有数据集".to_string()
            } else {
                format!(
                    "新生成（{:.1}ms）",
                    self.dataset.generation_ms.unwrap_or_default()
                )
            }
        ));

        out.push_str("## 打开（元数据）\n\n");
        out.push_str("| 轮数 | 图层数 | 冷启动 ms | 平均 ms | P50 | P95 | 最大 ms |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
        out.push_str(&format!(
            "| {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} |\n\n",
            self.open.rounds,
            self.open.layer_count,
            self.open.cold_ms,
            self.open.stats.mean_ms,
            self.open.stats.p50_ms,
            self.open.stats.p95_ms,
            self.open.stats.max_ms
        ));

        out.push_str("## 首屏（R-tree bbox 下推，阈值 < 2s）\n\n");
        out.push_str(
            "| 轮数 | 批次 | 返回要素 | 字段 | 视口 | 平均 ms | P50 | P95 | 最大 ms | 结果 |\n",
        );
        out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
        out.push_str(&format!(
            "| {} | {} | {} | {} | [{:.1}, {:.1}, {:.1}, {:.1}] | {:.2} | {:.2} | {:.2} | {:.2} | {} |\n\n",
            self.first_screen.rounds,
            self.first_screen.batch_size,
            self.first_screen.features_returned,
            self.first_screen.fields.join(", "),
            self.first_screen.viewport[0],
            self.first_screen.viewport[1],
            self.first_screen.viewport[2],
            self.first_screen.viewport[3],
            self.first_screen.stats.mean_ms,
            self.first_screen.stats.p50_ms,
            self.first_screen.stats.p95_ms,
            self.first_screen.stats.max_ms,
            if self.first_screen.meets_target {
                "通过"
            } else {
                "未通过"
            }
        ));

        out.push_str("## 属性分页（键集分页 + 字段裁剪）\n\n");
        out.push_str("| 页大小 | 页数 | 行数 | 字段 | 平均 ms | P50 | P95 | 最大 ms |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- |\n");
        out.push_str(&format!(
            "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} |\n\n",
            self.attribute_pagination.page_size,
            self.attribute_pagination.pages,
            self.attribute_pagination.rows,
            self.attribute_pagination.fields.join(", "),
            self.attribute_pagination.stats.mean_ms,
            self.attribute_pagination.stats.p50_ms,
            self.attribute_pagination.stats.p95_ms,
            self.attribute_pagination.stats.max_ms
        ));

        out.push_str("## UI 无阻塞（心跳）\n\n");
        out.push_str("| 心跳间隔 ms | 心跳次数 | 后台耗时 ms | 最大停顿 ms | 预算 ms | 结果 |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- |\n");
        out.push_str(&format!(
            "| {:.1} | {} | {:.2} | {:.2} | {:.0} | {} |\n\n",
            self.ui_blocking.heartbeat_interval_ms,
            self.ui_blocking.ticks,
            self.ui_blocking.workload_ms,
            self.ui_blocking.max_stall_ms,
            self.ui_blocking.budget_ms,
            if self.ui_blocking.blocked {
                "阻塞"
            } else {
                "无阻塞"
            }
        ));

        out.push_str("## 环境\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        out.push_str(&format!(
            "| 系统 | {} / {} |\n",
            self.environment.os, self.environment.arch
        ));
        out.push_str(&format!(
            "| CPU | {} |\n",
            self.environment.cpu.as_deref().unwrap_or("未知")
        ));
        out.push_str(&format!(
            "| 逻辑 CPU | {} |\n",
            self.environment
                .logical_cpus
                .map_or_else(|| "未知".to_string(), |value| value.to_string())
        ));
        out
    }

    /// 写出 JSON 与同名 Markdown 报告；返回 `(json_path, md_path)`。
    pub fn write(&self, json_path: &Path) -> BenchResult<(PathBuf, PathBuf)> {
        if let Some(parent) = json_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| BenchError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let json = self.to_json()?;
        fs::write(json_path, json).map_err(|source| BenchError::Io {
            path: json_path.to_path_buf(),
            source,
        })?;
        let md_path = json_path.with_extension("md");
        fs::write(&md_path, self.to_markdown()).map_err(|source| BenchError::Io {
            path: md_path.clone(),
            source,
        })?;
        Ok((json_path.to_path_buf(), md_path))
    }
}

/// 确保数据集存在且与配置匹配：匹配则复用，否则重新生成（先写临时文件再原子替换）。
pub fn ensure_dataset(
    config: &GpkgDatasetConfig,
    dataset_dir: &Path,
) -> BenchResult<DatasetArtifact> {
    config.validate()?;
    let gpkg_path = dataset_dir.join(GPKG_FILE_NAME);
    let manifest_path = dataset_dir.join(GPKG_MANIFEST_FILE_NAME);
    if let Ok(text) = fs::read_to_string(&manifest_path)
        && let Ok(manifest) = serde_json::from_str::<DatasetManifest>(&text)
        && manifest.schema == GPKG_DATASET_SCHEMA
        && manifest.layout_matches(config)
        && let Ok(metadata) = fs::metadata(&gpkg_path)
        && metadata.is_file()
        && metadata.len() == manifest.size_bytes
    {
        return Ok(DatasetArtifact {
            path: gpkg_path,
            manifest,
            reused: true,
            generation_ms: None,
        });
    }

    fs::create_dir_all(dataset_dir).map_err(|source| BenchError::Io {
        path: dataset_dir.to_path_buf(),
        source,
    })?;
    let temp_path = dataset_dir.join(format!("{GPKG_FILE_NAME}.tmp"));
    let _ = fs::remove_file(&temp_path);
    let started = Instant::now();
    let (checksum, size_bytes) = generate_gpkg(&temp_path, config)?;
    let generation_ms = started.elapsed().as_secs_f64() * 1000.0;
    if gpkg_path.exists() {
        fs::remove_file(&gpkg_path).map_err(|source| BenchError::Io {
            path: gpkg_path.clone(),
            source,
        })?;
    }
    fs::rename(&temp_path, &gpkg_path).map_err(|source| BenchError::Io {
        path: gpkg_path.clone(),
        source,
    })?;
    let manifest = DatasetManifest {
        schema: GPKG_DATASET_SCHEMA.to_string(),
        config: config.clone(),
        checksum,
        size_bytes,
        layer: GPKG_LAYER_NAME.to_string(),
    };
    let mut manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|error| BenchError::Config(format!("序列化数据集元数据失败：{error}")))?;
    manifest_json.push('\n');
    fs::write(&manifest_path, manifest_json).map_err(|source| BenchError::Io {
        path: manifest_path,
        source,
    })?;
    Ok(DatasetArtifact {
        path: gpkg_path,
        manifest,
        reused: false,
        generation_ms: Some(generation_ms),
    })
}

/// 运行 GeoPackage 打开基准并返回完整报告（不写文件）。
pub fn run_gpkg_bench(config: &GpkgBenchConfig) -> BenchResult<GpkgReport> {
    config.validate()?;
    let artifact = ensure_dataset(&config.dataset, &config.dataset_dir)?;
    let path = artifact.path.clone();
    let worker_config = config.clone();
    let (measurement, ui_blocking) = measure_ui_responsiveness(
        Duration::from_secs_f64(config.heartbeat_interval_ms / 1000.0),
        config.ui_stall_budget_ms,
        move || measure_workload(&path, &worker_config),
    )?;
    let manifest = &artifact.manifest;
    let meets_size_target = manifest.size_bytes >= config.min_size_bytes;
    let item = GpkgDatasetReport {
        path: artifact.path.display().to_string(),
        layer: manifest.layer.clone(),
        seed: config.dataset.seed,
        feature_count: config.dataset.feature_count,
        text_bytes: config.dataset.text_bytes,
        extent: config.dataset.extent,
        checksum: manifest.checksum.clone(),
        size_bytes: manifest.size_bytes,
        min_size_bytes: config.min_size_bytes,
        meets_size_target,
        reused: artifact.reused,
        generation_ms: artifact.generation_ms,
    };
    let environment = EnvironmentReport {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu: cpu_model(),
        logical_cpus: thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get),
    };
    let meets_target =
        meets_size_target && measurement.first_screen.meets_target && !ui_blocking.blocked;
    Ok(GpkgReport {
        schema: GPKG_REPORT_SCHEMA.to_string(),
        meets_target,
        dataset: item,
        open: measurement.open,
        first_screen: measurement.first_screen,
        attribute_pagination: measurement.attribute_pagination,
        ui_blocking,
        environment,
    })
}

struct WorkloadMeasurement {
    open: GpkgOpenReport,
    first_screen: GpkgFirstScreenReport,
    attribute_pagination: GpkgAttributePaginationReport,
}

fn measure_workload(path: &Path, config: &GpkgBenchConfig) -> BenchResult<WorkloadMeasurement> {
    let open = measure_open(path, config.open_rounds)?;
    let first_screen = measure_first_screen(path, config)?;
    let attribute_pagination = measure_pagination(path, config)?;
    Ok(WorkloadMeasurement {
        open,
        first_screen,
        attribute_pagination,
    })
}

fn measure_open(path: &Path, rounds: usize) -> BenchResult<GpkgOpenReport> {
    let mut samples = Vec::with_capacity(rounds);
    let mut cold_ms = 0.0;
    let mut layer_count = 0;
    for round in 0..rounds {
        let started = Instant::now();
        let gpkg = GeoPackage::open(path).map_err(data_err)?;
        let layers = gpkg.layers().map_err(data_err)?;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if layers.is_empty() {
            return Err(BenchError::Config(
                "GeoPackage 未包含任何矢量图层".to_string(),
            ));
        }
        layer_count = layers.len();
        if round == 0 {
            cold_ms = elapsed_ms;
        }
        samples.push(elapsed_ms);
    }
    let stats = LatencyStats::from_samples(&samples)
        .ok_or_else(|| BenchError::Config("打开测量没有耗时样本".to_string()))?;
    Ok(GpkgOpenReport {
        rounds,
        layer_count,
        cold_ms,
        stats,
    })
}

fn measure_first_screen(
    path: &Path,
    config: &GpkgBenchConfig,
) -> BenchResult<GpkgFirstScreenReport> {
    let viewport = extent_from(config.viewport)?;
    let mut samples = Vec::with_capacity(config.first_screen_rounds);
    let mut features_returned = 0usize;
    for _ in 0..config.first_screen_rounds {
        let started = Instant::now();
        let gpkg = GeoPackage::open(path).map_err(data_err)?;
        let layers = gpkg.layers().map_err(data_err)?;
        let info = layers
            .into_iter()
            .find(|layer| layer.table_name == GPKG_LAYER_NAME)
            .ok_or_else(|| BenchError::Data(format!("GeoPackage 中缺少图层 {GPKG_LAYER_NAME}")))?;
        let provider = GeoPackageProvider::from_info(path.to_path_buf(), info);
        let filter = ScanFilter::new()
            .with_bbox(viewport)
            .with_fields(config.fields.iter().cloned());
        let plan = provider.plan(&filter).map_err(data_err)?;
        if !plan.uses_rtree {
            return Err(BenchError::Data(
                "首屏视口查询未使用 R-tree 索引（缺少 rtree_points_geom）".to_string(),
            ));
        }
        let mut stream =
            provider.scan(ScanRequest::new(filter).with_batch_size(config.first_screen_batch_size));
        let batch = poll_next_batch(&mut stream)?;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let Some(batch) = batch else {
            return Err(BenchError::Config(
                "首屏视口未返回任何要素（检查视口是否与数据集范围相交）".to_string(),
            ));
        };
        if batch.is_empty() {
            return Err(BenchError::Config(
                "首屏视口未返回任何要素（检查视口是否与数据集范围相交）".to_string(),
            ));
        }
        if features_returned == 0 {
            features_returned = batch.len();
        }
        samples.push(elapsed_ms);
    }
    let stats = LatencyStats::from_samples(&samples)
        .ok_or_else(|| BenchError::Config("首屏测量没有耗时样本".to_string()))?;
    let meets_target = first_screen_meets_target(&stats, config.first_screen_budget_ms);
    Ok(GpkgFirstScreenReport {
        rounds: config.first_screen_rounds,
        batch_size: config.first_screen_batch_size,
        fields: config.fields.clone(),
        viewport: config.viewport,
        features_returned,
        stats,
        budget_ms: config.first_screen_budget_ms,
        meets_target,
    })
}

fn first_screen_meets_target(stats: &LatencyStats, budget_ms: f64) -> bool {
    stats.p95_ms < budget_ms
}

fn measure_pagination(
    path: &Path,
    config: &GpkgBenchConfig,
) -> BenchResult<GpkgAttributePaginationReport> {
    let provider = GeoPackageProvider::open(path, GPKG_LAYER_NAME).map_err(data_err)?;
    let filter = ScanFilter::new().with_fields(config.fields.iter().cloned());
    let mut stream =
        provider.scan(ScanRequest::new(filter).with_batch_size(config.pagination_page_size));
    let mut samples = Vec::with_capacity(config.pagination_pages);
    let mut rows = 0usize;
    for _ in 0..config.pagination_pages {
        let started = Instant::now();
        let Some(batch) = poll_next_batch(&mut stream)? else {
            break;
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        if batch.is_empty() {
            break;
        }
        samples.push(elapsed_ms);
        rows += batch.len();
    }
    let stats = LatencyStats::from_samples(&samples)
        .ok_or_else(|| BenchError::Config("属性分页测量没有耗时样本".to_string()))?;
    Ok(GpkgAttributePaginationReport {
        page_size: config.pagination_page_size,
        pages: samples.len(),
        rows,
        fields: config.fields.clone(),
        stats,
    })
}

/// 在后台线程执行测量工作，主线程按心跳间隔 tick 并记录最大停顿。
fn measure_ui_responsiveness<T, F>(
    heartbeat_interval: Duration,
    stall_budget_ms: f64,
    work: F,
) -> BenchResult<(T, UiBlockingReport)>
where
    T: Send + 'static,
    F: FnOnce() -> BenchResult<T> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let started = Instant::now();
        let result = work();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let _ = tx.send((result, elapsed_ms));
    });

    let mut ticks = 0u64;
    let mut max_stall_ms = 0.0f64;
    let mut last = Instant::now();
    let (result, workload_ms) = loop {
        let now = Instant::now();
        let gap_ms = now.duration_since(last).as_secs_f64() * 1000.0;
        max_stall_ms = max_stall_ms.max(gap_ms);
        last = now;
        ticks += 1;
        match rx.try_recv() {
            Ok((result, workload_ms)) => {
                join_worker(worker)?;
                break (result, workload_ms);
            }
            Err(TryRecvError::Empty) => thread::sleep(heartbeat_interval),
            Err(TryRecvError::Disconnected) => {
                join_worker(worker)?;
                return Err(BenchError::Config("UI 心跳测量线程异常退出".to_string()));
            }
        }
    };
    let value = result?;
    let blocked = max_stall_ms > stall_budget_ms;
    let report = UiBlockingReport {
        heartbeat_interval_ms: heartbeat_interval.as_secs_f64() * 1000.0,
        ticks,
        workload_ms,
        max_stall_ms,
        budget_ms: stall_budget_ms,
        blocked,
    };
    Ok((value, report))
}

fn join_worker<T>(worker: thread::JoinHandle<T>) -> BenchResult<()> {
    worker
        .join()
        .map(|_| ())
        .map_err(|_| BenchError::Config("UI 心跳测量后台线程 panic".to_string()))
}

fn poll_next_batch(
    stream: &mut BoxStream<hgis_data::Result<FeatureBatch>>,
) -> BenchResult<Option<FeatureBatch>> {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match stream.as_mut().poll_next(&mut cx) {
        Poll::Ready(Some(Ok(batch))) => Ok(Some(batch)),
        Poll::Ready(Some(Err(error))) => Err(data_err(error)),
        Poll::Ready(None) => Ok(None),
        Poll::Pending => Err(BenchError::Config(
            "GeoPackage 扫描流意外返回 Pending（该实现应同步就绪）".to_string(),
        )),
    }
}

fn extent_from(extent: [f64; 4]) -> BenchResult<Extent> {
    Extent::new(extent[0], extent[1], extent[2], extent[3])
        .map_err(|error| BenchError::Config(format!("无效范围 {extent:?}：{error}")))
}

fn data_err(error: DataError) -> BenchError {
    BenchError::Data(error.to_string())
}

fn sqlite_err(error: rusqlite::Error) -> BenchError {
    BenchError::Data(format!("SQLite：{error}"))
}

/// 确定性合成 GeoPackage（GPB 点几何 + R-tree + 描述文本），返回内容校验和与文件大小。
fn generate_gpkg(path: &Path, config: &GpkgDatasetConfig) -> BenchResult<(String, u64)> {
    let conn = Connection::open(path).map_err(sqlite_err)?;
    conn.execute_batch(
        "PRAGMA journal_mode=OFF;
         PRAGMA synchronous=OFF;
         PRAGMA temp_store=MEMORY;
         PRAGMA locking_mode=EXCLUSIVE;",
    )
    .map_err(sqlite_err)?;
    conn.execute_batch(
        "CREATE TABLE gpkg_spatial_ref_sys (
            srs_name TEXT NOT NULL,
            srs_id INTEGER PRIMARY KEY,
            organization TEXT NOT NULL,
            organization_coordsys_id INTEGER NOT NULL,
            definition TEXT NOT NULL,
            description TEXT
        );
        CREATE TABLE gpkg_contents (
            table_name TEXT PRIMARY KEY,
            data_type TEXT NOT NULL,
            identifier TEXT UNIQUE,
            description TEXT,
            last_change DATETIME,
            min_x DOUBLE,
            min_y DOUBLE,
            max_x DOUBLE,
            max_y DOUBLE,
            srs_id INTEGER
        );
        CREATE TABLE gpkg_geometry_columns (
            table_name TEXT NOT NULL,
            column_name TEXT NOT NULL,
            geometry_type_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL,
            z TINYINT NOT NULL,
            m TINYINT NOT NULL,
            PRIMARY KEY (table_name, column_name)
        );
        INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, 'GEOGCS[\"WGS 84\"]', NULL);
        INSERT INTO gpkg_spatial_ref_sys VALUES ('Undefined', -1, 'NONE', -1, 'undefined', NULL);
        CREATE TABLE points (
            fid INTEGER PRIMARY KEY,
            geom POINT,
            name TEXT,
            category TEXT,
            value REAL,
            description TEXT
        );
        CREATE VIRTUAL TABLE rtree_points_geom USING rtree(id, minx, maxx, miny, maxy);
        INSERT INTO gpkg_geometry_columns (table_name, column_name, geometry_type_name, srs_id, z, m)
            VALUES ('points', 'geom', 'POINT', 4326, 0, 0);",
    )
    .map_err(sqlite_err)?;
    let [min_x, min_y, max_x, max_y] = config.extent;
    conn.execute(
        "INSERT INTO gpkg_contents (table_name, data_type, identifier, description, last_change, min_x, min_y, max_x, max_y, srs_id)
         VALUES ('points', 'features', 'points', NULL, '2026-01-01T00:00:00Z', ?1, ?2, ?3, ?4, 4326)",
        params![min_x, min_y, max_x, max_y],
    )
    .map_err(sqlite_err)?;

    let width = max_x - min_x;
    let height = max_y - min_y;
    let pattern =
        b"hgis-gpkg-bench-0123456789-abcdefghijklmnopqrstuvwxyz-ABCDEFGHIJKLMNOPQRSTUVWXYZ-";
    let mut rng = SplitMix64::new(config.seed);
    let mut hash = FNV_OFFSET_BASIS;
    fnv1a_update(&mut hash, &config.seed.to_le_bytes());
    fnv1a_update(&mut hash, &(config.feature_count as u64).to_le_bytes());
    fnv1a_update(&mut hash, &(config.text_bytes as u64).to_le_bytes());
    for value in config.extent {
        fnv1a_update(&mut hash, &value.to_bits().to_le_bytes());
    }

    conn.execute_batch("BEGIN;").map_err(sqlite_err)?;
    {
        let mut insert = conn
            .prepare(
                "INSERT INTO points (fid, geom, name, category, value, description)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(sqlite_err)?;
        let mut insert_rtree = conn
            .prepare(
                "INSERT INTO rtree_points_geom (id, minx, maxx, miny, maxy)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(sqlite_err)?;
        let mut geom = Vec::with_capacity(96);
        let mut name = String::with_capacity(24);
        let mut description = String::with_capacity(config.text_bytes);
        for index in 0..config.feature_count {
            let fid = index as i64 + 1;
            let x = min_x + rng.next_unit() * width;
            let y = min_y + rng.next_unit() * height;
            let category_index = index % CATEGORIES.len();
            let category = CATEGORIES[category_index];
            let value = (fid % 10_000) as f64 / 100.0 + 0.001 * (index % 7) as f64;

            name.clear();
            write!(&mut name, "feature-{fid:08}").expect("写入内存字符串失败");
            description.clear();
            write!(&mut description, "row-{fid:08}-").expect("写入内存字符串失败");
            let mut offset = (index * 17) % pattern.len();
            while description.len() < config.text_bytes {
                let chunk_len = (config.text_bytes - description.len()).min(pattern.len() - offset);
                let chunk = std::str::from_utf8(&pattern[offset..offset + chunk_len])
                    .expect("模式串为 ASCII");
                description.push_str(chunk);
                offset = (offset + chunk_len) % pattern.len();
            }

            encode_gpb_point(&mut geom, x, y, 4326);
            fnv1a_update(&mut hash, &fid.to_le_bytes());
            fnv1a_update(&mut hash, &x.to_bits().to_le_bytes());
            fnv1a_update(&mut hash, &y.to_bits().to_le_bytes());
            fnv1a_update(&mut hash, &[category_index as u8]);
            fnv1a_update(&mut hash, &value.to_bits().to_le_bytes());
            fnv1a_update(&mut hash, description.as_bytes());

            insert
                .execute(params![
                    fid,
                    geom.as_slice(),
                    name.as_str(),
                    category,
                    value,
                    description.as_str()
                ])
                .map_err(sqlite_err)?;
            insert_rtree
                .execute(params![fid, x, x, y, y])
                .map_err(sqlite_err)?;
        }
    }
    conn.execute_batch("COMMIT;").map_err(sqlite_err)?;
    drop(conn);
    let size_bytes = fs::metadata(path)
        .map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    Ok((format!("{hash:016x}"), size_bytes))
}

fn encode_gpb_point(out: &mut Vec<u8>, x: f64, y: f64, srs_id: i32) {
    out.clear();
    out.extend_from_slice(b"GP");
    out.push(0);
    out.push(0x03);
    out.extend_from_slice(&srs_id.to_le_bytes());
    for value in [x, x, y, y] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.push(1);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

#[cfg(test)]
mod tests;
