//! ESRI Shapefile `.shp` / `.shx` 二进制解析：文件头、记录、几何类型（含 Z/M）与脏数据容错。

use hgis_geom::{
    Coord, Extent, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};

use crate::error::{DataError, Result};
use crate::shp::loss::{LossKind, LossNotice};

/// Shapefile 文件码。
pub const FILE_CODE: i32 = 9994;
/// Shapefile 主文件头长度（字节）。
pub const HEADER_SIZE: usize = 100;
/// 记录头长度（字节）。
pub const RECORD_HEADER_SIZE: usize = 8;
/// Shapefile 版本号。
pub const VERSION: i32 = 1000;

/// Shapefile 几何类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShapeType {
    /// 空几何（0）。
    Null,
    /// 点（1）。
    Point,
    /// 折线（3）。
    PolyLine,
    /// 多边形（5）。
    Polygon,
    /// 多点（8）。
    MultiPoint,
    /// 带 Z 的点（11）。
    PointZ,
    /// 带 Z 的折线（13）。
    PolyLineZ,
    /// 带 Z 的多边形（15）。
    PolygonZ,
    /// 带 Z 的多点（18）。
    MultiPointZ,
    /// 带 M 的点（21）。
    PointM,
    /// 带 M 的折线（23）。
    PolyLineM,
    /// 带 M 的多边形（25）。
    PolygonM,
    /// 带 M 的多点（28）。
    MultiPointM,
    /// MultiPatch（31，暂不支持）。
    MultiPatch,
}

/// 几何族（用于跨 Z/M 变体归类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeometryFamily {
    /// 空几何。
    Null,
    /// 点。
    Point,
    /// 线。
    Line,
    /// 面。
    Polygon,
    /// 多点。
    MultiPoint,
    /// MultiPatch。
    MultiPatch,
}

impl ShapeType {
    /// 全部已知类型。
    pub const ALL: [Self; 14] = [
        Self::Null,
        Self::Point,
        Self::PolyLine,
        Self::Polygon,
        Self::MultiPoint,
        Self::PointZ,
        Self::PolyLineZ,
        Self::PolygonZ,
        Self::MultiPointZ,
        Self::PointM,
        Self::PolyLineM,
        Self::PolygonM,
        Self::MultiPointM,
        Self::MultiPatch,
    ];

    /// 由类型代码构造。
    pub const fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Null),
            1 => Some(Self::Point),
            3 => Some(Self::PolyLine),
            5 => Some(Self::Polygon),
            8 => Some(Self::MultiPoint),
            11 => Some(Self::PointZ),
            13 => Some(Self::PolyLineZ),
            15 => Some(Self::PolygonZ),
            18 => Some(Self::MultiPointZ),
            21 => Some(Self::PointM),
            23 => Some(Self::PolyLineM),
            25 => Some(Self::PolygonM),
            28 => Some(Self::MultiPointM),
            31 => Some(Self::MultiPatch),
            _ => None,
        }
    }

    /// 类型代码。
    pub const fn code(self) -> i32 {
        match self {
            Self::Null => 0,
            Self::Point => 1,
            Self::PolyLine => 3,
            Self::Polygon => 5,
            Self::MultiPoint => 8,
            Self::PointZ => 11,
            Self::PolyLineZ => 13,
            Self::PolygonZ => 15,
            Self::MultiPointZ => 18,
            Self::PointM => 21,
            Self::PolyLineM => 23,
            Self::PolygonM => 25,
            Self::MultiPointM => 28,
            Self::MultiPatch => 31,
        }
    }

    /// 名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Null => "Null",
            Self::Point => "Point",
            Self::PolyLine => "PolyLine",
            Self::Polygon => "Polygon",
            Self::MultiPoint => "MultiPoint",
            Self::PointZ => "PointZ",
            Self::PolyLineZ => "PolyLineZ",
            Self::PolygonZ => "PolygonZ",
            Self::MultiPointZ => "MultiPointZ",
            Self::PointM => "PointM",
            Self::PolyLineM => "PolyLineM",
            Self::PolygonM => "PolygonM",
            Self::MultiPointM => "MultiPointM",
            Self::MultiPatch => "MultiPatch",
        }
    }

    /// 是否带 Z 维度。
    pub const fn has_z(self) -> bool {
        matches!(
            self,
            Self::PointZ | Self::PolyLineZ | Self::PolygonZ | Self::MultiPointZ
        )
    }

    /// 是否带 M 维度。
    pub const fn has_m(self) -> bool {
        matches!(
            self,
            Self::PointM | Self::PolyLineM | Self::PolygonM | Self::MultiPointM
        )
    }

    /// 是否 MultiPatch。
    pub const fn is_multipatch(self) -> bool {
        matches!(self, Self::MultiPatch)
    }

    /// 几何族。
    pub const fn family(self) -> GeometryFamily {
        match self {
            Self::Null => GeometryFamily::Null,
            Self::Point | Self::PointZ | Self::PointM => GeometryFamily::Point,
            Self::PolyLine | Self::PolyLineZ | Self::PolyLineM => GeometryFamily::Line,
            Self::Polygon | Self::PolygonZ | Self::PolygonM => GeometryFamily::Polygon,
            Self::MultiPoint | Self::MultiPointZ | Self::MultiPointM => GeometryFamily::MultiPoint,
            Self::MultiPatch => GeometryFamily::MultiPatch,
        }
    }
}

