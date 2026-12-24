//! 中国坐标系辅助（T0015）。
//!
//! 覆盖国内最常用的三套大地坐标系与高斯-克吕格（横轴墨卡托）分带：
//! - 基准：[`ChinaDatum`] —— CGCS2000（EPSG:4490）、Beijing 1954（EPSG:4214）、
//!   Xian 1980（EPSG:4610），附带各基准椭球参数；
//! - 分带：[`GaussKrugerBand`] —— 3° 带（带号 25..=45，中央经线 3n）与
//!   6° 带（带号 13..=23，中央经线 6n - 3），提供「经度 → 带号」「带号 → 中央经线」
//!   「东坐标 → 带号（带号自动识别）」等换算；
//! - 标准带 EPSG 映射：[`gauss_kruger_epsg`] 与反向识别 [`GaussKrugerZone`]，
//!   覆盖「带号版（东偏移 = 带号 × 1 000 000 + 500 000）」与「中央经线版（东偏移 500 000）」；
//! - 地方独立坐标系：[`LocalGaussKruger`]（自定义中央经线 / 东偏移 / 北偏移 / 尺度因子）；
//! - 七参数：[`SevenParameter`]（`+towgs84` 平移/旋转/尺度）。
//!
//! 口径与注意事项见 `docs/04-中国坐标系口径.md`。

use crate::crs::Crs;
use crate::error::{GeomError, Result};
use crate::geodesic::Ellipsoid;

/// 高斯-克吕格分带宽度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GaussKrugerBand {
    /// 3° 带：带号 n 覆盖 `[3n - 1.5, 3n + 1.5)`，中央经线 `3n`。
    Band3,
    /// 6° 带：带号 n 覆盖 `[6n - 6, 6n)`，中央经线 `6n - 3`。
    Band6,
}

impl GaussKrugerBand {
    /// 分带宽度（度）。
    pub const fn width_degrees(self) -> f64 {
        match self {
            Self::Band3 => 3.0,
            Self::Band6 => 6.0,
        }
    }

    /// 中文名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Band3 => "3° 带",
            Self::Band6 => "6° 带",
        }
    }

    /// 中国境内标准分带带号范围（含端点）。
    pub const fn china_zone_range(self) -> (u32, u32) {
        match self {
            Self::Band3 => (25, 45),
            Self::Band6 => (13, 23),
        }
    }

    /// 带号是否落在该分带的中国标准范围内。
    pub const fn is_china_zone(self, zone: u32) -> bool {
        let (lo, hi) = self.china_zone_range();
        zone >= lo && zone <= hi
    }

    /// 经度（度，东经为正）→ 所在带号。
    ///
    /// 半开区间口径：6° 带 n 覆盖 `[6n - 6, 6n)`；3° 带 n 覆盖 `[3n - 1.5, 3n + 1.5)`，
    /// 恰好落在边界上的经度归右侧（东侧）的带。经度超出 `[-180, 180]` 返回 `None`。
    pub fn zone_from_longitude(self, longitude: f64) -> Option<u32> {
        if !longitude.is_finite() || !(-180.0..=180.0).contains(&longitude) {
            return None;
        }
        let zone = match self {
            Self::Band6 => (longitude / 6.0).floor() as i64 + 1,
            Self::Band3 => ((longitude + 1.5) / 3.0).floor() as i64,
        };
        u32::try_from(zone).ok().filter(|&zone| zone >= 1)
    }

    /// 带号 → 中央经线（度）。
    pub fn central_meridian(self, zone: u32) -> f64 {
        match self {
            Self::Band3 => 3.0 * f64::from(zone),
            Self::Band6 => 6.0 * f64::from(zone) - 3.0,
        }
    }

    /// 中央经线（度）→ 带号（仅当中央经线恰好等于某个整数带号的中央经线时返回 `Some`）。
    pub fn zone_from_central_meridian(self, central_meridian: f64) -> Option<u32> {
        if !central_meridian.is_finite() {
            return None;
        }
        let raw = match self {
            Self::Band3 => central_meridian / 3.0,
            Self::Band6 => (central_meridian + 3.0) / 6.0,
        };
        let zone = raw.round();
        if (zone - raw).abs() > 1e-9 || zone < 1.0 || zone > f64::from(u32::MAX) {
            return None;
        }
        Some(zone as u32)
    }

    /// 带号 → 标准东偏移（米）。
    ///
    /// - 带号版（`with_zone_number = true`）：`带号 × 1 000 000 + 500 000`；
    /// - 中央经线版（`with_zone_number = false`）：固定 `500 000`。
    pub fn false_easting(zone: u32, with_zone_number: bool) -> f64 {
        if with_zone_number {
            f64::from(zone) * 1_000_000.0 + 500_000.0
        } else {
            500_000.0
        }
    }

    /// 由东坐标自动识别带号（针对带号版坐标，如 `20 448 688.86` → 6° 带 20）。
    ///
    /// 判定口径：带号版东坐标形如 `带号 × 1 000 000 + 500 000 ± 350 000`，取整数部分
    /// `floor(x / 1 000 000)` 即带号，并要求带号落在该分带的中国标准范围内；
    /// 中央经线版（`x ≈ 500 000`）或超出范围返回 `None`。
    pub fn zone_from_easting(self, easting: f64) -> Option<u32> {
        if !easting.is_finite() || easting < 1_000_000.0 {
            return None;
        }
        let zone = (easting / 1_000_000.0).floor();
        if zone > f64::from(u32::MAX) {
            return None;
        }
        let zone = zone as u32;
        self.is_china_zone(zone).then_some(zone)
    }

    /// 从带号版东坐标中剥离带号，返回 `(带号, 去带号东坐标)`；中央经线版返回 `None`。
    pub fn strip_zone_number(self, easting: f64) -> Option<(u32, f64)> {
        let zone = self.zone_from_easting(easting)?;
        Some((zone, easting - f64::from(zone) * 1_000_000.0))
    }
}

