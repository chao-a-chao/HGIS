use std::collections::BTreeMap;
use std::time::Instant;

use hgis_data::{
    Column, CompareOp, FeatureCollection, FeatureCollectionBuilder, Field, FieldType,
    GeometryArrayBuilder, Predicate, Scalar, Schema,
};
use hgis_geom::{Coord, Extent, GeoArrowType, Geometry, LineString, Point, Polygon};

use super::*;
use crate::session::{Project, Session};

fn point(x: f64, y: f64) -> Geometry {
    Geometry::Point(Point::new(x, y))
}

fn polygon(coords: &[(f64, f64)]) -> Polygon {
    Polygon::new(LineString::from_xy(coords))
}

fn rect_polygon(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Polygon {
    polygon(&[
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
        (min_x, min_y),
    ])
}

fn extent(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Extent {
    Extent::new(min_x, min_y, max_x, max_y).expect("范围")
}

struct Row {
    geometry: Option<Geometry>,
    attributes: Vec<Scalar>,
}

fn collection(
    geometry_type: GeoArrowType,
    fields: Vec<Field>,
    rows: Vec<Row>,
) -> FeatureCollection {
    let schema = Schema::new(fields, geometry_type).expect("Schema");
    let mut builder = FeatureCollectionBuilder::new(schema).expect("构建器");
    for row in rows {
        builder
            .push(row.geometry.as_ref(), &row.attributes)
            .expect("追加要素");
    }
    builder.finish().expect("集合")
}

fn row(geometry: Option<Geometry>, attributes: Vec<Scalar>) -> Row {
    Row {
        geometry,
        attributes,
    }
}

fn attribute_collection() -> FeatureCollection {
    let fields = vec![
        Field::new("name", FieldType::Utf8),
        Field::new("score", FieldType::Int64),
        Field::new("kind", FieldType::Utf8),
    ];
    let rows = vec![
        row(
            Some(point(0.0, 0.0)),
            vec![
                Scalar::Utf8("甲".to_string()),
                Scalar::Int64(10),
                Scalar::Utf8("road".to_string()),
            ],
        ),
        row(
            Some(point(1.0, 0.0)),
            vec![
                Scalar::Utf8("乙".to_string()),
                Scalar::Int64(30),
                Scalar::Utf8("river".to_string()),
            ],
        ),
        row(
            Some(point(2.0, 0.0)),
            vec![
                Scalar::Utf8("丙".to_string()),
                Scalar::Int64(20),
                Scalar::Utf8("road".to_string()),
            ],
        ),
        row(
            Some(point(3.0, 0.0)),
            vec![Scalar::Utf8("丁".to_string()), Scalar::Null, Scalar::Null],
        ),
        row(
            None,
            vec![
                Scalar::Utf8("戊".to_string()),
                Scalar::Int64(40),
                Scalar::Utf8("road".to_string()),
            ],
        ),
    ];
    collection(GeoArrowType::Point, fields, rows)
}

#[test]
fn selection_modes_new_add_remove_intersect_and_set_normalization() {
    let current = SelectionSet::new([3, 1, 2, 2]);
    assert_eq!(current.ids(), &[1, 2, 3]);
    assert_eq!(current.len(), 3);
    assert!(current.contains(2));
    assert!(!current.contains(9));
    assert!(SelectionSet::default().is_empty());

    let incoming = [2, 4, 4, 5];
    let cases = [
        (SelectionMode::New, vec![2, 4, 5]),
        (SelectionMode::Add, vec![1, 2, 3, 4, 5]),
        (SelectionMode::Remove, vec![1, 3]),
        (SelectionMode::Intersect, vec![2]),
    ];
    for (mode, expected) in cases {
        let result = current.combine(incoming, mode);
        assert_eq!(result.ids(), expected.as_slice(), "模式 {mode:?}");
        assert_eq!(current.ids(), &[1, 2, 3]);
    }
    assert_eq!(
        current.combine(incoming, SelectionMode::New).ids(),
        &[2, 4, 5]
    );
    assert!(current.combine([], SelectionMode::New).is_empty());
    assert_eq!(current.combine([], SelectionMode::Remove), current);
    assert!(current.combine([], SelectionMode::Intersect).is_empty());
    assert!(current.combine([7], SelectionMode::Intersect).is_empty());
    assert_eq!(SelectionMode::Add.as_str(), "add");

    let mode: SelectionMode =
        serde_json::from_str(&serde_json::to_string(&SelectionMode::Intersect).unwrap()).unwrap();
    assert_eq!(mode, SelectionMode::Intersect);
    let json = serde_json::to_string(&SelectionSet::new([2, 1, 1])).unwrap();
    assert_eq!(
        serde_json::from_str::<SelectionSet>(&json).unwrap().ids(),
        &[1, 2]
    );
}

#[test]
fn select_by_attributes_predicates_null_semantics_and_modes() {
    let attributes = attribute_collection();
    let none = SelectionSet::default();

    let by_kind = Predicate::eq("kind", Scalar::Utf8("road".to_string()));
    let selected =
        select_by_attributes(&attributes, &by_kind, &none, SelectionMode::New).expect("按属性选择");
    // 第 3 行 kind 为空值不匹配；第 4 行空几何仍按属性匹配
    assert_eq!(selected.ids(), &[0, 2, 4]);

    let combined = Predicate::and([
        Predicate::eq("kind", Scalar::Utf8("road".to_string())),
        Predicate::gt("score", Scalar::Int64(15)),
    ]);
    let selected =
        select_by_attributes(&attributes, &combined, &none, SelectionMode::New).expect("组合谓词");
    assert_eq!(selected.ids(), &[2, 4]);

    let any = Predicate::or([
        Predicate::lt("score", Scalar::Int64(20)),
        Predicate::eq("kind", Scalar::Utf8("river".to_string())),
    ]);
    let selected =
        select_by_attributes(&attributes, &any, &none, SelectionMode::New).expect("OR 谓词");
    assert_eq!(selected.ids(), &[0, 1]);

    let nulls = Predicate::is_null("score");
    assert_eq!(
        select_by_attributes(&attributes, &nulls, &none, SelectionMode::New)
            .expect("空值")
            .ids(),
        &[3]
    );
    let not_null = Predicate::is_not_null("score");
    assert_eq!(
        select_by_attributes(&attributes, &not_null, &none, SelectionMode::New)
            .expect("非空")
            .ids(),
        &[0, 1, 2, 4]
    );
    let ne = Predicate::compare("score", CompareOp::Ne, Scalar::Int64(10));
    assert_eq!(
        select_by_attributes(&attributes, &ne, &none, SelectionMode::New)
            .expect("NE")
            .ids(),
        &[1, 2, 4]
    );
    let negated = Predicate::negate(Predicate::eq("score", Scalar::Int64(10)));
    assert_eq!(
        select_by_attributes(&attributes, &negated, &none, SelectionMode::New)
            .expect("NOT")
            .ids(),
        &[1, 2, 3, 4]
    );

    let current = SelectionSet::new([1, 3]);
    let add =
        select_by_attributes(&attributes, &by_kind, &current, SelectionMode::Add).expect("添加");
    assert_eq!(add.ids(), &[0, 1, 2, 3, 4]);
    let remove =
        select_by_attributes(&attributes, &by_kind, &current, SelectionMode::Remove).expect("移除");
    assert_eq!(remove.ids(), &[1, 3]);
    let intersect = select_by_attributes(
        &attributes,
        &Predicate::ge("score", Scalar::Int64(20)),
        &SelectionSet::new([1, 2, 4]),
        SelectionMode::Intersect,
    )
    .expect("交集");
    assert_eq!(intersect.ids(), &[1, 2, 4]);

    let unknown = Predicate::eq("missing", Scalar::Int64(1));
    let err = select_by_attributes(&attributes, &unknown, &none, SelectionMode::New)
        .expect_err("未知字段");
    assert!(err.to_string().contains("missing"), "{err}");
    let wrong_type = Predicate::eq("name", Scalar::Int64(1));
    assert!(select_by_attributes(&attributes, &wrong_type, &none, SelectionMode::New).is_err());
    let null_value = Predicate::eq("score", Scalar::Null);
    assert!(select_by_attributes(&attributes, &null_value, &none, SelectionMode::New).is_err());
}

#[test]
fn select_by_geometry_point_tolerance_extent_and_polygon() {
    let fields = vec![Field::new("id", FieldType::Int64)];
    let none = SelectionSet::default();

    let points = collection(
        GeoArrowType::Point,
        fields.clone(),
        vec![
            row(Some(point(0.0, 0.0)), vec![Scalar::Int64(0)]),
            row(Some(point(5.0, 0.5)), vec![Scalar::Int64(1)]),
            row(Some(point(20.0, 20.0)), vec![Scalar::Int64(2)]),
            row(None, vec![Scalar::Int64(3)]),
        ],
    );

    let click = SelectionShape::point(Coord::new(0.0, 0.0));
    assert_eq!(
        select_by_geometry(&points, &click, &none, SelectionMode::New)
            .expect("点选")
            .ids(),
        &[0]
    );
    let tolerant = SelectionShape::point_with_tolerance(Coord::new(4.5, 0.5), 0.5);
    assert_eq!(
        select_by_geometry(&points, &tolerant, &none, SelectionMode::New)
            .expect("容差点选")
            .ids(),
        &[1]
    );
    let miss = SelectionShape::point(Coord::new(1.0, 1.0));
    assert!(
        select_by_geometry(&points, &miss, &none, SelectionMode::New)
            .expect("未命中")
            .is_empty()
    );
    let near = SelectionShape::point_with_tolerance(Coord::new(4.7, 0.4), 0.4);
    assert_eq!(
        select_by_geometry(&points, &near, &none, SelectionMode::New)
            .expect("容差命中")
            .ids(),
        &[1]
    );

    let box_shape = SelectionShape::extent(extent(-1.0, -1.0, 5.0, 1.0));
    assert_eq!(
        select_by_geometry(&points, &box_shape, &none, SelectionMode::New)
            .expect("矩形选择")
            .ids(),
        &[0, 1]
    );
    assert_eq!(box_shape.extent_of(), Some(extent(-1.0, -1.0, 5.0, 1.0)));

    let holed = Polygon::with_interiors(
        LineString::from_xy(&[
            (-10.0, -10.0),
            (25.0, -10.0),
            (25.0, 15.0),
            (-10.0, 15.0),
            (-10.0, -10.0),
        ]),
        vec![LineString::from_xy(&[
            (-1.0, -1.0),
            (1.0, -1.0),
            (1.0, 1.0),
            (-1.0, 1.0),
            (-1.0, -1.0),
        ])],
    );
    let lasso = SelectionShape::polygon(holed);
    assert_eq!(
        select_by_geometry(&points, &lasso, &none, SelectionMode::New)
            .expect("多边形选择")
            .ids(),
        &[1]
    );
    let triangle =
        SelectionShape::polygon(polygon(&[(4.0, 0.0), (6.0, 0.0), (5.0, 1.0), (4.0, 0.0)]));
    assert_eq!(
        select_by_geometry(&points, &triangle, &none, SelectionMode::New)
            .expect("三角形选择")
            .ids(),
        &[1]
    );

    let lines = collection(
        GeoArrowType::LineString,
        fields.clone(),
        vec![
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (0.0, -5.0),
                    (0.0, 5.0),
                ]))),
                vec![Scalar::Int64(0)],
            ),
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (-5.0, 1.0),
                    (1.0, -5.0),
                ]))),
                vec![Scalar::Int64(1)],
            ),
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (0.2, 0.2),
                    (0.8, 0.8),
                ]))),
                vec![Scalar::Int64(2)],
            ),
        ],
    );
    let unit = SelectionShape::extent(extent(0.0, 0.0, 1.0, 1.0));
    assert_eq!(
        select_by_geometry(&lines, &unit, &none, SelectionMode::New)
            .expect("线矩形选择")
            .ids(),
        &[0, 2]
    );
    let on_line = SelectionShape::point(Coord::new(0.5, 0.5));
    assert_eq!(
        select_by_geometry(&lines, &on_line, &none, SelectionMode::New)
            .expect("线点选")
            .ids(),
        &[2]
    );

    let polygons = collection(
        GeoArrowType::Polygon,
        fields,
        vec![
            row(
                Some(Geometry::Polygon(rect_polygon(0.0, 0.0, 2.0, 2.0))),
                vec![Scalar::Int64(0)],
            ),
            row(
                Some(Geometry::Polygon(rect_polygon(5.0, 0.0, 7.0, 2.0))),
                vec![Scalar::Int64(1)],
            ),
            row(
                Some(Geometry::Polygon(Polygon::with_interiors(
                    LineString::from_xy(&[
                        (10.0, 0.0),
                        (14.0, 0.0),
                        (14.0, 4.0),
                        (10.0, 4.0),
                        (10.0, 0.0),
                    ]),
                    vec![LineString::from_xy(&[
                        (10.5, 0.5),
                        (13.5, 0.5),
                        (13.5, 3.5),
                        (10.5, 3.5),
                        (10.5, 0.5),
                    ])],
                ))),
                vec![Scalar::Int64(2)],
            ),
        ],
    );
    let query = SelectionShape::extent(extent(1.0, 1.0, 6.0, 1.5));
    assert_eq!(
        select_by_geometry(&polygons, &query, &none, SelectionMode::New)
            .expect("面矩形选择")
            .ids(),
        &[0, 1]
    );
    let hole_query = SelectionShape::extent(extent(11.0, 1.0, 13.0, 3.0));
    assert!(
        select_by_geometry(&polygons, &hole_query, &none, SelectionMode::New)
            .expect("面孔内选择")
            .is_empty()
    );
    let before = SelectionSet::new([1]);
    let added = select_by_geometry(&polygons, &query, &before, SelectionMode::Add).expect("添加");
    assert_eq!(added.ids(), &[0, 1]);
    let removed =
        select_by_geometry(&polygons, &query, &before, SelectionMode::Remove).expect("移除");
    assert!(removed.is_empty());
    let intersected = select_by_geometry(
        &polygons,
        &query,
        &SelectionSet::new([0]),
        SelectionMode::Intersect,
    )
    .expect("交集");
    assert_eq!(intersected.ids(), &[0]);
}

