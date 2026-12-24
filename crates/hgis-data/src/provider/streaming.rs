//! 流式文件数据源的通用扫描内核（供 GeoJSON / CSV 等逐行解析的 Provider 复用）。
//!
//! 语义与 [`InMemoryProvider`](crate::provider::InMemoryProvider) 一致：
//! - bbox 按几何外包矩形相交过滤（空值/空几何不匹配）；
//! - 属性谓词在 Rust 侧按相同空值语义求值；
//! - 字段裁剪只输出请求的属性列（按请求顺序），几何与要素 ID 始终保留；
//! - limit 在过滤后生效，达到上限即停止读取源；
//! - 取消（扫描前 / 批次间 / 逐行读取中）返回 `Err(DataError::Cancelled)` 并结束；
//! - 进度回调：每产出一批 `finished = false`，结束/取消/出错时 `finished = true`；
//! - 源按需逐行读取，内存占用受批次大小约束（大文件流式读取内存平稳）。

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_core::Stream;
use hgis_core::CancellationToken;
use hgis_geom::Geometry;

use crate::error::{DataError, Result};
use crate::model::{Feature, FeatureCollection, FeatureCollectionBuilder, Scalar, Schema};
use crate::provider::filter::ScanFilter;
use crate::provider::progress::{ProgressCallback, ScanProgress};
use crate::provider::{BoxStream, FeatureBatch, OnceStream, ScanRequest};

/// 流式扫描计划（与过滤条件下推相关的能力描述）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamScanPlan {
    /// 是否带 bbox 过滤（逐行判断几何外包矩形）。
    pub bbox_filter: bool,
    /// 是否带属性谓词（逐行求值）。
    pub predicate_filter: bool,
    /// 是否请求字段裁剪。
    pub field_pruning: bool,
    /// 输出属性列数量（未裁剪时为源字段数）。
    pub projected_fields: usize,
    /// 行数上限（过滤后生效）。
    pub limit: Option<usize>,
}

/// 一次流式扫描的实际统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamScanStats {
    /// 从源读取的行数。
    pub rows_scanned: u64,
    /// 通过 bbox 与属性谓词的行数。
    pub rows_matched: u64,
    /// 实际产出的行数（受 limit 约束）。
    pub rows_emitted: u64,
    /// 产出的批次数。
    pub batches_emitted: u64,
    /// 几何解析失败或与图层几何类型不兼容的行数。
    pub invalid_geometries: u64,
    /// 属性值无法按推断类型解析而被置空的行数。
    pub lossy_rows: u64,
    /// 是否被取消。
    pub cancelled: bool,
}

/// 共享的统计槽（Provider 的 `last_stats` 读取）。
pub(crate) type StatsSink = Arc<Mutex<Option<StreamScanStats>>>;

/// 流式行源产出的一行（尚未裁剪）。
#[derive(Debug, Clone)]
pub(crate) struct Row {
    /// 要素 ID（缺省时由集合构建器按行号填充）。
    pub fid: Option<i64>,
    /// 已归一化到源 Schema 几何类型的几何。
    pub geometry: Option<Geometry>,
    /// 与源 Schema 字段一一对应的属性值。
    pub attributes: Vec<Scalar>,
    /// 几何解析失败或类型不兼容被置空。
    pub invalid_geometry: bool,
    /// 存在属性值无法按推断类型解析而被置空。
    pub lossy: bool,
}

impl Row {
    /// 构造无损失标记的行。
    pub(crate) fn new(
        fid: Option<i64>,
        geometry: Option<Geometry>,
        attributes: Vec<Scalar>,
    ) -> Self {
        Self {
            fid,
            geometry,
            attributes,
            invalid_geometry: false,
            lossy: false,
        }
    }
}

/// 流式行源：同步逐行拉取，供扫描与整层读取复用。
pub(crate) trait RowSource: Send {
    /// 读取下一行；源结束返回 `None`。
    fn next_row(&mut self) -> Option<Result<Row>>;