/// 中国常用大地坐标系（基准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChinaDatum {
    /// 2000 国家大地坐标系（CGCS2000），EPSG:4490，GRS80 椭球。
    Cgcs2000,
    /// 1954 北京坐标系，EPSG:4214，克拉索夫斯基椭球。
    Beijing1954,
    /// 1980 西安坐标系，EPSG:4610，IAG 75 椭球。
    Xian1980,
}

impl ChinaDatum {
    /// 全部基准。
    pub const ALL: [Self; 3] = [Self::Cgcs2000, Self::Beijing1954, Self::Xian1980];

    /// 地理坐标系 EPSG 代码（4490 / 4214 / 4610）。
    pub const fn geographic_epsg(self) -> u32 {
        match self {
            Self::Cgcs2000 => 4490,
            Self::Beijing1954 => 4214,
            Self::Xian1980 => 4610,
        }
    }

    /// 英文名称（与 EPSG / PROJ 一致）。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cgcs2000 => "CGCS2000",
            Self::Beijing1954 => "Beijing 1954",
            Self::Xian1980 => "Xian 1980",
        }
    }

    /// 中文名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cgcs2000 => "2000 国家大地坐标系（CGCS2000）",
            Self::Beijing1954 => "1954 北京坐标系",
            Self::Xian1980 => "1980 西安坐标系",
        }
    }

    /// 参考椭球。
    pub const fn ellipsoid(self) -> Ellipsoid {
        match self {
            Self::Cgcs2000 => Ellipsoid::CGCS2000,
            Self::Beijing1954 => Ellipsoid {
                a: 6_378_245.0,
                flattening: 1.0 / 298.3,
            },
            Self::Xian1980 => Ellipsoid {
                a: 6_378_140.0,
                flattening: 1.0 / 298.257,
            },
        }
    }

    /// PROJ `+ellps=` 名称。
    pub const fn proj_ellps(self) -> &'static str {
        match self {
            Self::Cgcs2000 => "GRS80",
            Self::Beijing1954 => "krass",
            Self::Xian1980 => "IAU76",
        }
    }

    /// 由地理坐标系 EPSG 代码识别基准。
    pub const fn from_epsg(code: u32) -> Option<Self> {
        match code {
            4490 => Some(Self::Cgcs2000),
            4214 => Some(Self::Beijing1954),
            4610 => Some(Self::Xian1980),
            _ => None,
        }
    }

    /// 地理坐标系 `Crs`（EPSG:4490 / 4214 / 4610）。
    pub fn crs(self) -> Result<Crs> {
        Crs::from_epsg(self.geographic_epsg())
    }
}