#[test]
fn selection_shape_validation_and_index_mismatch() {
    let attributes = attribute_collection();
    let none = SelectionSet::default();
    let bad_tolerance = SelectionShape::point_with_tolerance(Coord::new(0.0, 0.0), -1.0);
    assert!(select_by_geometry(&attributes, &bad_tolerance, &none, SelectionMode::New).is_err());
    let nan_tolerance = SelectionShape::point_with_tolerance(Coord::new(0.0, 0.0), f64::NAN);
    assert!(select_by_geometry(&attributes, &nan_tolerance, &none, SelectionMode::New).is_err());
    let bad_extent = SelectionShape::extent(Extent {
        min_x: 2.0,
        min_y: 0.0,
        max_x: 1.0,
        max_y: 1.0,
    });
    assert!(select_by_geometry(&attributes, &bad_extent, &none, SelectionMode::New).is_err());
    let empty_polygon = SelectionShape::polygon(Polygon::empty());
    assert!(select_by_geometry(&attributes, &empty_polygon, &none, SelectionMode::New).is_err());
    let nan_polygon = SelectionShape::polygon(polygon(&[
        (0.0, 0.0),
        (f64::NAN, 1.0),
        (1.0, 0.0),
        (0.0, 0.0),
    ]));
    assert!(select_by_geometry(&attributes, &nan_polygon, &none, SelectionMode::New).is_err());

    let index = SelectionIndex::build(&attributes);
    assert_eq!(index.row_count(), attributes.len());
    assert_eq!(index.indexed_count(), attributes.len() - 1);
    let small = collection(
        GeoArrowType::Point,
        vec![],
        vec![row(Some(point(0.0, 0.0)), vec![])],
    );
    let err = select_by_position(
        &small,
        &index,
        &SelectionShape::point(Coord::new(0.0, 0.0)),
        &none,
        SelectionMode::New,
    )
    .expect_err("索引与集合不匹配");
    assert!(err.to_string().contains("行数"), "{err}");
    assert_eq!(index.query_extent(&extent(0.0, 0.0, 0.0, 0.0)), vec![0]);
    assert!(
        index
            .query_extent(&extent(100.0, 100.0, 101.0, 101.0))
            .is_empty()
    );
}

