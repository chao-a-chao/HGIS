//! GeoPackage 数据提供者：R-tree 下推、键集分页扫描、取消与进度。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures_core::Stream;
use hgis_core::CancellationToken;
use hgis_geom::{Extent, Geometry};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};

use crate::error::{DataError, Result};
use crate::gpkg::{
    FetchedRow, GeoPackage, GeoPackageLayerInfo, build_page_collection, fetch_page, quote_ident,
};
use crate::model::{Feature, FeatureCollectionBuilder, Field, Scalar, Schema};
use crate::provider::filter::ScanFilter;
use crate::provider::progress::{ProgressCallback, ScanProgress};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, OnceStream, ScanRequest};

/// GeoPackage 扫描下推计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpkgScanPlan {
    /// bbox 是否通过 R-tree 索引下推。
    pub uses_rtree: bool,
    /// 是否带 bbox 过滤。
    pub bbox_filter: bool,
    /// 是否带属性谓词（Rust 侧求值）。
    pub predicate_filter: bool,
    /// 是否请求字段裁剪。
    pub field_pruning: bool,
    /// 输出属性列数量。
    pub projected_fields: usize,
    /// 行数上限。
    pub limit: Option<usize>,
}

/// 一次 GeoPackage 扫描的实际统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpkgScanStats {
    /// 执行的分页查询次数。
    pub pages: u64,
    /// 从数据库取回的行数（R-tree 候选行）。
    pub rows_fetched: u64,
    /// 通过精确 bbox 与属性谓词的行数。
    pub rows_matched: u64,
    /// 实际产出的行数。
    pub rows_emitted: u64,
    /// 产出的批次数。
    pub batches_emitted: u64,
    /// 输出属性列数量。
    pub fields_projected: usize,
    /// 是否使用 R-tree 索引。
    pub used_rtree: bool,
    /// 解析失败或几何类型不匹配的行数。
    pub invalid_geometries: u64,
    /// 是否被取消。
    pub cancelled: bool,
}

/// GeoPackage 图层提供者。
///
/// 元数据在打开时一次性读取（不扫描要素表）；每次 [`DataProvider::scan`] 打开独立的只读连接，
/// 以键集分页（`fid > ? ORDER BY fid LIMIT batch_size`）流式读取，支持取消与进度回调。
#[derive(Debug, Clone)]
pub struct GeoPackageProvider {
    path: PathBuf,
    info: GeoPackageLayerInfo,
    stats: Arc<Mutex<Option<GpkgScanStats>>>,
}

impl GeoPackageProvider {
    /// 打开 GeoPackage 并定位图层（仅读取元数据）。
    pub fn open(path: impl AsRef<Path>, layer: &str) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let gpkg = GeoPackage::open(&path)?;
        let info = gpkg.layer(layer)?;
        Ok(Self::from_info(path, info))
    }

    /// 由已读取的图层元数据构造提供者。
    pub fn from_info(path: PathBuf, info: GeoPackageLayerInfo) -> Self {
        Self {
            path,
            info,
            stats: Arc::new(Mutex::new(None)),
        }
    }

    /// 数据源路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 图层元数据。
    pub fn info(&self) -> &GeoPackageLayerInfo {
        &self.info
    }

    /// 计算下推计划（同时校验过滤条件）。
    pub fn plan(&self, filter: &ScanFilter) -> Result<GpkgScanPlan> {
        filter.validate(&self.info.schema)?;
        let projected = filter.project_schema(&self.info.schema)?;
        Ok(GpkgScanPlan {
            uses_rtree: filter.bbox().is_some() && self.info.has_rtree,
            bbox_filter: filter.bbox().is_some(),
            predicate_filter: filter.predicate().is_some(),
            field_pruning: filter.fields().is_some(),
            projected_fields: projected.fields().len(),
            limit: filter.limit(),
        })
    }

    /// 最近一次扫描的统计（未扫描时为 `None`）。
    pub fn last_stats(&self) -> Option<GpkgScanStats> {
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_stats(&self, stats: Option<GpkgScanStats>) {
        let mut guard = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = stats;
    }
}

impl DataProvider for GeoPackageProvider {
    fn schema(&self) -> &Schema {
        &self.info.schema
    }

    fn extent(&self) -> Option<Extent> {
        self.info.extent
    }

    fn crs(&self) -> Option<&str> {
        self.info.crs.as_deref()
    }

