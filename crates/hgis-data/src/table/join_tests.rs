use super::*;
use crate::model::{Bitmap, Int64Array};
use crate::{FeatureCollectionBuilder, FieldType};
use hgis_geom::GeoArrowType;
use std::time::{Duration, Instant};

/// 按给定键类型构造可空键、可空金额的测试表。
fn sample(kind: FieldType, rows: &[(Scalar, Scalar)]) -> Table {
    let schema = Schema::new(
        vec![
            Field::new("key", kind),
            Field::new("amount", FieldType::Int64),
        ],
        GeoArrowType::Point,
    )
    .unwrap()
    .with_geometry_name("shape")
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema)
        .unwrap()
        .with_crs("EPSG:4326");
    for (key, amount) in rows {
        builder.push(None, &[key.clone(), amount.clone()]).unwrap();
    }
    Table::from_collection(builder.finish().unwrap())
}

/// 左表含未命中、空键和重复键，右表含重复匹配与空金额。
fn tables() -> (Table, Table) {
    use Scalar::{Int64 as I, Null};
    let mut left = sample(
        FieldType::Int64,
        &[(I(1), I(5)), (I(2), Null), (Null, Null), (I(1), Null)],
    )
    .collection()
    .clone()
    .with_fids(
        Int64Array::new(
            vec![8, 9, 0, 10],
            Bitmap::from_bools(&[true, true, false, true]),
        )
        .unwrap(),
    )
    .unwrap();
    left.select_indices([0]).unwrap();
    (
        Table::from_collection(left),
        sample(
            FieldType::Int32,
            &[
                (Scalar::Int32(1), I(7)),
                (Null, I(99)),
                (Scalar::Int32(1), Null),
                (Scalar::Int32(1), I(3)),
            ],
        ),
    )
}

/// 首条匹配可通过别名查询，移除和恢复均不污染底表。
#[test]
fn join_first_remove_restore() {
    let (left, right) = tables();
    let mut view = left
        .join(
            &right,
            "key",
            "key",
            JoinMode::First,
            &[JoinField::new("amount", "金额")],
        )
        .unwrap();
    let before = view.table().page(0, 10).unwrap();
    assert_eq!(before.value(0, "金额"), Some(&Scalar::Int64(7)));
    assert_eq!(before.value(1, "金额"), Some(&Scalar::Null));
    assert_eq!(before.value(2, "金额"), Some(&Scalar::Null));
    assert_eq!(view.status().matched_rows, 2);
    assert!(view.status().to_string().contains("已连接"));
    view.remove();
    view.remove();
    assert!(view.status().to_string().contains("已移除"));
    assert!(std::ptr::eq(left.collection(), view.table().collection()));
    view.restore();
    view.restore();
    assert_eq!(before.rows, view.table().page(0, 10).unwrap().rows);
    assert!(left.schema().field("金额").is_none());
}

/// 展开保持左右源序、空 fid 和选择状态，别名参与排序分页。
#[test]
fn join_many() {
    let (left, right) = tables();
    let view = left
        .join(
            &right,
            "key",
            "key",
            JoinMode::All,
            &[JoinField::new("amount", "v")],
        )
        .unwrap();
    let table = view.table();
    assert_eq!(table.len(), 8);
    assert_eq!(table.schema().geometry_name(), "shape");
    assert_eq!(table.crs(), Some("EPSG:4326"));
    assert_eq!(table.collection().selected_count(), 3);
    assert_eq!(table.fid_at(2), Some(8));
    assert_eq!(table.fid_at(4), None);
    let page = table.page(0, 8).unwrap();
    assert_eq!(page.value(1, "v"), Some(&Scalar::Null));
    assert_eq!(page.value(2, "v"), Some(&Scalar::Int64(3)));
    let sorted = table
        .query(
            &TableQuery::new()
                .with_columns(["v"])
                .with_sort(SortKey::asc("v"))
                .with_page_size(2),
        )
        .unwrap();
    assert_eq!(sorted.rows[1].fid, Some(10));
    assert_eq!(sorted.value(0, "v"), Some(&Scalar::Int64(3)));
}

/// 汇总按键跳过空值，未匹配组仅计数返回零。
#[test]
fn join_summary() {
    use Aggregate::*;
    let (left, right) = tables();
    let fields =
        [Count, Sum, Mean, Min, Max].map(|op| JoinField::summary("amount", format!("{op:?}"), op));
    let view = left
        .join(&right, "key", "key", JoinMode::Summary, &fields)
        .unwrap();
    let page = view.table().page(0, 10).unwrap();
    use Scalar::{Int64 as I, Null};
    assert_eq!(
        &page.rows[0].values[2..],
        &[I(2), I(10), Scalar::Float64(5.), I(3), I(7)]
    );
    assert_eq!(&page.rows[1].values[2..], &[I(0), Null, Null, Null, Null]);
    assert_eq!(page.len(), 4);
}

/// 浮点键统一正负零，NaN 不匹配。
#[test]
fn join_float_keys() {
    use Scalar::{Float64 as F, Null};
    let t = sample(
        FieldType::Float64,
        &[(F(-0.), Null), (F(0.), Null), (F(f64::NAN), Null)],
    );
    let v = t
        .join(
            &t,
            "key",
            "key",
            JoinMode::All,
            &[JoinField::new("key", "k")],
        )
        .unwrap();
    assert_eq!(v.table().len(), 5);
    assert_eq!(v.status().matched_rows, 2);
}

