//! `FeatureCollection`：几何数组 + 属性列 + 行视图 + 选择/过滤位图 + 零拷贝切片。
//!
//! - 构造：[`FeatureCollection::new`]（校验 Schema / 几何 / 属性列）或 [`FeatureCollectionBuilder`] 逐要素追加；
//! - 追加：[`FeatureCollection::append`] 合并另一个同 Schema 的集合；
//! - 切片：[`FeatureCollection::slice`] 零拷贝（几何数组与属性列共享底层 `Arc` 缓冲）；
//! - 选择：[`FeatureCollection::set_selection`] / `select_indices` / `select_where` / `filter`；
//! - 行视图：[`RowView`] / [`RowIter`] 按行读取几何与属性标量；
//! - 序列化：serde（JSON 往返保留列式结构与位图状态）。

use hgis_geom::{Extent, GeoArrowType, Geometry};
use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DataError, Result};
use crate::model::bitmap::{Bitmap, BitmapBuilder};
use crate::model::column::{Column, ColumnBuilder, Int64Array, Scalar};
use crate::model::geometry::{GeometryArray, GeometryArrayBuilder};
use crate::model::schema::Schema;

/// 单行要素（行视图的具体化）。
#[derive(Debug, Clone, PartialEq)]
pub struct Feature {
    /// 要素 ID（可选）。
    pub fid: Option<i64>,
    /// 几何（可选，空几何用 `None` 表示空值）。
    pub geometry: Option<Geometry>,
    /// 属性值（与 Schema 字段一一对应）。
    pub attributes: Vec<Scalar>,
}

impl Feature {
    /// 构造要素（`fid = None`）。
    pub fn new(geometry: Option<Geometry>, attributes: Vec<Scalar>) -> Self {
        Self {
            fid: None,
            geometry,
            attributes,
        }
    }
}

/// 行视图：借用集合按行读取几何与属性。
#[derive(Debug, Clone, Copy)]
pub struct RowView<'a> {
    collection: &'a FeatureCollection,
    index: usize,
}

impl<'a> RowView<'a> {
    /// 行下标（集合内 0 基）。
    pub fn index(&self) -> usize {
        self.index
    }

    /// 要素 ID。
    pub fn fid(&self) -> Option<i64> {
        self.collection.fid(self.index)
    }

    /// 几何（空值返回 `None`）。
    pub fn geometry(&self) -> Option<Geometry> {
        self.collection.geometry().get(self.index)
    }

    /// 几何是否为空值。
    pub fn is_null_geometry(&self) -> bool {
        self.collection.geometry().is_null(self.index)
    }

    /// 按字段下标取属性标量（越界 panic）。
    pub fn attribute(&self, index: usize) -> Scalar {
        self.collection.columns()[index].scalar(self.index)
    }

    /// 按字段名取属性标量（字段不存在返回 `None`，空值返回 `Some(Scalar::Null)`）。
    pub fn get(&self, name: &str) -> Option<Scalar> {
        let index = self.collection.schema().field_index(name)?;
        Some(self.attribute(index))
    }

    /// 全部属性标量。
    pub fn attributes(&self) -> Vec<Scalar> {
        (0..self.collection.columns().len())
            .map(|index| self.attribute(index))
            .collect()
    }

    /// 该行是否被选中。
    pub fn is_selected(&self) -> bool {
        self.collection.is_selected(self.index)
    }

    /// 具体化为 [`Feature`]。
    pub fn to_feature(&self) -> Feature {
        Feature {
            fid: self.fid(),
            geometry: self.geometry(),
            attributes: self.attributes(),
        }
    }
}

/// 行迭代器（全部行或仅选中行）。
#[derive(Debug, Clone)]
pub struct RowIter<'a> {
    collection: &'a FeatureCollection,
    next: usize,
    selected_only: bool,
}

