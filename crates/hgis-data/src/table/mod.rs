//! 属性表：分页、列裁剪、筛选/排序下推、总行数与行定位（T0027）。
//!
//! 读取口径详见 `docs/10-属性表分页与排序口径.md`：
//! - [`Table`] 以列式 [`FeatureCollection`] 为存储，保留源行号与要素 ID；
//! - [`Table::from_provider_filtered`] 将 [`ScanFilter`]（bbox、属性谓词、字段裁剪、limit）
//!   下推到 [`DataProvider::scan`]，只物化与输出所需列；
//! - [`Table::query`] 支持属性谓词与外包框过滤、多列排序（可空值优先/靠后控制）、列裁剪与偏移分页，
//!   返回当前页行、投影 Schema、过滤后总行数、总页数与是否还有下一页；
//! - 排序结果按排序规格缓存（最多 [`MAX_SORT_CACHE`] 组），单列数值/布尔排序走预计算有序键的快路径；
//! - 每行携带源行号 [`TableRow::row_index`] 与可选要素 ID [`TableRow::fid`]，[`Table::locate_fid`]
//!   可在有序 fid 上二分查找、乱序 fid 上惰性哈希查找。

mod join;
#[cfg(test)]
mod join_tests;
#[cfg(test)]
mod tests;
pub use join::{Aggregate, JoinField, JoinMode, JoinStatus, JoinedTable};

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use futures_core::Stream;
use hgis_geom::Extent;

use crate::error::{DataError, Result};
use crate::model::{BinaryArray, Column, FeatureCollection, Field, Scalar, Schema, StringArray};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, Predicate, ScanFilter, ScanRequest};

/// 排序结果缓存的最大条目数（超出时清空后重建）。
pub const MAX_SORT_CACHE: usize = 8;

/// 表格默认每页行数。
pub const DEFAULT_PAGE_SIZE: usize = 100;

/// 排序键（字段名 + 方向 + 空值位置）。
///
/// 约定：空值（`Scalar::Null`）默认排在最后；升序/降序只影响非空值的相对顺序；
/// 浮点 NaN 视为大于所有有限数（降序时排在最前，`-0.0` 与 `0.0` 视为相等）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SortKey {
    field: String,
    descending: bool,
    nulls_first: bool,
}

impl SortKey {
    /// 升序排序（空值末尾）。
    pub fn asc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: false,
            nulls_first: false,
        }
    }

    /// 降序排序（空值末尾）。
    pub fn desc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            descending: true,
            nulls_first: false,
        }
    }

    /// 设置空值排在前面。
    pub fn nulls_first(mut self) -> Self {
        self.nulls_first = true;
        self
    }

    /// 设置空值排在后面（默认）。
    pub fn nulls_last(mut self) -> Self {
        self.nulls_first = false;
        self
    }

    /// 排序字段名。
    pub fn field(&self) -> &str {
        &self.field
    }

    /// 是否降序。
    pub fn is_descending(&self) -> bool {
        self.descending
    }

    /// 空值是否排在前面。
    pub fn is_nulls_first(&self) -> bool {
        self.nulls_first
    }
}

/// 属性表查询（过滤 + 列裁剪 + 排序 + 分页）。
#[derive(Debug, Clone, PartialEq)]
pub struct TableQuery {
    filter: Option<Predicate>,
    bbox: Option<Extent>,
    columns: Option<Vec<String>>,
    sort: Vec<SortKey>,
    page: usize,
    page_size: usize,
}

impl Default for TableQuery {
    fn default() -> Self {
        Self::new()
    }
}

