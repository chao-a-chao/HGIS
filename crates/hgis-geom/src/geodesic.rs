//! 椭球测地量算（T0014）。
//!
//! 基于 `geographiclib-rs`（GeographicLib 的 Rust 移植，Karney 算法）：
//! - 椭球定义：[`Ellipsoid`]（WGS84、CGCS2000、GRS80 与自定义长半轴/扁率）；
//! - 反算：[`GeodesicSolver::inverse`]（距离 + 起点/终点方位角 + 弧长）；
//! - 正算：[`GeodesicSolver::direct`]（给定起点、方位角、距离求终点与终点方位角）；
//! - 长度与面积：[`GeodesicSolver::line_length`]、[`GeodesicSolver::polygon_area_perimeter`]（支持内环/孔）。
//!
//! 坐标约定：本 crate 的 [`Coord`] 为 `x = 经度, y = 纬度`（度），与 GeographicLib 的 `(lat, lon)` 顺序相反，本模块内部已转换。

use geographiclib_rs::{DirectGeodesic, Geodesic, InverseGeodesic, PolygonArea, Winding};

use crate::coord::Coord;
use crate::error::{GeomError, Result};
use crate::geometry::{LineString, MultiPolygon, Polygon};

/// 参考椭球。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ellipsoid {
    /// 长半轴 a（米）。
    pub a: f64,
    /// 扁率 f = (a - b) / a。
    pub flattening: f64,
}

impl Ellipsoid {
    /// WGS 84：a = 6378137 m，1/f = 298.257223563。
    pub const WGS84: Self = Self {
        a: 6_378_137.0,
        flattening: 1.0 / 298.257_223_563,
    };

    /// CGCS2000（2000 国家大地坐标系）：a = 6378137 m，1/f = 298.257222101。
    pub const CGCS2000: Self = Self {
        a: 6_378_137.0,
        flattening: 1.0 / 298.257_222_101,
    };

    /// GRS 1980（NAD83 等使用，与 CGCS2000 扁率相同）。
    pub const GRS80: Self = Self {
        a: 6_378_137.0,
        flattening: 1.0 / 298.257_222_101,
    };

    /// 由长半轴 a 与扁率倒数 1/f 构造。
    pub fn from_a_inv_f(a: f64, inverse_flattening: f64) -> Result<Self> {
        if !a.is_finite() || a <= 0.0 {
            return Err(GeomError::InvalidCoord(format!("椭球长半轴无效: {a}")));
        }
        if !inverse_flattening.is_finite() || inverse_flattening <= 1.0 {
            return Err(GeomError::InvalidCoord(format!(
                "椭球扁率倒数无效（应 > 1）: {inverse_flattening}"
            )));
        }
        Ok(Self {
            a,
            flattening: 1.0 / inverse_flattening,
        })
    }

    /// 短半轴 b = a(1 - f)。
    pub fn semi_minor_axis(&self) -> f64 {
        self.a * (1.0 - self.flattening)
    }

    /// 扁率倒数 1/f。
    pub fn inverse_flattening(&self) -> f64 {
        1.0 / self.flattening
    }

    /// 第一偏心率平方 e² = f(2 - f)。
    pub fn first_eccentricity_squared(&self) -> f64 {
        self.flattening * (2.0 - self.flattening)
    }
}

/// 测地反算结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeodesicInverse {
    /// 椭球面最短距离（米）。
    pub distance: f64,
    /// 起点处正向方位角（度，正北为 0，顺时针为正，范围 (-180, 180]）。
    pub azimuth_start: f64,
    /// 终点处正向方位角（度）。
    pub azimuth_end: f64,
    /// 对应的球心角（度）。
    pub arc_length: f64,
}

/// 测地正算结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeodesicDirect {
    /// 终点坐标（x = 经度，y = 纬度）。
    pub end: Coord,
    /// 终点处正向方位角（度）。
    pub azimuth_end: f64,
}

