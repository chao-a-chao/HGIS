//! `model` 模块测试：位图、Schema、几何数组、属性列、FeatureCollection、
//! 行视图、选择/过滤位图、零拷贝切片、追加、序列化与百万要素内存预算。

use hgis_geom::{
    Coord, Extent, GeoArrowType, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon,
    Point, Polygon,
};

use crate::error::{DataError, Result};
use crate::model::bitmap::{Bitmap, BitmapBuilder};
use crate::model::collection::{Feature, FeatureCollection, FeatureCollectionBuilder};
use crate::model::column::{
    BinaryArray, BooleanArray, Column, ColumnBuilder, Float32Array, Float64Array, Int32Array,
    Int64Array, Scalar, StringArray,
};
use crate::model::geometry::{
    CoordBufferBuilder, CoordDim, GeometryArray, GeometryArrayBuilder, LineStringArrayBuilder,
    MultiLineStringArrayBuilder, MultiPointArrayBuilder, MultiPolygonArrayBuilder, PointArray,
    PointArrayBuilder, PolygonArrayBuilder,
};
use crate::model::schema::{Field, FieldType, Schema};

fn sample_polygon() -> Polygon {
    Polygon::with_interiors(
        LineString::from_xy(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (0.0, 0.0),
        ]),
        vec![LineString::from_xy(&[
            (2.0, 2.0),
            (4.0, 2.0),
            (4.0, 4.0),
            (2.0, 4.0),
            (2.0, 2.0),
        ])],
    )
}

fn sample_multi_polygon() -> MultiPolygon {
    MultiPolygon::new(vec![
        sample_polygon(),
        Polygon::new(LineString::from_xy(&[
            (20.0, 20.0),
            (30.0, 20.0),
            (30.0, 30.0),
            (20.0, 30.0),
            (20.0, 20.0),
        ])),
    ])
}

fn points_schema() -> Schema {
    Schema::new(
        vec![
            Field::new("id", FieldType::Int64).with_nullable(false),
            Field::new("name", FieldType::Utf8),
            Field::new("score", FieldType::Float64),
        ],
        GeoArrowType::Point,
    )
    .unwrap()
}

fn sample_points_collection() -> FeatureCollection {
    let mut builder = FeatureCollectionBuilder::new(points_schema())
        .unwrap()
        .with_crs("EPSG:4490")
        .with_fids();
    builder
        .push(
            Some(&Geometry::Point(Point::new(116.4, 39.9))),
            &[
                Scalar::Int64(1),
                Scalar::Utf8("北京".to_string()),
                Scalar::Float64(9.5),
            ],
        )
        .unwrap();
    builder
        .push(
            Some(&Geometry::Point(Point::new(121.47, 31.23))),
            &[
                Scalar::Int64(2),
                Scalar::Utf8("上海".to_string()),
                Scalar::Float64(8.5),
            ],
        )
        .unwrap();
    builder
        .push(
            None,
            &[Scalar::Int64(3), Scalar::Null, Scalar::Float64(7.0)],
        )
        .unwrap();
    builder
        .push(
            Some(&Geometry::Point(Point::new(113.26, 23.13))),
            &[
                Scalar::Int64(4),
                Scalar::Utf8("广州".to_string()),
                Scalar::Float64(9.0),
            ],
        )
        .unwrap();
    builder.finish().unwrap()
}

fn assert_collections_equal(left: &FeatureCollection, right: &FeatureCollection) {
    assert_eq!(left.schema(), right.schema());
    assert_eq!(left.len(), right.len());
    assert_eq!(left.crs(), right.crs());
    assert_eq!(left.selection(), right.selection());
    assert_eq!(
        left.geometry().geometry_type(),
        right.geometry().geometry_type()
    );
    assert_eq!(left.geometry().dim(), right.geometry().dim());
    assert_eq!(left.selected_count(), right.selected_count());
    assert_eq!(
        left.fids().map(|fids| fids.values_raw().to_vec()),
        right.fids().map(|fids| fids.values_raw().to_vec())
    );
    for index in 0..left.len() {
        assert_eq!(
            left.geometry().is_null(index),
            right.geometry().is_null(index),
            "第 {index} 行空几何标记不一致"
        );
        assert_eq!(
            left.geometry().get(index),
            right.geometry().get(index),
            "第 {index} 行几何不一致"
        );
        for column_index in 0..left.columns().len() {
            assert_eq!(
                left.columns()[column_index].scalar(index),
                right.columns()[column_index].scalar(index),
                "第 {index} 行第 {column_index} 列不一致"
            );
        }
        assert_eq!(left.is_selected(index), right.is_selected(index));
    }
}

// ---------------------------------------------------------------------------
// 位图
// ---------------------------------------------------------------------------

