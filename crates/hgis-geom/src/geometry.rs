//! 几何类型：Point / LineString / Polygon / Multi* 与统一 `Geometry` 枚举。
//!
//! 采用二维坐标（X/Y）；Z/M 在后续任务（T0020 GeoArrow 模型）中扩展。
//! 空几何：`LineString` / `Polygon` / `Multi*` 允许为空，`Point` 始终有效。

use serde::{Deserialize, Serialize};

use crate::coord::Coord;
use crate::error::{GeomError, Result};
use crate::extent::Extent;

/// 点。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub coord: Coord,
}

impl Point {
    /// 由 X/Y 构造。
    pub const fn new(x: f64, y: f64) -> Self {
        Self {
            coord: Coord::new(x, y),
        }
    }

    /// 由坐标构造。
    pub const fn from_coord(coord: Coord) -> Self {
        Self { coord }
    }

    /// X 坐标。
    pub const fn x(&self) -> f64 {
        self.coord.x
    }

    /// Y 坐标。
    pub const fn y(&self) -> f64 {
        self.coord.y
    }

    /// 点几何永不为空（空点由上层以 `Option<Point>` 表达）。
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// 包围盒（退化为单点）。
    pub fn bbox(&self) -> Result<Extent> {
        Extent::from_point(self.coord)
    }
}

/// 线（折线 / 线性环）。空 `coords` 表示空线。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LineString {
    pub coords: Vec<Coord>,
}

impl LineString {
    /// 由坐标序列构造。
    pub fn new(coords: Vec<Coord>) -> Self {
        Self { coords }
    }

    /// 由 `(x, y)` 序列构造。
    pub fn from_xy(points: &[(f64, f64)]) -> Self {
        Self {
            coords: points.iter().map(|&(x, y)| Coord::new(x, y)).collect(),
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.coords.is_empty()
    }

    /// 顶点数。
    pub fn len(&self) -> usize {
        self.coords.len()
    }

    /// 是否闭合（至少 2 个顶点且首尾相同）。
    pub fn is_closed(&self) -> bool {
        self.coords.len() >= 2 && self.coords.first() == self.coords.last()
    }

    /// 包围盒；空线返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        Extent::from_points(self.coords.iter().copied())
    }

    /// 平面长度（各段欧氏距离之和）。
    pub fn length(&self) -> f64 {
        self.coords
            .windows(2)
            .map(|pair| pair[0].distance(pair[1]))
            .sum()
    }
}

/// 多边形：外环 + 若干内环（孔）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Polygon {
    pub exterior: LineString,
    pub interiors: Vec<LineString>,
}

impl Polygon {
    /// 由外环构造无孔多边形。
    pub fn new(exterior: LineString) -> Self {
        Self {
            exterior,
            interiors: Vec::new(),
        }
    }

    /// 由外环与内环构造。
    pub fn with_interiors(exterior: LineString, interiors: Vec<LineString>) -> Self {
        Self {
            exterior,
            interiors,
        }
    }

    /// 空多边形。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 外环为空即视为空多边形。
    pub fn is_empty(&self) -> bool {
        self.exterior.is_empty()
    }

    /// 所有环（外环在前）。
    pub fn rings(&self) -> impl Iterator<Item = &LineString> {
        std::iter::once(&self.exterior).chain(self.interiors.iter())
    }

    /// 包围盒（由外环决定）；空多边形返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        self.exterior.bbox()
    }

    /// 平面面积：外环有向面积绝对值减去各内环绝对值。
    pub fn area(&self) -> f64 {
        let exterior = signed_ring_area(&self.exterior.coords).abs();
        let holes: f64 = self
            .interiors
            .iter()
            .map(|ring| signed_ring_area(&ring.coords).abs())
            .sum();
        (exterior - holes).max(0.0)
    }
}

/// 环的有向面积（鞋带公式；逆时针为正）。
fn signed_ring_area(coords: &[Coord]) -> f64 {
    if coords.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for pair in coords.windows(2) {
        sum += pair[0].x * pair[1].y - pair[1].x * pair[0].y;
    }
    // 若首尾未显式闭合，补上最后一段
    if coords.first() != coords.last() {
        let first = coords[0];
        let last = coords[coords.len() - 1];
        sum += last.x * first.y - first.x * last.y;
    }
    sum / 2.0
}

/// 多点。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MultiPoint {
    pub points: Vec<Point>,
}

impl MultiPoint {
    /// 构造。
    pub fn new(points: Vec<Point>) -> Self {
        Self { points }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// 点数。
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// 追加一个点。
    pub fn push(&mut self, point: Point) {
        self.points.push(point);
    }

    /// 包围盒；空返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        Extent::from_points(self.points.iter().map(|point| point.coord))
    }
}