/// 椭球面多边形量算结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeodesicArea {
    /// 面积（平方米，恒为非负；内环已扣除）。
    pub area: f64,
    /// 周长（米，外环 + 所有内环）。
    pub perimeter: f64,
}

/// 椭球测地求解器。
#[derive(Debug, Clone)]
pub struct GeodesicSolver {
    ellipsoid: Ellipsoid,
    inner: Geodesic,
}

impl GeodesicSolver {
    /// 按给定椭球创建求解器。
    pub fn new(ellipsoid: Ellipsoid) -> Self {
        Self {
            ellipsoid,
            inner: Geodesic::new(ellipsoid.a, ellipsoid.flattening),
        }
    }

    /// WGS 84 椭球求解器。
    pub fn wgs84() -> Self {
        Self::new(Ellipsoid::WGS84)
    }

    /// CGCS2000 椭球求解器。
    pub fn cgcs2000() -> Self {
        Self::new(Ellipsoid::CGCS2000)
    }

    /// 当前椭球。
    pub fn ellipsoid(&self) -> Ellipsoid {
        self.ellipsoid
    }

    /// 测地反算：两点间的椭球面最短距离与方位角。
    pub fn inverse(&self, from: Coord, to: Coord) -> GeodesicInverse {
        let (distance, azimuth_start, azimuth_end, arc_length) =
            <Geodesic as InverseGeodesic<(f64, f64, f64, f64)>>::inverse(
                &self.inner,
                from.y,
                from.x,
                to.y,
                to.x,
            );
        GeodesicInverse {
            distance,
            azimuth_start,
            azimuth_end,
            arc_length,
        }
    }

    /// 两点间椭球面距离（米）。
    pub fn distance(&self, from: Coord, to: Coord) -> f64 {
        self.inverse(from, to).distance
    }

    /// 起点指向终点的正向方位角（度，正北为 0，顺时针为正）。
    pub fn azimuth(&self, from: Coord, to: Coord) -> f64 {
        self.inverse(from, to).azimuth_start
    }

    /// 测地正算：从 `start` 沿 `azimuth_deg` 方向前进 `distance_m` 米后的终点。
    pub fn direct(&self, start: Coord, azimuth_deg: f64, distance_m: f64) -> GeodesicDirect {
        let (lat2, lon2, azimuth_end) = <Geodesic as DirectGeodesic<(f64, f64, f64)>>::direct(
            &self.inner,
            start.y,
            start.x,
            azimuth_deg,
            distance_m,
        );
        GeodesicDirect {
            end: Coord::new(lon2, lat2),
            azimuth_end,
        }
    }

    /// 折线长度（各段测地距离之和，米）。
    pub fn polyline_length(&self, coords: &[Coord]) -> f64 {
        coords
            .windows(2)
            .map(|pair| self.distance(pair[0], pair[1]))
            .sum()
    }

    /// 线要素长度（米）。
    pub fn line_length(&self, line: &LineString) -> f64 {
        self.polyline_length(&line.coords)
    }

    /// 多边形面积与周长（米 / 平方米）。
    ///
    /// - 外环与内环方向不限（Shapefile 顺时针、OGC 逆时针均可），面积始终非负；
    /// - 面积 = 外环测地面积 − 各内环测地面积（下限 0）；
    /// - 周长 = 外环周长 + 所有内环周长；
    /// - 少于 3 个不同顶点的环面积为 0，周长按退化折线计算。
    pub fn polygon_area_perimeter(&self, polygon: &Polygon) -> Result<GeodesicArea> {
        if polygon.is_empty() {
            return Ok(GeodesicArea {
                area: 0.0,
                perimeter: 0.0,
            });
        }
        let (exterior_area, exterior_perimeter) = self.ring_area_perimeter(&polygon.exterior)?;
        let mut area = exterior_area;
        let mut perimeter = exterior_perimeter;
        for hole in &polygon.interiors {
            let (hole_area, hole_perimeter) = self.ring_area_perimeter(hole)?;
            area -= hole_area;
            perimeter += hole_perimeter;
        }
        Ok(GeodesicArea {
            area: area.max(0.0),
            perimeter,
        })
    }