#[test]
fn select_by_location_uses_spatial_index_and_modes() {
    let fields = vec![Field::new("id", FieldType::Int64)];
    let targets = collection(
        GeoArrowType::Point,
        fields.clone(),
        vec![
            row(Some(point(0.5, 0.5)), vec![Scalar::Int64(0)]),
            row(Some(point(2.5, 2.5)), vec![Scalar::Int64(1)]),
            row(Some(point(10.0, 10.0)), vec![Scalar::Int64(2)]),
        ],
    );
    let sources = collection(
        GeoArrowType::Polygon,
        fields.clone(),
        vec![
            row(
                Some(Geometry::Polygon(rect_polygon(0.0, 0.0, 1.0, 1.0))),
                vec![Scalar::Int64(0)],
            ),
            row(
                Some(Geometry::Polygon(rect_polygon(2.0, 2.0, 3.0, 3.0))),
                vec![Scalar::Int64(1)],
            ),
            row(None, vec![Scalar::Int64(2)]),
        ],
    );
    let target_index = SelectionIndex::build(&targets);
    let none = SelectionSet::default();
    let all_sources = SelectionSet::new([0, 1, 2]);
    let selected = select_by_location(
        &targets,
        &target_index,
        &sources,
        &all_sources,
        &none,
        SelectionMode::New,
    )
    .expect("按位置选择");
    assert_eq!(selected.ids(), &[0, 1]);

    let only_second = SelectionSet::new([1]);
    let selected = select_by_location(
        &targets,
        &target_index,
        &sources,
        &only_second,
        &none,
        SelectionMode::New,
    )
    .expect("按位置选择");
    assert_eq!(selected.ids(), &[1]);

    let current = SelectionSet::new([1, 2]);
    assert_eq!(
        select_by_location(
            &targets,
            &target_index,
            &sources,
            &only_second,
            &current,
            SelectionMode::Add,
        )
        .expect("添加")
        .ids(),
        &[1, 2]
    );
    let current = SelectionSet::new([0, 2]);
    assert_eq!(
        select_by_location(
            &targets,
            &target_index,
            &sources,
            &only_second,
            &current,
            SelectionMode::Remove,
        )
        .expect("移除")
        .ids(),
        &[0, 2]
    );
    let current = SelectionSet::new([0, 1]);
    assert_eq!(
        select_by_location(
            &targets,
            &target_index,
            &sources,
            &only_second,
            &current,
            SelectionMode::Intersect,
        )
        .expect("交集")
        .ids(),
        &[1]
    );

    assert!(
        select_by_location(
            &targets,
            &target_index,
            &sources,
            &none,
            &SelectionSet::new([1]),
            SelectionMode::New,
        )
        .expect("空源")
        .is_empty()
    );

    let bad_source = SelectionSet::new([9]);
    assert!(
        select_by_location(
            &targets,
            &target_index,
            &sources,
            &bad_source,
            &none,
            SelectionMode::New,
        )
        .is_err()
    );
    let small = collection(
        GeoArrowType::Point,
        vec![Field::new("id", FieldType::Int64)],
        vec![row(Some(point(0.0, 0.0)), vec![Scalar::Int64(0)])],
    );
    assert!(
        select_by_location(
            &small,
            &target_index,
            &sources,
            &all_sources,
            &none,
            SelectionMode::New,
        )
        .is_err()
    );

    let lines = collection(
        GeoArrowType::LineString,
        vec![Field::new("id", FieldType::Int64)],
        vec![
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (-1.0, 0.5),
                    (2.0, 0.5),
                ]))),
                vec![Scalar::Int64(0)],
            ),
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (0.0, 0.2),
                    (0.8, 0.8),
                ]))),
                vec![Scalar::Int64(1)],
            ),
            row(
                Some(Geometry::LineString(LineString::from_xy(&[
                    (-1.0, -1.0),
                    (-0.5, -0.5),
                ]))),
                vec![Scalar::Int64(2)],
            ),
        ],
    );
    let line_index = SelectionIndex::build(&lines);
    let hit = select_by_location(
        &lines,
        &line_index,
        &sources,
        &SelectionSet::new([0]),
        &none,
        SelectionMode::New,
    )
    .expect("线按位置选择");
    assert_eq!(hit.ids(), &[0, 1]);

    // 面与面：被包含、相交与孔内不命中
    let line_index_select = SelectionIndex::build(&lines);
    assert_eq!(
        line_index_select
            .select(
                &lines,
                &SelectionShape::extent(extent(-1.0, 0.2, -0.2, 0.8)),
                &none,
                SelectionMode::New,
            )
            .expect("索引 select")
            .ids(),
        &[0]
    );
}