impl TableQuery {
    /// 默认查询：不过滤、不裁剪列、不排序、第 0 页、每页 [`DEFAULT_PAGE_SIZE`] 行。
    pub fn new() -> Self {
        Self {
            filter: None,
            bbox: None,
            columns: None,
            sort: Vec::new(),
            page: 0,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }

    /// 设置属性谓词过滤。
    pub fn with_filter(mut self, predicate: Predicate) -> Self {
        self.filter = Some(predicate);
        self
    }

    /// 设置外包框过滤（几何外包矩形相交；空几何不匹配）。
    pub fn with_bbox(mut self, bbox: Extent) -> Self {
        self.bbox = Some(bbox);
        self
    }

    /// 设置输出列（按请求顺序输出，不允许重复；空列表表示只返回行号与 fid）。
    pub fn with_columns<I, S>(mut self, columns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.columns = Some(columns.into_iter().map(Into::into).collect());
        self
    }

    /// 追加一个排序键（按追加顺序依次比较）。
    pub fn with_sort(mut self, key: SortKey) -> Self {
        self.sort.push(key);
        self
    }

    /// 追加多个排序键。
    pub fn with_sorts<I>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = SortKey>,
    {
        self.sort.extend(keys);
        self
    }

    /// 设置页号（0 基）。
    pub fn with_page(mut self, page: usize) -> Self {
        self.page = page;
        self
    }

    /// 设置每页行数（必须大于 0）。
    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size;
        self
    }

    /// 属性谓词。
    pub fn filter(&self) -> Option<&Predicate> {
        self.filter.as_ref()
    }

    /// 外包框。
    pub fn bbox(&self) -> Option<&Extent> {
        self.bbox.as_ref()
    }

    /// 输出列。
    pub fn columns(&self) -> Option<&[String]> {
        self.columns.as_deref()
    }

    /// 排序键。
    pub fn sort(&self) -> &[SortKey] {
        &self.sort
    }

    /// 页号（0 基）。
    pub fn page(&self) -> usize {
        self.page
    }

    /// 每页行数。
    pub fn page_size(&self) -> usize {
        self.page_size
    }

    /// 当前页首行偏移（`page * page_size`），溢出时报错。
    pub fn offset(&self) -> Result<usize> {
        if self.page_size == 0 {
            return Err(DataError::InvalidRequest("每页行数必须大于 0".to_string()));
        }
        self.page
            .checked_mul(self.page_size)
            .ok_or_else(|| DataError::InvalidRequest("分页偏移溢出".to_string()))
    }

    /// 是否带属性/空间过滤。
    pub fn is_filtered(&self) -> bool {
        self.filter.is_some() || self.bbox.is_some()
    }
}

/// 属性表结果行。
#[derive(Debug, Clone, PartialEq)]
pub struct TableRow {
    /// 原始表中的 0 基行号（排序/过滤后仍指向源行，可用于行定位）。
    pub row_index: usize,
    /// 要素 ID（源数据带 fid 列时有值）。
    pub fid: Option<i64>,
    /// 投影列值（顺序与 [`TablePage::schema`] 字段一致）。
    pub values: Vec<Scalar>,
}

impl TableRow {
    /// 按字段名取值（字段不在投影列中返回 `None`）。
    pub fn get<'a>(&'a self, schema: &Schema, field: &str) -> Option<&'a Scalar> {
        let index = schema.field_index(field)?;
        self.values.get(index)
    }
}

/// 属性表分页结果。
#[derive(Debug, Clone, PartialEq)]
pub struct TablePage {
    /// 输出列投影后的 Schema（几何类型与源表一致）。
    pub schema: Schema,
    /// 当前页行。
    pub rows: Vec<TableRow>,
    /// 当前页号（0 基）。
    pub page: usize,
    /// 每页行数。
    pub page_size: usize,
    /// 当前页首行在过滤排序结果中的偏移。
    pub offset: usize,
    /// 过滤后的总行数（未过滤时为表总行数）。
    pub total_rows: u64,
    /// 总页数（`ceil(total_rows / page_size)`，0 行时为 0）。
    pub page_count: u64,
    /// 当前页之后是否还有数据。
    pub has_more: bool,
    /// 是否应用了属性/空间过滤。
    pub filtered: bool,
    /// 是否应用了排序。
    pub sorted: bool,
}

impl TablePage {
    /// 当前页行数。
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 当前页是否为空。
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 按字段名取当前页某一行的值。
    pub fn value(&self, row: usize, field: &str) -> Option<&Scalar> {
        self.rows.get(row)?.get(&self.schema, field)
    }
}