/// 多线。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MultiLineString {
    pub lines: Vec<LineString>,
}

impl MultiLineString {
    /// 构造。
    pub fn new(lines: Vec<LineString>) -> Self {
        Self { lines }
    }

    /// 是否为空（无任何非空线）。
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(LineString::is_empty)
    }

    /// 线数量。
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// 包围盒；空返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        self.lines
            .iter()
            .filter_map(LineString::bbox)
            .reduce(|a, b| a.union(&b))
    }

    /// 平面总长度。
    pub fn length(&self) -> f64 {
        self.lines.iter().map(LineString::length).sum()
    }
}

/// 多面。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MultiPolygon {
    pub polygons: Vec<Polygon>,
}

impl MultiPolygon {
    /// 构造。
    pub fn new(polygons: Vec<Polygon>) -> Self {
        Self { polygons }
    }

    /// 是否为空（无任何非空面）。
    pub fn is_empty(&self) -> bool {
        self.polygons.iter().all(Polygon::is_empty)
    }

    /// 面数量。
    pub fn len(&self) -> usize {
        self.polygons.len()
    }

    /// 包围盒；空返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        self.polygons
            .iter()
            .filter_map(Polygon::bbox)
            .reduce(|a, b| a.union(&b))
    }

    /// 平面总面积。
    pub fn area(&self) -> f64 {
        self.polygons.iter().map(Polygon::area).sum()
    }
}

/// 统一几何枚举（与 Shapefile / GeoPackage / GeoArrow 几何类型一一对应）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Geometry {
    Point(Point),
    LineString(LineString),
    Polygon(Polygon),
    MultiPoint(MultiPoint),
    MultiLineString(MultiLineString),
    MultiPolygon(MultiPolygon),
}

