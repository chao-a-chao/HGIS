//! GeoArrow 互转占位（T0010）。
//!
//! T0020 会用真正的 `arrow` / `geoarrow-array` 列式数组替换这里的占位结构；
//! 本模块先固定「几何 → 交错坐标 + 偏移」的转换语义，供上层提前对接。

use serde::{Deserialize, Serialize};

use crate::coord::Coord;
use crate::geometry::{
    Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};

/// GeoArrow 几何类型（与 OGC WKB 类型码对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GeoArrowType {
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
}

impl GeoArrowType {
    /// OGC WKB 类型码。
    pub const fn wkb_type_code(self) -> u32 {
        match self {
            Self::Point => 1,
            Self::LineString => 2,
            Self::Polygon => 3,
            Self::MultiPoint => 4,
            Self::MultiLineString => 5,
            Self::MultiPolygon => 6,
        }
    }

    /// GeoArrow 扩展类型名（后续注册到 Arrow schema metadata）。
    pub const fn extension_name(self) -> &'static str {
        match self {
            Self::Point => "geoarrow.point",
            Self::LineString => "geoarrow.linestring",
            Self::Polygon => "geoarrow.polygon",
            Self::MultiPoint => "geoarrow.multipoint",
            Self::MultiLineString => "geoarrow.multilinestring",
            Self::MultiPolygon => "geoarrow.multipolygon",
        }
    }
}

/// 坐标布局（占位阶段固定为交错 f64；T0020 支持 Separated）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CoordLayout {
    /// `[x0, y0, x1, y1, ...]`
    Interleaved,
}

/// 几何的列式占位表示。
///
/// - `coords`：交错坐标 `[x0, y0, x1, y1, ...]`；
/// - `offsets`：线/面等变长类型的边界偏移（长度 = 要素数 + 1）；点类型为空。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeoArrowPlaceholder {
    pub geometry_type: GeoArrowType,
    pub layout: CoordLayout,
    /// 坐标维度（当前固定 2：X/Y）。
    pub dimension: usize,
    /// 几何要素数量（数组长度）。
    pub length: usize,
    pub coords: Vec<f64>,
    pub offsets: Vec<i32>,
}

impl GeoArrowPlaceholder {
    fn new(geometry_type: GeoArrowType, length: usize) -> Self {
        Self {
            geometry_type,
            layout: CoordLayout::Interleaved,
            dimension: 2,
            length,
            coords: Vec::new(),
            offsets: Vec::new(),
        }
    }

    fn push_coord(&mut self, coord: Coord) {
        self.coords.push(coord.x);
        self.coords.push(coord.y);
    }

    /// 坐标对数量。
    pub fn coord_count(&self) -> usize {
        self.coords.len() / 2
    }
}

/// 几何 → GeoArrow 占位表示。
pub trait ToGeoArrow {
    /// 转为列式占位结构。
    fn to_geoarrow(&self) -> GeoArrowPlaceholder;
}

impl ToGeoArrow for Point {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::Point, 1);
        out.push_coord(self.coord);
        out
    }
}

impl ToGeoArrow for LineString {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::LineString, 1);
        out.offsets = vec![0, self.coords.len() as i32];
        for coord in &self.coords {
            out.push_coord(*coord);
        }
        out
    }
}

impl ToGeoArrow for Polygon {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::Polygon, 1);
        let mut offset = 0i32;
        out.offsets.push(0);
        for ring in self.rings() {
            for coord in &ring.coords {
                out.push_coord(*coord);
            }
            offset += ring.coords.len() as i32;
            out.offsets.push(offset);
        }
        out
    }
}

impl ToGeoArrow for MultiPoint {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::MultiPoint, self.points.len());
        for point in &self.points {
            out.push_coord(point.coord);
        }
        out
    }
}