/// 中国标准高斯-克吕格投影的 EPSG 代码。
///
/// 映射表（带号 z 为 3° 带 25..=45 / 6° 带 13..=23）：
///
/// | 基准 | 6° 带号版 | 6° 中央经线版 | 3° 带号版 | 3° 中央经线版 |
/// |------|-----------|---------------|-----------|---------------|
/// | CGCS2000 | 4478 + z（4491–4501） | 4489 + z（4502–4512） | 4488 + z（4513–4533） | 4509 + z（4534–4554） |
/// | Beijing 1954 | 21400 + z（21413–21423） | 21440 + z（21453–21463） | 2376 + z（2401–2421） | 2397 + z（2422–2442） |
/// | Xian 1980 | 2314 + z（2327–2337） | 2325 + z（2338–2348） | 2324 + z（2349–2369） | 2345 + z（2370–2390） |
pub fn gauss_kruger_epsg(
    datum: ChinaDatum,
    band: GaussKrugerBand,
    zone: u32,
    with_zone_number: bool,
) -> Result<u32> {
    if !band.is_china_zone(zone) {
        let (lo, hi) = band.china_zone_range();
        return Err(GeomError::Crs(format!(
            "{}带号 {zone} 超出中国标准分带范围 {lo}..={hi}",
            band.label()
        )));
    }
    let base: u32 = match (datum, band, with_zone_number) {
        (ChinaDatum::Cgcs2000, GaussKrugerBand::Band6, true) => 4478,
        (ChinaDatum::Cgcs2000, GaussKrugerBand::Band6, false) => 4489,
        (ChinaDatum::Cgcs2000, GaussKrugerBand::Band3, true) => 4488,
        (ChinaDatum::Cgcs2000, GaussKrugerBand::Band3, false) => 4509,
        (ChinaDatum::Beijing1954, GaussKrugerBand::Band6, true) => 21400,
        (ChinaDatum::Beijing1954, GaussKrugerBand::Band6, false) => 21440,
        (ChinaDatum::Beijing1954, GaussKrugerBand::Band3, true) => 2376,
        (ChinaDatum::Beijing1954, GaussKrugerBand::Band3, false) => 2397,
        (ChinaDatum::Xian1980, GaussKrugerBand::Band6, true) => 2314,
        (ChinaDatum::Xian1980, GaussKrugerBand::Band6, false) => 2325,
        (ChinaDatum::Xian1980, GaussKrugerBand::Band3, true) => 2324,
        (ChinaDatum::Xian1980, GaussKrugerBand::Band3, false) => 2345,
    };
    Ok(base + zone)
}

/// 一个中国标准高斯-克吕格投影带（由 EPSG 代码识别或由基准/分带/带号构造）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GaussKrugerZone {
    /// 大地基准。
    pub datum: ChinaDatum,
    /// 分带宽度。
    pub band: GaussKrugerBand,
    /// 带号。
    pub zone: u32,
    /// 是否带带号（`true` = 带号版，东偏移含带号前缀；`false` = 中央经线版）。
    pub with_zone_number: bool,
    /// 对应 EPSG 代码。
    pub epsg: u32,
}

impl GaussKrugerZone {
    /// 由基准、分带、带号与是否带号构造并校验。
    pub fn new(
        datum: ChinaDatum,
        band: GaussKrugerBand,
        zone: u32,
        with_zone_number: bool,
    ) -> Result<Self> {
        let epsg = gauss_kruger_epsg(datum, band, zone, with_zone_number)?;
        Ok(Self {
            datum,
            band,
            zone,
            with_zone_number,
            epsg,
        })
    }

    /// 由 EPSG 代码识别中国标准高斯-克吕格投影带；非中国标准带返回 `None`。
    pub fn from_epsg(code: u32) -> Option<Self> {
        for datum in ChinaDatum::ALL {
            for band in [GaussKrugerBand::Band3, GaussKrugerBand::Band6] {
                let (lo, hi) = band.china_zone_range();
                for with_zone_number in [true, false] {
                    for zone in lo..=hi {
                        let candidate =
                            gauss_kruger_epsg(datum, band, zone, with_zone_number).ok()?;
                        if candidate == code {
                            return Some(Self {
                                datum,
                                band,
                                zone,
                                with_zone_number,
                                epsg: code,
                            });
                        }
                    }
                }
            }
        }
        None
    }

    /// 由 `Crs` 的 EPSG 代码识别。
    pub fn identify(crs: &Crs) -> Option<Self> {
        crs.epsg().and_then(Self::from_epsg)
    }