enum FidIndex {
    None,
    Sorted,
    Map(HashMap<i64, usize>),
}

/// 属性表（列式物化快照 + 排序缓存 + 惰性 fid 索引）。
pub struct Table {
    collection: Arc<FeatureCollection>,
    sort_cache: Mutex<HashMap<Vec<SortKey>, Arc<Vec<u32>>>>,
    fid_index: OnceLock<FidIndex>,
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("rows", &self.collection.len())
            .field("schema", self.collection.schema())
            .field("crs", &self.collection.crs())
            .finish()
    }
}

impl Table {
    /// 由已物化的要素集合构造（零拷贝共享列缓冲）。
    pub fn from_collection(collection: FeatureCollection) -> Self {
        Self::from_shared_collection(Arc::new(collection))
    }

    /// 由共享要素集合构造。
    pub fn from_shared_collection(collection: Arc<FeatureCollection>) -> Self {
        Self {
            collection,
            sort_cache: Mutex::new(HashMap::new()),
            fid_index: OnceLock::new(),
        }
    }

    /// 从任意 [`DataProvider`] 全量物化为属性表。
    pub fn from_provider(provider: &dyn DataProvider) -> Result<Self> {
        Self::from_provider_filtered(provider, &ScanFilter::new())
    }

    /// 将 [`ScanFilter`] 下推到 [`DataProvider::scan`] 后物化为属性表：只读取并保留投影列、
    /// 只物化满足 bbox/谓词/limit 的行；过滤与列裁剪在扫描阶段完成，表本身仅含结果集。
    pub fn from_provider_filtered(
        provider: &dyn DataProvider,
        filter: &ScanFilter,
    ) -> Result<Self> {
        filter.validate(provider.schema())?;
        let projected = filter.project_schema(provider.schema())?;
        let stream = provider.scan(ScanRequest::new(filter.clone()));
        let batches = collect_batches(stream)?;
        let mut collection: Option<FeatureCollection> = None;
        for batch in batches {
            if batch.is_empty() {
                continue;
            }
            let mut current = batch.into_collection();
            if current.crs().is_none() {
                if let Some(crs) = provider.crs() {
                    current = current.with_crs(crs);
                }
            }
            match &mut collection {
                Some(accumulated) => accumulated.append(&current)?,
                None => collection = Some(current),
            }
        }
        let collection = match collection {
            Some(collection) => collection,
            None => {
                let mut empty = FeatureCollection::empty(projected)?;
                if let Some(crs) = provider.crs() {
                    empty = empty.with_crs(crs);
                }
                empty
            }
        };
        Ok(Self::from_collection(collection))
    }

    /// 完整 Schema（表实际包含的列）。
    pub fn schema(&self) -> &Schema {
        self.collection.schema()
    }

    /// CRS 定义字符串。
    pub fn crs(&self) -> Option<&str> {
        self.collection.crs()
    }

    /// 外包范围（忽略空几何）。
    pub fn extent(&self) -> Option<Extent> {
        self.collection.extent()
    }

    /// 表行数。
    pub fn len(&self) -> usize {
        self.collection.len()
    }

    /// 是否为空表。
    pub fn is_empty(&self) -> bool {
        self.collection.is_empty()
    }

    /// 列名列表（按 Schema 顺序）。
    pub fn column_names(&self) -> Vec<&str> {
        self.collection
            .schema()
            .fields()
            .iter()
            .map(Field::name)
            .collect()
    }

    /// 底层要素集合引用。
    pub fn collection(&self) -> &FeatureCollection {
        &self.collection
    }

    /// 底层数据占用字节数（不含 Schema/CRS 字符串）。
    pub fn memory_size(&self) -> usize {
        self.collection.memory_size()
    }