#[test]
fn model_bitmap_basics() {
    let mut builder = BitmapBuilder::with_capacity(10);
    for value in [
        true, false, true, true, false, false, true, false, false, true,
    ] {
        builder.push(value);
    }
    let bitmap = builder.finish();
    assert_eq!(bitmap.len(), 10);
    assert_eq!(bitmap.count_ones(), 5);
    assert_eq!(bitmap.count_zeros(), 5);
    assert_eq!(bitmap.indices().collect::<Vec<_>>(), vec![0, 2, 3, 6, 9]);
    assert!(bitmap.get(0));
    assert!(!bitmap.get(1));
    assert_eq!(bitmap.try_get(10), None);
    assert!(!bitmap.is_all_set());
    assert!(!bitmap.is_all_unset());
    assert_eq!(bitmap.iter().filter(|&v| v).count(), 5);

    let all_set = Bitmap::new(70, true);
    assert!(all_set.is_all_set());
    assert_eq!(all_set.count_ones(), 70);
    let all_unset = Bitmap::new(70, false);
    assert!(all_unset.is_all_unset());
    assert_eq!(Bitmap::empty().len(), 0);
    assert!(Bitmap::empty().is_all_set());

    let from_bools = Bitmap::from_bools(&[true, false, true]);
    assert_eq!(from_bools, Bitmap::from_indices(3, [0, 2]).unwrap());
    assert!(matches!(
        Bitmap::from_indices(3, [3]),
        Err(DataError::InvalidSelection(_))
    ));

    // 位运算
    let left = Bitmap::from_bools(&[true, true, false, false]);
    let right = Bitmap::from_bools(&[true, false, true, false]);
    assert_eq!(
        left.and(&right).unwrap().iter().collect::<Vec<_>>(),
        vec![true, false, false, false]
    );
    assert_eq!(
        left.or(&right).unwrap().iter().collect::<Vec<_>>(),
        vec![true, true, true, false]
    );
    assert_eq!(
        left.and_not(&right).unwrap().iter().collect::<Vec<_>>(),
        vec![false, true, false, false]
    );
    assert_eq!(
        left.not().iter().collect::<Vec<_>>(),
        vec![false, false, true, true]
    );
    assert!(matches!(
        left.and(&Bitmap::new(3, true)),
        Err(DataError::InvalidSelection(_))
    ));

    // 切片零拷贝
    let sliced = bitmap.slice(2, 5);
    assert_eq!(sliced.len(), 5);
    assert_eq!(
        sliced.iter().collect::<Vec<_>>(),
        vec![true, true, false, false, true]
    );
    assert!(sliced.shares_buffers_with(&bitmap));
    assert_eq!(sliced.count_ones(), 3);
    assert_eq!(sliced.indices().collect::<Vec<_>>(), vec![0, 1, 4]);
    assert_eq!(
        sliced.slice(1, 2).iter().collect::<Vec<_>>(),
        vec![true, false]
    );
}

