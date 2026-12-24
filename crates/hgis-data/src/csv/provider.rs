//! CSV 流式数据提供者（[`CsvProvider`]）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hgis_geom::Extent;

use crate::csv::reader::{CsvLayout, CsvRowSource};
use crate::csv::{CsvEncoding, CsvOptions, layout_of};
use crate::error::Result;
use crate::model::Schema;
use crate::provider::filter::ScanFilter;
use crate::provider::streaming::{
    RowSource, StatsSink, StreamScanPlan, StreamScanStats, plan_stream, read_stats, scan_stream,
};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, ScanRequest};

/// CSV 流式数据提供者。
///
/// 打开时只读取表头并抽样前 N 行推断 Schema；每次 [`DataProvider::scan`] 重新打开文件
/// 按需逐行读取，内存占用受批次大小约束。CSV 不含几何：`extent` 为 `None`，`crs` 为 `None`，
/// 几何类型固定为 `Point` 且所有行几何为空值。
#[derive(Debug, Clone)]
pub struct CsvProvider {
    path: PathBuf,
    layout: CsvLayout,
    stats: StatsSink,
}

impl CsvProvider {
    /// 以默认选项打开。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, &CsvOptions::default())
    }

    /// 以指定选项打开（推断 Schema 与读取参数）。
    pub fn open_with(path: impl AsRef<Path>, options: &CsvOptions) -> Result<Self> {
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

    /// 实际使用的分隔符字节。
    pub fn delimiter(&self) -> u8 {
        self.layout.delimiter
    }

    /// 首行是否为表头。
    pub fn has_header(&self) -> bool {
        self.layout.has_header
    }

    /// 实际使用的文本编码。
    pub fn encoding(&self) -> CsvEncoding {
        self.layout.encoding
    }

    /// 类型推断抽样的数据行数。
    pub fn sampled_rows(&self) -> usize {
        self.layout.sampled_rows
    }

    /// Schema 推断阶段的警告（表头重命名、编码替换等）。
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

impl DataProvider for CsvProvider {
    fn schema(&self) -> &Schema {
        &self.layout.schema
    }

    fn extent(&self) -> Option<Extent> {
        None
    }

    fn crs(&self) -> Option<&str> {
        None
    }

    fn row_count(&self) -> Option<u64> {
        None
    }

    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>> {
        let schema = self.layout.schema.clone();
        let delimiter = self.layout.delimiter;
        let has_header = self.layout.has_header;
        let encoding = self.layout.encoding;
        let path = self.path.clone();
        let stats = Arc::clone(&self.stats);
        let scan_schema = schema.clone();
        scan_stream(schema, request, None, stats, move || {
            let source = CsvRowSource::open(&path, scan_schema, delimiter, has_header, encoding)?;
            Ok(Box::new(source) as Box<dyn RowSource>)
        })
    }
}