#[test]
fn apply_selection_to_session_emits_selection_changed_and_keeps_other_layers() {
    let mut session = Session::new(Project::new("选择工程").expect("工程")).expect("会话");
    let first = session.add_layer("点").expect("图层");
    let second = session.add_layer("线").expect("图层");
    session
        .set_selection(Some(second), BTreeMap::from([(second, vec![7])]))
        .expect("初始选择");

    session
        .apply_selection(first, &SelectionSet::new([2, 1]), SelectionMode::New)
        .expect("新建选择");
    let selection = session.selection();
    assert_eq!(selection.active_layer, Some(first));
    assert_eq!(selection.selected.get(&first), Some(&vec![1, 2]));
    assert_eq!(selection.selected.get(&second), Some(&vec![7]));
    assert_eq!(session.events().len(), 4);
    assert!(matches!(
        session.events().last(),
        Some(crate::session::EngineEvent::SelectionChanged { .. })
    ));

    session
        .apply_selection(first, &SelectionSet::new([3, 2]), SelectionMode::Add)
        .expect("添加");
    assert_eq!(
        session.selection().selected.get(&first),
        Some(&vec![1, 2, 3])
    );
    session
        .apply_selection(first, &SelectionSet::new([2]), SelectionMode::Remove)
        .expect("移除");
    assert_eq!(session.selection().selected.get(&first), Some(&vec![1, 3]));
    session
        .apply_selection(first, &SelectionSet::new([3, 4]), SelectionMode::Intersect)
        .expect("交集");
    assert_eq!(session.selection().selected.get(&first), Some(&vec![3]));
    session
        .apply_selection(first, &SelectionSet::new([3]), SelectionMode::Remove)
        .expect("移除全部");
    assert!(!session.selection().selected.contains_key(&first));
    assert_eq!(session.selection().selected.get(&second), Some(&vec![7]));

    let before = session.snapshot();
    assert!(
        session
            .apply_selection(99, &SelectionSet::new([1]), SelectionMode::New)
            .is_err()
    );
    assert_eq!(session.snapshot(), before);
}