#[test]
fn model_bitmap_serde_round_trip() {
    let bitmap = Bitmap::from_bools(&[true, false, true, true, false, true, false, false, true]);
    let sliced = bitmap.slice(3, 4);
    for value in [&bitmap, &sliced] {
        let json = serde_json::to_string(value).unwrap();
        let back: Bitmap = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value);
        assert_eq!(back.bit_offset(), value.bit_offset());
    }
    assert!(serde_json::from_str::<Bitmap>(r#"{"len":10,"bit_offset":0,"words":[]}"#).is_err());
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

#[test]
fn model_schema_validation_and_lookup() {
    let schema = points_schema();
    assert_eq!(schema.len(), 3);
    assert!(!schema.is_empty());
    assert_eq!(schema.geometry_name(), "geometry");
    assert_eq!(schema.geometry_type(), GeoArrowType::Point);
    assert_eq!(schema.field_index("name"), Some(1));
    assert_eq!(
        schema.field("score").unwrap().data_type(),
        FieldType::Float64
    );
    assert!(!schema.field("id").unwrap().is_nullable());
    assert!(schema.field("missing").is_none());
    assert!(FieldType::Int64.is_numeric());
    assert!(!FieldType::Utf8.is_numeric());
    assert_eq!(FieldType::Binary.name(), "binary");

    let custom = schema.clone().with_geometry_name("geom").unwrap();
    assert_eq!(custom.geometry_name(), "geom");

    let duplicate = Schema::new(
        vec![
            Field::new("a", FieldType::Int64),
            Field::new("a", FieldType::Utf8),
        ],
        GeoArrowType::Point,
    );
    assert!(matches!(duplicate, Err(DataError::InvalidSchema(_))));

    let empty_name = Schema::new(
        vec![Field::new("  ", FieldType::Int64)],
        GeoArrowType::Point,
    );
    assert!(matches!(empty_name, Err(DataError::InvalidSchema(_))));

    let conflict = Schema::new(
        vec![Field::new("geometry", FieldType::Int64)],
        GeoArrowType::Point,
    );
    assert!(matches!(conflict, Err(DataError::InvalidSchema(_))));

    let json = serde_json::to_string(&schema).unwrap();
    let back: Schema = serde_json::from_str(&json).unwrap();
    assert_eq!(back, schema);
}

// ---------------------------------------------------------------------------
// 几何数组
// ---------------------------------------------------------------------------

#[test]
fn model_point_array_builder_slice_and_serde() {
    let mut builder = PointArrayBuilder::new();
    builder.push_coord(Coord::new(1.0, 2.0));
    builder.push_null();
    builder.push_point(&Point::new(3.0, 4.0));
    let array = builder.finish();
    assert_eq!(array.len(), 3);
    assert!(!array.is_null(0));
    assert!(array.is_null(1));
    assert_eq!(array.coord(0), Some(Coord::new(1.0, 2.0)));
    assert_eq!(array.coord(1), None);
    assert_eq!(array.get(2), Some(Geometry::Point(Point::new(3.0, 4.0))));
    assert_eq!(array.extent().unwrap().to_array(), [1.0, 2.0, 3.0, 4.0]);
    assert!(array.validate().is_ok());
    assert_eq!(
        array.memory_size(),
        3 * 2 * 8 + array.validity().memory_size()
    );

    // 零拷贝切片
    let sliced = array.slice(1, 2);
    assert_eq!(sliced.len(), 2);
    assert!(sliced.is_null(0));
    assert_eq!(sliced.coord(1), Some(Coord::new(3.0, 4.0)));
    assert!(sliced.shares_buffers_with(&array));
    assert_eq!(sliced.offset(), 1);
    assert_eq!(sliced.extent().unwrap().to_array(), [3.0, 4.0, 3.0, 4.0]);

    // serde 往返（含切片）
    for value in [&array, &sliced] {
        let wrapped = GeometryArray::Point(value.clone());
        let json = serde_json::to_string(&wrapped).unwrap();
        let back: GeometryArray = serde_json::from_str(&json).unwrap();
        assert_eq!(back.geometry_type(), GeoArrowType::Point);
        assert_eq!(back.len(), value.len());
        for index in 0..value.len() {
            assert_eq!(back.is_null(index), value.is_null(index));
            assert_eq!(
                back.get(index),
                value
                    .coord(index)
                    .map(|coord| Geometry::Point(Point::from_coord(coord)))
            );
        }
        assert!(back.validate().is_ok());
    }

    // 由坐标序列快速构造
    let from_coords = PointArray::from_coords(&[Coord::new(5.0, 6.0), Coord::new(7.0, 8.0)]);
    assert_eq!(from_coords.len(), 2);
    assert_eq!(from_coords.coord(1), Some(Coord::new(7.0, 8.0)));
}

#[test]
fn model_coord_dimensions_z_and_m() {
    let mut builder = PointArrayBuilder::with_dim(CoordDim::Xyzm);
    builder.push_coord_zm(Coord::new(1.0, 2.0), Some(3.0), Some(4.0));
    builder.push_coord(Coord::new(5.0, 6.0));
    let array = builder.finish();
    assert_eq!(array.coords().dim(), CoordDim::Xyzm);
    assert_eq!(array.coords().dim().dimension(), 4);
    assert!(array.coords().dim().has_z() && array.coords().dim().has_m());
    assert_eq!(array.coords().coord(0), Coord::new(1.0, 2.0));
    assert_eq!(array.coords().z(0), Some(3.0));
    assert_eq!(array.coords().m(0), Some(4.0));
    assert_eq!(array.coords().z(1), Some(0.0));
    assert_eq!(array.coords().m(1), Some(0.0));
    assert_eq!(
        array.memory_size(),
        2 * 4 * 8 + array.validity().memory_size()
    );

    let xyz = CoordDim::Xyz;
    assert!(xyz.has_z() && !xyz.has_m());
    assert_eq!(xyz.dimension(), 3);
    assert_eq!(CoordDim::Xym.name(), "xym");
    assert_eq!(CoordDim::Xy.dimension(), 2);

    let mut buffer = CoordBufferBuilder::with_capacity(CoordDim::Xyz, 2);
    buffer.push_zm(Coord::new(1.0, 2.0), Some(10.0), None);
    assert_eq!(buffer.len(), 1);
    let buffer = buffer.finish();
    assert_eq!(buffer.z(0), Some(10.0));
    assert_eq!(buffer.m(0), None);

    // 几何数组保留维度
    let mut array_builder = GeometryArrayBuilder::new_with_dim(GeoArrowType::Point, CoordDim::Xyz);
    array_builder
        .push(&Geometry::Point(Point::new(9.0, 8.0)))
        .unwrap();
    let array = array_builder.finish().unwrap();
    assert_eq!(array.dim(), CoordDim::Xyz);
}

#[test]
fn model_line_and_polygon_arrays() {
    let line_a = LineString::from_xy(&[(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)]);
    let line_empty = LineString::new(Vec::new());
    let mut builder = LineStringArrayBuilder::new();
    builder.push_line(&line_a);
    builder.push_null();
    builder.push_line(&line_empty);
    let lines = builder.finish().unwrap();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines.line(0), Some(line_a.clone()));
    assert!(lines.is_null(1));
    assert_eq!(lines.line(1), None);
    assert_eq!(lines.line(2), Some(line_empty));
    assert_eq!(lines.offsets(), &[0, 3, 3, 3]);
    assert_eq!(lines.extent().unwrap().to_array(), [0.0, 0.0, 2.0, 1.0]);
    assert!(lines.validate().is_ok());

    let sliced = lines.slice(1, 2);
    assert!(sliced.is_null(0));
    assert_eq!(sliced.line(1), Some(LineString::new(Vec::new())));
    assert!(sliced.shares_buffers_with(&lines));
    let json = serde_json::to_string(&GeometryArray::LineString(sliced.clone())).unwrap();
    let back: GeometryArray = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), 2);
    assert!(back.is_null(0));
    assert_eq!(
        back.get(1),
        Some(Geometry::LineString(LineString::new(Vec::new())))
    );

    // 面（带孔）+ 空面 + 空值
    let polygon = sample_polygon();
    let mut builder = PolygonArrayBuilder::new();
    builder.push_polygon(&polygon);
    builder.push_null();
    builder.push_polygon(&Polygon::empty());
    let polygons = builder.finish().unwrap();
    assert_eq!(polygons.len(), 3);
    assert_eq!(polygons.polygon(0), Some(polygon.clone()));
    assert!(polygons.is_null(1));
    assert_eq!(polygons.polygon(2), Some(Polygon::empty()));
    // 环偏移：外环 5 点、内环 5 点、空面的空外环 → [0, 5, 10, 10]；几何偏移：[0, 2, 2, 3]
    assert_eq!(polygons.ring_offsets(), &[0, 5, 10, 10]);
    assert_eq!(polygons.geom_offsets(), &[0, 2, 2, 3]);
    assert_eq!(
        polygons.extent().unwrap().to_array(),
        [0.0, 0.0, 10.0, 10.0]
    );
    assert!(polygons.validate().is_ok());

    let sliced = polygons.slice(1, 2);
    assert!(sliced.is_null(0));
    assert_eq!(sliced.polygon(1), Some(Polygon::empty()));
    assert!(sliced.shares_buffers_with(&polygons));
    let json = serde_json::to_string(&GeometryArray::Polygon(sliced.clone())).unwrap();
    let back: GeometryArray = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), 2);
    assert!(back.is_null(0));
    assert_eq!(back.get(1), Some(Geometry::Polygon(Polygon::empty())));
}