    /// 多边形面积（平方米）。
    pub fn polygon_area(&self, polygon: &Polygon) -> Result<f64> {
        Ok(self.polygon_area_perimeter(polygon)?.area)
    }

    /// 多部件多边形总面积（平方米）。
    pub fn multi_polygon_area(&self, multi: &MultiPolygon) -> Result<f64> {
        let mut total = 0.0;
        for polygon in &multi.polygons {
            total += self.polygon_area(polygon)?;
        }
        Ok(total)
    }

    fn ring_area_perimeter(&self, ring: &LineString) -> Result<(f64, f64)> {
        let mut coords: Vec<Coord> = ring.coords.clone();
        for coord in &coords {
            if !coord.is_finite() {
                return Err(GeomError::InvalidCoord(format!(
                    "环包含非有限坐标: ({}, {})",
                    coord.x, coord.y
                )));
            }
        }
        // 去掉显式闭合的重复末点（PolygonArea 会自动闭合）
        if coords.len() >= 2 && coords.first() == coords.last() {
            coords.pop();
        }
        if coords.is_empty() {
            return Ok((0.0, 0.0));
        }
        if coords.len() == 1 {
            return Ok((0.0, 0.0));
        }
        if coords.len() == 2 {
            // 退化环（两点往返）：面积为 0，周长按闭合往返计算
            return Ok((0.0, 2.0 * self.distance(coords[0], coords[1])));
        }
        // 依据环在经纬平面上的绕向选择 Winding，避免顺时针环被当成「补集」
        let winding = if ring_signed_area(&coords) >= 0.0 {
            Winding::CounterClockwise
        } else {
            Winding::Clockwise
        };
        let mut polygon = PolygonArea::new(&self.inner, winding);
        for coord in &coords {
            polygon.add_point(coord.y, coord.x);
        }
        let (perimeter, area, _count) = polygon.compute(false);
        Ok((area.abs(), perimeter))
    }
}

/// 经纬平面上的鞋带公式有向面积（仅用于判断环的绕向，不用于面积量算）。
fn ring_signed_area(coords: &[Coord]) -> f64 {
    let mut sum = 0.0;
    for pair in coords.windows(2) {
        sum += pair[0].x * pair[1].y - pair[1].x * pair[0].y;
    }
    if let (Some(first), Some(last)) = (coords.first(), coords.last()) {
        sum += last.x * first.y - first.x * last.y;
    }
    sum
}