#[test]
fn million_features_by_position_select_under_one_second() {
    const SIDE: usize = 1000;
    const COUNT: usize = SIDE * SIDE;

    let schema = Schema::new(vec![], GeoArrowType::Point).expect("Schema");
    let mut geometry = GeometryArrayBuilder::new(GeoArrowType::Point);
    for row in 0..COUNT {
        let x = (row % SIDE) as f64;
        let y = (row / SIDE) as f64;
        geometry
            .push(&Geometry::Point(Point::new(x, y)))
            .expect("点");
    }
    let collection = FeatureCollection::new(
        schema,
        geometry.finish().expect("几何数组"),
        Vec::<Column>::new(),
    )
    .expect("集合");
    assert_eq!(collection.len(), 1_000_000);

    let index = SelectionIndex::build(&collection);
    assert_eq!(index.indexed_count(), 1_000_000);

    let current = SelectionSet::new([0]);
    let shape = SelectionShape::extent(extent(250.0, 250.0, 260.0, 260.0));
    let started = Instant::now();
    let selected = select_by_position(&collection, &index, &shape, &current, SelectionMode::Add)
        .expect("按位置选择");
    let elapsed = started.elapsed();
    assert_eq!(selected.len(), 11 * 11 + 1);
    assert!(selected.contains(0));
    assert!(selected.contains((250 * SIDE + 250) as u64));
    assert!(
        elapsed.as_secs_f64() < 1.0,
        "百万要素按位置选择耗时 {elapsed:?}，应 < 1s"
    );

    let point_shape = SelectionShape::point_with_tolerance(Coord::new(500.0, 500.0), 0.2);
    let started = Instant::now();
    let hit = select_by_position(
        &collection,
        &index,
        &point_shape,
        &SelectionSet::default(),
        SelectionMode::New,
    )
    .expect("点选");
    let elapsed = started.elapsed();
    assert_eq!(hit.ids(), &[(500 * SIDE + 500) as u64]);
    assert!(elapsed.as_secs_f64() < 1.0, "百万要素点选耗时 {elapsed:?}");
}