#[test]
fn model_multi_geometry_arrays() {
    let multi_point = MultiPoint::new(vec![Point::new(0.0, 0.0), Point::new(1.0, 2.0)]);
    let mut builder = MultiPointArrayBuilder::new();
    builder.push_multi_point(&multi_point);
    builder.push_null();
    builder.push_multi_point(&MultiPoint::new(vec![Point::new(5.0, 5.0)]));
    let points = builder.finish().unwrap();
    assert_eq!(points.len(), 3);
    assert_eq!(points.multi_point(0), Some(multi_point.clone()));
    assert!(points.is_null(1));
    assert_eq!(points.geom_offsets(), &[0, 2, 2, 3]);
    assert_eq!(points.extent().unwrap().to_array(), [0.0, 0.0, 5.0, 5.0]);
    assert!(points.validate().is_ok());
    let json = serde_json::to_string(&GeometryArray::MultiPoint(points.slice(1, 2))).unwrap();
    let back: GeometryArray = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), 2);
    assert!(back.is_null(0));
    assert_eq!(
        back.get(1),
        Some(Geometry::MultiPoint(MultiPoint::new(vec![Point::new(
            5.0, 5.0
        )])))
    );

    let multi_line = MultiLineString::new(vec![
        LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0)]),
        LineString::from_xy(&[(2.0, 0.0), (3.0, 0.0), (4.0, 0.0)]),
    ]);
    let mut builder = MultiLineStringArrayBuilder::new();
    builder.push_multi_line(&multi_line);
    builder.push_null();
    let lines = builder.finish().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines.multi_line_string(0), Some(multi_line.clone()));
    assert!(lines.is_null(1));
    assert_eq!(lines.line_offsets(), &[0, 2, 5]);
    assert_eq!(lines.geom_offsets(), &[0, 2, 2]);
    assert_eq!(lines.extent().unwrap().to_array(), [0.0, 0.0, 4.0, 0.0]);
    assert!(lines.validate().is_ok());
    let json = serde_json::to_string(&GeometryArray::MultiLineString(lines.clone())).unwrap();
    let back: GeometryArray = serde_json::from_str(&json).unwrap();
    assert_eq!(back.get(0), Some(Geometry::MultiLineString(multi_line)));

    let multi_polygon = sample_multi_polygon();
    let mut builder = MultiPolygonArrayBuilder::new();
    builder.push_multi_polygon(&multi_polygon);
    builder.push_null();
    builder.push_multi_polygon(&MultiPolygon::new(vec![Polygon::empty()]));
    let polygons = builder.finish().unwrap();
    assert_eq!(polygons.len(), 3);
    assert_eq!(polygons.multi_polygon(0), Some(multi_polygon.clone()));
    assert!(polygons.is_null(1));
    assert_eq!(
        polygons.multi_polygon(2),
        Some(MultiPolygon::new(vec![Polygon::empty()]))
    );
    // 面 0：2 环 + 1 环 = 3 环；面 1：空面的空外环 1 环
    assert_eq!(polygons.ring_offsets(), &[0, 5, 10, 15, 15]);
    assert_eq!(polygons.poly_offsets(), &[0, 2, 3, 4]);
    assert_eq!(polygons.geom_offsets(), &[0, 2, 2, 3]);
    assert_eq!(
        polygons.extent().unwrap().to_array(),
        [0.0, 0.0, 30.0, 30.0]
    );
    assert!(polygons.validate().is_ok());
    let json = serde_json::to_string(&GeometryArray::MultiPolygon(polygons.slice(0, 2))).unwrap();
    let back: GeometryArray = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), 2);
    assert_eq!(back.get(0), Some(Geometry::MultiPolygon(multi_polygon)));
    assert!(back.is_null(1));
}

#[test]
fn model_geometry_array_builder_concat_and_errors() {
    let mut builder = GeometryArrayBuilder::new(GeoArrowType::Point);
    builder
        .push(&Geometry::Point(Point::new(0.0, 0.0)))
        .unwrap();
    builder.push_null();
    builder
        .push(&Geometry::Point(Point::new(1.0, 1.0)))
        .unwrap();
    let array = builder.finish().unwrap();
    assert_eq!(array.geometry_type(), GeoArrowType::Point);
    assert_eq!(array.len(), 3);
    assert_eq!(array.validity().len(), 3);
    assert!(array.validate().is_ok());

    // 类型不匹配
    let mut wrong = GeometryArrayBuilder::new(GeoArrowType::Point);
    let err = wrong
        .push(&Geometry::LineString(LineString::from_xy(&[
            (0.0, 0.0),
            (1.0, 1.0),
        ])))
        .unwrap_err();
    assert!(matches!(err, DataError::InvalidGeometry(_)));
    assert!(err.to_string().contains("geoarrow.point"));

    // 非有限坐标
    let mut nan = GeometryArrayBuilder::new(GeoArrowType::Point);
    assert!(
        nan.push(&Geometry::Point(Point::new(f64::NAN, 0.0)))
            .is_err()
    );

    // 由可选几何序列构造
    let array = GeometryArray::from_optional_geometries(
        GeoArrowType::Point,
        vec![Some(Geometry::Point(Point::new(2.0, 3.0))), None],
    )
    .unwrap();
    assert_eq!(array.len(), 2);
    assert!(array.is_null(1));
    assert_eq!(array.extent().unwrap().to_array(), [2.0, 3.0, 2.0, 3.0]);

    // 拼接
    let other = GeometryArray::from_optional_geometries(
        GeoArrowType::Point,
        vec![Some(Geometry::Point(Point::new(4.0, 5.0)))],
    )
    .unwrap();
    let merged = array.concat(&other).unwrap();
    assert_eq!(merged.len(), 3);
    assert!(merged.is_null(1));
    assert_eq!(merged.get(2), Some(Geometry::Point(Point::new(4.0, 5.0))));

    // 类型不一致的拼接报错
    let lines = GeometryArrayBuilder::new(GeoArrowType::LineString)
        .finish()
        .unwrap();
    assert!(matches!(
        array.concat(&lines),
        Err(DataError::InvalidGeometry(_))
    ));
}

// ---------------------------------------------------------------------------
// 属性列
// ---------------------------------------------------------------------------

