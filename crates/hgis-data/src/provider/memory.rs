//! 内存数据提供者（[`InMemoryProvider`]）：以 [`FeatureCollection`] 为数据源，
//! 作为过滤下推、取消、进度等扫描语义的参考实现与测试基线。

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_core::Stream;
use hgis_core::CancellationToken;
use hgis_geom::Extent;

use crate::error::{DataError, Result};
use crate::model::{ColumnBuilder, FeatureCollection, GeometryArrayBuilder, Int64Array, Schema};
use crate::provider::filter::ScanFilter;
use crate::provider::progress::{ProgressCallback, ScanProgress};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, OnceStream, ScanRequest};

/// 下推计划：描述一次扫描将如何使用过滤条件下推（可通过 [`InMemoryProvider::plan`] 预先查看）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushdownPlan {
    /// bbox 与数据范围不相交，整次扫描直接剪枝（不检查任何行）。
    pub extent_pruned: bool,
    /// 逐行应用 bbox 过滤。
    pub bbox_filter: bool,
    /// 逐行应用属性谓词。
    pub predicate_filter: bool,
    /// 是否请求了字段裁剪。
    pub field_pruning: bool,
    /// 输出属性列数量（未裁剪时为源字段数）。
    pub projected_fields: usize,
    /// 请求的行数上限（含 0）。
    pub limit: Option<usize>,
}

/// 一次扫描的实际统计（扫描结束后可通过 [`InMemoryProvider::last_stats`] 读取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanStats {
    /// 实际检查的源行数。
    pub rows_examined: u64,
    /// 匹配过滤条件的行数。
    pub rows_matched: u64,
    /// 实际产出的行数（受 limit 约束）。
    pub rows_emitted: u64,
    /// 产出的批次数。
    pub batches_emitted: u64,
    /// 输出属性列数量。
    pub fields_projected: usize,
    /// 是否因 bbox 与数据范围不相交而整体剪枝。
    pub extent_pruned: bool,
    /// 是否被取消。
    pub cancelled: bool,
}

/// 内存数据提供者：对 [`FeatureCollection`] 实现 [`DataProvider`]。
///
/// 过滤下推行为：
/// - bbox：先与数据整体范围比较，若不相交则直接剪枝（0 行检查）；否则逐行比较几何外包矩形；
/// - 属性谓词：逐行求值；
/// - 字段裁剪：只物化请求的属性列（按请求顺序），几何列、要素 ID 与 CRS 始终保留；
/// - limit：在过滤之后生效，匹配行数达到上限即停止扫描。
///
/// 每次扫描结束后（正常结束、取消或出错）把实际统计写入共享状态，可通过 [`Self::last_stats`] 读取。
#[derive(Debug, Clone)]
pub struct InMemoryProvider {
    collection: Arc<FeatureCollection>,
    extent: Option<Extent>,
    stats: Arc<Mutex<Option<ScanStats>>>,
}

impl InMemoryProvider {
    /// 由要素集合构造（接管所有权）。
    pub fn new(collection: FeatureCollection) -> Self {
        Self::from_shared(Arc::new(collection))
    }

    /// 由共享要素集合构造（零拷贝复用）。
    pub fn from_shared(collection: Arc<FeatureCollection>) -> Self {
        let extent = collection.extent();
        Self {
            collection,
            extent,
            stats: Arc::new(Mutex::new(None)),
        }
    }

    /// 底层要素集合。
    pub fn collection(&self) -> &FeatureCollection {
        &self.collection
    }

    /// 计算下推计划（同时校验过滤条件）。
    pub fn plan(&self, filter: &ScanFilter) -> Result<PushdownPlan> {
        let schema = self.collection.schema();
        filter.validate(schema)?;
        let extent_pruned = match filter.bbox() {
            Some(bbox) => match self.extent {
                Some(extent) => !extent.intersects(&bbox),
                None => true,
            },
            None => false,
        };
        let projected = filter.project_schema(schema)?;
        Ok(PushdownPlan {
            extent_pruned,
            bbox_filter: filter.bbox().is_some(),
            predicate_filter: filter.predicate().is_some(),
            field_pruning: filter.fields().is_some(),
            projected_fields: projected.fields().len(),
            limit: filter.limit(),
        })
    }

