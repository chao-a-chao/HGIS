//! T1006 属性左连接。按左表源序输出，右表同键按源序匹配，空键与 NaN 不匹配。
//! 结果是独立的属性表快照，展开后 row_index 指向结果行，fid 仍属于左表。

mod geometry;

use super::{Table, ordered_f64};
use crate::model::{BitmapBuilder, Int64Array};
use crate::{
    Column, ColumnBuilder, DataError, FeatureCollection, Field, FieldType, Result, Scalar, Schema,
};
use std::{collections::HashMap, fmt};

/// 同键右行的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinMode {
    /// 仅取右表首行。
    First,
    /// 逐条展开，一对多。
    All,
    /// 每个左行返回一组汇总值。
    Summary,
}

/// 按右表键汇总，跳过空值及 NaN；无有效值时仅 Count 返回零。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregate {
    Count,
    Sum,
    Mean,
    Min,
    Max,
}

/// 右表字段及输出别名，别名也是分页、过滤、排序使用的列名。
#[derive(Debug, Clone)]
pub struct JoinField {
    source: String,
    alias: String,
    aggregate: Option<Aggregate>,
}
impl JoinField {
    /// 将 source 原值输出为 alias，适用于首条与展开模式。
    pub fn new(source: impl Into<String>, alias: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            alias: alias.into(),
            aggregate: None,
        }
    }
    /// 按 aggregate 汇总 source 并输出为 alias，计数为 Int64，均值为 Float64。
    pub fn summary(
        source: impl Into<String>,
        alias: impl Into<String>,
        aggregate: Aggregate,
    ) -> Self {
        Self {
            aggregate: Some(aggregate),
            ..Self::new(source, alias)
        }
    }
}

/// 连接快照统计。移除后仍保留上次统计，matched_rows 按左表行数计。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinStatus {
    pub active: bool,
    pub mode: JoinMode,
    pub left_rows: usize,
    pub matched_rows: usize,
    pub output_rows: usize,
}
impl fmt::Display for JoinStatus {
    /// 返回用于属性表显示的连接状态与匹配统计。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = if self.active {
            "已连接"
        } else {
            "已移除"
        };
        let mode = match self.mode {
            JoinMode::First => "首条",
            JoinMode::All => "一对多",
            JoinMode::Summary => "汇总",
        };
        write!(
            f,
            "{state}（{mode}），匹配 {}/{} 行，连接结果 {} 行",
            self.matched_rows, self.left_rows, self.output_rows
        )
    }
}

/// 保留原表与连接快照，切换时各自的排序和 fid 缓存互不影响。
#[derive(Debug)]
pub struct JoinedTable {
    original: Table,
    joined: Table,
    status: JoinStatus,
}
impl JoinedTable {
    /// 返回当前可查询的表，移除后为左表。
    pub fn table(&self) -> &Table {
        if self.status.active {
            &self.joined
        } else {
            &self.original
        }
    }
    /// 返回当前状态及连接统计。
    pub fn status(&self) -> JoinStatus {
        self.status
    }
    /// 移除当前连接，保留结果以便恢复。
    pub fn remove(&mut self) {
        self.status.active = false;
    }
    /// 恢复原连接快照，无需重读右表。
    pub fn restore(&mut self) {
        self.status.active = true;
    }
}

/// 借用变长列缓冲，整数与浮点分别按各自精度族提升。
#[derive(Debug, Hash, PartialEq, Eq)]
enum Key<'a> {
    Bool(bool),
    Int(i64),
    Float(u64),
    Text(&'a str),
    Bytes(&'a [u8]),
}

/// 从列中提取指定行的哈希键，浮点零沿用属性表排序规范。
fn key(col: &Column, row: usize) -> Option<Key<'_>> {
    let float = |v: f64| (!v.is_nan()).then(|| Key::Float(ordered_f64(v)));
    match col {
        Column::Bool(a) => a.get(row).map(Key::Bool),
        Column::Int32(a) => a.get(row).map(|v| Key::Int(v.into())),
        Column::Int64(a) => a.get(row).map(Key::Int),
        Column::Float32(a) => float(a.get(row)?.into()),
        Column::Float64(a) => float(a.get(row)?),
        Column::Utf8(a) => a.get(row).map(Key::Text),
        Column::Binary(a) => a.get(row).map(Key::Bytes),
    }
}