#[test]
fn model_columns_all_types() {
    let bools = Column::Bool(BooleanArray::from_values([true, false, true]));
    let int32 = Column::Int32(Int32Array::from_values(vec![1, 2, 3]));
    let int64 = Column::Int64(Int64Array::from_values(vec![10, 20, 30]));
    let float32 = Column::Float32(Float32Array::from_values(vec![1.5, 2.5, 3.5]));
    let float64 = Column::Float64(Float64Array::from_values(vec![0.1, 0.2, 0.3]));
    let utf8 = Column::Utf8(StringArray::from_strings(vec![
        Some("甲"),
        None,
        Some("丙"),
    ]));
    let binary = Column::Binary(BinaryArray::from_bytes(vec![
        Some(vec![1u8, 2, 3]),
        None,
        Some(vec![]),
    ]));

    assert_eq!(bools.data_type(), FieldType::Bool);
    assert_eq!(int32.data_type(), FieldType::Int32);
    assert_eq!(int64.data_type(), FieldType::Int64);
    assert_eq!(float32.data_type(), FieldType::Float32);
    assert_eq!(float64.data_type(), FieldType::Float64);
    assert_eq!(utf8.data_type(), FieldType::Utf8);
    assert_eq!(binary.data_type(), FieldType::Binary);

    assert_eq!(bools.scalar(1), Scalar::Bool(false));
    assert_eq!(int32.scalar(2), Scalar::Int32(3));
    assert_eq!(int64.scalar(0), Scalar::Int64(10));
    assert_eq!(float32.scalar(1), Scalar::Float32(2.5));
    assert_eq!(float64.scalar(2), Scalar::Float64(0.3));
    assert_eq!(utf8.scalar(0), Scalar::Utf8("甲".to_string()));
    assert_eq!(utf8.scalar(1), Scalar::Null);
    assert!(utf8.is_null(1));
    assert!(!utf8.is_valid(1));
    assert_eq!(utf8.get(1), None);
    assert_eq!(binary.scalar(0), Scalar::Binary(vec![1, 2, 3]));
    assert_eq!(binary.scalar(2), Scalar::Binary(vec![]));
    assert!(binary.is_null(1));

    assert_eq!(Scalar::Int32(5).as_i64(), Some(5));
    assert_eq!(Scalar::Float32(1.5).as_f64(), Some(1.5));
    assert_eq!(Scalar::Utf8("x".to_string()).as_str(), Some("x"));
    assert_eq!(Scalar::Binary(vec![9]).as_bytes(), Some(&[9u8][..]));
    assert!(Scalar::Null.is_null());
    assert_eq!(Scalar::Null.data_type(), None);
    assert_eq!(Scalar::Bool(true).as_bool(), Some(true));

    let nulls = Column::nulls(FieldType::Utf8, 2);
    assert_eq!(nulls.len(), 2);
    assert!(nulls.is_null(0) && nulls.is_null(1));
    let nulls_i64 = Column::nulls(FieldType::Int64, 2);
    assert_eq!(nulls_i64.len(), 2);
    assert_eq!(nulls_i64.scalar(1), Scalar::Null);

    // 空值 + 类型化数组构造
    let validity = Bitmap::from_bools(&[true, false, true]);
    let with_nulls = Int64Array::new(vec![1, 0, 3], validity).unwrap();
    assert_eq!(with_nulls.get(1), None);
    assert_eq!(with_nulls.scalar(2), Scalar::Int64(3));
    assert!(matches!(
        Int64Array::new(vec![1, 2], Bitmap::from_bools(&[true])),
        Err(DataError::InvalidColumn(_))
    ));
}

#[test]
fn model_column_slice_concat_and_serde() {
    let utf8 = Column::Utf8(StringArray::from_strings(vec![
        Some("a"),
        None,
        Some("ccc"),
        Some("dddd"),
    ]));
    let sliced = utf8.slice(1, 2);
    assert_eq!(sliced.len(), 2);
    assert!(sliced.is_null(0));
    assert_eq!(sliced.scalar(1), Scalar::Utf8("ccc".to_string()));
    assert!(sliced.shares_buffers_with(&utf8));

    let numeric = Column::Float64(Float64Array::from_values(vec![1.0, 2.0, 3.0]));
    let sliced_num = numeric.slice(1, 2);
    assert_eq!(sliced_num.scalar(0), Scalar::Float64(2.0));
    assert!(sliced_num.shares_buffers_with(&numeric));

    // 拼接
    let merged = utf8.concat(&sliced).unwrap();
    assert_eq!(merged.len(), 6);
    assert_eq!(merged.scalar(0), Scalar::Utf8("a".to_string()));
    assert_eq!(merged.scalar(5), Scalar::Utf8("ccc".to_string()));
    assert!(matches!(
        utf8.concat(&numeric),
        Err(DataError::InvalidColumn(_))
    ));

    // 全类型 serde 往返（含切片）
    let columns = vec![
        Column::Bool(BooleanArray::from_values([true, false, true])),
        Column::Int32(Int32Array::from_values(vec![1, 2, 3])),
        Column::Int64(Int64Array::from_values(vec![10, 20, 30])),
        Column::Float32(Float32Array::from_values(vec![1.5, 2.5, 3.5])),
        Column::Float64(Float64Array::from_values(vec![0.1, 0.2, 0.3])),
        utf8.clone(),
        Column::Binary(BinaryArray::from_bytes(vec![
            Some(vec![1u8, 2]),
            None,
            Some(vec![3u8]),
        ])),
    ];
    for column in &columns {
        let json = serde_json::to_string(column).unwrap();
        let back: Column = serde_json::from_str(&json).unwrap();
        assert_eq!(back.data_type(), column.data_type());
        assert_eq!(back.len(), column.len());
        for index in 0..column.len() {
            assert_eq!(back.scalar(index), column.scalar(index));
        }
    }
    let json = serde_json::to_string(&sliced).unwrap();
    let back: Column = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), 2);
    assert!(back.is_null(0));
    assert_eq!(back.scalar(1), Scalar::Utf8("ccc".to_string()));
}

#[test]
fn model_column_builder_errors() {
    let mut builder = ColumnBuilder::new(FieldType::Int64);
    builder.push(&Scalar::Int64(1)).unwrap();
    builder.push(&Scalar::Null).unwrap();
    builder.push(&Scalar::Int64(3)).unwrap();
    let column = builder.finish().unwrap();
    assert_eq!(column.len(), 3);
    assert_eq!(column.scalar(1), Scalar::Null);
    assert_eq!(column.scalar(2), Scalar::Int64(3));

    let mut wrong = ColumnBuilder::new(FieldType::Int64);
    let err = wrong.push(&Scalar::Utf8("x".to_string())).unwrap_err();
    assert!(matches!(err, DataError::InvalidColumn(_)));
    assert!(err.to_string().contains("int64"));
    assert_eq!(wrong.len(), 0);

    let mut utf8 = ColumnBuilder::new(FieldType::Utf8);
    utf8.push(&Scalar::Utf8("你好".to_string())).unwrap();
    utf8.push(&Scalar::Null).unwrap();
    let column = utf8.finish().unwrap();
    assert_eq!(column.scalar(0), Scalar::Utf8("你好".to_string()));
    assert!(column.is_null(1));

    // 非法 UTF-8 字符串数组拒绝
    let bad = StringArray::new(vec![0xFF, 0xFE], vec![0, 2], Bitmap::new(1, true));
    assert!(matches!(bad, Err(DataError::InvalidColumn(_))));
}