impl<'a> Iterator for RowIter<'a> {
    type Item = RowView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.next < self.collection.len() {
            let index = self.next;
            self.next += 1;
            if !self.selected_only || self.collection.is_selected(index) {
                return Some(RowView {
                    collection: self.collection,
                    index,
                });
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.collection.len().saturating_sub(self.next);
        (0, Some(remaining))
    }
}

/// 要素集合（列式存储：几何数组 + 属性列 + 可选要素 ID + 选择位图 + CRS 定义）。
#[derive(Debug, Clone)]
pub struct FeatureCollection {
    schema: Schema,
    geometry: GeometryArray,
    columns: Vec<Column>,
    fids: Option<Int64Array>,
    selection: Bitmap,
    crs: Option<String>,
}

impl FeatureCollection {
    /// 由 Schema、几何数组与属性列构造（校验类型与长度一致）。
    pub fn new(schema: Schema, geometry: GeometryArray, columns: Vec<Column>) -> Result<Self> {
        schema.validate()?;
        geometry.validate()?;
        if geometry.geometry_type() != schema.geometry_type() {
            return Err(DataError::InvalidGeometry(format!(
                "几何数组类型 {} 与 Schema 几何类型 {} 不一致",
                geometry.geometry_type().extension_name(),
                schema.geometry_type().extension_name()
            )));
        }
        if columns.len() != schema.fields().len() {
            return Err(DataError::InvalidColumn(format!(
                "属性列数量 {} 与 Schema 字段数量 {} 不一致",
                columns.len(),
                schema.fields().len()
            )));
        }
        let len = geometry.len();
        for (field, column) in schema.fields().iter().zip(&columns) {
            if column.data_type() != field.data_type() {
                return Err(DataError::InvalidColumn(format!(
                    "字段 {} 期望类型 {}，实际 {}",
                    field.name(),
                    field.data_type().name(),
                    column.data_type().name()
                )));
            }
            if column.len() != len {
                return Err(DataError::InvalidColumn(format!(
                    "字段 {} 长度 {} 与几何长度 {len} 不一致",
                    field.name(),
                    column.len()
                )));
            }
            column.validate()?;
        }
        Ok(Self {
            schema,
            geometry,
            columns,
            fids: None,
            selection: Bitmap::new(len, false),
            crs: None,
        })
    }

    /// 构造空集合（0 行）。
    pub fn empty(schema: Schema) -> Result<Self> {
        schema.validate()?;
        let geometry = GeometryArrayBuilder::new(schema.geometry_type()).finish()?;
        let columns = schema
            .fields()
            .iter()
            .map(|field| Column::nulls(field.data_type(), 0))
            .collect();
        Self::new(schema, geometry, columns)
    }

    /// 设置要素 ID 列（长度须等于行数）。
    pub fn with_fids(mut self, fids: Int64Array) -> Result<Self> {
        if fids.len() != self.len() {
            return Err(DataError::InvalidColumn(format!(
                "要素 ID 长度 {} 与行数 {} 不一致",
                fids.len(),
                self.len()
            )));
        }
        fids.validate()?;
        self.fids = Some(fids);
        Ok(self)
    }

    /// 设置 CRS 定义字符串（如 `EPSG:4490`）。
    pub fn with_crs(mut self, crs: impl Into<String>) -> Self {
        self.crs = Some(crs.into());
        self
    }

    /// 设置选择位图（长度须等于行数）。
    pub fn with_selection(mut self, selection: Bitmap) -> Result<Self> {
        if selection.len() != self.len() {
            return Err(DataError::InvalidSelection(format!(
                "选择位图长度 {} 与行数 {} 不一致",
                selection.len(),
                self.len()
            )));
        }
        self.selection = selection;
        Ok(self)
    }

    /// Schema。
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// 几何数组。
    pub fn geometry(&self) -> &GeometryArray {
        &self.geometry
    }

    /// 属性列。
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// 按字段名取属性列。
    pub fn column(&self, name: &str) -> Option<&Column> {
        let index = self.schema.field_index(name)?;
        self.columns.get(index)
    }

    /// 按字段名取属性列下标。
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.schema.field_index(name)
    }

    /// 要素 ID 列。
    pub fn fids(&self) -> Option<&Int64Array> {
        self.fids.as_ref()
    }

    /// 第 `row` 行的要素 ID。
    pub fn fid(&self, row: usize) -> Option<i64> {
        self.fids.as_ref().and_then(|fids| fids.get(row))
    }

    /// CRS 定义字符串。
    pub fn crs(&self) -> Option<&str> {
        self.crs.as_deref()
    }

    /// 行数。
    pub fn len(&self) -> usize {
        self.geometry.len()
    }

    /// 是否为空集合。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 选择位图。
    pub fn selection(&self) -> &Bitmap {
        &self.selection
    }

    /// 选中行数。
    pub fn selected_count(&self) -> usize {
        self.selection.count_ones()
    }