/// `.shx` 索引条目（字节偏移与内容长度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShxEntry {
    /// 记录在 `.shp` 中的字节偏移（指向记录头）。
    pub offset: u32,
    /// 记录内容长度（字节，不含 8 字节记录头）。
    pub content_length: u32,
}

/// `.shp` 文件头。
#[derive(Debug, Clone, PartialEq)]
pub struct ShpHeader {
    /// 头部声明的文件长度（字节）。
    pub file_length: usize,
    /// 版本号（正常为 1000）。
    pub version: i32,
    /// 几何类型。
    pub shape_type: ShapeType,
    /// 头部声明的外包范围（非法或全零时为 `None`）。
    pub bbox: Option<Extent>,
    /// Z 范围。
    pub z_range: Option<(f64, f64)>,
    /// M 范围。
    pub m_range: Option<(f64, f64)>,
}

/// 解析后的 `.shp` 记录。
#[derive(Debug, Clone)]
pub struct ShpRecord {
    /// 记录号（记录头中声明的 1 基序号）。
    pub number: i32,
    /// 记录头在 `.shp` 中的字节偏移。
    pub offset: usize,
    /// 记录几何类型代码。
    pub shape_type: i32,
    /// 解析出的二维几何（空几何/不支持的记录为 `None`）。
    pub geometry: Option<Geometry>,
    /// 记录是否带 Z 维度。
    pub has_z: bool,
    /// 记录是否带 M 维度。
    pub has_m: bool,
}

