//! GeoArrow 要素模型（T0020）：列式几何数组、属性列、行视图、Schema、
//! 选择/过滤位图、零拷贝切片与 [`FeatureCollection`]。
//!
//! 模块划分：
//! - [`bitmap`]：选择/过滤位图与有效性位图（[`Bitmap`]、[`BitmapBuilder`]）；
//! - [`schema`]：字段类型、字段与 Schema；
//! - [`geometry`]：坐标缓冲与六种几何数组（[`GeometryArray`] 及专用构建器）；
//! - [`column`]：属性列（[`Column`]、[`Scalar`]、[`ColumnBuilder`]）与类型化数组；
//! - [`collection`]：[`FeatureCollection`]、[`FeatureCollectionBuilder`]、[`RowView`]、[`RowIter`]、[`Feature`]。
//!
//! 坐标维度：[`CoordDim`] 支持 XY / XYZ / XYM / XYZM；几何模型（`hgis_geom::Geometry`）
//! 为二维，构建器默认 XY，可显式指定维度（Z/M 槽位按 `push_zm` 或 0 填充）。
//!
//! 零拷贝：几何数组与属性列的 `slice` 共享 `Arc` 缓冲，仅调整元素偏移与有效性位图偏移；
//! [`GeometryArray::shares_buffers_with`] / [`Column::shares_buffers_with`] 可用于断言。

pub mod bitmap;
pub mod collection;
pub mod column;
pub mod geometry;
pub mod schema;

pub use bitmap::{Bitmap, BitmapBuilder};
pub use collection::{Feature, FeatureCollection, FeatureCollectionBuilder, RowIter, RowView};
pub use column::{
    BinaryArray, BooleanArray, Column, ColumnBuilder, Float32Array, Float64Array, Int32Array,
    Int64Array, Scalar, StringArray,
};
pub use geometry::{
    CoordBuffer, CoordBufferBuilder, CoordDim, GeometryArray, GeometryArrayBuilder,
    LineStringArray, LineStringArrayBuilder, MultiLineStringArray, MultiLineStringArrayBuilder,
    MultiPointArray, MultiPointArrayBuilder, MultiPolygonArray, MultiPolygonArrayBuilder,
    PointArray, PointArrayBuilder, PolygonArray, PolygonArrayBuilder,
};
pub use schema::{Field, FieldType, Schema};

#[cfg(test)]
mod tests;