    /// 按源行号取整行（全部列）。
    pub fn row_at(&self, row_index: usize) -> Option<TableRow> {
        if row_index >= self.collection.len() {
            return None;
        }
        let values = self
            .collection
            .columns()
            .iter()
            .map(|column| column.scalar(row_index))
            .collect();
        Some(TableRow {
            row_index,
            fid: self.collection.fid(row_index),
            values,
        })
    }

    /// 按源行号取要素 ID。
    pub fn fid_at(&self, row_index: usize) -> Option<i64> {
        if row_index >= self.collection.len() {
            return None;
        }
        self.collection.fid(row_index)
    }

    /// 行定位：由要素 ID 查找源行号（有序 fid 二分查找，乱序 fid 惰性建哈希表；无 fid 列返回 `None`）。
    pub fn locate_fid(&self, fid: i64) -> Option<usize> {
        let index = self.fid_index.get_or_init(|| match self.collection.fids() {
            None => FidIndex::None,
            Some(fids) => {
                let mut strictly_increasing = true;
                let mut previous: Option<i64> = None;
                for row in 0..fids.len() {
                    match fids.get(row) {
                        Some(value) => {
                            if previous.is_some_and(|prev| value <= prev) {
                                strictly_increasing = false;
                                break;
                            }
                            previous = Some(value);
                        }
                        None => {
                            strictly_increasing = false;
                            break;
                        }
                    }
                }
                if strictly_increasing {
                    FidIndex::Sorted
                } else {
                    let mut map = HashMap::with_capacity(fids.len());
                    for row in 0..fids.len() {
                        if let Some(value) = fids.get(row) {
                            map.entry(value).or_insert(row);
                        }
                    }
                    FidIndex::Map(map)
                }
            }
        });
        match index {
            FidIndex::None => None,
            FidIndex::Map(map) => map.get(&fid).copied(),
            FidIndex::Sorted => {
                let fids = self.collection.fids()?;
                let mut low = 0usize;
                let mut high = fids.len();
                while low < high {
                    let mid = low + (high - low) / 2;
                    let value = fids.get(mid)?;
                    match value.cmp(&fid) {
                        std::cmp::Ordering::Less => low = mid + 1,
                        std::cmp::Ordering::Greater => high = mid,
                        std::cmp::Ordering::Equal => return Some(mid),
                    }
                }
                None
            }
        }
    }

    /// 快捷分页（不过滤、不裁剪、不排序）。
    pub fn page(&self, page: usize, page_size: usize) -> Result<TablePage> {
        self.query(&TableQuery::new().with_page(page).with_page_size(page_size))
    }

    /// 执行属性表查询。
    pub fn query(&self, query: &TableQuery) -> Result<TablePage> {
        let schema = self.collection.schema();
        let offset = query.offset()?;
        if let Some(predicate) = &query.filter {
            predicate.validate(schema)?;
        }
        let (projected, column_indices) = self.project_schema(query.columns.as_deref())?;
        for key in &query.sort {
            if schema.field_index(&key.field).is_none() {
                return Err(DataError::InvalidColumn(format!(
                    "排序字段不存在: {}",
                    key.field
                )));
            }
        }

        let filtered = if query.is_filtered() {
            Some(self.filter_rows(query.filter.as_ref(), query.bbox.as_ref()))
        } else {
            None
        };
        let sorted = if query.sort.is_empty() {
            None
        } else {
            Some(self.sorted_indices(&query.sort)?)
        };

        let n = self.collection.len();
        let total: usize;
        let page_rows: Vec<u32> = match sorted {
            None => match &filtered {
                None => {
                    total = n;
                    let start = offset.min(n);
                    let end = offset.saturating_add(query.page_size).min(n);
                    (start..end).map(|row| row as u32).collect()
                }
                Some(rows) => {
                    total = rows.len();
                    let start = offset.min(rows.len());
                    let end = offset.saturating_add(query.page_size).min(rows.len());
                    rows[start..end].to_vec()
                }
            },
            Some(order) => match &filtered {
                None => {
                    total = n;
                    let start = offset.min(n);
                    let end = offset.saturating_add(query.page_size).min(n);
                    order[start..end].to_vec()
                }
                Some(rows) => {
                    let mut mask = vec![false; n];
                    for &row in rows {
                        mask[row as usize] = true;
                    }
                    let mut ordered = Vec::with_capacity(rows.len());
                    for &row in order.iter() {
                        if mask[row as usize] {
                            ordered.push(row);
                        }
                    }
                    total = ordered.len();
                    let start = offset.min(ordered.len());
                    let end = offset.saturating_add(query.page_size).min(ordered.len());
                    ordered[start..end].to_vec()
                }
            },
        };

        let columns = self.collection.columns();
        let rows: Vec<TableRow> = page_rows
            .iter()
            .map(|&row| {
                let row = row as usize;
                let values = column_indices
                    .iter()
                    .map(|&column| columns[column].scalar(row))
                    .collect();
                TableRow {
                    row_index: row,
                    fid: self.collection.fid(row),
                    values,
                }
            })
            .collect();
        let total_rows = total as u64;
        let page_count = if total_rows == 0 {
            0
        } else {
            total_rows.div_ceil(query.page_size as u64)
        };
        let has_more = (offset as u64).saturating_add(rows.len() as u64) < total_rows;
        Ok(TablePage {
            schema: projected,
            rows,
            page: query.page,
            page_size: query.page_size,
            offset,
            total_rows,
            page_count,
            has_more,
            filtered: query.is_filtered(),
            sorted: !query.sort.is_empty(),
        })
    }