/// 工程快照及独立选择数据段均保留活动图层和跨层计数，非法引用不能部分写回。
#[test]
fn highlight_project_selection_roundtrip() {
    let mut session = Session::new(Project::new("测试").unwrap()).unwrap();
    let a = session.add_layer("甲").unwrap();
    let b = session.add_layer("乙").unwrap();
    session
        .set_selection(Some(b), BTreeMap::from([(a, vec![2, 0, 2]), (b, vec![0])]))
        .unwrap();
    let saved = session.selection_json().unwrap();
    let snapshot = serde_json::to_vec(&session.snapshot()).unwrap();
    let restored = Session::from_snapshot(&serde_json::from_slice(&snapshot).unwrap()).unwrap();
    assert_eq!(restored.selection().feature_count(), 3);
    session.set_selection(None, BTreeMap::new()).unwrap();
    session.restore_selection_json(&saved).unwrap();
    assert_eq!(session.selection(), restored.selection());
    assert!(
        session
            .restore_selection_json(br#"{"active_layer":null,"selected":{"999":[0]}}"#)
            .is_err()
    );
    assert_eq!(session.selection(), restored.selection());
}

/// 导出按源行顺序保留属性和坐标系，空选择与失效行号分别返回空集合与错误。
#[test]
fn highlight_export_selected_features() {
    let data = attribute_collection().with_crs("EPSG:4326");
    let mut session = Session::new(Project::new("测试").unwrap()).unwrap();
    let id = session.add_layer("点").unwrap();
    assert!(session.export_selection(id, &data).unwrap().is_empty());
    session
        .apply_selection(id, &SelectionSet::new([2, 0, 2]), SelectionMode::New)
        .unwrap();
    let out = session.export_selection(id, &data).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out.crs(), data.crs());
    assert_eq!(
        out.row(0).unwrap().attributes(),
        data.row(0).unwrap().attributes()
    );
    assert_eq!(
        out.row(1).unwrap().geometry(),
        data.row(2).unwrap().geometry()
    );
    session
        .apply_selection(id, &SelectionSet::new([u64::MAX]), SelectionMode::Add)
        .unwrap();
    assert!(session.export_selection(id, &data).is_err());
}
