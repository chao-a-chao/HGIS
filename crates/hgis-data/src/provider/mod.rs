//! 数据提供者抽象（[`DataProvider`]）与扫描接口。
//!
//! 统一约定：
//! - [`DataProvider::scan`] 接收 [`ScanRequest`]（过滤条件 + 取消令牌 + 批次大小 + 进度回调），
//!   返回惰性的异步批次流 [`BoxStream`]；每次 `poll_next` 最多产出一个 [`FeatureBatch`]；
//! - 过滤条件下推：外包框（bbox）、属性谓词（[`Predicate`]）、字段裁剪（`fields`）、行数上限（`limit`）；
//! - 取消：每个批次开始前检查 [`CancellationToken`]，已取消时流产出 `Err(DataError::Cancelled)` 并结束；
//! - 进度：每产出一批回调一次 `finished = false`，扫描结束（含取消、空结果、出错）时回调一次 `finished = true`；
//! - 校验失败（非法过滤条件、批次大小为 0）时，流只产出一个 `Err` 并结束。

pub mod filter;
pub mod memory;
pub mod progress;
pub(crate) mod streaming;
#[cfg(test)]
mod tests;

pub use filter::{CompareOp, Predicate, ScanFilter};
pub use memory::{InMemoryProvider, PushdownPlan, ScanStats};
pub use progress::{ProgressCallback, ScanProgress, progress_callback};
pub use streaming::{StreamScanPlan, StreamScanStats};

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use hgis_core::CancellationToken;
use hgis_geom::Extent;

use crate::error::{DataError, Result};
use crate::model::{FeatureCollection, Schema};

/// 异步批次流类型别名。
pub type BoxStream<T> = Pin<Box<dyn Stream<Item = T> + Send + 'static>>;

/// 默认批次行数。
pub const DEFAULT_BATCH_SIZE: usize = 65_536;

/// 扫描结果批次：一个携带若干行的 [`FeatureCollection`]。
#[derive(Debug, Clone)]
pub struct FeatureBatch {
    index: u64,
    collection: FeatureCollection,
    rows_scanned: u64,
    total_rows: Option<u64>,
}

impl FeatureBatch {
    /// 构造批次。
    pub fn new(
        index: u64,
        collection: FeatureCollection,
        rows_scanned: u64,
        total_rows: Option<u64>,
    ) -> Self {
        Self {
            index,
            collection,
            rows_scanned,
            total_rows,
        }
    }

    /// 批次序号（0 基递增）。
    pub fn index(&self) -> u64 {
        self.index
    }

    /// 批次内的要素集合（已应用字段裁剪与过滤）。
    pub fn collection(&self) -> &FeatureCollection {
        &self.collection
    }

    /// 取出批次内的要素集合。
    pub fn into_collection(self) -> FeatureCollection {
        self.collection
    }

    /// 批次行数。
    pub fn len(&self) -> usize {
        self.collection.len()
    }

    /// 批次是否为空。
    pub fn is_empty(&self) -> bool {
        self.collection.is_empty()
    }

    /// 产出该批次时已检查的源行数。
    pub fn rows_scanned(&self) -> u64 {
        self.rows_scanned
    }

    /// 源数据总行数（未知时为 `None`）。
    pub fn total_rows(&self) -> Option<u64> {
        self.total_rows
    }
}

/// 扫描请求：过滤条件、取消令牌、批次大小与进度回调。
#[derive(Clone)]
pub struct ScanRequest {
    filter: ScanFilter,
    cancel: CancellationToken,
    batch_size: usize,
    progress: Option<ProgressCallback>,
}

impl ScanRequest {
    /// 以默认选项（未取消令牌、[`DEFAULT_BATCH_SIZE`] 批次、无进度回调）构造扫描请求。
    pub fn new(filter: ScanFilter) -> Self {
        Self {
            filter,
            cancel: CancellationToken::new(),
            batch_size: DEFAULT_BATCH_SIZE,
            progress: None,
        }
    }

    /// 过滤条件。
    pub fn filter(&self) -> &ScanFilter {
        &self.filter
    }

    /// 取消令牌。
    pub fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }

    /// 每批最多行数。
    pub fn batch_size(&self) -> usize {
        self.batch_size
    }

    /// 进度回调。
    pub fn progress(&self) -> Option<&ProgressCallback> {
        self.progress.as_ref()
    }

    /// 设置取消令牌。
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// 设置每批最多行数（必须大于 0，否则 [`ScanRequest::validate`] 返回 [`DataError::InvalidRequest`]）。
    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }

    /// 设置进度回调（闭包）。
    pub fn with_progress<F>(mut self, callback: F) -> Self
    where
        F: Fn(&ScanProgress) + Send + Sync + 'static,
    {
        self.progress = Some(progress_callback(callback));
        self
    }

    /// 设置进度回调（共享回调）。
    pub fn with_progress_callback(mut self, callback: ProgressCallback) -> Self {
        self.progress = Some(callback);
        self
    }

    /// 校验请求（批次大小与过滤条件）。
    pub fn validate(&self, schema: &Schema) -> Result<()> {
        if self.batch_size == 0 {
            return Err(DataError::InvalidRequest("批次大小必须大于 0".to_string()));
        }
        self.filter.validate(schema)
    }
}

impl std::fmt::Debug for ScanRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanRequest")
            .field("filter", &self.filter)
            .field("cancel", &self.cancel)
            .field("batch_size", &self.batch_size)
            .field("has_progress", &self.progress.is_some())
            .finish()
    }
}

/// 数据提供者：统一描述任意数据源（内存、Shapefile、GeoPackage、GeoJSON…）的元数据与扫描能力。
///
/// 实现者需保证：
/// - `schema` 与 `crs` 在 provider 生命周期内稳定；
/// - `scan` 返回的流按请求顺序产出批次，批次内行序与源数据一致；
/// - 已取消的令牌在首次轮询时即返回 `Err(DataError::Cancelled)`，不检查任何行。
pub trait DataProvider: Send + Sync {
    /// 数据源 Schema（未经字段裁剪的完整定义）。
    fn schema(&self) -> &Schema;

    /// 数据源外包范围（无几何或空数据时为 `None`）。
    fn extent(&self) -> Option<Extent>;

    /// 数据源 CRS 定义字符串（如 `EPSG:4490`）。
    fn crs(&self) -> Option<&str>;

    /// 数据源总行数（未知时返回 `None`）。
    fn row_count(&self) -> Option<u64> {
        None
    }

    /// 发起一次异步扫描。
    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>>;
}

/// 只产出一个元素的流（用于请求校验失败时返回单个错误）。
pub(crate) struct OnceStream<T> {
    item: Option<T>,
}

impl<T> OnceStream<T> {
    pub(crate) fn new(item: T) -> Self {
        Self { item: Some(item) }
    }
}

impl<T: Unpin> Stream for OnceStream<T> {
    type Item = T;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<T>> {
        Poll::Ready(self.get_mut().item.take())
    }
}