    fn row_count(&self) -> Option<u64> {
        None
    }

    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>> {
        self.set_stats(None);
        let schema = &self.info.schema;
        if let Err(err) = request.validate(schema) {
            self.set_stats(Some(GpkgScanStats::default()));
            return Box::pin(OnceStream::new(Err(err)));
        }
        let plan = match self.plan(request.filter()) {
            Ok(plan) => plan,
            Err(err) => {
                self.set_stats(Some(GpkgScanStats::default()));
                return Box::pin(OnceStream::new(Err(err)));
            }
        };
        let output_schema = match request.filter().project_schema(schema) {
            Ok(projected) => projected,
            Err(err) => {
                self.set_stats(Some(GpkgScanStats::default()));
                return Box::pin(OnceStream::new(Err(err)));
            }
        };
        let conn = match open_read_only(&self.path) {
            Ok(conn) => conn,
            Err(err) => {
                self.set_stats(Some(GpkgScanStats::default()));
                return Box::pin(OnceStream::new(Err(err)));
            }
        };

        // 读取列：输出列 + 谓词引用但未输出的列
        let output_names: Option<Vec<String>> =
            request.filter().fields().map(|names| names.to_vec());
        let mut fetch_names: Vec<String> = match &output_names {
            Some(names) => names.clone(),
            None => schema
                .fields()
                .iter()
                .map(|field| field.name().to_string())
                .collect(),
        };
        if let Some(predicate) = request.filter().predicate() {
            let mut referenced = Vec::new();
            predicate.collect_fields(&mut referenced);
            for name in referenced {
                if !fetch_names.iter().any(|existing| existing == &name) {
                    fetch_names.push(name);
                }
            }
        }
        let fetch_fields: Vec<Field> = fetch_names
            .iter()
            .filter_map(|name| schema.field(name).cloned())
            .collect();
        let fetch_schema = match Schema::new(fetch_fields, schema.geometry_type())
            .and_then(|fetch| fetch.with_geometry_name(schema.geometry_name().to_string()))
        {
            Ok(fetch_schema) => fetch_schema,
            Err(err) => {
                self.set_stats(Some(GpkgScanStats::default()));
                return Box::pin(OnceStream::new(Err(DataError::InvalidSchema(
                    err.to_string(),
                ))));
            }
        };
        let output_indices: Option<Vec<usize>> = output_names.as_ref().map(|names| {
            names
                .iter()
                .map(|name| {
                    fetch_names
                        .iter()
                        .position(|candidate| candidate == name)
                        .expect("输出字段已校验且包含在读取列中")
                })
                .collect()
        });

        // 构造分页 SQL
        let info = &self.info;
        let fid_expr = info.fid_expr();
        let mut select_parts = vec![
            format!("{fid_expr} AS \"__hgis_fid\""),
            format!(
                "t.{} AS \"__hgis_geom\"",
                quote_ident(&info.geometry_column)
            ),
        ];
        for (index, name) in fetch_names.iter().enumerate() {
            select_parts.push(format!("t.{} AS \"__hgis_c{index}\"", quote_ident(name)));
        }
        let mut sql = format!(
            "SELECT {} FROM {} AS t",
            select_parts.join(", "),
            quote_ident(&info.table_name)
        );
        let mut tail_params: Vec<Value> = Vec::new();
        let mut conditions: Vec<String> = Vec::new();
        if plan.uses_rtree {
            let rtree = quote_ident(&info.rtree_table());
            sql.push_str(&format!(" JOIN {rtree} AS r ON {fid_expr} = r.id"));
            if let Some(bbox) = request.filter().bbox() {
                // R-tree 使用 32 位浮点存储，查询边界按相对误差外扩，精确过滤在 Rust 侧完成
                let eps = |value: f64| value.abs().max(1.0) * 1e-6;
                conditions.push("r.minx <= ?".to_string());
                tail_params.push(Value::Real(bbox.max_x + eps(bbox.max_x)));
                conditions.push("r.maxx >= ?".to_string());
                tail_params.push(Value::Real(bbox.min_x - eps(bbox.min_x)));
                conditions.push("r.miny <= ?".to_string());
                tail_params.push(Value::Real(bbox.max_y + eps(bbox.max_y)));
                conditions.push("r.maxy >= ?".to_string());
                tail_params.push(Value::Real(bbox.min_y - eps(bbox.min_y)));
            }
        }
        conditions.insert(0, format!("{fid_expr} > ?"));
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
        sql.push_str(&format!(" ORDER BY {fid_expr} LIMIT ?"));
        tail_params.push(Value::Integer(request.batch_size() as i64));

        let extent_pruned = match (request.filter().bbox(), info.extent) {
            (Some(bbox), Some(extent)) => !extent.intersects(&bbox),
            _ => false,
        };
        let state = GpkgScanStream {
            provider: self.clone(),
            conn,
            sql,
            tail_params,
            fetch_schema,
            output_schema,
            output_indices,
            filter: request.filter().clone(),
            cancel: request.cancel().clone(),
            progress: request.progress().cloned(),
            batch_size: request.batch_size(),
            next_fid: i64::MIN,
            exhausted: false,
            pending: VecDeque::new(),
            pages: 0,
            rows_fetched: 0,
            rows_matched: 0,
            rows_emitted: 0,
            batches: 0,
            invalid_geometries: 0,
            used_rtree: plan.uses_rtree && !extent_pruned,
            extent_pruned,
            cancelled: false,
            done: false,
        };
        Box::pin(state)
    }
}