    /// 最近一次扫描的实际统计（尚未扫描时为 `None`）。
    pub fn last_stats(&self) -> Option<ScanStats> {
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_stats(&self, stats: Option<ScanStats>) {
        let mut guard = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = stats;
    }
}

impl DataProvider for InMemoryProvider {
    fn schema(&self) -> &Schema {
        self.collection.schema()
    }

    fn extent(&self) -> Option<Extent> {
        self.extent
    }

    fn crs(&self) -> Option<&str> {
        self.collection.crs()
    }

    fn row_count(&self) -> Option<u64> {
        Some(self.collection.len() as u64)
    }

    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>> {
        self.set_stats(None);
        let schema = self.collection.schema();
        if let Err(err) = request.validate(schema) {
            self.set_stats(Some(ScanStats::default()));
            return Box::pin(OnceStream::new(Err(err)));
        }
        let plan = match self.plan(request.filter()) {
            Ok(plan) => plan,
            Err(err) => {
                self.set_stats(Some(ScanStats::default()));
                return Box::pin(OnceStream::new(Err(err)));
            }
        };
        let projected_schema = match request.filter().project_schema(schema) {
            Ok(projected) => projected,
            Err(err) => {
                self.set_stats(Some(ScanStats::default()));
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
                .collect()
        });
        let state = MemoryScanStream {
            provider: self.clone(),
            filter: request.filter().clone(),
            schema: projected_schema,
            field_indices,
            cancel: request.cancel().clone(),
            progress: request.progress().cloned(),
            batch_size: request.batch_size(),
            total_rows: Some(self.collection.len() as u64),
            next_row: 0,
            rows_examined: 0,
            rows_matched: 0,
            rows_emitted: 0,
            batches: 0,
            extent_pruned: plan.extent_pruned,
            limit: plan.limit,
            cancelled: false,
            done: false,
        };
        Box::pin(state)
    }
}

struct MemoryScanStream {
    provider: InMemoryProvider,
    filter: ScanFilter,
    schema: Schema,
    field_indices: Option<Vec<usize>>,
    cancel: CancellationToken,
    progress: Option<ProgressCallback>,
    batch_size: usize,
    total_rows: Option<u64>,
    next_row: usize,
    rows_examined: u64,
    rows_matched: u64,
    rows_emitted: u64,
    batches: u64,
    extent_pruned: bool,
    limit: Option<usize>,
    cancelled: bool,
    done: bool,
}

impl MemoryScanStream {
    fn report_progress(&self, finished: bool) {
        if let Some(callback) = &self.progress {
            callback(&ScanProgress {
                rows_scanned: self.rows_examined,
                rows_matched: self.rows_matched,
                rows_emitted: self.rows_emitted,
                batches_emitted: self.batches,
                total_rows: self.total_rows,
                finished,
            });
        }
    }

    /// 结束扫描：记录统计并回调最终进度。
    fn finish(&mut self) {
        self.done = true;
        self.report_progress(true);
        self.provider.set_stats(Some(ScanStats {
            rows_examined: self.rows_examined,
            rows_matched: self.rows_matched,
            rows_emitted: self.rows_emitted,
            batches_emitted: self.batches,
            fields_projected: self.schema.fields().len(),
            extent_pruned: self.extent_pruned,
            cancelled: self.cancelled,
        }));
    }

    fn build_batch(
        &self,
        collection: &FeatureCollection,
        indices: &[usize],
    ) -> Result<FeatureCollection> {
        match &self.field_indices {
            None => collection.take(indices),
            Some(field_indices) => {
                take_projected(collection, indices, self.schema.clone(), field_indices)
            }
        }
    }
}

impl Stream for MemoryScanStream {
    type Item = Result<FeatureBatch>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if this.cancel.is_cancelled() {
            this.cancelled = true;
            this.finish();
            return Poll::Ready(Some(Err(DataError::Cancelled)));
        }
        let collection = Arc::clone(&this.provider.collection);
        let len = collection.len();
        if this.extent_pruned || this.limit == Some(0) || this.next_row >= len {
            this.finish();
            return Poll::Ready(None);
        }