fn read_i32_be(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f64_le(bytes: &[u8], offset: usize) -> Option<f64> {
    let slice = bytes.get(offset..offset + 8)?;
    Some(f64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_bbox(bytes: &[u8], offset: usize) -> Option<Extent> {
    let min_x = read_f64_le(bytes, offset)?;
    let min_y = read_f64_le(bytes, offset + 8)?;
    let max_x = read_f64_le(bytes, offset + 16)?;
    let max_y = read_f64_le(bytes, offset + 24)?;
    Extent::new(min_x, min_y, max_x, max_y).ok()
}

fn read_range(bytes: &[u8], offset: usize) -> Option<(f64, f64)> {
    let min = read_f64_le(bytes, offset)?;
    let max = read_f64_le(bytes, offset + 8)?;
    if min.is_finite() && max.is_finite() && min <= max {
        Some((min, max))
    } else {
        None
    }
}

/// 解析 `.shp` 文件头（校验文件码，长度/版本/范围异常时记录损失通知而不失败）。
pub fn parse_shp_header(bytes: &[u8], notices: &mut Vec<LossNotice>) -> Result<ShpHeader> {
    if bytes.len() < HEADER_SIZE {
        return Err(DataError::InvalidShapefile(format!(
            "SHP 头部不足 {HEADER_SIZE} 字节（实际 {} 字节）",
            bytes.len()
        )));
    }
    let file_code = read_i32_be(bytes, 0).unwrap_or(0);
    if file_code != FILE_CODE {
        return Err(DataError::InvalidShapefile(format!(
            "SHP 文件码无效: {file_code}（应为 {FILE_CODE}）"
        )));
    }
    let declared_words = read_i32_be(bytes, 24).unwrap_or(0);
    let file_length = if declared_words > 0 {
        declared_words as usize * 2
    } else {
        0
    };
    if file_length != bytes.len() {
        notices.push(LossNotice::new(
            LossKind::FileLengthMismatch,
            format!(
                "SHP 头部声明文件长度 {file_length} 字节，实际 {} 字节",
                bytes.len()
            ),
        ));
    }
    let version = read_i32_le(bytes, 28).unwrap_or(0);
    if version != VERSION {
        notices.push(LossNotice::new(
            LossKind::InvalidHeader,
            format!("SHP 版本号为 {version}（正常应为 {VERSION}）"),
        ));
    }
    let shape_code = read_i32_le(bytes, 32).unwrap_or(0);
    let shape_type = match ShapeType::from_code(shape_code) {
        Some(shape_type) => shape_type,
        None => {
            notices.push(LossNotice::new(
                LossKind::UnsupportedShapeType,
                format!("SHP 头部几何类型代码 {shape_code} 不支持，按 Null 处理"),
            ));
            ShapeType::Null
        }
    };
    let bbox = read_bbox(bytes, 36);
    if bbox.is_none() {
        let values = [
            read_f64_le(bytes, 36).unwrap_or(0.0),
            read_f64_le(bytes, 44).unwrap_or(0.0),
            read_f64_le(bytes, 52).unwrap_or(0.0),
            read_f64_le(bytes, 60).unwrap_or(0.0),
        ];
        if values.iter().any(|value| *value != 0.0) {
            notices.push(LossNotice::new(
                LossKind::InvalidHeader,
                "SHP 头部外包范围非法（非有限或下限大于上限），已忽略",
            ));
        }
    }
    Ok(ShpHeader {
        file_length,
        version,
        shape_type,
        bbox,
        z_range: read_range(bytes, 68),
        m_range: read_range(bytes, 84),
    })
}

/// 解析 `.shx` 索引文件。
pub fn parse_shx(bytes: &[u8], notices: &mut Vec<LossNotice>) -> Result<Vec<ShxEntry>> {
    if bytes.len() < HEADER_SIZE {
        return Err(DataError::InvalidShapefile(format!(
            "SHX 头部不足 {HEADER_SIZE} 字节（实际 {} 字节）",
            bytes.len()
        )));
    }
    let file_code = read_i32_be(bytes, 0).unwrap_or(0);
    if file_code != FILE_CODE {
        return Err(DataError::InvalidShapefile(format!(
            "SHX 文件码无效: {file_code}（应为 {FILE_CODE}）"
        )));
    }
    let mut entries = Vec::new();
    let mut offset = HEADER_SIZE;
    while offset + 8 <= bytes.len() {
        let raw_offset = read_i32_be(bytes, offset).unwrap_or(0);
        let raw_length = read_i32_be(bytes, offset + 4).unwrap_or(0);
        if raw_offset < 0 || raw_length < 0 {
            notices.push(LossNotice::with_record(
                LossKind::InvalidRecordHeader,
                entries.len(),
                format!(
                    "SHX 第 {} 条索引非法（偏移 {raw_offset}，长度 {raw_length}），后续索引忽略",
                    entries.len()
                ),
            ));
            break;
        }
        entries.push(ShxEntry {
            offset: raw_offset as u32 * 2,
            content_length: raw_length as u32 * 2,
        });
        offset += 8;
    }
    if offset < bytes.len() {
        notices.push(LossNotice::new(
            LossKind::TruncatedRecord,
            format!(
                "SHX 尾部存在 {} 字节无法构成完整索引项",
                bytes.len() - offset
            ),
        ));
    }
    Ok(entries)
}

/// 解析 `.shp` 全部记录（容错：截断/非法记录产生损失通知并尽量保留已读记录）。
pub(crate) fn parse_shp_records(
    bytes: &[u8],
    notices: &mut Vec<LossNotice>,
    zm_records: &mut usize,
) -> Vec<ShpRecord> {
    let mut records = Vec::new();
    let mut offset = HEADER_SIZE;
    while offset + RECORD_HEADER_SIZE <= bytes.len() {
        let number = read_i32_be(bytes, offset).unwrap_or(0);
        let content_words = read_i32_be(bytes, offset + 4).unwrap_or(0);
        let record_index = records.len();
        if content_words <= 0 {
            notices.push(LossNotice::with_record(
                LossKind::InvalidRecordHeader,
                record_index,
                format!(
                    "记录 {record_index} 内容长度非法（{content_words} 个 16 位字），停止解析后续记录"
                ),
            ));
            break;
        }
        let content_bytes = content_words as usize * 2;
        let content_start = offset + RECORD_HEADER_SIZE;
        let content_end = content_start.saturating_add(content_bytes);
        let truncated = content_end > bytes.len();
        let content = if truncated {
            &bytes[content_start..]
        } else {
            &bytes[content_start..content_end]
        };
        // 截断通知由 parse_shape 按具体几何类型记录，避免重复。
        let outcome = parse_shape(content, record_index, notices, zm_records);
        records.push(ShpRecord {
            number,
            offset,
            shape_type: outcome.shape_type,
            geometry: outcome.geometry,
            has_z: outcome.has_z,
            has_m: outcome.has_m,
        });
        if truncated {
            break;
        }
        offset = content_end;
    }
    if offset < bytes.len() && bytes.len() - offset < RECORD_HEADER_SIZE {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            records.len(),
            format!("SHP 尾部存在 {} 字节无法构成记录头", bytes.len() - offset),
        ));
    }
    records
}

struct ShapeOutcome {
    shape_type: i32,
    geometry: Option<Geometry>,
    has_z: bool,
    has_m: bool,
}

impl ShapeOutcome {
    fn null(shape_type: i32) -> Self {
        Self {
            shape_type,
            geometry: None,
            has_z: false,
            has_m: false,
        }
    }
}

fn parse_shape(
    content: &[u8],
    record_index: usize,
    notices: &mut Vec<LossNotice>,
    zm_records: &mut usize,
) -> ShapeOutcome {
    let Some(shape_code) = read_i32_le(content, 0) else {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!("记录 {record_index} 缺少几何类型代码"),
        ));
        return ShapeOutcome::null(0);
    };
    let Some(shape_type) = ShapeType::from_code(shape_code) else {
        notices.push(LossNotice::with_record(
            LossKind::UnsupportedShapeType,
            record_index,
            format!("记录 {record_index} 几何类型代码 {shape_code} 不支持"),
        ));
        return ShapeOutcome::null(shape_code);
    };
    match shape_type {
        ShapeType::Null => ShapeOutcome::null(shape_code),
        ShapeType::Point | ShapeType::PointZ | ShapeType::PointM => {
            parse_point(content, shape_type, record_index, notices, zm_records)
        }
        ShapeType::PolyLine
        | ShapeType::Polygon
        | ShapeType::PolyLineZ
        | ShapeType::PolygonZ
        | ShapeType::PolyLineM
        | ShapeType::PolygonM => parse_poly(content, shape_type, record_index, notices, zm_records),
        ShapeType::MultiPoint | ShapeType::MultiPointZ | ShapeType::MultiPointM => {
            parse_multipoint(content, shape_type, record_index, notices, zm_records)
        }
        ShapeType::MultiPatch => {
            notices.push(LossNotice::with_record(
                LossKind::UnsupportedShapeType,
                record_index,
                format!("记录 {record_index} 为 MultiPatch 类型，暂不支持，几何置空"),
            ));
            ShapeOutcome::null(shape_code)
        }
    }
}