/// 错误字段、别名冲突和不兼容类型均在连接前拒绝。
#[test]
fn join_invalid() {
    let (left, right) = tables();
    for (key, field, alias) in [
        ("missing", "key", "v"),
        ("key", "bad", "v"),
        ("key", "key", "amount"),
        ("key", "key", "shape"),
    ] {
        assert!(
            left.join(
                &right,
                key,
                "key",
                JoinMode::First,
                &[JoinField::new(field, alias)]
            )
            .is_err()
        );
    }
    assert!(
        left.join(
            &sample(FieldType::Utf8, &[]),
            "key",
            "key",
            JoinMode::First,
            &[JoinField::new("key", "k")]
        )
        .is_err()
    );
}

/// 计时包括右表建索引与完整输出列物化，不含测试数据生成。
#[test]
fn join_100k() {
    let rows: Vec<_> = (0..100_000)
        .map(|i| (Scalar::Int64(i), Scalar::Int64(i * 2)))
        .collect();
    let left = sample(FieldType::Int64, &rows);
    let right = sample(
        FieldType::Int64,
        &rows.into_iter().rev().collect::<Vec<_>>(),
    );
    let start = Instant::now();
    let view = left
        .join(
            &right,
            "key",
            "key",
            JoinMode::First,
            &[JoinField::new("amount", "v")],
        )
        .unwrap();
    let elapsed = start.elapsed();
    eprintln!("100k join: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(view.status().matched_rows, 100_000);
    assert_eq!(
        view.table().page(999, 100).unwrap().value(99, "v"),
        Some(&Scalar::Int64(199_998))
    );
}

/// 展开切片时必须复制原坐标的 Z/M，不能经二维行视图丢失。
#[test]
fn join_many_zm() {
    use crate::model::{CoordBuffer, CoordDim, GeometryArray, PointArray};
    let (left, right) = tables();
    let coords = CoordBuffer::new((0..16).map(f64::from).collect(), CoordDim::Xyzm).unwrap();
    let points = PointArray::new(coords, Bitmap::new(4, true)).unwrap();
    let data = FeatureCollection::new(
        left.schema().clone(),
        GeometryArray::Point(points),
        left.collection().columns().to_vec(),
    )
    .unwrap();
    let view = Table::from_collection(data.slice(3, 1))
        .join(
            &right,
            "key",
            "key",
            JoinMode::All,
            &[JoinField::new("amount", "v")],
        )
        .unwrap();
    let GeometryArray::Point(points) = view.table().collection().geometry() else {
        panic!("几何类型改变")
    };
    assert_eq!(points.coords().raw(), [12., 13., 14., 15.].repeat(3));
}

/// 空右表与溢出不能改变左表，文本键精确匹配。
#[test]
fn join_empty_and_overflow() {
    let k = Scalar::Utf8("甲".into());
    let t = sample(
        FieldType::Utf8,
        &[(k.clone(), Scalar::Int64(i64::MAX)), (k, Scalar::Int64(1))],
    );
    let fields = [JoinField::summary("amount", "s", Aggregate::Sum)];
    assert!(matches!(
        t.join(&t, "key", "key", JoinMode::Summary, &fields),
        Err(DataError::InvalidRequest(_))
    ));
    let empty = sample(FieldType::Utf8, &[]);
    let v = t
        .join(&empty, "key", "key", JoinMode::Summary, &fields)
        .unwrap();
    assert_eq!(v.status().matched_rows, 0);
    assert_eq!(v.table().len(), 2);
    assert_eq!(
        v.table().page(0, 2).unwrap().value(1, "s"),
        Some(&Scalar::Null)
    );
}

/// 多面切片展开时保留嵌套环、空部件和未命中行的空几何。
#[test]
fn join_many_multipolygon() {
    use hgis_geom::{Geometry, LineString, MultiPolygon, Polygon};
    let shape = Geometry::MultiPolygon(MultiPolygon::new(vec![
        Polygon::empty(),
        Polygon::new(LineString::from_xy(&[
            (1., 1.),
            (2., 1.),
            (2., 2.),
            (1., 1.),
        ])),
    ]));
    let schema = Schema::new(
        vec![Field::new("id", FieldType::Int64)],
        GeoArrowType::MultiPolygon,
    )
    .unwrap();
    let mut builder = FeatureCollectionBuilder::new(schema).unwrap();
    for id in [0, 1, 2] {
        builder
            .push((id != 2).then_some(&shape), &[Scalar::Int64(id)])
            .unwrap();
    }
    let left = Table::from_collection(builder.finish().unwrap().slice(1, 2));
    let (_, right) = tables();
    let view = left
        .join(
            &right,
            "id",
            "key",
            JoinMode::All,
            &[JoinField::new("amount", "v")],
        )
        .unwrap();
    let geom = view.table().collection().geometry();
    assert_eq!(geom.len(), 4);
    for i in 0..3 {
        assert_eq!(geom.get(i).as_ref(), Some(&shape));
    }
    assert!(geom.is_null(3));
}