// ---------------------------------------------------------------------------
// FeatureCollection
// ---------------------------------------------------------------------------

#[test]
fn model_collection_build_rows_and_extent() {
    let collection = sample_points_collection();
    assert_eq!(collection.len(), 4);
    assert!(!collection.is_empty());
    assert_eq!(collection.crs(), Some("EPSG:4490"));
    assert_eq!(collection.schema().len(), 3);
    assert_eq!(collection.columns().len(), 3);
    assert_eq!(collection.column_index("name"), Some(1));
    assert!(collection.column("name").is_some());
    assert!(collection.column("missing").is_none());
    assert_eq!(
        collection.extent().unwrap().to_array(),
        [113.26, 23.13, 121.47, 39.9]
    );
    assert_eq!(collection.selected_count(), 0);
    assert_eq!(collection.fids().unwrap().len(), 4);
    assert_eq!(collection.fid(2), Some(2));

    let row = collection.row(0).unwrap();
    assert_eq!(row.index(), 0);
    assert_eq!(row.fid(), Some(0));
    assert_eq!(
        row.geometry(),
        Some(Geometry::Point(Point::new(116.4, 39.9)))
    );
    assert!(!row.is_null_geometry());
    assert_eq!(row.attribute(0), Scalar::Int64(1));
    assert_eq!(row.get("name"), Some(Scalar::Utf8("北京".to_string())));
    assert_eq!(row.get("score"), Some(Scalar::Float64(9.5)));
    assert_eq!(row.get("missing"), None);
    assert_eq!(row.attributes().len(), 3);
    assert!(!row.is_selected());

    let null_row = collection.row(2).unwrap();
    assert!(null_row.is_null_geometry());
    assert_eq!(null_row.geometry(), None);
    assert_eq!(null_row.get("name"), Some(Scalar::Null));

    let feature = row.to_feature();
    assert_eq!(feature.fid, Some(0));
    assert_eq!(feature.attributes.len(), 3);
    assert!(collection.row(4).is_none());

    let rows: Vec<_> = collection.rows().collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3].get("name"), Some(Scalar::Utf8("广州".to_string())));

    // 空集合
    let empty = FeatureCollection::empty(points_schema()).unwrap();
    assert_eq!(empty.len(), 0);
    assert!(empty.is_empty());
    assert_eq!(empty.extent(), None);
    assert_eq!(empty.rows().count(), 0);
}

#[test]
fn model_collection_selection_filter_and_take() {
    let mut collection = sample_points_collection();
    assert_eq!(collection.select_indices([0, 2]).unwrap(), 2);
    assert_eq!(collection.selected_count(), 2);
    assert!(collection.is_selected(0));
    assert!(!collection.is_selected(1));
    assert!(collection.is_selected(2));
    assert_eq!(
        collection
            .selected_rows()
            .map(|row| row.index())
            .collect::<Vec<_>>(),
        vec![0, 2]
    );

    // 越界下标报错且不修改原选择
    assert!(matches!(
        collection.select_indices([0, 9]),
        Err(DataError::InvalidSelection(_))
    ));
    assert_eq!(collection.selected_count(), 2);

    // 按谓词选择：score >= 9.0
    let count = collection.select_where(
        |row| matches!(row.get("score"), Some(Scalar::Float64(value)) if value >= 9.0),
    );
    assert_eq!(count, 2);
    assert_eq!(
        collection
            .selected_rows()
            .map(|row| row.index())
            .collect::<Vec<_>>(),
        vec![0, 3]
    );

    // 位图过滤
    let mask = Bitmap::from_bools(&[false, true, true, false]);
    let filtered = collection.filter(&mask).unwrap();
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered.row(0).unwrap().fid(), Some(1));
    assert_eq!(filtered.row(1).unwrap().fid(), Some(2));
    assert!(filtered.row(1).unwrap().is_null_geometry());
    assert_eq!(filtered.selected_count(), 0);
    assert_eq!(filtered.crs(), Some("EPSG:4490"));
    assert_eq!(filtered.fids().unwrap().len(), 2);
    assert!(matches!(
        collection.filter(&Bitmap::new(2, true)),
        Err(DataError::InvalidSelection(_))
    ));

    // 按行下标提取
    let taken = collection.take(&[3, 0]).unwrap();
    assert_eq!(taken.len(), 2);
    assert_eq!(taken.row(0).unwrap().fid(), Some(3));
    assert_eq!(taken.row(1).unwrap().fid(), Some(0));
    assert!(matches!(
        collection.take(&[4]),
        Err(DataError::InvalidSelection(_))
    ));

    collection.select_all();
    assert_eq!(collection.selected_count(), 4);
    collection.clear_selection();
    assert_eq!(collection.selected_count(), 0);
    assert!(matches!(
        collection.set_selection(Bitmap::new(2, true)),
        Err(DataError::InvalidSelection(_))
    ));
}

#[test]
fn model_collection_slice_zero_copy() {
    let mut collection = sample_points_collection();
    collection.select_indices([1, 2]).unwrap();
    let sliced = collection.slice(1, 2);
    assert_eq!(sliced.len(), 2);
    assert_eq!(sliced.row(0).unwrap().fid(), Some(1));
    assert_eq!(sliced.row(1).unwrap().fid(), Some(2));
    assert_eq!(
        sliced.row(0).unwrap().geometry(),
        Some(Geometry::Point(Point::new(121.47, 31.23)))
    );
    assert!(sliced.row(1).unwrap().is_null_geometry());
    assert_eq!(
        sliced.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("上海".to_string()))
    );
    assert!(sliced.geometry().shares_buffers_with(collection.geometry()));
    for (left, right) in sliced.columns().iter().zip(collection.columns()) {
        assert!(left.shares_buffers_with(right));
    }
    assert!(
        sliced
            .fids()
            .unwrap()
            .shares_buffers_with(collection.fids().unwrap())
    );
    assert!(
        sliced
            .selection()
            .shares_buffers_with(collection.selection())
    );
    assert_eq!(sliced.selected_count(), 2);
    assert!(sliced.is_selected(0) && sliced.is_selected(1));
    assert_eq!(sliced.crs(), Some("EPSG:4490"));

    // 二次切片仍共享缓冲
    let inner = sliced.slice(1, 1);
    assert_eq!(inner.len(), 1);
    assert!(inner.row(0).unwrap().is_null_geometry());
    assert!(inner.geometry().shares_buffers_with(collection.geometry()));
}