    /// 取走累计的读取警告（整层读取用；扫描时忽略）。
    fn take_warnings(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// 计算流式扫描计划（同时校验过滤条件）。
pub(crate) fn plan_stream(schema: &Schema, filter: &ScanFilter) -> Result<StreamScanPlan> {
    filter.validate(schema)?;
    let projected = filter.project_schema(schema)?;
    Ok(StreamScanPlan {
        bbox_filter: filter.bbox().is_some(),
        predicate_filter: filter.predicate().is_some(),
        field_pruning: filter.fields().is_some(),
        projected_fields: projected.fields().len(),
        limit: filter.limit(),
    })
}

/// 将行源的全部行收集为要素集合（整层读取）。
pub(crate) fn collect_rows(
    source: &mut dyn RowSource,
    schema: &Schema,
    crs: Option<&str>,
) -> Result<FeatureCollection> {
    let mut builder = FeatureCollectionBuilder::new(schema.clone())?.with_fids();
    if let Some(crs) = crs {
        builder = builder.with_crs(crs.to_string());
    }
    while let Some(row) = source.next_row() {
        let row = row?;
        builder.push_feature(&Feature {
            fid: row.fid,
            geometry: row.geometry,
            attributes: row.attributes,
        })?;
    }
    builder.finish()
}

/// 创建流式扫描流（校验请求、投影字段、打开行源；校验失败返回单个错误流）。
pub(crate) fn scan_stream(
    schema: Schema,
    request: ScanRequest,
    crs: Option<String>,
    stats: StatsSink,
    open_source: impl FnOnce() -> Result<Box<dyn RowSource>>,
) -> BoxStream<Result<FeatureBatch>> {
    set_stats(&stats, None);
    if let Err(err) = request.validate(&schema) {
        set_stats(&stats, Some(StreamScanStats::default()));
        return Box::pin(OnceStream::new(Err(err)));
    }
    let output_schema = match request.filter().project_schema(&schema) {
        Ok(projected) => projected,
        Err(err) => {
            set_stats(&stats, Some(StreamScanStats::default()));
            return Box::pin(OnceStream::new(Err(err)));
        }
    };
    let field_indices = request.filter().fields().map(|names| {
        names
            .iter()
            .map(|name| {
                schema
                    .field_index(name)
                    .expect("过滤条件已校验，字段必然存在")
            })
            .collect::<Vec<_>>()
    });
    let source = match open_source() {
        Ok(source) => source,
        Err(err) => {
            set_stats(&stats, Some(StreamScanStats::default()));
            return Box::pin(OnceStream::new(Err(err)));
        }
    };
    let state = StreamingScan {
        source,
        schema,
        output_schema,
        field_indices,
        filter: request.filter().clone(),
        cancel: request.cancel().clone(),
        progress: request.progress().cloned(),
        batch_size: request.batch_size(),
        crs,
        stats,
        rows_scanned: 0,
        rows_matched: 0,
        rows_emitted: 0,
        batches: 0,
        invalid_geometries: 0,
        lossy_rows: 0,
        cancelled: false,
        exhausted: false,
        done: false,
    };
    Box::pin(state)
}

pub(crate) fn set_stats(stats: &StatsSink, value: Option<StreamScanStats>) {
    let mut guard = stats.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = value;
}

pub(crate) fn read_stats(stats: &StatsSink) -> Option<StreamScanStats> {
    *stats.lock().unwrap_or_else(PoisonError::into_inner)
}

struct StreamingScan {
    source: Box<dyn RowSource>,
    schema: Schema,
    output_schema: Schema,
    field_indices: Option<Vec<usize>>,
    filter: ScanFilter,
    cancel: CancellationToken,
    progress: Option<ProgressCallback>,
    batch_size: usize,
    crs: Option<String>,
    stats: StatsSink,
    rows_scanned: u64,
    rows_matched: u64,
    rows_emitted: u64,
    batches: u64,
    invalid_geometries: u64,
    lossy_rows: u64,
    cancelled: bool,
    exhausted: bool,
    done: bool,
}

impl StreamingScan {
    fn report_progress(&self, finished: bool) {
        if let Some(callback) = &self.progress {
            callback(&ScanProgress {
                rows_scanned: self.rows_scanned,
                rows_matched: self.rows_matched,
                rows_emitted: self.rows_emitted,
                batches_emitted: self.batches,
                total_rows: None,
                finished,
            });
        }
    }

    fn finish(&mut self) {
        self.done = true;
        self.report_progress(true);
        set_stats(
            &self.stats,
            Some(StreamScanStats {
                rows_scanned: self.rows_scanned,
                rows_matched: self.rows_matched,
                rows_emitted: self.rows_emitted,
                batches_emitted: self.batches,
                invalid_geometries: self.invalid_geometries,
                lossy_rows: self.lossy_rows,
                cancelled: self.cancelled,
            }),
        );
    }

    fn cancel_now(&mut self) -> Poll<Option<Result<FeatureBatch>>> {
        self.cancelled = true;
        self.finish();
        Poll::Ready(Some(Err(DataError::Cancelled)))
    }

    fn row_matches(&self, row: &Row) -> bool {
        if let Some(bbox) = self.filter.bbox() {
            let Some(geometry) = &row.geometry else {
                return false;
            };
            let Some(geometry_bbox) = geometry.bbox() else {
                return false;
            };
            if !geometry_bbox.intersects(&bbox) {
                return false;
            }
        }
        if let Some(predicate) = self.filter.predicate()
            && !predicate.matches_attributes(&self.schema, &row.attributes)
        {
            return false;
        }
        true
    }

    fn project_attributes(&self, attributes: Vec<Scalar>) -> Vec<Scalar> {
        match &self.field_indices {
            None => attributes,
            Some(indices) => indices
                .iter()
                .map(|&index| attributes.get(index).cloned().unwrap_or(Scalar::Null))
                .collect(),
        }
    }
}

impl Stream for StreamingScan {
    type Item = Result<FeatureBatch>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if this.cancel.is_cancelled() {
            return this.cancel_now();
        }
        if this.filter.limit() == Some(0) {
            this.finish();
            return Poll::Ready(None);
        }
        let max_rows = match this.filter.limit() {
            Some(limit) => limit
                .saturating_sub(this.rows_emitted as usize)
                .min(this.batch_size),
            None => this.batch_size,
        };
        if max_rows == 0 {
            this.finish();
            return Poll::Ready(None);
        }

        let mut builder = match FeatureCollectionBuilder::new(this.output_schema.clone()) {
            Ok(builder) => builder.with_fids(),
            Err(err) => {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        };
        if let Some(crs) = &this.crs {
            builder = builder.with_crs(crs.clone());
        }

        while builder.len() < max_rows {
            if this.cancel.is_cancelled() {
                return this.cancel_now();
            }
            if this.exhausted {
                break;
            }
            let next = match this.source.next_row() {
                None => {
                    this.exhausted = true;
                    break;
                }
                Some(Err(err)) => {
                    this.finish();
                    return Poll::Ready(Some(Err(err)));
                }
                Some(Ok(row)) => row,
            };
            this.rows_scanned += 1;
            if next.invalid_geometry {
                this.invalid_geometries += 1;
            }
            if next.lossy {
                this.lossy_rows += 1;
            }
            if !this.row_matches(&next) {
                continue;
            }
            this.rows_matched += 1;
            let attributes = this.project_attributes(next.attributes);
            if let Err(err) = builder.push_feature(&Feature {
                fid: next.fid,
                geometry: next.geometry,
                attributes,
            }) {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        }

        if builder.is_empty() {
            this.finish();
            return Poll::Ready(None);
        }
        let collection = match builder.finish() {
            Ok(collection) => collection,
            Err(err) => {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        };
        let batch_index = this.batches;
        this.batches += 1;
        let batch_len = collection.len();
        this.rows_emitted += batch_len as u64;
        let terminal = this.exhausted
            || this
                .filter
                .limit()
                .is_some_and(|limit| this.rows_emitted >= limit as u64);
        let batch = FeatureBatch::new(batch_index, collection, this.rows_scanned, None);
        if terminal {
            this.finish();
        } else {
            this.report_progress(false);
        }
        Poll::Ready(Some(Ok(batch)))
    }
}
