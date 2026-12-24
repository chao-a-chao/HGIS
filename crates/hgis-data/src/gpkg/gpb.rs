//! GeoPackage 二进制几何（GPB）与 WKB 解析。
//!
//! GPB 结构：魔数 `GP`（2 字节）+ 版本（1）+ 标志（1）+ SRS ID（4，按标志字节序）+
//! 可选包络（XY 32 字节 / XYZ 48 / XYM 48 / XYZM 64，顺序为 minx, maxx, miny, maxy）+ WKB。
//! WKB 支持 Point/LineString/Polygon/MultiPoint/MultiLineString/MultiPolygon/GeometryCollection
//! 及 ISO Z/M 变体与 EWKB 标志；Z/M 解析校验后降级为二维几何。

use hgis_geom::{
    Coord, Extent, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};

use crate::error::{DataError, Result};

/// GPB 魔数。
pub const GPB_MAGIC: [u8; 2] = [0x47, 0x50];

/// 解析后的 GPB 几何。
#[derive(Debug, Clone, PartialEq)]
pub struct GpbGeometry {
    /// 二维几何（空值/空点/空集合为 `None`）。
    pub geometry: Option<Geometry>,
    /// 头部声明的 SRS ID。
    pub srs_id: i32,
    /// 头部包络（若存在且合法）。
    pub envelope: Option<Extent>,
    /// WKB 是否带 Z。
    pub has_z: bool,
    /// WKB 是否带 M。
    pub has_m: bool,
    /// 头部是否标记空几何。
    pub empty: bool,
}

fn invalid(message: impl Into<String>) -> DataError {
    DataError::InvalidGeometry(message.into())
}

/// 解析 GPB 字节。
pub fn parse_gpb(bytes: &[u8]) -> Result<GpbGeometry> {
    if bytes.len() < 8 {
        return Err(invalid(format!(
            "GPB 头部不足 8 字节（实际 {} 字节）",
            bytes.len()
        )));
    }
    if bytes[0..2] != GPB_MAGIC {
        return Err(invalid("GPB 魔数不是 GP"));
    }
    let flags = bytes[3];
    let little = flags & 0x01 != 0;
    let envelope_indicator = (flags >> 1) & 0x07;
    let empty = flags & 0x10 != 0;
    let extended = flags & 0x20 != 0;
    if extended {
        return Err(invalid("不支持扩展 GPB 几何类型"));
    }
    let srs_id = read_i32(bytes, 4, little)?;
    let envelope_bytes = match envelope_indicator {
        0 => 0usize,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        other => return Err(invalid(format!("GPB 包络指示值非法: {other}"))),
    };
    let envelope = if envelope_indicator == 0 {
        None
    } else {
        let min_x = read_f64(bytes, 8, little)?;
        let max_x = read_f64(bytes, 16, little)?;
        let min_y = read_f64(bytes, 24, little)?;
        let max_y = read_f64(bytes, 32, little)?;
        Extent::new(min_x, min_y, max_x, max_y).ok()
    };
    let wkb_offset = 8 + envelope_bytes;
    if wkb_offset >= bytes.len() {
        return Err(invalid("GPB 缺少 WKB 数据"));
    }
    if empty {
        return Ok(GpbGeometry {
            geometry: None,
            srs_id,
            envelope,
            has_z: false,
            has_m: false,
            empty: true,
        });
    }
    let mut reader = WkbReader {
        data: &bytes[wkb_offset..],
        pos: 0,
        has_z: false,
        has_m: false,
    };
    let geometry = reader.read_geometry()?;
    let geometry = match geometry {
        Geometry::Point(point) => {
            if point.x().is_finite() && point.y().is_finite() {
                Some(Geometry::Point(point))
            } else {
                None
            }
        }
        other => Some(other),
    };
    Ok(GpbGeometry {
        geometry,
        srs_id,
        envelope,
        has_z: reader.has_z,
        has_m: reader.has_m,
        empty: false,
    })
}

/// 解析标准 WKB（不含 GPB 头），返回二维几何（空点/空几何返回 `None`）。
///
/// 供 GDAL 兼容层将 OGR 几何导出的 WKB 转换为模型几何。
pub fn parse_wkb(bytes: &[u8]) -> Result<Option<Geometry>> {
    let mut reader = WkbReader {
        data: bytes,
        pos: 0,
        has_z: false,
        has_m: false,
    };
    let geometry = reader.read_geometry()?;
    Ok(match geometry {
        Geometry::Point(point) => {
            if point.x().is_finite() && point.y().is_finite() {
                Some(Geometry::Point(point))
            } else {
                None
            }
        }
        other => Some(other),
    })
}