/// 按字段名解析列，缺失时沿用属性表错误类型。
fn column<'a>(table: &'a Table, name: &str) -> Result<&'a Column> {
    table
        .collection()
        .column(name)
        .ok_or_else(|| DataError::InvalidColumn(format!("字段不存在: {name}")))
}

/// 校验模式与汇总参数并推导结果类型，整数求和提升至 Int64。
fn output_type(mode: JoinMode, op: Option<Aggregate>, kind: FieldType) -> Result<FieldType> {
    use FieldType::*;
    match (mode, op) {
        (JoinMode::First | JoinMode::All, None) => Ok(kind),
        (JoinMode::Summary, Some(Aggregate::Count)) => Ok(Int64),
        (JoinMode::Summary, Some(agg)) => match kind {
            Int32 | Int64 if agg != Aggregate::Mean => Ok(Int64),
            Int32 | Int64 | Float32 | Float64 => Ok(Float64),
            _ => Err(DataError::InvalidRequest("数值汇总需要数值字段".into())),
        },
        _ => Err(DataError::InvalidRequest("连接模式与汇总字段不一致".into())),
    }
}

/// 对同键右行计算单列统计，整数用 i128 累加以避免大整数精度损失。
fn summarize(col: &Column, rows: &[usize], op: Aggregate) -> Result<Scalar> {
    use Aggregate::*;
    let mut count = 0i64;
    let mut integer = 0i128;
    let mut float = 0f64;
    for &row in rows {
        if col.is_null(row) {
            continue;
        }
        let value = col.scalar(row);
        if let Some(v) = value.as_i64() {
            let v = i128::from(v);
            integer = match op {
                Min if count > 0 => integer.min(v),
                Max if count > 0 => integer.max(v),
                _ => integer + v,
            };
        } else if let Some(v) = value.as_f64() {
            if v.is_nan() {
                continue;
            }
            float = match op {
                Min if count > 0 => float.min(v),
                Max if count > 0 => float.max(v),
                _ => float + v,
            };
        }
        count += 1;
    }
    if op == Count {
        return Ok(Scalar::Int64(count));
    }
    if count == 0 {
        return Ok(Scalar::Null);
    }
    if matches!(col, Column::Int32(_) | Column::Int64(_)) {
        if op != Mean {
            return i64::try_from(integer)
                .map(Scalar::Int64)
                .map_err(|_| DataError::InvalidRequest("汇总结果超出 Int64 范围".into()));
        }
        float = integer as f64;
    }
    Ok(Scalar::Float64(if op == Mean {
        float / count as f64
    } else {
        float
    }))
}

/// 扩展左表并拼接结果列。无扩行时共享原列与几何，扩行时按原索引恢复选择与空 fid。
fn materialize(
    left: &FeatureCollection,
    indices: &[usize],
    schema: Schema,
    extra: Vec<Column>,
) -> Result<Table> {
    let expanded = indices.len() != left.len();
    let (geometry, mut columns) = if expanded {
        let mut columns = Vec::with_capacity(schema.len());
        for col in left.columns() {
            let mut builder = ColumnBuilder::new(col.data_type());
            for &i in indices {
                builder.push(&col.scalar(i))?;
            }
            columns.push(builder.finish()?);
        }
        (geometry::expand(left.geometry(), indices)?, columns)
    } else {
        (left.geometry().clone(), left.columns().to_vec())
    };
    columns.extend(extra);
    let mut result = FeatureCollection::new(schema, geometry, columns)?;
    if let Some(crs) = left.crs() {
        result = result.with_crs(crs);
    }
    if expanded {
        // 重复行继承左行的选择状态，空 fid 通过有效位与真实的 0 区分。
        let mut selected = BitmapBuilder::with_capacity(indices.len());
        selected.extend_bools(indices.iter().map(|&i| left.is_selected(i)));
        result = result.with_selection(selected.finish())?;
        if let Some(fids) = left.fids() {
            let mut valid = BitmapBuilder::with_capacity(indices.len());
            valid.extend_bools(indices.iter().map(|&i| fids.is_valid(i)));
            let ids = indices
                .iter()
                .map(|&i| fids.get(i).unwrap_or_default())
                .collect();
            result = result.with_fids(Int64Array::new(ids, valid.finish())?)?;
        }
    } else {
        result = result.with_selection(left.selection().clone())?;
        if let Some(fids) = left.fids() {
            result = result.with_fids(fids.clone())?;
        }
    }
    Ok(Table::from_collection(result))
}