impl Default for GeodesicSolver {
    fn default() -> Self {
        Self::wgs84()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 独立实现的 Vincenty 反算（WGS84），用于与 GeographicLib 结果交叉验证。
    fn vincenty_inverse_wgs84(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> (f64, f64) {
        let a = 6_378_137.0_f64;
        let f = 1.0 / 298.257_223_563;
        let b = (1.0 - f) * a;
        let to_rad = |deg: f64| deg.to_radians();
        let (phi1, phi2) = (to_rad(lat1), to_rad(lat2));
        let l = to_rad(lon2 - lon1);
        let u1 = ((1.0 - f) * phi1.tan()).atan();
        let u2 = ((1.0 - f) * phi2.tan()).atan();
        let (sin_u1, cos_u1) = u1.sin_cos();
        let (sin_u2, cos_u2) = u2.sin_cos();
        let mut lambda = l;
        let mut sin_sigma = 0.0;
        let mut cos_sigma = 0.0;
        let mut sigma = 0.0;
        let mut cos_sq_alpha = 0.0;
        let mut cos_2sigma_m = 0.0;
        for _ in 0..200 {
            let (sin_lambda, cos_lambda) = lambda.sin_cos();
            sin_sigma = ((cos_u2 * sin_lambda).powi(2)
                + (cos_u1 * sin_u2 - sin_u1 * cos_u2 * cos_lambda).powi(2))
            .sqrt();
            if sin_sigma == 0.0 {
                return (0.0, 0.0);
            }
            cos_sigma = sin_u1 * sin_u2 + cos_u1 * cos_u2 * cos_lambda;
            sigma = sin_sigma.atan2(cos_sigma);
            let sin_alpha = cos_u1 * cos_u2 * sin_lambda / sin_sigma;
            cos_sq_alpha = 1.0 - sin_alpha * sin_alpha;
            cos_2sigma_m = if cos_sq_alpha == 0.0 {
                0.0
            } else {
                cos_sigma - 2.0 * sin_u1 * sin_u2 / cos_sq_alpha
            };
            let c = f / 16.0 * cos_sq_alpha * (4.0 + f * (4.0 - 3.0 * cos_sq_alpha));
            let lambda_next = l
                + (1.0 - c)
                    * f
                    * sin_alpha
                    * (sigma
                        + c * sin_sigma
                            * (cos_2sigma_m + c * cos_sigma * (-1.0 + 2.0 * cos_2sigma_m.powi(2))));
            if (lambda_next - lambda).abs() < 1e-13 {
                lambda = lambda_next;
                break;
            }
            lambda = lambda_next;
        }
        let u_sq = cos_sq_alpha * (a * a - b * b) / (b * b);
        let big_a =
            1.0 + u_sq / 16_384.0 * (4096.0 + u_sq * (-768.0 + u_sq * (320.0 - 175.0 * u_sq)));
        let big_b = u_sq / 1024.0 * (256.0 + u_sq * (-128.0 + u_sq * (74.0 - 47.0 * u_sq)));
        let delta_sigma = big_b
            * sin_sigma
            * (cos_2sigma_m
                + big_b / 4.0
                    * (cos_sigma * (-1.0 + 2.0 * cos_2sigma_m.powi(2))
                        - big_b / 6.0
                            * cos_2sigma_m
                            * (-3.0 + 4.0 * sin_sigma.powi(2))
                            * (-3.0 + 4.0 * cos_2sigma_m.powi(2))));
        let distance = b * big_a * (sigma - delta_sigma);
        let azimuth =
            (cos_u2 * lambda.sin()).atan2(cos_u1 * sin_u2 - sin_u1 * cos_u2 * lambda.cos());
        (distance, azimuth.to_degrees())
    }

    #[test]
    fn ellipsoid_parameters() {
        let wgs84 = Ellipsoid::WGS84;
        assert!((wgs84.semi_minor_axis() - 6_356_752.314_245_179).abs() < 1e-6);
        assert!((wgs84.inverse_flattening() - 298.257_223_563).abs() < 1e-9);
        assert!((wgs84.first_eccentricity_squared() - 0.006_694_379_990_141_4).abs() < 1e-15);

        let cgcs2000 = Ellipsoid::CGCS2000;
        assert_eq!(cgcs2000.a, 6_378_137.0);
        assert!((cgcs2000.inverse_flattening() - 298.257_222_101).abs() < 1e-9);
        assert!((cgcs2000.semi_minor_axis() - 6_356_752.314_14).abs() < 1e-6);

        assert_eq!(Ellipsoid::GRS80, Ellipsoid::CGCS2000);
        let custom = Ellipsoid::from_a_inv_f(6_378_137.0, 298.257_223_563).unwrap();
        assert!((custom.flattening - Ellipsoid::WGS84.flattening).abs() < 1e-18);
        assert!(Ellipsoid::from_a_inv_f(0.0, 298.257).is_err());
        assert!(Ellipsoid::from_a_inv_f(6_378_137.0, 1.0).is_err());
        assert!(Ellipsoid::from_a_inv_f(6_378_137.0, f64::NAN).is_err());
    }

    #[test]
    fn geographiclib_reference_direct() {
        // GeographicLib 文档示例：从 JFK 出发 10000 km，方位角 45°
        let solver = GeodesicSolver::wgs84();
        let result = solver.direct(Coord::new(-73.78, 40.64), 45.0, 10_000_000.0);
        assert!(
            (result.end.y - 32.621_100_463_725_796).abs() < 1e-9,
            "lat = {}",
            result.end.y
        );
        assert!(
            (result.end.x - 49.052_487_092_959_836).abs() < 1e-9,
            "lon = {}",
            result.end.x
        );
        assert!(
            (result.azimuth_end - 140.405_985_876_800_7).abs() < 1e-9,
            "azi2 = {}",
            result.azimuth_end
        );
    }

    #[test]
    fn geographiclib_reference_inverse() {
        // GeographicLib 文档示例：洛杉矶附近 → 塔林
        let solver = GeodesicSolver::wgs84();
        let from = Coord::new(-118.288_423_7, 34.095_925);
        let to = Coord::new(24.734_164_9, 59.432_343_9);
        let inv = solver.inverse(from, to);
        assert!(
            (inv.distance - 9_094_718.727_511_38).abs() < 1e-3,
            "distance = {}",
            inv.distance
        );
        assert!((inv.distance - 9_094_718.727_511_38).abs() < 1e-6);
        assert!(inv.azimuth_start.is_finite());
        assert!(inv.azimuth_end.is_finite());
        assert!(inv.arc_length > 0.0);
    }

    #[test]
    fn equator_and_meridian_reference() {
        let solver = GeodesicSolver::wgs84();
        // 赤道上 1° 经差 = a * π/180（精确圆弧）
        let inv = solver.inverse(Coord::new(0.0, 0.0), Coord::new(1.0, 0.0));
        let expected = 6_378_137.0 * std::f64::consts::PI / 180.0;
        assert!(
            (inv.distance - expected).abs() < 1e-6,
            "distance = {}",
            inv.distance
        );
        assert!((inv.azimuth_start - 90.0).abs() < 1e-9);

        // 赤道 → 北极：WGS84 子午线象限 ≈ 10_001_965.729_3 m
        let meridian = solver.distance(Coord::new(0.0, 0.0), Coord::new(0.0, 90.0));
        assert!(
            (meridian - 10_001_965.729_3).abs() < 0.001,
            "meridian = {meridian}"
        );

        // 方位角：正北 0°、正东 90°
        assert!(
            solver
                .azimuth(Coord::new(0.0, 0.0), Coord::new(0.0, 1.0))
                .abs()
                < 1e-9
        );
        assert!((solver.azimuth(Coord::new(0.0, 0.0), Coord::new(1.0, 0.0)) - 90.0).abs() < 1e-9);
    }

    #[test]
    fn direct_inverse_round_trip() {
        let solver = GeodesicSolver::wgs84();
        let pairs = [
            (Coord::new(116.391, 39.907), Coord::new(121.4737, 31.2304)), // 北京 → 上海
            (Coord::new(116.391, 39.907), Coord::new(87.6168, 43.8256)),  // 北京 → 乌鲁木齐
            (Coord::new(113.2644, 23.1291), Coord::new(113.2645, 23.1292)), // 约 14 m
            (Coord::new(-73.9857, 40.7484), Coord::new(2.3522, 48.8566)), // 纽约 → 巴黎
        ];
        for (from, to) in pairs {
            let inv = solver.inverse(from, to);
            assert!(inv.distance > 0.0);
            let forward = solver.direct(from, inv.azimuth_start, inv.distance);
            assert!(
                (forward.end.x - to.x).abs() < 1e-8,
                "lon 往返误差: {} vs {}",
                forward.end.x,
                to.x
            );
            assert!(
                (forward.end.y - to.y).abs() < 1e-8,
                "lat 往返误差: {} vs {}",
                forward.end.y,
                to.y
            );
            let back = solver.inverse(forward.end, to);
            assert!(back.distance < 0.001, "往返距离误差 = {} m", back.distance);

            // 终点处正向方位角与反向起点的方位角相差 180°
            let reverse = solver.inverse(to, from);
            let diff = ((inv.azimuth_end - reverse.azimuth_start).abs() - 180.0).abs();
            assert!(diff < 1e-6, "反向方位角差 = {diff}");
            assert!((inv.distance - reverse.distance).abs() < 1e-6);
        }
    }

    #[test]
    fn matches_independent_vincenty_within_one_millimetre() {
        let solver = GeodesicSolver::wgs84();
        let pairs = [
            (Coord::new(116.391, 39.907), Coord::new(121.4737, 31.2304)),
            (Coord::new(116.391, 39.907), Coord::new(87.6168, 43.8256)),
            (Coord::new(113.2644, 23.1291), Coord::new(114.0579, 22.5431)),
            (
                Coord::new(-118.288_423_7, 34.095_925),
                Coord::new(24.734_164_9, 59.432_343_9),
            ),
            (Coord::new(0.0, 0.0), Coord::new(1.0, 1.0)),
        ];
        for (from, to) in pairs {
            let ours = solver.inverse(from, to);
            let (vincenty_distance, vincenty_azimuth) =
                vincenty_inverse_wgs84(from.y, from.x, to.y, to.x);
            let diff = (ours.distance - vincenty_distance).abs();
            assert!(
                diff < 0.001,
                "与 Vincenty 距离差 {diff} m（{} vs {}）",
                ours.distance,
                vincenty_distance
            );
            let azi_diff =
                ((ours.azimuth_start - vincenty_azimuth + 180.0).rem_euclid(360.0) - 180.0).abs();
            assert!(azi_diff < 1e-6, "与 Vincenty 方位角差 {azi_diff}°");
        }
    }

    #[test]
    fn wgs84_and_cgcs2000_agree_within_tolerance() {
        let wgs84 = GeodesicSolver::wgs84();
        let cgcs2000 = GeodesicSolver::cgcs2000();
        assert_eq!(wgs84.ellipsoid(), Ellipsoid::WGS84);
        assert_eq!(cgcs2000.ellipsoid(), Ellipsoid::CGCS2000);

        let from = Coord::new(116.391, 39.907);
        let to = Coord::new(121.4737, 31.2304);
        let d1 = wgs84.distance(from, to);
        let d2 = cgcs2000.distance(from, to);
        assert!((d1 - d2).abs() < 0.001, "距离差 {} m", (d1 - d2).abs());

        let polygon = Polygon::new(LineString::from_xy(&[
            (116.0, 39.0),
            (117.0, 39.0),
            (117.0, 40.0),
            (116.0, 40.0),
            (116.0, 39.0),
        ]));
        let a1 = wgs84.polygon_area(&polygon).unwrap();
        let a2 = cgcs2000.polygon_area(&polygon).unwrap();
        assert!(
            (a1 - a2).abs() / a1 < 1e-6,
            "面积相对差 {}",
            (a1 - a2).abs() / a1
        );
    }

    #[test]
    fn polygon_area_matches_geographiclib_reference() {
        // GeographicLib PolygonArea 文档示例：赤道附近 1°×1° 方块
        let solver = GeodesicSolver::wgs84();
        let polygon = Polygon::new(LineString::from_xy(&[
            (0.0, 0.0),
            (1.0, 0.0),
            (1.0, 1.0),
            (0.0, 1.0),
            (0.0, 0.0),
        ]));
        let result = solver.polygon_area_perimeter(&polygon).unwrap();
        assert!(
            (result.area - 12_308_778_361.469_452).abs() / 12_308_778_361.469_452 < 1e-6,
            "area = {}",
            result.area
        );
        assert!(
            (result.area - 12_308_778_361.469_452).abs() / 12_308_778_361.469_452 < 1e-9,
            "area = {}",
            result.area
        );
        assert!(
            (result.perimeter - 443_770.917_248_302).abs() < 0.001,
            "perimeter = {}",
            result.perimeter
        );

        // 顺时针环（Shapefile 外环方向）面积仍为正且一致
        let clockwise = Polygon::new(LineString::from_xy(&[
            (0.0, 0.0),
            (0.0, 1.0),
            (1.0, 1.0),
            (1.0, 0.0),
            (0.0, 0.0),
        ]));
        let cw = solver.polygon_area_perimeter(&clockwise).unwrap();
        assert!(
            (cw.area - result.area).abs() < 1e-3,
            "cw area = {}",
            cw.area
        );
        assert!((cw.perimeter - result.perimeter).abs() < 1e-6);
    }

    #[test]
    fn polygon_with_hole_and_degenerate_rings() {
        let solver = GeodesicSolver::wgs84();
        let exterior =
            LineString::from_xy(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)]);
        let hole = LineString::from_xy(&[
            (0.25, 0.25),
            (0.75, 0.25),
            (0.75, 0.75),
            (0.25, 0.75),
            (0.25, 0.25),
        ]);
        let outer = solver
            .polygon_area_perimeter(&Polygon::new(exterior.clone()))
            .unwrap();
        let hole_only = solver
            .polygon_area_perimeter(&Polygon::new(hole.clone()))
            .unwrap();
        let with_hole = solver
            .polygon_area_perimeter(&Polygon::with_interiors(exterior, vec![hole]))
            .unwrap();
        assert!((with_hole.area - (outer.area - hole_only.area)).abs() < 1e-3);
        assert!((with_hole.perimeter - (outer.perimeter + hole_only.perimeter)).abs() < 1e-6);
        assert!(with_hole.area > 0.0 && with_hole.area < outer.area);

        // 空多边形 / 少于 3 点
        let empty = solver.polygon_area_perimeter(&Polygon::empty()).unwrap();
        assert_eq!(
            empty,
            GeodesicArea {
                area: 0.0,
                perimeter: 0.0
            }
        );
        let degenerate = solver
            .polygon_area_perimeter(&Polygon::new(LineString::from_xy(&[
                (0.0, 0.0),
                (1.0, 0.0),
                (0.0, 0.0),
            ])))
            .unwrap();
        assert_eq!(degenerate.area, 0.0);
        assert!(degenerate.perimeter > 200_000.0);

        // 非有限坐标报错
        let bad = Polygon::new(LineString::from_xy(&[
            (0.0, 0.0),
            (f64::NAN, 1.0),
            (1.0, 1.0),
            (0.0, 0.0),
        ]));
        assert!(solver.polygon_area_perimeter(&bad).is_err());
    }