fn read_i32(bytes: &[u8], offset: usize, little: bool) -> Result<i32> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid("GPB 读取 i32 越界"))?;
    let raw = [slice[0], slice[1], slice[2], slice[3]];
    Ok(if little {
        i32::from_le_bytes(raw)
    } else {
        i32::from_be_bytes(raw)
    })
}

fn read_f64(bytes: &[u8], offset: usize, little: bool) -> Result<f64> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| invalid("GPB 读取 f64 越界"))?;
    let raw = [
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ];
    Ok(if little {
        f64::from_le_bytes(raw)
    } else {
        f64::from_be_bytes(raw)
    })
}

struct WkbReader<'a> {
    data: &'a [u8],
    pos: usize,
    has_z: bool,
    has_m: bool,
}

impl<'a> WkbReader<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8> {
        let byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| invalid("WKB 意外结束"))?;
        self.pos += 1;
        Ok(byte)
    }

    fn read_u32(&mut self, little: bool) -> Result<u32> {
        let slice = self
            .data
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| invalid("WKB 读取 u32 越界"))?;
        let raw = [slice[0], slice[1], slice[2], slice[3]];
        self.pos += 4;
        Ok(if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    }

    fn read_f64(&mut self, little: bool) -> Result<f64> {
        let slice = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| invalid("WKB 读取 f64 越界"))?;
        let raw = [
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ];
        self.pos += 8;
        Ok(if little {
            f64::from_le_bytes(raw)
        } else {
            f64::from_be_bytes(raw)
        })
    }

    fn read_coord(&mut self, little: bool, has_z: bool, has_m: bool) -> Result<Coord> {
        let x = self.read_f64(little)?;
        let y = self.read_f64(little)?;
        if has_z {
            let _z = self.read_f64(little)?;
        }
        if has_m {
            let _m = self.read_f64(little)?;
        }
        // GeoPackage 以 (NaN, NaN) 表示 POINT EMPTY，交由调用方转为空几何；其余非有限坐标视为损坏
        if x.is_nan() && y.is_nan() {
            return Ok(Coord::new(x, y));
        }
        if !x.is_finite() || !y.is_finite() {
            return Err(invalid(format!("WKB 坐标非有限: ({x}, {y})")));
        }
        Ok(Coord::new(x, y))
    }

    /// 读取必须为有限值的坐标（线、面、多部件中不允许空点）。
    fn read_coord_finite(&mut self, little: bool, has_z: bool, has_m: bool) -> Result<Coord> {
        let coord = self.read_coord(little, has_z, has_m)?;
        if !coord.is_finite() {
            return Err(invalid(format!(
                "WKB 坐标非有限: ({}, {})",
                coord.x, coord.y
            )));
        }
        Ok(coord)
    }

    fn ensure_coords(&self, count: usize, coord_bytes: usize) -> Result<()> {
        let needed = count
            .checked_mul(coord_bytes)
            .ok_or_else(|| invalid("WKB 坐标数量溢出"))?;
        if self.remaining() < needed {
            return Err(invalid(format!(
                "WKB 坐标数据截断（需要 {needed} 字节，剩余 {} 字节）",
                self.remaining()
            )));
        }
        Ok(())
    }

    fn read_geometry(&mut self) -> Result<Geometry> {
        let order = self.read_u8()?;
        let little = match order {
            0 => false,
            1 => true,
            other => return Err(invalid(format!("WKB 字节序非法: {other}"))),
        };
        let raw_type = self.read_u32(little)?;
        let mut type_code = raw_type;
        let mut has_z = false;
        let mut has_m = false;
        // EWKB 标志
        if type_code & 0x8000_0000 != 0 {
            has_z = true;
            type_code &= !0x8000_0000;
        }
        if type_code & 0x4000_0000 != 0 {
            has_m = true;
            type_code &= !0x4000_0000;
        }
        if type_code & 0x2000_0000 != 0 {
            type_code &= !0x2000_0000;
            let _srid = self.read_u32(little)?;
        }
        // ISO WKB 维度后缀
        match type_code / 1000 {
            0 => {}
            1 => has_z = true,
            2 => has_m = true,
            3 => {
                has_z = true;
                has_m = true;
            }
            other => return Err(invalid(format!("WKB 类型维度非法: {other}"))),
        }
        let base = type_code % 1000;
        let coord_bytes = 16 + if has_z { 8 } else { 0 } + if has_m { 8 } else { 0 };
        if has_z || has_m {
            self.has_z |= has_z;
            self.has_m |= has_m;
        }
        match base {
            1 => {
                self.ensure_coords(1, coord_bytes)?;
                let coord = self.read_coord(little, has_z, has_m)?;
                Ok(Geometry::Point(Point::from_coord(coord)))
            }
            2 => {
                let count = self.read_u32(little)? as usize;
                self.ensure_coords(count, coord_bytes)?;
                let mut coords = Vec::with_capacity(count);
                for _ in 0..count {
                    coords.push(self.read_coord_finite(little, has_z, has_m)?);
                }
                Ok(Geometry::LineString(LineString::new(coords)))
            }
            3 => {
                let ring_count = self.read_u32(little)? as usize;
                let mut rings: Vec<Vec<Coord>> = Vec::with_capacity(ring_count.min(1024));
                for _ in 0..ring_count {
                    let count = self.read_u32(little)? as usize;
                    self.ensure_coords(count, coord_bytes)?;
                    let mut coords = Vec::with_capacity(count);
                    for _ in 0..count {
                        coords.push(self.read_coord_finite(little, has_z, has_m)?);
                    }
                    rings.push(coords);
                }
                if rings.is_empty() {
                    Ok(Geometry::Polygon(Polygon::empty()))
                } else {
                    let exterior = LineString::new(rings.remove(0));
                    let interiors = rings.into_iter().map(LineString::new).collect();
                    Ok(Geometry::Polygon(Polygon::with_interiors(
                        exterior, interiors,
                    )))
                }
            }
            4 => {
                let count = self.read_u32(little)? as usize;
                let mut points = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    let child = self.read_geometry()?;
                    match child {
                        Geometry::Point(point) => {
                            if point.x().is_finite() && point.y().is_finite() {
                                points.push(point);
                            }
                        }
                        other => {
                            return Err(invalid(format!(
                                "MultiPoint 子几何不是点: {}",
                                other.geometry_type()
                            )));
                        }
                    }
                }
                Ok(Geometry::MultiPoint(MultiPoint::new(points)))
            }
            5 => {
                let count = self.read_u32(little)? as usize;
                let mut lines = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    match self.read_geometry()? {
                        Geometry::LineString(line) => lines.push(line),
                        other => {
                            return Err(invalid(format!(
                                "MultiLineString 子几何不是线: {}",
                                other.geometry_type()
                            )));
                        }
                    }
                }
                Ok(Geometry::MultiLineString(MultiLineString::new(lines)))
            }
            6 => {
                let count = self.read_u32(little)? as usize;
                let mut polygons = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    match self.read_geometry()? {
                        Geometry::Polygon(polygon) => polygons.push(polygon),
                        other => {
                            return Err(invalid(format!(
                                "MultiPolygon 子几何不是面: {}",
                                other.geometry_type()
                            )));
                        }
                    }
                }
                Ok(Geometry::MultiPolygon(MultiPolygon::new(polygons)))
            }
            7 => {
                let count = self.read_u32(little)? as usize;
                let mut children = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    children.push(self.read_geometry()?);
                }
                flatten_collection(children)
            }
            other => Err(invalid(format!("不支持的 WKB 几何类型代码: {other}"))),
        }
    }
}