impl ToGeoArrow for MultiLineString {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::MultiLineString, self.lines.len());
        let mut offset = 0i32;
        out.offsets.push(0);
        for line in &self.lines {
            for coord in &line.coords {
                out.push_coord(*coord);
            }
            offset += line.coords.len() as i32;
            out.offsets.push(offset);
        }
        out
    }
}

impl ToGeoArrow for MultiPolygon {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        let mut out = GeoArrowPlaceholder::new(GeoArrowType::MultiPolygon, self.polygons.len());
        let mut offset = 0i32;
        out.offsets.push(0);
        for polygon in &self.polygons {
            for ring in polygon.rings() {
                for coord in &ring.coords {
                    out.push_coord(*coord);
                }
                offset += ring.coords.len() as i32;
                out.offsets.push(offset);
            }
        }
        out
    }
}

impl ToGeoArrow for Geometry {
    fn to_geoarrow(&self) -> GeoArrowPlaceholder {
        match self {
            Self::Point(point) => point.to_geoarrow(),
            Self::LineString(line) => line.to_geoarrow(),
            Self::Polygon(polygon) => polygon.to_geoarrow(),
            Self::MultiPoint(multi) => multi.to_geoarrow(),
            Self::MultiLineString(multi) => multi.to_geoarrow(),
            Self::MultiPolygon(multi) => multi.to_geoarrow(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geoarrow_type_codes() {
        assert_eq!(GeoArrowType::Point.wkb_type_code(), 1);
        assert_eq!(GeoArrowType::Polygon.wkb_type_code(), 3);
        assert_eq!(
            GeoArrowType::MultiPolygon.extension_name(),
            "geoarrow.multipolygon"
        );
    }

    #[test]
    fn point_and_linestring_placeholders() {
        let point = Point::new(1.0, 2.0).to_geoarrow();
        assert_eq!(point.geometry_type, GeoArrowType::Point);
        assert_eq!(point.length, 1);
        assert_eq!(point.coords, vec![1.0, 2.0]);
        assert!(point.offsets.is_empty());

        let line = LineString::from_xy(&[(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)]).to_geoarrow();
        assert_eq!(line.geometry_type, GeoArrowType::LineString);
        assert_eq!(line.coord_count(), 3);
        assert_eq!(line.offsets, vec![0, 3]);
        assert_eq!(line.coords, vec![0.0, 0.0, 1.0, 1.0, 2.0, 0.0]);
    }

    #[test]
    fn polygon_placeholder_offsets_all_rings() {
        let polygon = Polygon::with_interiors(
            LineString::from_xy(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 0.0)]),
            vec![LineString::from_xy(&[
                (1.0, 1.0),
                (2.0, 1.0),
                (2.0, 2.0),
                (1.0, 1.0),
            ])],
        );
        let out = polygon.to_geoarrow();
        assert_eq!(out.geometry_type, GeoArrowType::Polygon);
        assert_eq!(out.length, 1);
        assert_eq!(out.offsets, vec![0, 4, 8]);
        assert_eq!(out.coord_count(), 8);
    }

    #[test]
    fn multi_geometries_placeholder() {
        let multi_point =
            MultiPoint::new(vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)]).to_geoarrow();
        assert_eq!(multi_point.geometry_type, GeoArrowType::MultiPoint);
        assert_eq!(multi_point.length, 2);
        assert_eq!(multi_point.coord_count(), 2);

        let multi_line = MultiLineString::new(vec![
            LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0)]),
            LineString::from_xy(&[(2.0, 0.0), (3.0, 0.0), (4.0, 0.0)]),
        ])
        .to_geoarrow();
        assert_eq!(multi_line.offsets, vec![0, 2, 5]);
        assert_eq!(multi_line.length, 2);

        let geometry = Geometry::MultiPolygon(MultiPolygon::new(vec![Polygon::new(
            LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 0.0)]),
        )]));
        let out = geometry.to_geoarrow();
        assert_eq!(out.geometry_type, GeoArrowType::MultiPolygon);
        assert_eq!(out.offsets, vec![0, 4]);
    }
}