    /// 中央经线（度）。
    pub fn central_meridian(&self) -> f64 {
        self.band.central_meridian(self.zone)
    }

    /// 标准东偏移（米）。
    pub fn false_easting(&self) -> f64 {
        GaussKrugerBand::false_easting(self.zone, self.with_zone_number)
    }

    /// 对应 EPSG 的 `Crs`。
    pub fn to_crs(&self) -> Result<Crs> {
        Crs::from_epsg(self.epsg)
    }
}

/// 地方独立坐标系（高斯-克吕格 / 横轴墨卡托，可自定义中央经线与东/北偏移）。
///
/// 默认值：东偏移 500 000 m、北偏移 0 m、尺度因子 1.0、`lat_0 = 0`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalGaussKruger {
    /// 基准（决定椭球）。
    pub datum: ChinaDatum,
    /// 中央经线（度）。
    pub central_meridian: f64,
    /// 东偏移（米）。
    pub false_easting: f64,
    /// 北偏移（米）。
    pub false_northing: f64,
    /// 尺度因子。
    pub scale_factor: f64,
}

impl LocalGaussKruger {
    /// 以基准与中央经线创建地方坐标系（默认东偏移 500 000、北偏移 0、尺度因子 1）。
    pub fn new(datum: ChinaDatum, central_meridian: f64) -> Result<Self> {
        let local = Self {
            datum,
            central_meridian,
            false_easting: 500_000.0,
            false_northing: 0.0,
            scale_factor: 1.0,
        };
        local.validate()?;
        Ok(local)
    }

    /// 设置东偏移（米）。
    pub fn with_false_easting(mut self, false_easting: f64) -> Self {
        self.false_easting = false_easting;
        self
    }

    /// 设置北偏移（米）。
    pub fn with_false_northing(mut self, false_northing: f64) -> Self {
        self.false_northing = false_northing;
        self
    }

    /// 设置尺度因子。
    pub fn with_scale_factor(mut self, scale_factor: f64) -> Self {
        self.scale_factor = scale_factor;
        self
    }

    /// 校验参数（中央经线有限且在 `[-180, 180]`，偏移有限，尺度因子有限且 > 0）。
    pub fn validate(&self) -> Result<()> {
        if !self.central_meridian.is_finite() || !(-180.0..=180.0).contains(&self.central_meridian)
        {
            return Err(GeomError::InvalidCoord(format!(
                "地方坐标系中央经线无效: {}",
                self.central_meridian
            )));
        }
        if !self.false_easting.is_finite() || !self.false_northing.is_finite() {
            return Err(GeomError::InvalidCoord(format!(
                "地方坐标系偏移无效: x_0={}, y_0={}",
                self.false_easting, self.false_northing
            )));
        }
        if !self.scale_factor.is_finite() || self.scale_factor <= 0.0 {
            return Err(GeomError::InvalidCoord(format!(
                "地方坐标系尺度因子无效: {}",
                self.scale_factor
            )));
        }
        Ok(())
    }

    /// 生成 PROJ 字符串（可直接交给 [`Crs::from_proj_string`]）。
    pub fn to_proj_string(&self) -> String {
        format!(
            "+proj=tmerc +lat_0=0 +lon_0={} +k={} +x_0={} +y_0={} +ellps={} +units=m +no_defs +type=crs",
            self.central_meridian,
            self.scale_factor,
            self.false_easting,
            self.false_northing,
            self.datum.proj_ellps()
        )
    }

    /// 生成 `Crs`。
    pub fn to_crs(&self) -> Result<Crs> {
        self.validate()?;
        Crs::from_proj_string(&self.to_proj_string())
    }

    /// 地方坐标系的中央经线是否与某个标准分带中央经线一致；一致时返回该带。
    pub fn standard_zone(&self, band: GaussKrugerBand) -> Option<GaussKrugerZone> {
        let zone = band.zone_from_central_meridian(self.central_meridian)?;
        if !band.is_china_zone(zone) {
            return None;
        }
        let standard_easting = GaussKrugerBand::false_easting(zone, false);
        if (self.false_easting - standard_easting).abs() > 1e-6
            || self.false_northing.abs() > 1e-6
            || (self.scale_factor - 1.0).abs() > 1e-12
        {
            return None;
        }
        GaussKrugerZone::new(self.datum, band, zone, false).ok()
    }
}