#[test]
fn model_collection_append_and_errors() {
    let mut left = sample_points_collection();
    left.select_indices([0]).unwrap();

    let mut right_builder = FeatureCollectionBuilder::new(points_schema())
        .unwrap()
        .with_crs("EPSG:4490")
        .with_fids();
    right_builder
        .push_feature(&Feature {
            fid: Some(5),
            geometry: Some(Geometry::Point(Point::new(104.06, 30.67))),
            attributes: vec![
                Scalar::Int64(5),
                Scalar::Utf8("成都".to_string()),
                Scalar::Float64(8.0),
            ],
        })
        .unwrap();
    let mut right = right_builder.finish().unwrap();
    right.select_indices([0]).unwrap();

    left.append(&right).unwrap();
    assert_eq!(left.len(), 5);
    assert_eq!(left.row(4).unwrap().fid(), Some(5));
    assert_eq!(
        left.row(4).unwrap().get("name"),
        Some(Scalar::Utf8("成都".to_string()))
    );
    assert_eq!(left.selected_count(), 2);
    assert!(left.is_selected(0));
    assert!(left.is_selected(4));
    assert_eq!(
        left.extent().unwrap().to_array(),
        [104.06, 23.13, 121.47, 39.9]
    );
    assert_eq!(left.fids().unwrap().len(), 5);

    // Schema 不一致
    let other_schema = Schema::new(
        vec![Field::new("id", FieldType::Int64)],
        GeoArrowType::Point,
    )
    .unwrap();
    let other = FeatureCollection::empty(other_schema).unwrap();
    assert!(matches!(left.append(&other), Err(DataError::Append(_))));

    // CRS 不一致
    let different_crs = right.clone().with_crs("EPSG:4326");
    let before = left.len();
    assert!(matches!(
        left.append(&different_crs),
        Err(DataError::Append(_))
    ));
    assert_eq!(left.len(), before);

    // 要素 ID 存在性不一致
    let no_fids_builder = FeatureCollectionBuilder::new(points_schema())
        .unwrap()
        .with_crs("EPSG:4490");
    let no_fids = no_fids_builder.finish().unwrap();
    assert!(matches!(left.append(&no_fids), Err(DataError::Append(_))));
    assert_eq!(left.len(), before);
}

#[test]
fn model_collection_polygons_and_serde_round_trip() {
    let schema = Schema::new(
        vec![
            Field::new("id", FieldType::Int64).with_nullable(false),
            Field::new("active", FieldType::Bool),
            Field::new("ratio", FieldType::Float32),
            Field::new("blob", FieldType::Binary),
        ],
        GeoArrowType::Polygon,
    )
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema)
        .unwrap()
        .with_crs("EPSG:4490")
        .with_fids();
    builder
        .push(
            Some(&Geometry::Polygon(sample_polygon())),
            &[
                Scalar::Int64(1),
                Scalar::Bool(true),
                Scalar::Float32(0.5),
                Scalar::Binary(vec![1, 2]),
            ],
        )
        .unwrap();
    builder
        .push(
            None,
            &[
                Scalar::Int64(2),
                Scalar::Null,
                Scalar::Float32(1.5),
                Scalar::Null,
            ],
        )
        .unwrap();
    let mut collection = builder.finish().unwrap();
    collection.select_where(|row| row.fid() == Some(1));

    let json = serde_json::to_string(&collection).unwrap();
    let back: FeatureCollection = serde_json::from_str(&json).unwrap();
    assert_collections_equal(&collection, &back);
    assert_eq!(back.geometry().geometry_type(), GeoArrowType::Polygon);
    assert!(back.row(1).unwrap().is_null_geometry());
    assert_eq!(back.row(0).unwrap().get("active"), Some(Scalar::Bool(true)));
    assert_eq!(
        back.row(0).unwrap().get("blob"),
        Some(Scalar::Binary(vec![1, 2]))
    );
    assert!(back.is_selected(1));

    // 切片后的集合同样可序列化往返
    let sliced = collection.slice(1, 1);
    let json = serde_json::to_string(&sliced).unwrap();
    let back: FeatureCollection = serde_json::from_str(&json).unwrap();
    assert_collections_equal(&sliced, &back);
}