impl Geometry {
    /// 几何类型名称（OGC / GeoArrow 命名）。
    pub const fn geometry_type(&self) -> &'static str {
        match self {
            Self::Point(_) => "Point",
            Self::LineString(_) => "LineString",
            Self::Polygon(_) => "Polygon",
            Self::MultiPoint(_) => "MultiPoint",
            Self::MultiLineString(_) => "MultiLineString",
            Self::MultiPolygon(_) => "MultiPolygon",
        }
    }

    /// 是否为空几何。
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Point(point) => point.is_empty(),
            Self::LineString(line) => line.is_empty(),
            Self::Polygon(polygon) => polygon.is_empty(),
            Self::MultiPoint(multi) => multi.is_empty(),
            Self::MultiLineString(multi) => multi.is_empty(),
            Self::MultiPolygon(multi) => multi.is_empty(),
        }
    }

    /// 包围盒；空几何返回 `None`。
    pub fn bbox(&self) -> Option<Extent> {
        match self {
            Self::Point(point) => point.bbox().ok(),
            Self::LineString(line) => line.bbox(),
            Self::Polygon(polygon) => polygon.bbox(),
            Self::MultiPoint(multi) => multi.bbox(),
            Self::MultiLineString(multi) => multi.bbox(),
            Self::MultiPolygon(multi) => multi.bbox(),
        }
    }

    /// 顶点总数（用于容量估算与测试）。
    pub fn num_coords(&self) -> usize {
        match self {
            Self::Point(_) => 1,
            Self::LineString(line) => line.len(),
            Self::Polygon(polygon) => polygon.rings().map(LineString::len).sum(),
            Self::MultiPoint(multi) => multi.len(),
            Self::MultiLineString(multi) => multi.lines.iter().map(LineString::len).sum(),
            Self::MultiPolygon(multi) => multi
                .polygons
                .iter()
                .flat_map(Polygon::rings)
                .map(LineString::len)
                .sum(),
        }
    }

    /// 校验坐标是否全部有限；发现非有限值时返回错误。
    pub fn validate(&self) -> Result<()> {
        let check = |coords: &[Coord]| -> Result<()> {
            if let Some(coord) = coords.iter().find(|coord| !coord.is_finite()) {
                return Err(GeomError::InvalidGeometry(format!(
                    "几何包含非有限坐标: ({}, {})",
                    coord.x, coord.y
                )));
            }
            Ok(())
        };
        match self {
            Self::Point(point) => check(&[point.coord]),
            Self::LineString(line) => check(&line.coords),
            Self::Polygon(polygon) => {
                for ring in polygon.rings() {
                    check(&ring.coords)?;
                }
                Ok(())
            }
            Self::MultiPoint(multi) => check(
                &multi
                    .points
                    .iter()
                    .map(|point| point.coord)
                    .collect::<Vec<_>>(),
            ),
            Self::MultiLineString(multi) => {
                for line in &multi.lines {
                    check(&line.coords)?;
                }
                Ok(())
            }
            Self::MultiPolygon(multi) => {
                for polygon in &multi.polygons {
                    for ring in polygon.rings() {
                        check(&ring.coords)?;
                    }
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Polygon {
        Polygon::new(LineString::from_xy(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (0.0, 0.0),
        ]))
    }

    #[test]
    fn point_construction_and_bbox() {
        let point = Point::new(3.0, 4.0);
        assert_eq!(point.x(), 3.0);
        assert_eq!(point.y(), 4.0);
        assert!(!point.is_empty());
        assert_eq!(point.bbox().unwrap().to_array(), [3.0, 4.0, 3.0, 4.0]);
    }

    #[test]
    fn linestring_length_and_closed() {
        let line = LineString::from_xy(&[(0.0, 0.0), (3.0, 4.0), (3.0, 0.0)]);
        assert_eq!(line.len(), 3);
        assert!(!line.is_empty());
        assert!(!line.is_closed());
        assert!((line.length() - 9.0).abs() < 1e-12);
        assert_eq!(line.bbox().unwrap().to_array(), [0.0, 0.0, 3.0, 4.0]);

        let closed = LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0), (0.0, 0.0)]);
        assert!(closed.is_closed());
    }

    #[test]
    fn polygon_area_with_hole() {
        let polygon = Polygon::with_interiors(
            LineString::from_xy(&[
                (0.0, 0.0),
                (10.0, 0.0),
                (10.0, 10.0),
                (0.0, 10.0),
                (0.0, 0.0),
            ]),
            vec![LineString::from_xy(&[
                (2.0, 2.0),
                (2.0, 4.0),
                (4.0, 4.0),
                (4.0, 2.0),
                (2.0, 2.0),
            ])],
        );
        assert!((polygon.area() - 96.0).abs() < 1e-12);
        assert_eq!(polygon.bbox().unwrap().to_array(), [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(polygon.rings().count(), 2);
        assert!(!polygon.is_empty());
    }

    #[test]
    fn empty_geometries_have_no_bbox() {
        let empties = [
            Geometry::LineString(LineString::default()),
            Geometry::Polygon(Polygon::empty()),
            Geometry::MultiPoint(MultiPoint::default()),
            Geometry::MultiLineString(MultiLineString::default()),
            Geometry::MultiPolygon(MultiPolygon::default()),
        ];
        for geometry in empties {
            assert!(geometry.is_empty(), "{} 应为空", geometry.geometry_type());
            assert!(geometry.bbox().is_none());
            assert_eq!(geometry.num_coords(), 0);
            geometry.validate().unwrap();
        }
    }

    #[test]
    fn multi_geometries_bbox_and_measures() {
        let multi_point = MultiPoint::new(vec![Point::new(0.0, 0.0), Point::new(2.0, 3.0)]);
        assert_eq!(multi_point.len(), 2);
        assert_eq!(multi_point.bbox().unwrap().to_array(), [0.0, 0.0, 2.0, 3.0]);

        let multi_line = MultiLineString::new(vec![
            LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0)]),
            LineString::from_xy(&[(5.0, 5.0), (5.0, 8.0)]),
        ]);
        assert!((multi_line.length() - 4.0).abs() < 1e-12);
        assert_eq!(multi_line.bbox().unwrap().to_array(), [0.0, 0.0, 5.0, 8.0]);

        let multi_polygon = MultiPolygon::new(vec![
            square(),
            Polygon::new(LineString::from_xy(&[
                (20.0, 20.0),
                (30.0, 20.0),
                (30.0, 30.0),
                (20.0, 30.0),
                (20.0, 20.0),
            ])),
        ]);
        assert!((multi_polygon.area() - 200.0).abs() < 1e-12);
        assert_eq!(
            multi_polygon.bbox().unwrap().to_array(),
            [0.0, 0.0, 30.0, 30.0]
        );
    }

    #[test]
    fn geometry_validate_rejects_non_finite() {
        let bad = Geometry::Point(Point::new(f64::NAN, 0.0));
        assert!(bad.validate().is_err());
        let good = Geometry::Polygon(square());
        good.validate().unwrap();
        let err: hgis_core::HgisError = GeomError::InvalidGeometry("x".to_string()).into();
        assert!(matches!(err, hgis_core::HgisError::InvalidInput(_)));
    }
}