    #[test]
    fn line_and_multi_polygon_measures() {
        let solver = GeodesicSolver::cgcs2000();
        let line =
            LineString::from_xy(&[(116.391, 39.907), (121.4737, 31.2304), (87.6168, 43.8256)]);
        let expected = solver.distance(Coord::new(116.391, 39.907), Coord::new(121.4737, 31.2304))
            + solver.distance(Coord::new(121.4737, 31.2304), Coord::new(87.6168, 43.8256));
        assert!((solver.line_length(&line) - expected).abs() < 1e-6);
        assert_eq!(solver.polyline_length(&[]), 0.0);
        assert_eq!(solver.polyline_length(&line.coords[..1]), 0.0);

        let square = |x0: f64, y0: f64| {
            Polygon::new(LineString::from_xy(&[
                (x0, y0),
                (x0 + 1.0, y0),
                (x0 + 1.0, y0 + 1.0),
                (x0, y0 + 1.0),
                (x0, y0),
            ]))
        };
        let multi = MultiPolygon::new(vec![square(0.0, 0.0), square(10.0, 10.0)]);
        let total = solver.multi_polygon_area(&multi).unwrap();
        let sum = solver.polygon_area(&square(0.0, 0.0)).unwrap()
            + solver.polygon_area(&square(10.0, 10.0)).unwrap();
        assert!((total - sum).abs() < 1e-6);
    }
}