fn parse_point(
    content: &[u8],
    shape_type: ShapeType,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
    zm_records: &mut usize,
) -> ShapeOutcome {
    let required = match shape_type {
        ShapeType::Point => 20,
        ShapeType::PointZ | ShapeType::PointM => 28,
        _ => 20,
    };
    if content.len() < required {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!(
                "记录 {record_index} 的 {} 长度不足（需要 {required} 字节，实际 {} 字节）",
                shape_type.label(),
                content.len()
            ),
        ));
        return ShapeOutcome::null(shape_type.code());
    }
    let x = read_f64_le(content, 4).unwrap_or(f64::NAN);
    let y = read_f64_le(content, 12).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        notices.push(LossNotice::with_record(
            LossKind::InvalidGeometry,
            record_index,
            format!("记录 {record_index} 点坐标非有限（{x}, {y}）"),
        ));
        return ShapeOutcome::null(shape_type.code());
    }
    let has_z = shape_type == ShapeType::PointZ;
    let has_m =
        shape_type == ShapeType::PointM || (shape_type == ShapeType::PointZ && content.len() >= 36);
    if shape_type.has_z() || shape_type.has_m() {
        *zm_records += 1;
    }
    ShapeOutcome {
        shape_type: shape_type.code(),
        geometry: Some(Geometry::Point(Point::new(x, y))),
        has_z,
        has_m,
    }
}