fn open_read_only(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

type PendingRow = (i64, Option<Geometry>, Vec<Scalar>);

struct GpkgScanStream {
    provider: GeoPackageProvider,
    conn: Connection,
    sql: String,
    tail_params: Vec<Value>,
    fetch_schema: Schema,
    output_schema: Schema,
    output_indices: Option<Vec<usize>>,
    filter: ScanFilter,
    cancel: CancellationToken,
    progress: Option<ProgressCallback>,
    batch_size: usize,
    next_fid: i64,
    exhausted: bool,
    pending: VecDeque<PendingRow>,
    pages: u64,
    rows_fetched: u64,
    rows_matched: u64,
    rows_emitted: u64,
    batches: u64,
    invalid_geometries: u64,
    used_rtree: bool,
    extent_pruned: bool,
    cancelled: bool,
    done: bool,
}

impl GpkgScanStream {
    fn report_progress(&self, finished: bool) {
        if let Some(callback) = &self.progress {
            callback(&ScanProgress {
                rows_scanned: self.rows_fetched,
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
        self.provider.set_stats(Some(GpkgScanStats {
            pages: self.pages,
            rows_fetched: self.rows_fetched,
            rows_matched: self.rows_matched,
            rows_emitted: self.rows_emitted,
            batches_emitted: self.batches,
            fields_projected: self.output_schema.fields().len(),
            used_rtree: self.used_rtree,
            invalid_geometries: self.invalid_geometries,
            cancelled: self.cancelled,
        }));
    }

    /// 取下一页候选行，并应用精确 bbox 与属性谓词，匹配行进入 `pending`。
    fn fetch_and_filter_page(&mut self) -> Result<()> {
        let mut values = Vec::with_capacity(1 + self.tail_params.len());
        values.push(Value::Integer(self.next_fid));
        values.extend(self.tail_params.iter().cloned());
        let rows = fetch_page(
            &self.conn,
            &self.sql,
            &values,
            &self.fetch_schema,
            self.provider.info(),
        )?;
        self.pages += 1;
        if rows.is_empty() {
            self.exhausted = true;
            return Ok(());
        }
        if rows.len() < self.batch_size {
            self.exhausted = true;
        }
        self.rows_fetched += rows.len() as u64;
        self.invalid_geometries += rows
            .iter()
            .filter(|row: &&FetchedRow| row.invalid_geometry)
            .count() as u64;
        if let Some(last) = rows.last() {
            self.next_fid = last.fid;
        }
        let page_collection = build_page_collection(&self.fetch_schema, &rows)?;
        for row in page_collection.rows() {
            if let Some(bbox) = self.filter.bbox() {
                let Some(geometry) = row.geometry() else {
                    continue;
                };
                let Some(geometry_bbox) = geometry.bbox() else {
                    continue;
                };
                if !geometry_bbox.intersects(&bbox) {
                    continue;
                }
            }
            if let Some(predicate) = self.filter.predicate()
                && !predicate.matches(&row)
            {
                continue;
            }
            let fid = row.fid().unwrap_or(0);
            let geometry = row.geometry();
            let attributes: Vec<Scalar> = match &self.output_indices {
                None => row.attributes(),
                Some(indices) => indices.iter().map(|&index| row.attribute(index)).collect(),
            };
            self.rows_matched += 1;
            self.pending.push_back((fid, geometry, attributes));
        }
        Ok(())
    }

    fn build_batch(&self, batch_rows: &[PendingRow]) -> Result<crate::model::FeatureCollection> {
        let mut builder = FeatureCollectionBuilder::new(self.output_schema.clone())?.with_fids();
        if let Some(crs) = &self.provider.info().crs {
            builder = builder.with_crs(crs.clone());
        }
        for (fid, geometry, attributes) in batch_rows {
            builder.push_feature(&Feature {
                fid: Some(*fid),
                geometry: geometry.clone(),
                attributes: attributes.clone(),
            })?;
        }
        builder.finish()
    }
}

impl Stream for GpkgScanStream {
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
        if this.extent_pruned || this.filter.limit() == Some(0) {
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

        let mut batch_rows: Vec<PendingRow> = Vec::new();
        while batch_rows.len() < max_rows {
            if this.cancel.is_cancelled() {
                this.cancelled = true;
                this.finish();
                return Poll::Ready(Some(Err(DataError::Cancelled)));
            }
            if let Some(row) = this.pending.pop_front() {
                batch_rows.push(row);
                continue;
            }
            if this.exhausted {
                break;
            }
            if let Err(err) = this.fetch_and_filter_page() {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        }
        if batch_rows.is_empty() {
            this.finish();
            return Poll::Ready(None);
        }
        let collection = match this.build_batch(&batch_rows) {
            Ok(collection) => collection,
            Err(err) => {
                this.finish();
                return Poll::Ready(Some(Err(err)));
            }
        };
        let batch_index = this.batches;
        this.batches += 1;
        this.rows_emitted += batch_rows.len() as u64;
        let terminal = (this.pending.is_empty() && this.exhausted)
            || this
                .filter
                .limit()
                .is_some_and(|limit| this.rows_emitted >= limit as u64);
        let batch = FeatureBatch::new(batch_index, collection, this.rows_fetched, None);
        if terminal {
            this.finish();
        } else {
            this.report_progress(false);
        }
        Poll::Ready(Some(Ok(batch)))
    }
}