    /// 取排序后的全部行号（按排序规格缓存；空排序返回恒等序列）。
    pub fn sorted_indices(&self, sort: &[SortKey]) -> Result<Arc<Vec<u32>>> {
        let schema = self.collection.schema();
        for key in sort {
            if schema.field_index(&key.field).is_none() {
                return Err(DataError::InvalidColumn(format!(
                    "排序字段不存在: {}",
                    key.field
                )));
            }
        }
        if sort.is_empty() {
            return Ok(Arc::new(
                (0..self.collection.len() as u32).collect::<Vec<u32>>(),
            ));
        }
        let cache_key = sort.to_vec();
        {
            let cache = self
                .sort_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(order) = cache.get(&cache_key) {
                return Ok(order.clone());
            }
        }
        let order = Arc::new(self.compute_sorted_indices(sort));
        let mut cache = self
            .sort_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_SORT_CACHE {
            cache.clear();
        }
        cache.insert(cache_key, order.clone());
        Ok(order)
    }

    /// 当前排序缓存条目数。
    pub fn sort_cache_entries(&self) -> usize {
        self.sort_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// 清空排序缓存。
    pub fn clear_sort_cache(&self) {
        self.sort_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    fn project_schema(&self, columns: Option<&[String]>) -> Result<(Schema, Vec<usize>)> {
        let schema = self.collection.schema();
        let Some(names) = columns else {
            let indices = (0..schema.fields().len()).collect();
            return Ok((schema.clone(), indices));
        };
        let mut seen = HashSet::with_capacity(names.len());
        let mut fields = Vec::with_capacity(names.len());
        let mut indices = Vec::with_capacity(names.len());
        for name in names {
            if !seen.insert(name.as_str()) {
                return Err(DataError::InvalidRequest(format!("输出列重复: {name}")));
            }
            let index = schema
                .field_index(name)
                .ok_or_else(|| DataError::InvalidColumn(format!("字段不存在: {name}")))?;
            fields.push(schema.fields()[index].clone());
            indices.push(index);
        }
        let projected = Schema::new(fields, schema.geometry_type())?
            .with_geometry_name(schema.geometry_name())?;
        Ok((projected, indices))
    }

    fn filter_rows(&self, predicate: Option<&Predicate>, bbox: Option<&Extent>) -> Vec<u32> {
        let mut rows = Vec::new();
        let n = self.collection.len();
        match (predicate, bbox) {
            (None, None) => (0..n as u32).collect(),
            (Some(predicate), None) => {
                for row in 0..n {
                    if predicate.matches(&self.collection.row(row).expect("行号在范围内")) {
                        rows.push(row as u32);
                    }
                }
                rows
            }
            (None, Some(bbox)) => {
                let geometry = self.collection.geometry();
                for row in 0..n {
                    if geometry
                        .get(row)
                        .and_then(|geom| geom.bbox())
                        .is_some_and(|extent| extent.intersects(bbox))
                    {
                        rows.push(row as u32);
                    }
                }
                rows
            }
            (Some(predicate), Some(bbox)) => {
                let geometry = self.collection.geometry();
                for row in 0..n {
                    let in_bbox = geometry
                        .get(row)
                        .and_then(|geom| geom.bbox())
                        .is_some_and(|extent| extent.intersects(bbox));
                    if in_bbox
                        && predicate.matches(&self.collection.row(row).expect("行号在范围内"))
                    {
                        rows.push(row as u32);
                    }
                }
                rows
            }
        }
    }

    fn compute_sorted_indices(&self, sort: &[SortKey]) -> Vec<u32> {
        let schema = self.collection.schema();
        let n = self.collection.len();
        let key_columns: Vec<KeyColumn<'_>> = sort
            .iter()
            .map(|key| {
                let index = schema.field_index(&key.field).expect("排序字段已校验");
                KeyColumn::new(&self.collection.columns()[index], key)
            })
            .collect();
        // 单列数值/布尔快路径：预计算有序键后直接排序 (rank, value, row) 三元组。
        if let [KeyColumn::Ordered { keys, .. }] = key_columns.as_slice() {
            let mut pairs: Vec<(u8, u64, u32)> = Vec::with_capacity(n);
            for (row, (rank, value)) in keys.iter().copied().enumerate() {
                pairs.push((rank, value, row as u32));
            }
            pairs.sort_unstable();
            return pairs.into_iter().map(|(_, _, row)| row).collect();
        }
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by(|&left, &right| {
            let (left, right) = (left as usize, right as usize);
            for column in &key_columns {
                let ordering = column.compare(left, right);
                if ordering != std::cmp::Ordering::Equal {
                    return ordering;
                }
            }
            left.cmp(&right)
        });
        order
    }
}

fn collect_batches(stream: BoxStream<Result<FeatureBatch>>) -> Result<Vec<FeatureBatch>> {
    let items = drive_stream(stream);
    let mut batches = Vec::with_capacity(items.len());
    for item in items {
        batches.push(item?);
    }
    Ok(batches)
}

struct ThreadWaker {
    thread: Thread,
    notified: AtomicBool,
}

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.notified.store(true, AtomicOrdering::SeqCst);
        self.thread.unpark();
    }
}