struct PolyBase {
    parts: Vec<Vec<Coord>>,
    num_points: usize,
    consumed: usize,
}

/// 解析 PolyLine/Polygon 基础段（Box + NumParts + NumPoints + Parts + Points）。
fn parse_poly_base(
    content: &[u8],
    shape_type: ShapeType,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
) -> Option<PolyBase> {
    let label = shape_type.label();
    if content.len() < 44 {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!(
                "记录 {record_index} 的 {label} 头部长度不足（需要 44 字节，实际 {} 字节）",
                content.len()
            ),
        ));
        return None;
    }
    let num_parts = read_i32_le(content, 36).unwrap_or(0);
    let num_points = read_i32_le(content, 40).unwrap_or(0);
    if num_parts < 0 || num_points < 0 {
        notices.push(LossNotice::with_record(
            LossKind::InvalidGeometry,
            record_index,
            format!("记录 {record_index} 的 {label} 分片数/点数非法（{num_parts}/{num_points}）"),
        ));
        return None;
    }
    let num_parts = num_parts as usize;
    let num_points = num_points as usize;
    let parts_bytes = match num_parts.checked_mul(4) {
        Some(bytes) => bytes,
        None => {
            notices.push(LossNotice::with_record(
                LossKind::InvalidGeometry,
                record_index,
                format!("记录 {record_index} 的 {label} 分片数过大"),
            ));
            return None;
        }
    };
    let points_bytes = match num_points.checked_mul(16) {
        Some(bytes) => bytes,
        None => {
            notices.push(LossNotice::with_record(
                LossKind::InvalidGeometry,
                record_index,
                format!("记录 {record_index} 的 {label} 点数过大"),
            ));
            return None;
        }
    };
    let points_offset = 44 + parts_bytes;
    let consumed = match points_offset.checked_add(points_bytes) {
        Some(consumed) => consumed,
        None => {
            notices.push(LossNotice::with_record(
                LossKind::InvalidGeometry,
                record_index,
                format!("记录 {record_index} 的 {label} 长度溢出"),
            ));
            return None;
        }
    };
    if content.len() < consumed {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!(
                "记录 {record_index} 的 {label} 需要 {consumed} 字节，实际 {} 字节",
                content.len()
            ),
        ));
        return None;
    }
    let mut raw_parts = Vec::with_capacity(num_parts);
    for index in 0..num_parts {
        raw_parts.push(read_i32_le(content, 44 + index * 4).unwrap_or(0));
    }
    let mut repaired = false;
    let mut starts: Vec<usize> = Vec::with_capacity(num_parts);
    let mut previous = 0usize;
    for raw in raw_parts {
        let mut value = raw;
        if value < 0 {
            value = 0;
            repaired = true;
        }
        let mut value = value as usize;
        if value > num_points {
            value = num_points;
            repaired = true;
        }
        if value < previous {
            value = previous;
            repaired = true;
        }
        starts.push(value);
        previous = value;
    }
    if starts.is_empty() {
        if num_points > 0 {
            starts.push(0);
            repaired = true;
        }
    } else if starts[0] != 0 {
        starts[0] = 0;
        repaired = true;
    }
    if repaired {
        notices.push(LossNotice::with_record(
            LossKind::GeometryRepair,
            record_index,
            format!("记录 {record_index} 的 {label} 分片偏移非法，已裁剪修复"),
        ));
    }
    let mut coords = Vec::with_capacity(num_points);
    for index in 0..num_points {
        let offset = points_offset + index * 16;
        let x = read_f64_le(content, offset).unwrap_or(f64::NAN);
        let y = read_f64_le(content, offset + 8).unwrap_or(f64::NAN);
        if !x.is_finite() || !y.is_finite() {
            notices.push(LossNotice::with_record(
                LossKind::InvalidGeometry,
                record_index,
                format!("记录 {record_index} 的 {label} 含非有限坐标（{x}, {y}）"),
            ));
            return None;
        }
        coords.push(Coord::new(x, y));
    }
    let mut parts = Vec::with_capacity(starts.len());
    for (part_index, &start) in starts.iter().enumerate() {
        let end = starts.get(part_index + 1).copied().unwrap_or(num_points);
        if end <= start {
            continue;
        }
        parts.push(coords[start..end].to_vec());
    }
    Some(PolyBase {
        parts,
        num_points,
        consumed,
    })
}