/// 将 GeometryCollection 子几何压平为同质多几何（空集合返回空 MultiPoint）。
fn flatten_collection(children: Vec<Geometry>) -> Result<Geometry> {
    if children.is_empty() {
        return Ok(Geometry::MultiPoint(MultiPoint::new(Vec::new())));
    }
    let mut points = Vec::new();
    let mut lines = Vec::new();
    let mut polygons = Vec::new();
    let mut only_points = true;
    let mut only_lines = true;
    let mut only_polygons = true;
    for child in children {
        match child {
            Geometry::Point(point) => {
                only_lines = false;
                only_polygons = false;
                points.push(point);
            }
            Geometry::MultiPoint(multi) => {
                only_lines = false;
                only_polygons = false;
                points.extend(multi.points);
            }
            Geometry::LineString(line) => {
                only_points = false;
                only_polygons = false;
                lines.push(line);
            }
            Geometry::MultiLineString(multi) => {
                only_points = false;
                only_polygons = false;
                lines.extend(multi.lines);
            }
            Geometry::Polygon(polygon) => {
                only_points = false;
                only_lines = false;
                polygons.push(polygon);
            }
            Geometry::MultiPolygon(multi) => {
                only_points = false;
                only_lines = false;
                polygons.extend(multi.polygons);
            }
        }
    }
    if only_points {
        Ok(Geometry::MultiPoint(MultiPoint::new(points)))
    } else if only_lines {
        Ok(Geometry::MultiLineString(MultiLineString::new(lines)))
    } else if only_polygons {
        Ok(Geometry::MultiPolygon(MultiPolygon::new(polygons)))
    } else {
        Err(invalid("混合类型 GeometryCollection 无法表示为单一几何"))
    }
}