        let remaining_limit = match this.limit {
            Some(limit) => limit.saturating_sub(this.rows_emitted as usize),
            None => usize::MAX,
        };
        let max_rows = remaining_limit.min(this.batch_size);
        if max_rows == 0 {
            this.finish();
            return Poll::Ready(None);
        }

        let mut indices: Vec<usize> = Vec::with_capacity(max_rows.min(len - this.next_row));
        while this.next_row < len && indices.len() < max_rows {
            if this.cancel.is_cancelled() {
                this.cancelled = true;
                this.finish();
                return Poll::Ready(Some(Err(DataError::Cancelled)));
            }
            let index = this.next_row;
            this.next_row += 1;
            this.rows_examined += 1;
            if row_matches(&collection, index, &this.filter) {
                this.rows_matched += 1;
                indices.push(index);
            }
        }

        if indices.is_empty() {
            this.finish();
            return Poll::Ready(None);
        }

        let batch_collection = match this.build_batch(&collection, &indices) {
            Ok(collection) => collection,
            Err(err) => {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        };
        let batch_index = this.batches;
        this.batches += 1;
        this.rows_emitted += indices.len() as u64;
        let terminal = this.next_row >= len
            || this
                .limit
                .is_some_and(|limit| this.rows_emitted >= limit as u64);
        let batch = FeatureBatch::new(
            batch_index,
            batch_collection,
            this.rows_examined,
            this.total_rows,
        );
        if terminal {
            this.finish();
        } else {
            this.report_progress(false);
        }
        Poll::Ready(Some(Ok(batch)))
    }
}

/// 逐行判断是否匹配过滤条件（bbox 按几何外包矩形相交，谓词按属性求值）。
fn row_matches(collection: &FeatureCollection, index: usize, filter: &ScanFilter) -> bool {
    if let Some(bbox) = filter.bbox() {
        let Some(geometry) = collection.geometry().get(index) else {
            return false;
        };
        let Some(geometry_bbox) = geometry.bbox() else {
            return false;
        };
        if !geometry_bbox.intersects(&bbox) {
            return false;
        }
    }
    if let Some(predicate) = filter.predicate() {
        let Some(row) = collection.row(index) else {
            return false;
        };
        if !predicate.matches(&row) {
            return false;
        }
    }
    true
}

/// 按行下标提取子集，同时只物化指定的属性列（列裁剪下推）。
fn take_projected(
    source: &FeatureCollection,
    indices: &[usize],
    schema: Schema,
    field_indices: &[usize],
) -> Result<FeatureCollection> {
    let mut geometry_builder = GeometryArrayBuilder::new_with_dim(
        source.geometry().geometry_type(),
        source.geometry().dim(),
    );
    let source_fields = source.schema().fields();
    let mut column_builders: Vec<ColumnBuilder> = field_indices
        .iter()
        .map(|&index| ColumnBuilder::new(source_fields[index].data_type()))
        .collect();
    let mut fids = source.fids().map(|_| Vec::with_capacity(indices.len()));
    for &index in indices {
        match source.geometry().get(index) {
            Some(geometry) => geometry_builder.push(&geometry)?,
            None => geometry_builder.push_null(),
        }
        for (builder, &column_index) in column_builders.iter_mut().zip(field_indices) {
            builder.push(&source.columns()[column_index].scalar(index))?;
        }
        if let (Some(target), Some(source_fids)) = (fids.as_mut(), source.fids()) {
            target.push(source_fids.get(index).unwrap_or(0));
        }
    }
    let geometry = geometry_builder.finish()?;
    let columns = column_builders
        .into_iter()
        .map(ColumnBuilder::finish)
        .collect::<Result<Vec<_>>>()?;
    let mut result = FeatureCollection::new(schema, geometry, columns)?;
    if let Some(fids) = fids {
        result = result.with_fids(Int64Array::from_values(fids))?;
    }
    if let Some(crs) = source.crs() {
        result = result.with_crs(crs.to_string());
    }
    Ok(result)
}