/// Z 段（范围 16 字节 + Z 数组 8×点数）是否完整存在。
fn z_section_present(content: &[u8], base: &PolyBase) -> bool {
    let Some(z_bytes) = base.num_points.checked_mul(8) else {
        return false;
    };
    let Some(z_end) = base
        .consumed
        .checked_add(16)
        .and_then(|v| v.checked_add(z_bytes))
    else {
        return false;
    };
    content.len() >= z_end
}

fn m_section_present(content: &[u8], offset: usize, num_points: usize) -> bool {
    let Some(m_bytes) = num_points.checked_mul(8) else {
        return false;
    };
    let Some(end) = offset.checked_add(16).and_then(|v| v.checked_add(m_bytes)) else {
        return false;
    };
    content.len() >= end
}

fn parse_poly(
    content: &[u8],
    shape_type: ShapeType,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
    zm_records: &mut usize,
) -> ShapeOutcome {
    let Some(base) = parse_poly_base(content, shape_type, record_index, notices) else {
        return ShapeOutcome::null(shape_type.code());
    };
    let mut has_z = false;
    let mut has_m = false;
    let mut after_base = base.consumed;
    if shape_type.has_z() {
        if z_section_present(content, &base) {
            has_z = true;
            after_base = base.consumed + 16 + base.num_points * 8;
        } else {
            notices.push(LossNotice::with_record(
                LossKind::TruncatedRecord,
                record_index,
                format!(
                    "记录 {record_index} 的 {} 缺少完整 Z 数组，仅保留 XY 几何",
                    shape_type.label()
                ),
            ));
        }
        if m_section_present(content, after_base, base.num_points) {
            has_m = true;
        }
        *zm_records += 1;
    } else if shape_type.has_m() {
        if m_section_present(content, base.consumed, base.num_points) {
            has_m = true;
        } else if content.len() > base.consumed {
            notices.push(LossNotice::with_record(
                LossKind::TruncatedRecord,
                record_index,
                format!(
                    "记录 {record_index} 的 {} M 数组截断，忽略 M 值",
                    shape_type.label()
                ),
            ));
        }
        *zm_records += 1;
    }
    let geometry = match shape_type.family() {
        GeometryFamily::Line => {
            if base.parts.len() <= 1 {
                let line = base.parts.into_iter().next().unwrap_or_default();
                Geometry::LineString(LineString::new(line))
            } else {
                let lines: Vec<LineString> = base.parts.into_iter().map(LineString::new).collect();
                Geometry::MultiLineString(MultiLineString::new(lines))
            }
        }
        GeometryFamily::Polygon => build_polygons(base.parts, record_index, notices),
        _ => return ShapeOutcome::null(shape_type.code()),
    };
    ShapeOutcome {
        shape_type: shape_type.code(),
        geometry: Some(geometry),
        has_z,
        has_m,
    }
}

