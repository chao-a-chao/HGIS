//! 几何序列化（serde JSON）与综合行为测试。

use hgis_geom::{
    Coord, Extent, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};

fn sample_geometries() -> Vec<Geometry> {
    let square = Polygon::new(LineString::from_xy(&[
        (0.0, 0.0),
        (4.0, 0.0),
        (4.0, 4.0),
        (0.0, 4.0),
        (0.0, 0.0),
    ]));
    vec![
        Geometry::Point(Point::new(1.5, 2.5)),
        Geometry::LineString(LineString::from_xy(&[(0.0, 0.0), (1.0, 2.0), (3.0, 1.0)])),
        Geometry::Polygon(square.clone()),
        Geometry::MultiPoint(MultiPoint::new(vec![
            Point::new(0.0, 0.0),
            Point::new(1.0, 1.0),
        ])),
        Geometry::MultiLineString(MultiLineString::new(vec![
            LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0)]),
            LineString::from_xy(&[(2.0, 2.0), (3.0, 3.0)]),
        ])),
        Geometry::MultiPolygon(MultiPolygon::new(vec![square])),
    ]
}

#[test]
fn geometry_json_round_trip() {
    for geometry in sample_geometries() {
        let json = serde_json::to_string(&geometry).expect("serialize");
        let decoded: Geometry = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(geometry, decoded, "{} 往返不一致", geometry.geometry_type());
    }
}

#[test]
fn empty_geometry_json_round_trip() {
    let empty = Geometry::LineString(LineString::default());
    let json = serde_json::to_string(&empty).unwrap();
    let decoded: Geometry = serde_json::from_str(&json).unwrap();
    assert!(decoded.is_empty());
    assert!(decoded.bbox().is_none());

    let empty_polygon = Geometry::Polygon(Polygon::empty());
    let decoded: Geometry =
        serde_json::from_str(&serde_json::to_string(&empty_polygon).unwrap()).unwrap();
    assert!(decoded.is_empty());
}

#[test]
fn extent_json_round_trip() {
    let extent = Extent::new(100.0, 20.0, 130.0, 50.0).unwrap();
    let json = serde_json::to_string(&extent).unwrap();
    let decoded: Extent = serde_json::from_str(&json).unwrap();
    assert_eq!(extent, decoded);
}

#[test]
fn bbox_across_all_geometry_types() {
    let expectations: Vec<(Geometry, Option<[f64; 4]>)> = vec![
        (
            Geometry::Point(Point::new(1.0, 2.0)),
            Some([1.0, 2.0, 1.0, 2.0]),
        ),
        (
            Geometry::LineString(LineString::from_xy(&[(0.0, 0.0), (2.0, 3.0)])),
            Some([0.0, 0.0, 2.0, 3.0]),
        ),
        (
            Geometry::Polygon(Polygon::new(LineString::from_xy(&[
                (-1.0, -1.0),
                (1.0, -1.0),
                (1.0, 1.0),
                (-1.0, -1.0),
            ]))),
            Some([-1.0, -1.0, 1.0, 1.0]),
        ),
        (
            Geometry::MultiPoint(MultiPoint::new(vec![
                Point::new(0.0, 5.0),
                Point::new(4.0, -2.0),
            ])),
            Some([0.0, -2.0, 4.0, 5.0]),
        ),
        (
            Geometry::MultiLineString(MultiLineString::new(vec![
                LineString::from_xy(&[(0.0, 0.0), (1.0, 1.0)]),
                LineString::from_xy(&[(10.0, 10.0), (20.0, 5.0)]),
            ])),
            Some([0.0, 0.0, 20.0, 10.0]),
        ),
        (Geometry::MultiPolygon(MultiPolygon::new(vec![])), None),
    ];

    for (geometry, expected) in expectations {
        let bbox = geometry.bbox();
        match expected {
            Some(array) => assert_eq!(bbox.expect("bbox").to_array(), array),
            None => assert!(bbox.is_none()),
        }
    }
}

#[test]
fn coord_serialization_is_plain_xy() {
    let json = serde_json::to_string(&Coord::new(1.0, 2.0)).unwrap();
    assert_eq!(json, r#"{"x":1.0,"y":2.0}"#);
}