impl Table {
    /// 用 left_key 与 right_key 等值左连接 right，按 mode 处理重复键并按 fields 顺序输出。
    /// 未匹配行保留，右列补空（计数为零）。同族整数、同族浮点可跨位宽连接。
    pub fn join(
        &self,
        right: &Table,
        left_key: &str,
        right_key: &str,
        mode: JoinMode,
        fields: &[JoinField],
    ) -> Result<JoinedTable> {
        use FieldType::*;
        let lhs = column(self, left_key)?;
        let rhs = column(right, right_key)?;
        let types = (lhs.data_type(), rhs.data_type());
        if types.0 != types.1
            && !matches!(
                types,
                (Int32 | Int64, Int32 | Int64) | (Float32 | Float64, Float32 | Float64)
            )
        {
            return Err(DataError::InvalidRequest("连接字段类型不兼容".into()));
        }
        let mut defs = self.schema().fields().to_vec();
        let mut outputs = Vec::new();
        for field in fields {
            let col = column(right, &field.source)?;
            let ty = output_type(mode, field.aggregate, col.data_type())?;
            defs.push(Field::new(&field.alias, ty));
            outputs.push((col, field.aggregate, ColumnBuilder::new(ty)));
        }
        let schema = Schema::new(defs, self.schema().geometry_type())?
            .with_geometry_name(self.schema().geometry_name())?;
        let mut index = HashMap::with_capacity(right.len());
        for row in 0..right.len() {
            if let Some(k) = key(rhs, row) {
                index.entry(k).or_insert_with(Vec::new).push(row);
            }
        }
        let mut indices = Vec::with_capacity(self.len());
        let mut matched_rows = 0;
        // 只汇总命中的键，重复左键复用结果，避免重复扫描同一右表组。
        let mut cache = HashMap::new();
        for row in 0..self.len() {
            let group = key(lhs, row)
                .and_then(|k| index.get(&k))
                .map_or(&[][..], Vec::as_slice);
            matched_rows += usize::from(!group.is_empty());
            if mode == JoinMode::Summary {
                indices.push(row);
                use std::collections::hash_map::Entry;
                let values = match cache.entry(group.first().copied()) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(
                        outputs
                            .iter()
                            .map(|(col, op, _)| summarize(col, group, op.expect("已校验汇总模式")))
                            .collect::<Result<Vec<_>>>()?,
                    ),
                };
                for ((_, _, builder), value) in outputs.iter_mut().zip(values.iter()) {
                    builder.push(value)?;
                }
            } else {
                let n = if mode == JoinMode::All {
                    group.len().max(1)
                } else {
                    1
                };
                for i in 0..n {
                    indices.push(row);
                    for (col, _, builder) in &mut outputs {
                        match group.get(i) {
                            Some(&r) => builder.push(&col.scalar(r))?,
                            None => builder.push_null(),
                        }
                    }
                }
            }
        }
        let extra = outputs
            .into_iter()
            .map(|(_, _, builder)| builder.finish())
            .collect::<Result<_>>()?;
        let joined = materialize(self.collection(), &indices, schema, extra)?;
        Ok(JoinedTable {
            original: Table::from_shared_collection(self.collection.clone()),
            joined,
            status: JoinStatus {
                active: true,
                mode,
                left_rows: self.len(),
                matched_rows,
                output_rows: indices.len(),
            },
        })
    }
}