fn parse_multipoint(
    content: &[u8],
    shape_type: ShapeType,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
    zm_records: &mut usize,
) -> ShapeOutcome {
    let label = shape_type.label();
    if content.len() < 40 {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!(
                "记录 {record_index} 的 {label} 头部长度不足（需要 40 字节，实际 {} 字节）",
                content.len()
            ),
        ));
        return ShapeOutcome::null(shape_type.code());
    }
    let num_points = read_i32_le(content, 36).unwrap_or(0);
    if num_points < 0 {
        notices.push(LossNotice::with_record(
            LossKind::InvalidGeometry,
            record_index,
            format!("记录 {record_index} 的 {label} 点数非法（{num_points}）"),
        ));
        return ShapeOutcome::null(shape_type.code());
    }
    let num_points = num_points as usize;
    let Some(points_bytes) = num_points.checked_mul(16) else {
        notices.push(LossNotice::with_record(
            LossKind::InvalidGeometry,
            record_index,
            format!("记录 {record_index} 的 {label} 点数过大"),
        ));
        return ShapeOutcome::null(shape_type.code());
    };
    let Some(consumed) = 40usize.checked_add(points_bytes) else {
        notices.push(LossNotice::with_record(
            LossKind::InvalidGeometry,
            record_index,
            format!("记录 {record_index} 的 {label} 长度溢出"),
        ));
        return ShapeOutcome::null(shape_type.code());
    };
    if content.len() < consumed {
        notices.push(LossNotice::with_record(
            LossKind::TruncatedRecord,
            record_index,
            format!(
                "记录 {record_index} 的 {label} 需要 {consumed} 字节，实际 {} 字节",
                content.len()
            ),
        ));
        return ShapeOutcome::null(shape_type.code());
    }
    let mut points = Vec::with_capacity(num_points);
    for index in 0..num_points {
        let offset = 40 + index * 16;
        let x = read_f64_le(content, offset).unwrap_or(f64::NAN);
        let y = read_f64_le(content, offset + 8).unwrap_or(f64::NAN);
        if !x.is_finite() || !y.is_finite() {
            notices.push(LossNotice::with_record(
                LossKind::InvalidGeometry,
                record_index,
                format!("记录 {record_index} 的 {label} 含非有限坐标（{x}, {y}）"),
            ));
            return ShapeOutcome::null(shape_type.code());
        }
        points.push(Point::new(x, y));
    }
    let mut has_z = false;
    let mut has_m = false;
    if shape_type.has_z() {
        let z_end = consumed + 16 + num_points * 8;
        if content.len() >= z_end {
            has_z = true;
            if m_section_present(content, z_end, num_points) {
                has_m = true;
            }
        } else {
            notices.push(LossNotice::with_record(
                LossKind::TruncatedRecord,
                record_index,
                format!("记录 {record_index} 的 {label} 缺少完整 Z 数组，仅保留 XY 几何"),
            ));
        }
        *zm_records += 1;
    } else if shape_type.has_m() {
        if m_section_present(content, consumed, num_points) {
            has_m = true;
        }
        *zm_records += 1;
    }
    ShapeOutcome {
        shape_type: shape_type.code(),
        geometry: Some(Geometry::MultiPoint(MultiPoint::new(points))),
        has_z,
        has_m,
    }
}

fn orient(a: Coord, b: Coord, c: Coord) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn on_segment(a: Coord, b: Coord, point: Coord) -> bool {
    point.x >= a.x.min(b.x)
        && point.x <= a.x.max(b.x)
        && point.y >= a.y.min(b.y)
        && point.y <= a.y.max(b.y)
}

fn segments_intersect(a: Coord, b: Coord, c: Coord, d: Coord) -> bool {
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    let straddles = (o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0);
    if straddles && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0)) {
        return true;
    }
    (o1 == 0.0 && on_segment(a, b, c))
        || (o2 == 0.0 && on_segment(a, b, d))
        || (o3 == 0.0 && on_segment(c, d, a))
        || (o4 == 0.0 && on_segment(c, d, b))
}

/// 检测已闭合环是否存在自相交或非相邻边接触（相邻边共享端点不算）。
fn ring_self_intersects(ring: &[Coord]) -> bool {
    let edge_count = ring.len().saturating_sub(1);
    if edge_count < 4 {
        return false;
    }
    for i in 0..edge_count {
        let (a, b) = (ring[i], ring[i + 1]);
        if a == b {
            continue;
        }
        for j in (i + 2)..edge_count {
            if i == 0 && j + 1 == edge_count {
                continue;
            }
            let (c, d) = (ring[j], ring[j + 1]);
            if c == d {
                continue;
            }
            if segments_intersect(a, b, c, d) {
                return true;
            }
        }
    }
    false
}

fn signed_area(ring: &[Coord]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for index in 0..ring.len() - 1 {
        let a = ring[index];
        let b = ring[index + 1];
        sum += a.x * b.y - b.x * a.y;
    }
    sum / 2.0
}