/// 以阻塞方式驱动流直到结束（数据层不引入异步运行时）。
fn drive_stream<S: Stream + Unpin>(mut stream: S) -> Vec<S::Item> {
    let state = Arc::new(ThreadWaker {
        thread: thread::current(),
        notified: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&state));
    let mut context = Context::from_waker(&waker);
    let mut items = Vec::new();
    loop {
        match Pin::new(&mut stream).poll_next(&mut context) {
            Poll::Ready(Some(item)) => items.push(item),
            Poll::Ready(None) => return items,
            Poll::Pending => {
                while !state.notified.swap(false, AtomicOrdering::SeqCst) {
                    thread::park();
                }
            }
        }
    }
}

/// 浮点有序键：`-inf < ... < -0.0 == 0.0 < ... < +inf < NaN` 映射为 `u64` 升序。
fn ordered_f64(value: f64) -> u64 {
    let value = if value.is_nan() {
        f64::NAN
    } else if value == 0.0 {
        0.0
    } else {
        value
    };
    let bits = value.to_bits();
    if bits & (1u64 << 63) != 0 {
        !bits
    } else {
        bits | (1u64 << 63)
    }
}

/// 有符号整数有序键（`i64::MIN` 最小、`i64::MAX` 最大）。
fn ordered_i64(value: i64) -> u64 {
    (value as u64) ^ (1u64 << 63)
}

