//! GeoJSON 流式数据提供者（[`GeoJsonProvider`]）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hgis_geom::Extent;

use crate::error::Result;
use crate::geojson::reader::{GeoJsonLayout, GeoJsonRowSource, open_reader};
use crate::geojson::{GeoJsonOptions, layout_of};
use crate::model::Schema;
use crate::provider::filter::ScanFilter;
use crate::provider::streaming::{
    RowSource, StatsSink, StreamScanPlan, StreamScanStats, plan_stream, read_stats, scan_stream,
};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, ScanRequest};

/// GeoJSON 流式数据提供者。
///
/// 打开时只抽样读取前 N 个要素推断 Schema（不保留要素内容）；每次 [`DataProvider::scan`]
/// 重新打开文件按需逐要素读取，内存占用受批次大小约束。`extent` 与 `row_count` 在流式模式下
/// 返回 `None`（不预扫描整个文件）。
#[derive(Debug, Clone)]
pub struct GeoJsonProvider {
    path: PathBuf,
    layout: GeoJsonLayout,
    stats: StatsSink,
}

impl GeoJsonProvider {
    /// 以默认选项打开。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, &GeoJsonOptions::default())
    }

    /// 以指定选项打开（抽样推断 Schema）。
    pub fn open_with(path: impl AsRef<Path>, options: &GeoJsonOptions) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let layout = layout_of(&path, options)?;
        Ok(Self {
            path,
            layout,
            stats: Arc::new(Mutex::new(None)),
        })
    }

    /// 数据源路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 推断时的抽样要素数量。
    pub fn sampled_features(&self) -> usize {
        self.layout.sampled_features
    }

    /// Schema 推断阶段的警告（字段重命名、混合几何类型等）。
    pub fn schema_warnings(&self) -> &[String] {
        &self.layout.warnings
    }

    /// 计算扫描计划（同时校验过滤条件）。
    pub fn plan(&self, filter: &ScanFilter) -> Result<StreamScanPlan> {
        plan_stream(&self.layout.schema, filter)
    }

    /// 最近一次扫描的统计（未扫描时为 `None`）。
    pub fn last_stats(&self) -> Option<StreamScanStats> {
        read_stats(&self.stats)
    }
}

impl DataProvider for GeoJsonProvider {
    fn schema(&self) -> &Schema {
        &self.layout.schema
    }

    fn extent(&self) -> Option<Extent> {
        None
    }

    fn crs(&self) -> Option<&str> {
        self.layout.crs.as_deref()
    }

    fn row_count(&self) -> Option<u64> {
        None
    }

    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>> {
        let schema = self.layout.schema.clone();
        let layout = self.layout.clone();
        let path = self.path.clone();
        let crs = self.layout.crs.clone();
        let stats = Arc::clone(&self.stats);
        scan_stream(schema, request, crs, stats, move || {
            let reader = open_reader(&path)?;
            let source = GeoJsonRowSource::new(reader, layout);
            Ok(Box::new(source) as Box<dyn RowSource>)
        })
    }
}