fn point_in_ring(point: Coord, ring: &[Coord]) -> bool {
    let count = ring.len();
    if count < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = count - 1;
    for index in 0..count {
        let current = ring[index];
        let last = ring[previous];
        if (current.y > point.y) != (last.y > point.y) {
            let x_intersect =
                (last.x - current.x) * (point.y - current.y) / (last.y - current.y) + current.x;
            if point.x < x_intersect {
                inside = !inside;
            }
        }
        previous = index;
    }
    inside
}

/// 将 Shapefile 环集合组装为 Polygon / MultiPolygon（按环绕向识别外环与洞环，容错归属）。
fn build_polygons(
    raw_rings: Vec<Vec<Coord>>,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
) -> Geometry {
    let mut rings: Vec<Vec<Coord>> = Vec::with_capacity(raw_rings.len());
    let mut repaired = false;
    let mut self_intersecting = false;
    for mut ring in raw_rings {
        if ring.is_empty() {
            repaired = true;
            continue;
        }
        if ring.first() != ring.last() {
            let first = ring[0];
            ring.push(first);
            repaired = true;
        }
        self_intersecting |= ring_self_intersects(&ring);
        rings.push(ring);
    }
    if repaired {
        notices.push(LossNotice::with_record(
            LossKind::GeometryRepair,
            record_index,
            format!("记录 {record_index} 的环未闭合或为空，已修复"),
        ));
    }
    if self_intersecting {
        notices.push(LossNotice::with_record(
            LossKind::GeometryRepair,
            record_index,
            format!("记录 {record_index} 的多边形环存在自相交，已标记并保留原始环"),
        ));
    }
    if rings.is_empty() {
        return Geometry::Polygon(Polygon::empty());
    }
    let areas: Vec<f64> = rings.iter().map(|ring| signed_area(ring)).collect();
    let has_clockwise = areas.iter().any(|&area| area < 0.0);
    let mut outers: Vec<(Vec<Coord>, Vec<Vec<Coord>>)> = Vec::new();
    let mut holes: Vec<Vec<Coord>> = Vec::new();
    if has_clockwise {
        for (ring, &area) in rings.into_iter().zip(&areas) {
            if area < 0.0 {
                outers.push((ring, Vec::new()));
            } else {
                holes.push(ring);
            }
        }
    } else {
        if areas.len() > 1 {
            notices.push(LossNotice::with_record(
                LossKind::GeometryRepair,
                record_index,
                format!("记录 {record_index} 的多边形环全部为逆时针，均按外环处理"),
            ));
        }
        for ring in rings {
            outers.push((ring, Vec::new()));
        }
    }
    for hole in holes {
        let anchor = hole[0];
        let mut best: Option<(usize, f64)> = None;
        for (index, (outer, _)) in outers.iter().enumerate() {
            let Some(bbox) = Extent::from_points(outer.iter().copied()) else {
                continue;
            };
            if !bbox.contains(anchor) {
                continue;
            }
            if !point_in_ring(anchor, outer) {
                continue;
            }
            let area = bbox.area();
            if best.is_none_or(|(_, best_area)| area < best_area) {
                best = Some((index, area));
            }
        }
        match best {
            Some((index, _)) => outers[index].1.push(hole),
            None => {
                notices.push(LossNotice::with_record(
                    LossKind::GeometryRepair,
                    record_index,
                    format!("记录 {record_index} 存在无法归属外环的洞环，按独立外环处理"),
                ));
                outers.push((hole, Vec::new()));
            }
        }
    }
    let polygons: Vec<Polygon> = outers
        .into_iter()
        .map(|(outer, interiors)| {
            let exterior = LineString::new(outer);
            if interiors.is_empty() {
                Polygon::new(exterior)
            } else {
                Polygon::with_interiors(
                    exterior,
                    interiors.into_iter().map(LineString::new).collect(),
                )
            }
        })
        .collect();
    if polygons.len() == 1 {
        let mut polygons = polygons;
        Geometry::Polygon(polygons.pop().expect("恰好一个多边形"))
    } else {
        Geometry::MultiPolygon(MultiPolygon::new(polygons))
    }
}