fn compare_optional<T>(
    left: Option<T>,
    right: Option<T>,
    nulls_first: bool,
    descending: bool,
    compare: impl FnOnce(T, T) -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    match (left, right) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => {
            if nulls_first {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        }
        (Some(_), None) => {
            if nulls_first {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Less
            }
        }
        (Some(left), Some(right)) => {
            let ordering = compare(left, right);
            if descending {
                ordering.reverse()
            } else {
                ordering
            }
        }
    }
}

/// 排序键列：数值/布尔预计算为有序键，字符串/二进制直接引用原数组。
enum KeyColumn<'a> {
    Ordered {
        keys: Vec<(u8, u64)>,
    },
    Text {
        array: &'a StringArray,
        descending: bool,
        nulls_first: bool,
    },
    Binary {
        array: &'a BinaryArray,
        descending: bool,
        nulls_first: bool,
    },
}

impl<'a> KeyColumn<'a> {
    fn new(column: &'a Column, key: &SortKey) -> Self {
        if let Some(keys) = build_ordered_keys(column, key) {
            return Self::Ordered { keys };
        }
        match column {
            Column::Utf8(array) => Self::Text {
                array,
                descending: key.descending,
                nulls_first: key.nulls_first,
            },
            Column::Binary(array) => Self::Binary {
                array,
                descending: key.descending,
                nulls_first: key.nulls_first,
            },
            _ => unreachable!("非字符串/二进制列均可生成有序键"),
        }
    }

    fn compare(&self, left: usize, right: usize) -> std::cmp::Ordering {
        match self {
            Self::Ordered { keys } => {
                let (left_rank, left_value) = keys[left];
                let (right_rank, right_value) = keys[right];
                left_rank
                    .cmp(&right_rank)
                    .then(left_value.cmp(&right_value))
            }
            Self::Text {
                array,
                descending,
                nulls_first,
            } => compare_optional(
                array.get(left),
                array.get(right),
                *nulls_first,
                *descending,
                str::cmp,
            ),
            Self::Binary {
                array,
                descending,
                nulls_first,
            } => compare_optional(
                array.get(left),
                array.get(right),
                *nulls_first,
                *descending,
                |a, b| a.cmp(b),
            ),
        }
    }
}

/// 数值/布尔列生成有序键 `(rank, ordered_value)`：`rank` 编码空值位置，`ordered_value` 已按方向翻转。
fn build_ordered_keys(column: &Column, key: &SortKey) -> Option<Vec<(u8, u64)>> {
    let null_rank: u8 = if key.nulls_first { 0 } else { 1 };
    let valid_rank: u8 = 1 - null_rank;
    let descending = key.descending;
    let flip = |ordered: u64| if descending { !ordered } else { ordered };
    let n = column.len();
    let mut keys = Vec::with_capacity(n);
    match column {
        Column::Bool(array) => {
            for index in 0..n {
                keys.push(match array.get(index) {
                    Some(value) => (valid_rank, flip(if value { 1 } else { 0 })),
                    None => (null_rank, 0),
                });
            }
        }
        Column::Int32(array) => {
            for index in 0..n {
                keys.push(match array.get(index) {
                    Some(value) => (valid_rank, flip(ordered_i64(i64::from(value)))),
                    None => (null_rank, 0),
                });
            }
        }
        Column::Int64(array) => {
            for index in 0..n {
                keys.push(match array.get(index) {
                    Some(value) => (valid_rank, flip(ordered_i64(value))),
                    None => (null_rank, 0),
                });
            }
        }
        Column::Float32(array) => {
            for index in 0..n {
                keys.push(match array.get(index) {
                    Some(value) => (valid_rank, flip(ordered_f64(f64::from(value)))),
                    None => (null_rank, 0),
                });
            }
        }
        Column::Float64(array) => {
            for index in 0..n {
                keys.push(match array.get(index) {
                    Some(value) => (valid_rank, flip(ordered_f64(value))),
                    None => (null_rank, 0),
                });
            }
        }
        Column::Utf8(_) | Column::Binary(_) => return None,
    }
    Some(keys)
}