/// 七参数（布尔莎-沃尔夫 / Helmert）：平移（米）、旋转（角秒）、尺度（ppm）。
///
/// 以 `+towgs84=dx,dy,dz,rx,ry,rz,ds` 形式写入 PROJ 字符串；PROJ 将其视为
/// 源基准到 WGS 84 的基准变换（BoundCRS）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SevenParameter {
    /// X 平移（米）。
    pub dx: f64,
    /// Y 平移（米）。
    pub dy: f64,
    /// Z 平移（米）。
    pub dz: f64,
    /// X 旋转（角秒）。
    pub rx_arcsec: f64,
    /// Y 旋转（角秒）。
    pub ry_arcsec: f64,
    /// Z 旋转（角秒）。
    pub rz_arcsec: f64,
    /// 尺度变化（ppm）。
    pub scale_ppm: f64,
}

impl SevenParameter {
    /// 全零参数（恒等）。
    pub const ZERO: Self = Self {
        dx: 0.0,
        dy: 0.0,
        dz: 0.0,
        rx_arcsec: 0.0,
        ry_arcsec: 0.0,
        rz_arcsec: 0.0,
        scale_ppm: 0.0,
    };

    /// 是否全部为 0。
    pub fn is_identity(&self) -> bool {
        self.dx == 0.0
            && self.dy == 0.0
            && self.dz == 0.0
            && self.rx_arcsec == 0.0
            && self.ry_arcsec == 0.0
            && self.rz_arcsec == 0.0
            && self.scale_ppm == 0.0
    }

    /// 校验参数是否有限。
    pub fn validate(&self) -> Result<()> {
        let values = [
            self.dx,
            self.dy,
            self.dz,
            self.rx_arcsec,
            self.ry_arcsec,
            self.rz_arcsec,
            self.scale_ppm,
        ];
        if values.iter().any(|value| !value.is_finite()) {
            return Err(GeomError::InvalidCoord("七参数包含非有限数值".to_string()));
        }
        Ok(())
    }

    /// `+towgs84=` 参数值。
    pub fn to_towgs84(&self) -> String {
        format!(
            "{},{},{},{},{},{},{}",
            self.dx,
            self.dy,
            self.dz,
            self.rx_arcsec,
            self.ry_arcsec,
            self.rz_arcsec,
            self.scale_ppm
        )
    }

    /// 带七参数的地理 CRS 的 PROJ 字符串。
    pub fn to_proj_string(&self, datum: ChinaDatum) -> String {
        format!(
            "+proj=longlat +ellps={} +towgs84={} +no_defs +type=crs",
            datum.proj_ellps(),
            self.to_towgs84()
        )
    }

    /// 带七参数的地理 CRS。
    pub fn to_crs(&self, datum: ChinaDatum) -> Result<Crs> {
        self.validate()?;
        Crs::from_proj_string(&self.to_proj_string(datum))
    }
}