#[test]
fn model_collection_invalid_construction_errors() {
    let schema = points_schema();
    let point = Geometry::Point(Point::new(1.0, 2.0));
    let geometry =
        GeometryArray::from_optional_geometries(GeoArrowType::Point, vec![Some(point.clone())])
            .unwrap();

    // 几何类型与 Schema 不一致
    let line_geometry = GeometryArray::from_optional_geometries(
        GeoArrowType::LineString,
        vec![Some(Geometry::LineString(LineString::from_xy(&[
            (0.0, 0.0),
            (1.0, 1.0),
        ])))],
    )
    .unwrap();
    let columns_ok = vec![
        Column::Int64(Int64Array::from_values(vec![1])),
        Column::Utf8(StringArray::from_strings(vec![Some("a")])),
        Column::Float64(Float64Array::from_values(vec![1.0])),
    ];
    assert!(matches!(
        FeatureCollection::new(schema.clone(), line_geometry, columns_ok.clone()),
        Err(DataError::InvalidGeometry(_))
    ));

    // 属性列数量不一致
    assert!(matches!(
        FeatureCollection::new(schema.clone(), geometry.clone(), vec![]),
        Err(DataError::InvalidColumn(_))
    ));

    // 属性列类型不一致
    let mut wrong_type = columns_ok.clone();
    wrong_type[0] = Column::Int32(Int32Array::from_values(vec![1]));
    let err = FeatureCollection::new(schema.clone(), geometry.clone(), wrong_type).unwrap_err();
    assert!(matches!(err, DataError::InvalidColumn(_)));
    assert!(err.to_string().contains("id"));

    // 属性列长度不一致
    let mut wrong_len = columns_ok.clone();
    wrong_len[1] = Column::Utf8(StringArray::from_strings(vec![Some("a"), Some("b")]));
    assert!(matches!(
        FeatureCollection::new(schema.clone(), geometry.clone(), wrong_len),
        Err(DataError::InvalidColumn(_))
    ));

    let collection = FeatureCollection::new(schema.clone(), geometry, columns_ok).unwrap();
    // 要素 ID 长度不一致
    assert!(matches!(
        collection
            .clone()
            .with_fids(Int64Array::from_values(vec![1, 2])),
        Err(DataError::InvalidColumn(_))
    ));

    // 构建器校验：属性数量 / 类型 / 空值约束 / 几何类型
    let mut builder = FeatureCollectionBuilder::new(schema).unwrap();
    assert!(matches!(
        builder.push(Some(&point), &[Scalar::Int64(1)]),
        Err(DataError::InvalidColumn(_))
    ));
    assert!(matches!(
        builder.push(
            Some(&point),
            &[
                Scalar::Utf8("x".to_string()),
                Scalar::Null,
                Scalar::Float64(0.0)
            ]
        ),
        Err(DataError::InvalidColumn(_))
    ));
    // id 字段非空
    assert!(matches!(
        builder.push(
            Some(&point),
            &[Scalar::Null, Scalar::Null, Scalar::Float64(0.0)]
        ),
        Err(DataError::InvalidColumn(_))
    ));
    assert!(matches!(
        builder.push(
            Some(&Geometry::Point(Point::new(f64::INFINITY, 0.0))),
            &[Scalar::Int64(1), Scalar::Null, Scalar::Float64(0.0)]
        ),
        Err(DataError::Geom(_))
    ));
    // 失败后构建器仍为空
    assert!(builder.is_empty());
    builder
        .push(
            Some(&point),
            &[Scalar::Int64(1), Scalar::Null, Scalar::Float64(0.0)],
        )
        .unwrap();
    let finished = builder.finish().unwrap();
    assert_eq!(finished.len(), 1);

    // push_feature
    let mut builder = FeatureCollectionBuilder::new(points_schema())
        .unwrap()
        .with_fids();
    builder
        .push_feature(&Feature {
            fid: Some(42),
            geometry: Some(point),
            attributes: vec![
                Scalar::Int64(7),
                Scalar::Utf8("x".to_string()),
                Scalar::Float64(1.0),
            ],
        })
        .unwrap();
    let collection = builder.finish().unwrap();
    assert_eq!(collection.fid(0), Some(42));
}

#[test]
fn model_million_features_memory_budget() {
    const COUNT: usize = 1_000_000;
    let schema = Schema::new(
        vec![
            Field::new("id", FieldType::Int64).with_nullable(false),
            Field::new("value", FieldType::Float64).with_nullable(false),
        ],
        GeoArrowType::Point,
    )
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema).unwrap();
    for index in 0..COUNT {
        let x = 100.0 + (index % 1000) as f64 * 0.001;
        let y = 30.0 + (index / 1000) as f64 * 0.001;
        let geometry = Geometry::Point(Point::new(x, y));
        let attributes = [
            Scalar::Int64(index as i64),
            Scalar::Float64(index as f64 * 0.5),
        ];
        builder.push(Some(&geometry), &attributes).unwrap();
    }
    let mut collection = builder.finish().unwrap();
    assert_eq!(collection.len(), COUNT);

    // 内存预算：几何 16 MB + 属性列 16 MB + 位图约 0.5 MB ≈ 32.4 MB，预算 40 MiB
    let memory = collection.memory_size();
    assert!(
        memory <= 40 * 1024 * 1024,
        "百万点要素内存 {memory} 字节超过 40 MiB 预算"
    );
    assert!(memory >= 32_000_000, "内存统计偏低: {memory} 字节");

    let extent = collection.extent().unwrap();
    assert_eq!(extent, Extent::new(100.0, 30.0, 100.999, 30.999).unwrap());

    // 选择位图与按需访问
    let selected = collection.select_where(|row| row.fid().is_none() && row.index() % 2 == 0);
    // 无 fids 列时 fid() 为 None；偶数行选中
    assert_eq!(selected, COUNT / 2);
    assert_eq!(collection.selected_count(), COUNT / 2);
    assert_eq!(
        collection.row(123_456).unwrap().get("id"),
        Some(Scalar::Int64(123_456))
    );
    assert_eq!(
        collection.row(123_456).unwrap().get("value"),
        Some(Scalar::Float64(123_456.0 * 0.5))
    );

    // 零拷贝切片：10 万行共享全部底层缓冲
    let sliced = collection.slice(500_000, 100_000);
    assert_eq!(sliced.len(), 100_000);
    assert!(sliced.geometry().shares_buffers_with(collection.geometry()));
    for (left, right) in sliced.columns().iter().zip(collection.columns()) {
        assert!(left.shares_buffers_with(right));
    }
    assert_eq!(
        sliced.row(0).unwrap().get("id"),
        Some(Scalar::Int64(500_000))
    );
    assert_eq!(
        sliced.row(99_999).unwrap().get("id"),
        Some(Scalar::Int64(599_999))
    );
    assert!(sliced.geometry().get(0).is_some());
}

#[test]
fn model_public_result_alias_and_error_conversion() {
    fn check() -> Result<()> {
        let mut bitmap = Bitmap::from_indices(4, [0, 2])?;
        assert_eq!(bitmap.count_ones(), 2);
        bitmap = bitmap.not();
        assert_eq!(bitmap.count_ones(), 2);
        Ok(())
    }
    assert!(check().is_ok());
    let err: hgis_core::HgisError = DataError::InvalidSchema("x".to_string()).into();
    assert!(err.to_string().contains("Schema"));
}