    /// 第 `row` 行是否被选中。
    pub fn is_selected(&self, row: usize) -> bool {
        self.selection.get(row)
    }

    /// 设置选择位图（长度须等于行数）。
    pub fn set_selection(&mut self, selection: Bitmap) -> Result<()> {
        if selection.len() != self.len() {
            return Err(DataError::InvalidSelection(format!(
                "选择位图长度 {} 与行数 {} 不一致",
                selection.len(),
                self.len()
            )));
        }
        self.selection = selection;
        Ok(())
    }

    /// 全选。
    pub fn select_all(&mut self) {
        self.selection = Bitmap::new(self.len(), true);
    }

    /// 清空选择。
    pub fn clear_selection(&mut self) {
        self.selection = Bitmap::new(self.len(), false);
    }

    /// 按行下标选择（越界报错，不修改原选择）。
    pub fn select_indices(&mut self, indices: impl IntoIterator<Item = usize>) -> Result<usize> {
        let selection = Bitmap::from_indices(self.len(), indices)?;
        let count = selection.count_ones();
        self.selection = selection;
        Ok(count)
    }

    /// 按谓词选择（逐行回调，返回选中行数）。
    pub fn select_where<F>(&mut self, predicate: F) -> usize
    where
        F: Fn(RowView<'_>) -> bool,
    {
        let len = self.len();
        let mut indices = Vec::new();
        for index in 0..len {
            let row = RowView {
                collection: self,
                index,
            };
            if predicate(row) {
                indices.push(index);
            }
        }
        let selection = Bitmap::from_indices(len, indices).expect("行下标在范围内");
        let count = selection.count_ones();
        self.selection = selection;
        count
    }

    /// 按位图过滤（位图长度须等于行数），返回新集合（不保留选择状态）。
    pub fn filter(&self, mask: &Bitmap) -> Result<Self> {
        if mask.len() != self.len() {
            return Err(DataError::InvalidSelection(format!(
                "过滤位图长度 {} 与行数 {} 不一致",
                mask.len(),
                self.len()
            )));
        }
        let indices: Vec<usize> = mask.indices().collect();
        self.take(&indices)
    }

    /// 按行下标列表提取新集合（保留 CRS 与要素 ID，不保留选择状态）。
    pub fn take(&self, indices: &[usize]) -> Result<Self> {
        let len = self.len();
        for &index in indices {
            if index >= len {
                return Err(DataError::InvalidSelection(format!(
                    "行下标越界: {index} >= {len}"
                )));
            }
        }
        let mut geometry_builder =
            GeometryArrayBuilder::new_with_dim(self.geometry.geometry_type(), self.geometry.dim());
        let mut column_builders: Vec<ColumnBuilder> = self
            .schema
            .fields()
            .iter()
            .map(|field| ColumnBuilder::new(field.data_type()))
            .collect();
        let mut fids = self
            .fids
            .as_ref()
            .map(|_| Vec::with_capacity(indices.len()));
        for &index in indices {
            match self.geometry.get(index) {
                Some(geometry) => geometry_builder.push(&geometry)?,
                None => geometry_builder.push_null(),
            }
            for (builder, column) in column_builders.iter_mut().zip(&self.columns) {
                builder.push(&column.scalar(index))?;
            }
            if let (Some(target), Some(source)) = (fids.as_mut(), self.fids.as_ref()) {
                target.push(source.get(index).unwrap_or(0));
            }
        }
        let geometry = geometry_builder.finish()?;
        let columns = column_builders
            .into_iter()
            .map(ColumnBuilder::finish)
            .collect::<Result<Vec<_>>>()?;
        let mut result = Self::new(self.schema.clone(), geometry, columns)?;
        if let Some(fids) = fids {
            result = result.with_fids(Int64Array::from_values(fids))?;
        }
        if let Some(crs) = &self.crs {
            result = result.with_crs(crs.clone());
        }
        Ok(result)
    }

    /// 零拷贝切片（`offset + len <= len()`）；几何数组、属性列、要素 ID 与选择位图共享底层缓冲。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len(),
            "FeatureCollection 切片越界: offset={offset}, len={len}, 行数={}",
            self.len()
        );
        Self {
            schema: self.schema.clone(),
            geometry: self.geometry.slice(offset, len),
            columns: self
                .columns
                .iter()
                .map(|column| column.slice(offset, len))
                .collect(),
            fids: self.fids.as_ref().map(|fids| fids.slice(offset, len)),
            selection: self.selection.slice(offset, len),
            crs: self.crs.clone(),
        }
    }

    /// 追加另一个同 Schema 集合（失败时保持原集合不变）。
    pub fn append(&mut self, other: &FeatureCollection) -> Result<()> {
        if self.schema != other.schema {
            return Err(DataError::Append("Schema 不一致，无法追加要素".to_string()));
        }
        if let (Some(left), Some(right)) = (&self.crs, &other.crs)
            && left != right
        {
            return Err(DataError::Append(format!("CRS 不一致: {left} vs {right}")));
        }
        let fids = match (&self.fids, &other.fids) {
            (Some(left), Some(right)) => {
                let mut values = Vec::with_capacity(left.len() + right.len());
                for index in 0..left.len() {
                    values.push(left.get(index).unwrap_or(0));
                }
                for index in 0..right.len() {
                    values.push(right.get(index).unwrap_or(0));
                }
                Some(Int64Array::from_values(values))
            }
            (None, None) => None,
            _ => {
                return Err(DataError::Append(
                    "要素 ID 列存在性不一致，无法追加".to_string(),
                ));
            }
        };
        let geometry = self.geometry.concat(&other.geometry)?;
        let mut columns = Vec::with_capacity(self.columns.len());
        for (left, right) in self.columns.iter().zip(&other.columns) {
            columns.push(left.concat(right)?);
        }
        let mut selection = BitmapBuilder::with_capacity(self.len() + other.len());
        selection.extend(&self.selection);
        selection.extend(&other.selection);
        let crs = self.crs.clone().or_else(|| other.crs.clone());
        self.geometry = geometry;
        self.columns = columns;
        self.fids = fids;
        self.selection = selection.finish();
        self.crs = crs;
        Ok(())
    }

    /// 包围盒（忽略空值与空几何）。
    pub fn extent(&self) -> Option<Extent> {
        self.geometry.extent()
    }

    /// 底层数据缓冲字节数（几何 + 属性列 + 要素 ID + 选择位图；不含 Schema 与 CRS 字符串）。
    pub fn memory_size(&self) -> usize {
        self.geometry.memory_size()
            + self.columns.iter().map(Column::memory_size).sum::<usize>()
            + self.fids.as_ref().map(Int64Array::memory_size).unwrap_or(0)
            + self.selection.memory_size()
    }

    /// 第 `row` 行视图（越界返回 `None`）。
    pub fn row(&self, row: usize) -> Option<RowView<'_>> {
        (row < self.len()).then_some(RowView {
            collection: self,
            index: row,
        })
    }

    /// 全部行迭代器。
    pub fn rows(&self) -> RowIter<'_> {
        RowIter {
            collection: self,
            next: 0,
            selected_only: false,
        }
    }

    /// 仅选中行迭代器。
    pub fn selected_rows(&self) -> RowIter<'_> {
        RowIter {
            collection: self,
            next: 0,
            selected_only: true,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct FeatureCollectionRepr {
    schema: Schema,
    geometry: GeometryArray,
    columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fids: Option<Int64Array>,
    selection: Bitmap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crs: Option<String>,
}

impl Serialize for FeatureCollection {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        FeatureCollectionRepr {
            schema: self.schema.clone(),
            geometry: self.geometry.clone(),
            columns: self.columns.clone(),
            fids: self.fids.clone(),
            selection: self.selection.clone(),
            crs: self.crs.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FeatureCollection {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let repr = FeatureCollectionRepr::deserialize(deserializer)?;
        let mut collection = FeatureCollection::new(repr.schema, repr.geometry, repr.columns)
            .map_err(D::Error::custom)?;
        if let Some(fids) = repr.fids {
            collection = collection.with_fids(fids).map_err(D::Error::custom)?;
        }
        if let Some(crs) = repr.crs {
            collection = collection.with_crs(crs);
        }
        collection
            .set_selection(repr.selection)
            .map_err(D::Error::custom)?;
        Ok(collection)
    }
}

/// 要素集合构建器（逐要素追加，最后统一成列）。
#[derive(Debug, Clone)]
pub struct FeatureCollectionBuilder {
    schema: Schema,
    geometry: GeometryArrayBuilder,
    columns: Vec<ColumnBuilder>,
    fids: Option<Vec<i64>>,
    crs: Option<String>,
}

impl FeatureCollectionBuilder {
    /// 按 Schema 创建构建器。
    pub fn new(schema: Schema) -> Result<Self> {
        schema.validate()?;
        let geometry = GeometryArrayBuilder::new(schema.geometry_type());
        let columns = schema
            .fields()
            .iter()
            .map(|field| ColumnBuilder::new(field.data_type()))
            .collect();
        Ok(Self {
            schema,
            geometry,
            columns,
            fids: None,
            crs: None,
        })
    }

    /// 设置 CRS 定义字符串。
    pub fn with_crs(mut self, crs: impl Into<String>) -> Self {
        self.crs = Some(crs.into());
        self
    }

    /// 启用要素 ID 列（`push_feature` 使用 `Feature::fid`，缺省取当前行号）。
    pub fn with_fids(mut self) -> Self {
        self.fids = Some(Vec::new());
        self
    }

    /// 已追加行数。
    pub fn len(&self) -> usize {
        self.geometry.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 追加一行：几何（`None` 为空值）+ 属性标量（须与 Schema 字段一一对应）。
    pub fn push(&mut self, geometry: Option<&Geometry>, attributes: &[Scalar]) -> Result<()> {
        self.push_with_fid(None, geometry, attributes)
    }

    /// 追加一个 [`Feature`]。
    pub fn push_feature(&mut self, feature: &Feature) -> Result<()> {
        self.push_with_fid(feature.fid, feature.geometry.as_ref(), &feature.attributes)
    }

    fn push_with_fid(
        &mut self,
        fid: Option<i64>,
        geometry: Option<&Geometry>,
        attributes: &[Scalar],
    ) -> Result<()> {
        if attributes.len() != self.columns.len() {
            return Err(DataError::InvalidColumn(format!(
                "属性数量 {} 与 Schema 字段数量 {} 不一致",
                attributes.len(),
                self.columns.len()
            )));
        }
        // 先整体校验，避免中途失败留下半行状态
        for (field, value) in self.schema.fields().iter().zip(attributes) {
            if value.is_null() {
                if !field.is_nullable() {
                    return Err(DataError::InvalidColumn(format!(
                        "字段 {} 不允许空值",
                        field.name()
                    )));
                }
            } else if value.data_type() != Some(field.data_type()) {
                return Err(DataError::InvalidColumn(format!(
                    "字段 {} 期望类型 {}，实际 {:?}",
                    field.name(),
                    field.data_type().name(),
                    value.data_type().map(|ty| ty.name())
                )));
            }
        }
        if let Some(geometry) = geometry {
            let expected = self.schema.geometry_type();
            let actual = geometry_type_of(geometry);
            if expected != actual {
                return Err(DataError::InvalidGeometry(format!(
                    "几何类型不匹配: 期望 {}，实际 {}",
                    expected.extension_name(),
                    actual.extension_name()
                )));
            }
            geometry.validate()?;
        }
        let row_index = self.geometry.len() as i64;
        match geometry {
            Some(geometry) => self.geometry.push(geometry)?,
            None => self.geometry.push_null(),
        }
        for (builder, value) in self.columns.iter_mut().zip(attributes) {
            builder.push(value)?;
        }
        if let Some(fids) = &mut self.fids {
            fids.push(fid.unwrap_or(row_index));
        }
        Ok(())
    }

    /// 完成构造。
    pub fn finish(self) -> Result<FeatureCollection> {
        let geometry = self.geometry.finish()?;
        let columns = self
            .columns
            .into_iter()
            .map(ColumnBuilder::finish)
            .collect::<Result<Vec<_>>>()?;
        let mut collection = FeatureCollection::new(self.schema, geometry, columns)?;
        if let Some(fids) = self.fids {
            collection = collection.with_fids(Int64Array::from_values(fids))?;
        }
        if let Some(crs) = self.crs {
            collection = collection.with_crs(crs);
        }
        Ok(collection)
    }
}

fn geometry_type_of(geometry: &Geometry) -> GeoArrowType {
    match geometry {
        Geometry::Point(_) => GeoArrowType::Point,
        Geometry::LineString(_) => GeoArrowType::LineString,
        Geometry::Polygon(_) => GeoArrowType::Polygon,
        Geometry::MultiPoint(_) => GeoArrowType::MultiPoint,
        Geometry::MultiLineString(_) => GeoArrowType::MultiLineString,
        Geometry::MultiPolygon(_) => GeoArrowType::MultiPolygon,
    }
}