/// 便捷函数：把带号版东坐标规范化为中央经线版东坐标（去掉带号前缀）。
///
/// 返回 `(带号, 中央经线版东坐标, 中央经线)`；非带号版或带号不在中国标准范围返回 `None`。
pub fn normalize_zone_easting(easting: f64, band: GaussKrugerBand) -> Option<(u32, f64, f64)> {
    let (zone, local) = band.strip_zone_number(easting)?;
    Some((zone, local, band.central_meridian(zone)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_math_round_trips() {
        for band in [GaussKrugerBand::Band3, GaussKrugerBand::Band6] {
            let (lo, hi) = band.china_zone_range();
            for zone in lo..=hi {
                let cm = band.central_meridian(zone);
                assert_eq!(band.zone_from_central_meridian(cm), Some(zone));
                assert_eq!(band.zone_from_longitude(cm), Some(zone));
                assert!(band.is_china_zone(zone));
            }
        }
        assert_eq!(GaussKrugerBand::Band6.central_meridian(20), 117.0);
        assert_eq!(GaussKrugerBand::Band3.central_meridian(39), 117.0);
        assert_eq!(GaussKrugerBand::Band6.zone_from_longitude(116.4), Some(20));
        assert_eq!(GaussKrugerBand::Band3.zone_from_longitude(116.4), Some(39));
        assert_eq!(GaussKrugerBand::Band6.zone_from_longitude(180.0), Some(31));
        assert_eq!(GaussKrugerBand::Band6.zone_from_longitude(f64::NAN), None);
    }

    #[test]
    fn epsg_formulas_and_reverse() {
        assert_eq!(
            gauss_kruger_epsg(ChinaDatum::Cgcs2000, GaussKrugerBand::Band6, 20, true).unwrap(),
            4498
        );
        assert_eq!(
            gauss_kruger_epsg(ChinaDatum::Cgcs2000, GaussKrugerBand::Band3, 39, false).unwrap(),
            4548
        );
        assert_eq!(
            gauss_kruger_epsg(ChinaDatum::Beijing1954, GaussKrugerBand::Band6, 20, true).unwrap(),
            21420
        );
        assert_eq!(
            gauss_kruger_epsg(ChinaDatum::Xian1980, GaussKrugerBand::Band3, 39, true).unwrap(),
            2363
        );
        for datum in ChinaDatum::ALL {
            for band in [GaussKrugerBand::Band3, GaussKrugerBand::Band6] {
                let (lo, hi) = band.china_zone_range();
                for with_zone_number in [true, false] {
                    for zone in lo..=hi {
                        let epsg = gauss_kruger_epsg(datum, band, zone, with_zone_number).unwrap();
                        let parsed = GaussKrugerZone::from_epsg(epsg).unwrap();
                        assert_eq!(parsed.datum, datum);
                        assert_eq!(parsed.band, band);
                        assert_eq!(parsed.zone, zone);
                        assert_eq!(parsed.with_zone_number, with_zone_number);
                        assert_eq!(parsed.epsg, epsg);
                    }
                }
            }
        }
        assert!(gauss_kruger_epsg(ChinaDatum::Cgcs2000, GaussKrugerBand::Band6, 24, true).is_err());
        assert!(GaussKrugerZone::from_epsg(4326).is_none());
    }

    #[test]
    fn easting_detection() {
        let band6 = GaussKrugerBand::Band6;
        assert_eq!(band6.zone_from_easting(20_448_688.86), Some(20));
        assert_eq!(band6.zone_from_easting(500_000.0), None);
        assert_eq!(band6.zone_from_easting(13_500_000.0), Some(13));
        assert_eq!(band6.zone_from_easting(23_500_000.0), Some(23));
        assert_eq!(band6.zone_from_easting(24_500_000.0), None);
        assert_eq!(band6.strip_zone_number(20_500_000.0), Some((20, 500_000.0)));

        let band3 = GaussKrugerBand::Band3;
        assert_eq!(band3.zone_from_easting(38_500_000.0), Some(38));
        assert_eq!(band3.zone_from_easting(25_500_000.0), Some(25));
        assert_eq!(band3.zone_from_easting(45_500_000.0), Some(45));
        assert_eq!(band3.zone_from_easting(24_500_000.0), None);
    }

    #[test]
    fn local_and_seven_parameter_strings() {
        let local = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 114.5)
            .unwrap()
            .with_false_easting(400_000.0)
            .with_false_northing(1_000.0);
        let text = local.to_proj_string();
        assert!(text.contains("+proj=tmerc"));
        assert!(text.contains("+lon_0=114.5"));
        assert!(text.contains("+x_0=400000"));
        assert!(text.contains("+y_0=1000"));
        assert!(text.contains("+ellps=GRS80"));
        assert!(local.validate().is_ok());
        assert!(LocalGaussKruger::new(ChinaDatum::Cgcs2000, 200.0).is_err());

        let std = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 117.0).unwrap();
        let zone = std.standard_zone(GaussKrugerBand::Band6).unwrap();
        assert_eq!(zone.epsg, 4509);
        let non_std = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 117.2).unwrap();
        assert!(non_std.standard_zone(GaussKrugerBand::Band6).is_none());

        let params = SevenParameter {
            dx: -12.9,
            dy: 113.5,
            dz: -36.1,
            rx_arcsec: 0.4,
            ry_arcsec: -0.2,
            rz_arcsec: 0.7,
            scale_ppm: 0.0,
        };
        assert_eq!(
            params.to_proj_string(ChinaDatum::Beijing1954),
            "+proj=longlat +ellps=krass +towgs84=-12.9,113.5,-36.1,0.4,-0.2,0.7,0 +no_defs +type=crs"
        );
        assert!(!params.is_identity());
        assert!(SevenParameter::ZERO.is_identity());
    }
}
