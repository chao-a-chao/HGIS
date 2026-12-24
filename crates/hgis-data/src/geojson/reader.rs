//! GeoJSON / NDJSON 流式解析、Schema 推断与要素转换。
//!
//! 支持：
//! - FeatureCollection（`features` 数组逐要素流式读取，内存只保留当前要素）；
//! - NDJSON（多个顶层 Feature / FeatureCollection / 数组依次读取）；
//! - 顶层 Feature、要素数组与裸几何对象；
//! - 几何：Point / LineString / Polygon / MultiPoint / MultiLineString / MultiPolygon /
//!   GeometryCollection（同质压平）；坐标第三维及以后忽略（降级二维）；`null` 几何为空值；
//! - 属性类型推断：基于前 N 个要素合并（Int64 + Float64 → Float64；冲突 → Utf8；
//!   数组/对象序列化为 JSON 文本）；属性顺序按首次出现顺序保留；
//! - CRS：RFC 7946 缺省 `EPSG:4326`；兼容旧式 `crs` 成员（`urn:ogc:def:crs:EPSG::4326`、
//!   `EPSG:4326`、OGC CRS84 等）归一化为 `EPSG:xxxx`。

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use hgis_geom::{
    Coord, GeoArrowType, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point,
    Polygon,
};
use serde_json::{Map, Value};

use crate::error::{DataError, Result};
use crate::geojson::GeoJsonOptions;
use crate::gpkg::normalize_geometry;
use crate::model::{Field, FieldType, Scalar, Schema};
use crate::provider::streaming::{Row, RowSource};

/// 读取警告上限（超出后不再追加，避免脏数据产生海量警告）。
const MAX_WARNINGS: usize = 100;

fn invalid(message: impl Into<String>) -> DataError {
    DataError::InvalidGeoJson(message.into())
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < MAX_WARNINGS {
        warnings.push(message);
    }
}

// ---------------------------------------------------------------------------
// 字节级 JSON 游标
// ---------------------------------------------------------------------------

struct JsonCursor<R: BufRead> {
    reader: R,
    peeked: Option<u8>,
    offset: u64,
}

impl<R: BufRead> JsonCursor<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            peeked: None,
            offset: 0,
        }
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        if self.peeked.is_some() {
            return Ok(self.peeked);
        }
        let buf = self.reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let byte = buf[0];
        self.reader.consume(1);
        self.peeked = Some(byte);
        Ok(self.peeked)
    }

    fn next_byte(&mut self) -> Result<Option<u8>> {
        if let Some(byte) = self.peeked.take() {
            self.offset += 1;
            return Ok(Some(byte));
        }
        let buf = self.reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let byte = buf[0];
        self.reader.consume(1);
        self.offset += 1;
        Ok(Some(byte))
    }

    fn skip_ws(&mut self) -> Result<()> {
        while let Some(byte) = self.peek()? {
            if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
                self.next_byte()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn expect(&mut self, expected: u8, what: &str) -> Result<()> {
        self.skip_ws()?;
        match self.next_byte()? {
            Some(byte) if byte == expected => Ok(()),
            Some(byte) => Err(invalid(format!(
                "偏移 {} 处期望{what} '{}'，实际 '{}'",
                self.offset, expected as char, byte as char
            ))),
            None => Err(invalid(format!(
                "偏移 {} 处意外结束，期望{what} '{}'",
                self.offset, expected as char
            ))),
        }
    }

    /// 读取原始 JSON 字符串（含两侧引号，保留转义序列）。
    fn read_raw_string(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match self.next_byte()? {
            Some(b'"') => out.push(b'"'),
            _ => return Err(invalid("期望字符串起始引号")),
        }
        loop {
            let Some(byte) = self.next_byte()? else {
                return Err(invalid("JSON 字符串未闭合"));
            };
            out.push(byte);
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(escaped) = self.next_byte()? else {
                        return Err(invalid("JSON 字符串转义未结束"));
                    };
                    out.push(escaped);
                }
                _ => {}
            }
        }
    }

    fn read_string(&mut self) -> Result<String> {
        self.skip_ws()?;
        let raw = self.read_raw_string()?;
        serde_json::from_slice::<String>(&raw)
            .map_err(|err| invalid(format!("JSON 字符串解析失败: {err}")))
    }

    /// 读取一个完整 JSON 值的原始字节（对象/数组按嵌套深度截取，字符串内不误判）。
    fn read_value_raw(&mut self) -> Result<Vec<u8>> {
        self.skip_ws()?;
        let Some(first) = self.peek()? else {
            return Err(invalid("JSON 值意外结束"));
        };
        match first {
            b'"' => self.read_raw_string(),
            b'{' | b'[' => {
                let mut out = Vec::new();
                let mut depth = 0usize;
                loop {
                    self.skip_ws()?;
                    let Some(byte) = self.peek()? else {
                        return Err(invalid("JSON 容器未闭合"));
                    };
                    match byte {
                        b'"' => {
                            let raw = self.read_raw_string()?;
                            out.extend_from_slice(&raw);
                        }
                        b'{' | b'[' => {
                            self.next_byte()?;
                            depth += 1;
                            out.push(byte);
                        }
                        b'}' | b']' => {
                            self.next_byte()?;
                            depth = depth
                                .checked_sub(1)
                                .ok_or_else(|| invalid("JSON 括号不匹配"))?;
                            out.push(byte);
                            if depth == 0 {
                                return Ok(out);
                            }
                        }
                        _ => {
                            self.next_byte()?;
                            out.push(byte);
                        }
                    }
                }
            }
            _ => {
                let mut out = Vec::new();
                while let Some(byte) = self.peek()? {
                    if matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b',' | b']' | b'}') {
                        break;
                    }
                    self.next_byte()?;
                    out.push(byte);
                }
                if out.is_empty() {
                    return Err(invalid("缺少 JSON 值"));
                }
                Ok(out)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GeoJSON 要素与几何
// ---------------------------------------------------------------------------

/// 解析出的原始要素（属性仍为 JSON 值）。
#[derive(Debug, Clone)]
pub(crate) struct RawFeature {
    pub geometry: Option<Geometry>,
    pub properties: Map<String, Value>,
    pub id: Option<i64>,
}

const GEOMETRY_TYPES: &[&str] = &[
    "Point",
    "LineString",
    "Polygon",
    "MultiPoint",
    "MultiLineString",
    "MultiPolygon",
    "GeometryCollection",
];

fn feature_from_map(mut map: Map<String, Value>) -> Result<RawFeature> {
    let kind = map.get("type").and_then(Value::as_str).map(str::to_string);
    if let Some(kind) = kind.as_deref() {
        if kind == "FeatureCollection" {
            return Err(invalid(
                "FeatureCollection 缺少合法的 features 数组（或 features 不是数组）",
            ));
        }
        if GEOMETRY_TYPES.contains(&kind) {
            let geometry = parse_geometry(&Value::Object(map))?;
            return Ok(RawFeature {
                geometry,
                properties: Map::new(),
                id: None,
            });
        }
        if kind != "Feature" && !map.contains_key("geometry") && !map.contains_key("properties") {
            return Err(invalid(format!("无法识别的 GeoJSON 对象类型: {kind}")));
        }
    } else if !map.contains_key("geometry") && !map.contains_key("properties") {
        return Err(invalid("GeoJSON 对象缺少 type 字段"));
    }

    let geometry = match map.remove("geometry") {
        None | Some(Value::Null) => None,
        Some(value @ Value::Object(_)) => parse_geometry(&value)?,
        Some(_) => return Err(invalid("geometry 必须是对象或 null")),
    };
    let properties = match map.remove("properties") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(properties)) => properties,
        Some(_) => return Err(invalid("properties 必须是对象或 null")),
    };
    let id = match map.remove("id") {
        Some(Value::Number(number)) => number.as_i64(),
        _ => None,
    };
    Ok(RawFeature {
        geometry,
        properties,
        id,
    })
}

fn parse_feature_bytes(bytes: &[u8]) -> Result<RawFeature> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|err| invalid(format!("要素 JSON 解析失败: {err}")))?;
    match value {
        Value::Object(map) => feature_from_map(map),
        _ => Err(invalid("要素必须是 JSON 对象")),
    }
}

fn parse_position(value: &Value) -> Result<Coord> {
    let Value::Array(items) = value else {
        return Err(invalid("坐标位置必须是数组"));
    };
    if items.len() < 2 {
        return Err(invalid("坐标位置至少需要 2 个分量"));
    }
    let Some(x) = items[0].as_f64() else {
        return Err(invalid("坐标 X 必须是数值"));
    };
    let Some(y) = items[1].as_f64() else {
        return Err(invalid("坐标 Y 必须是数值"));
    };
    if !x.is_finite() || !y.is_finite() {
        return Err(invalid("坐标必须是有限数值"));
    }
    Ok(Coord::new(x, y))
}

fn parse_positions(value: &Value) -> Result<Vec<Coord>> {
    let Value::Array(items) = value else {
        return Err(invalid("坐标序列必须是数组"));
    };
    items.iter().map(parse_position).collect()
}

fn parse_ring(value: &Value) -> Result<Vec<Coord>> {
    parse_positions(value)
}

fn parse_polygon_coords(value: &Value) -> Result<Polygon> {
    let Value::Array(rings) = value else {
        return Err(invalid("Polygon 坐标必须是环数组"));
    };
    if rings.is_empty() {
        return Ok(Polygon::empty());
    }
    let mut parsed: Vec<Vec<Coord>> = Vec::with_capacity(rings.len());
    for ring in rings {
        parsed.push(parse_ring(ring)?);
    }
    let exterior = LineString::new(parsed.remove(0));
    let interiors = parsed.into_iter().map(LineString::new).collect();
    Ok(Polygon::with_interiors(exterior, interiors))
}

fn parse_geometry(value: &Value) -> Result<Option<Geometry>> {
    let Value::Object(map) = value else {
        return Err(invalid("geometry 必须是对象"));
    };
    let Some(kind) = map.get("type").and_then(Value::as_str) else {
        return Err(invalid("geometry 缺少 type 字段"));
    };
    match kind {
        "Point" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("Point 缺少 coordinates"))?;
            if matches!(coordinates, Value::Null) {
                return Ok(None);
            }
            let Value::Array(items) = coordinates else {
                return Err(invalid("Point 的 coordinates 必须是数组"));
            };
            if items.is_empty() {
                return Ok(None);
            }
            let coord = parse_position(coordinates)?;
            Ok(Some(Geometry::Point(Point::from_coord(coord))))
        }
        "LineString" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("LineString 缺少 coordinates"))?;
            let coords = parse_positions(coordinates)?;
            Ok(Some(Geometry::LineString(LineString::new(coords))))
        }
        "Polygon" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("Polygon 缺少 coordinates"))?;
            Ok(Some(Geometry::Polygon(parse_polygon_coords(coordinates)?)))
        }
        "MultiPoint" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("MultiPoint 缺少 coordinates"))?;
            let points = parse_positions(coordinates)?
                .into_iter()
                .map(Point::from_coord)
                .collect();
            Ok(Some(Geometry::MultiPoint(MultiPoint::new(points))))
        }
        "MultiLineString" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("MultiLineString 缺少 coordinates"))?;
            let Value::Array(lines) = coordinates else {
                return Err(invalid("MultiLineString 的 coordinates 必须是数组"));
            };
            let mut parsed = Vec::with_capacity(lines.len());
            for line in lines {
                parsed.push(LineString::new(parse_positions(line)?));
            }
            Ok(Some(Geometry::MultiLineString(MultiLineString::new(
                parsed,
            ))))
        }
        "MultiPolygon" => {
            let coordinates = map
                .get("coordinates")
                .ok_or_else(|| invalid("MultiPolygon 缺少 coordinates"))?;
            let Value::Array(polygons) = coordinates else {
                return Err(invalid("MultiPolygon 的 coordinates 必须是数组"));
            };
            let mut parsed = Vec::with_capacity(polygons.len());
            for polygon in polygons {
                parsed.push(parse_polygon_coords(polygon)?);
            }
            Ok(Some(Geometry::MultiPolygon(MultiPolygon::new(parsed))))
        }
        "GeometryCollection" => {
            let geometries = map
                .get("geometries")
                .ok_or_else(|| invalid("GeometryCollection 缺少 geometries"))?;
            let Value::Array(items) = geometries else {
                return Err(invalid("GeometryCollection 的 geometries 必须是数组"));
            };
            let mut children = Vec::with_capacity(items.len());
            for item in items {
                if let Some(geometry) = parse_geometry(item)? {
                    children.push(geometry);
                }
            }
            Ok(Some(flatten_collection(children)?))
        }
        other => Err(invalid(format!("不支持的几何类型: {other}"))),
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

fn geometry_arrow_type(geometry: &Geometry) -> GeoArrowType {
    match geometry {
        Geometry::Point(_) => GeoArrowType::Point,
        Geometry::LineString(_) => GeoArrowType::LineString,
        Geometry::Polygon(_) => GeoArrowType::Polygon,
        Geometry::MultiPoint(_) => GeoArrowType::MultiPoint,
        Geometry::MultiLineString(_) => GeoArrowType::MultiLineString,
        Geometry::MultiPolygon(_) => GeoArrowType::MultiPolygon,
    }
}

// ---------------------------------------------------------------------------
// CRS 归一化
// ---------------------------------------------------------------------------

fn normalize_crs_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.contains("CRS84") {
        return Some("EPSG:4326".to_string());
    }
    if upper.contains("EPSG") {
        let code = trimmed
            .rsplit(|ch: char| !ch.is_ascii_digit())
            .find(|segment| !segment.is_empty())?;
        let value: u32 = code.parse().ok()?;
        if value > 0 {
            return Some(format!("EPSG:{value}"));
        }
    }
    None
}

fn parse_crs_raw(raw: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(raw).ok()?;
    match value {
        Value::String(name) => normalize_crs_name(&name),
        Value::Object(map) => {
            let properties = map.get("properties")?;
            if let Some(name) = properties.get("name").and_then(Value::as_str) {
                return normalize_crs_name(name);
            }
            if let Some(code) = properties.get("code") {
                let number = code
                    .as_u64()
                    .or_else(|| code.as_str().and_then(|text| text.parse().ok()))?;
                return Some(format!("EPSG:{number}"));
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 流式读取器
// ---------------------------------------------------------------------------

enum ArrayContext {
    TopLevelObject { parts: Vec<(String, Vec<u8>)> },
    TopLevelArray,
}

enum State {
    Start,
    ObjectMembers {
        parts: Vec<(String, Vec<u8>)>,
        had_features: bool,
    },
    ArrayElements {
        context: ArrayContext,
    },
    Done,
}

/// GeoJSON / NDJSON 流式要素读取器：每次 `next_feature` 只解析一个要素。
pub(crate) struct GeoJsonReader<R: BufRead> {
    cursor: JsonCursor<R>,
    state: State,
    crs: Option<String>,
    crs_seen: bool,
}

impl<R: BufRead> GeoJsonReader<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            cursor: JsonCursor::new(reader),
            state: State::Start,
            crs: None,
            crs_seen: false,
        }
    }

    /// 头部 `crs` 成员归一化后的定义（未见该成员时为 `None`）。
    pub(crate) fn crs(&self) -> Option<&str> {
        self.crs.as_deref()
    }

    /// 是否读取到 `crs` 成员（含无法识别的值）。
    pub(crate) fn crs_seen(&self) -> bool {
        self.crs_seen
    }

    fn fail(&mut self, err: DataError) -> Option<Result<RawFeature>> {
        self.state = State::Done;
        Some(Err(err))
    }

    /// 读取下一个要素；正常结束返回 `None`。
    pub(crate) fn next_feature(&mut self) -> Option<Result<RawFeature>> {
        loop {
            let state = std::mem::replace(&mut self.state, State::Done);
            match state {
                State::Done => {
                    self.state = State::Done;
                    return None;
                }
                State::Start => {
                    if let Err(err) = self.cursor.skip_ws() {
                        return self.fail(err);
                    }
                    let peeked = match self.cursor.peek() {
                        Ok(peeked) => peeked,
                        Err(err) => return self.fail(err),
                    };
                    match peeked {
                        None => {
                            self.state = State::Done;
                            return None;
                        }
                        Some(b'{') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            self.state = State::ObjectMembers {
                                parts: Vec::new(),
                                had_features: false,
                            };
                        }
                        Some(b'[') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            self.state = State::ArrayElements {
                                context: ArrayContext::TopLevelArray,
                            };
                        }
                        Some(byte) => {
                            return self.fail(invalid(format!(
                                "偏移 {} 处顶层应为对象或数组，实际 '{}'",
                                self.cursor.offset, byte as char
                            )));
                        }
                    }
                }
                State::ObjectMembers {
                    mut parts,
                    had_features,
                } => {
                    if let Err(err) = self.cursor.skip_ws() {
                        return self.fail(err);
                    }
                    let peeked = match self.cursor.peek() {
                        Ok(peeked) => peeked,
                        Err(err) => return self.fail(err),
                    };
                    match peeked {
                        None => return self.fail(invalid("顶层 JSON 对象未闭合")),
                        Some(b'}') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            if had_features {
                                self.state = State::Start;
                                continue;
                            }
                            let map = match parts_to_map(&parts) {
                                Ok(map) => map,
                                Err(err) => return self.fail(err),
                            };
                            self.state = State::Start;
                            return Some(feature_from_map(map));
                        }
                        Some(b'"') => {
                            let key = match self.cursor.read_string() {
                                Ok(key) => key,
                                Err(err) => return self.fail(err),
                            };
                            if let Err(err) = self.cursor.expect(b':', "冒号") {
                                return self.fail(err);
                            }
                            if let Err(err) = self.cursor.skip_ws() {
                                return self.fail(err);
                            }
                            let next = match self.cursor.peek() {
                                Ok(next) => next,
                                Err(err) => return self.fail(err),
                            };
                            if key == "features" && next == Some(b'[') {
                                if let Err(err) = self.cursor.next_byte() {
                                    return self.fail(err);
                                }
                                self.state = State::ArrayElements {
                                    context: ArrayContext::TopLevelObject { parts },
                                };
                                continue;
                            }
                            let raw = match self.cursor.read_value_raw() {
                                Ok(raw) => raw,
                                Err(err) => return self.fail(err),
                            };
                            if key == "crs" && !self.crs_seen {
                                self.crs = parse_crs_raw(&raw);
                                self.crs_seen = true;
                            }
                            parts.push((key, raw));
                            self.state = State::ObjectMembers {
                                parts,
                                had_features,
                            };
                        }
                        Some(b',') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            self.state = State::ObjectMembers {
                                parts,
                                had_features,
                            };
                        }
                        Some(byte) => {
                            return self.fail(invalid(format!(
                                "偏移 {} 处对象成员应为键或 '}}'，实际 '{}'",
                                self.cursor.offset, byte as char
                            )));
                        }
                    }
                }
                State::ArrayElements { context } => {
                    if let Err(err) = self.cursor.skip_ws() {
                        return self.fail(err);
                    }
                    let peeked = match self.cursor.peek() {
                        Ok(peeked) => peeked,
                        Err(err) => return self.fail(err),
                    };
                    match peeked {
                        None => return self.fail(invalid("features 数组未闭合")),
                        Some(b']') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            match context {
                                ArrayContext::TopLevelObject { parts } => {
                                    self.state = State::ObjectMembers {
                                        parts,
                                        had_features: true,
                                    };
                                }
                                ArrayContext::TopLevelArray => {
                                    self.state = State::Start;
                                }
                            }
                            continue;
                        }
                        Some(b',') => {
                            if let Err(err) = self.cursor.next_byte() {
                                return self.fail(err);
                            }
                            self.state = State::ArrayElements { context };
                        }
                        Some(b'{') => {
                            let raw = match self.cursor.read_value_raw() {
                                Ok(raw) => raw,
                                Err(err) => return self.fail(err),
                            };
                            self.state = State::ArrayElements { context };
                            return Some(parse_feature_bytes(&raw));
                        }
                        Some(byte) => {
                            return self.fail(invalid(format!(
                                "偏移 {} 处数组元素应为对象，实际 '{}'",
                                self.cursor.offset, byte as char
                            )));
                        }
                    }
                }
            }
        }
    }
}

fn parts_to_map(parts: &[(String, Vec<u8>)]) -> Result<Map<String, Value>> {
    let mut map = Map::new();
    for (key, raw) in parts {
        let value: Value = serde_json::from_slice(raw)
            .map_err(|err| invalid(format!("字段 {key} 的 JSON 解析失败: {err}")))?;
        map.insert(key.clone(), value);
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Schema 推断
// ---------------------------------------------------------------------------

/// GeoJSON 图层布局：Schema、原始属性键映射、推断警告与 CRS。
#[derive(Debug, Clone)]
pub(crate) struct GeoJsonLayout {
    pub schema: Schema,
    /// 与 `schema.fields()` 一一对应的原始 JSON 属性键（字段重命名时仍按原键取值）。
    pub property_keys: Vec<String>,
    pub warnings: Vec<String>,
    pub crs: Option<String>,
    pub sampled_features: usize,
}

fn json_value_type(value: &Value) -> Option<FieldType> {
    match value {
        Value::Null => None,
        Value::Bool(_) => Some(FieldType::Bool),
        Value::Number(number) => {
            if number.is_i64()
                || number
                    .as_u64()
                    .is_some_and(|value| value <= i64::MAX as u64)
            {
                Some(FieldType::Int64)
            } else {
                Some(FieldType::Float64)
            }
        }
        Value::String(_) => Some(FieldType::Utf8),
        Value::Array(_) | Value::Object(_) => Some(FieldType::Utf8),
    }
}

fn merge_field_type(current: Option<FieldType>, observed: Option<FieldType>) -> Option<FieldType> {
    match (current, observed) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(a), Some(b)) if a.is_numeric() && b.is_numeric() => Some(FieldType::Float64),
        _ => Some(FieldType::Utf8),
    }
}

fn family_of(data_type: GeoArrowType) -> u8 {
    match data_type {
        GeoArrowType::Point | GeoArrowType::MultiPoint => 0,
        GeoArrowType::LineString | GeoArrowType::MultiLineString => 1,
        GeoArrowType::Polygon | GeoArrowType::MultiPolygon => 2,
    }
}

fn infer_geometry_type(observed: &[GeoArrowType], warnings: &mut Vec<String>) -> GeoArrowType {
    let Some(&first) = observed.first() else {
        return GeoArrowType::Point;
    };
    let family = family_of(first);
    let mut has_multi = false;
    let mut foreign = 0usize;
    for &data_type in observed {
        if family_of(data_type) == family {
            if matches!(
                data_type,
                GeoArrowType::MultiPoint
                    | GeoArrowType::MultiLineString
                    | GeoArrowType::MultiPolygon
            ) {
                has_multi = true;
            }
        } else {
            foreign += 1;
        }
    }
    let chosen = match (family, has_multi) {
        (0, false) => GeoArrowType::Point,
        (0, true) => GeoArrowType::MultiPoint,
        (1, false) => GeoArrowType::LineString,
        (1, true) => GeoArrowType::MultiLineString,
        (2, false) => GeoArrowType::Polygon,
        _ => GeoArrowType::MultiPolygon,
    };
    if foreign > 0 {
        push_warning(
            warnings,
            format!(
                "图层包含混合几何类型，仅保留 {}，其余几何置空",
                chosen.extension_name()
            ),
        );
    }
    chosen
}

/// 打开 GeoJSON 文件（去除 UTF-8 BOM）。
pub(crate) fn open_reader(path: &Path) -> Result<GeoJsonReader<BufReader<File>>> {
    let file =
        File::open(path).map_err(|err| invalid(format!("无法打开 {}: {err}", path.display())))?;
    let mut reader = BufReader::new(file);
    let buf = reader.fill_buf()?;
    if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
        reader.consume(3);
    }
    Ok(GeoJsonReader::new(reader))
}

/// 抽样前 `sample_size` 个要素推断布局（不保留要素内容）。
pub(crate) fn sample_layout(path: &Path, options: &GeoJsonOptions) -> Result<GeoJsonLayout> {
    let mut reader = open_reader(path)?;
    let sample_size = options.sample_size().max(1);
    let mut order: Vec<String> = Vec::new();
    let mut types: std::collections::HashMap<String, Option<FieldType>> =
        std::collections::HashMap::new();
    let mut geometry_types: Vec<GeoArrowType> = Vec::new();
    let mut sampled = 0usize;
    while sampled < sample_size {
        match reader.next_feature() {
            None => break,
            Some(Err(err)) => return Err(err),
            Some(Ok(feature)) => {
                sampled += 1;
                for (key, value) in &feature.properties {
                    if !types.contains_key(key) {
                        order.push(key.clone());
                        types.insert(key.clone(), None);
                    }
                    let entry = types.get_mut(key).expect("刚插入的键必然存在");
                    *entry = merge_field_type(*entry, json_value_type(value));
                }
                if let Some(geometry) = &feature.geometry {
                    geometry_types.push(geometry_arrow_type(geometry));
                }
            }
        }
    }

    let mut warnings = Vec::new();
    let geometry_type = infer_geometry_type(&geometry_types, &mut warnings);
    let mut used: HashSet<String> = HashSet::new();
    let mut fields = Vec::with_capacity(order.len());
    let mut property_keys = Vec::with_capacity(order.len());
    for (index, key) in order.iter().enumerate() {
        let mut name = key.clone();
        if name.trim().is_empty() {
            let renamed = format!("field_{}", index + 1);
            push_warning(&mut warnings, format!("属性名为空，已重命名为 {renamed}"));
            name = renamed;
        }
        if name == Schema::DEFAULT_GEOMETRY_NAME {
            let renamed = format!("{name}_1");
            push_warning(
                &mut warnings,
                format!("属性名与几何字段冲突，已重命名为 {renamed}"),
            );
            name = renamed;
        }
        let base = name.clone();
        let mut suffix = 2usize;
        while !used.insert(name.clone()) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        let data_type = types.get(key).copied().flatten().unwrap_or(FieldType::Utf8);
        fields.push(Field::new(name, data_type));
        property_keys.push(key.clone());
    }
    let schema = Schema::new(fields, geometry_type)
        .map_err(|err| invalid(format!("Schema 构造失败: {err}")))?;
    let crs = if reader.crs_seen() {
        if reader.crs().is_none() {
            push_warning(&mut warnings, "无法识别的 crs 定义，已忽略".to_string());
        }
        reader.crs().map(str::to_string)
    } else {
        Some("EPSG:4326".to_string())
    };
    Ok(GeoJsonLayout {
        schema,
        property_keys,
        warnings,
        crs,
        sampled_features: sampled,
    })
}

// ---------------------------------------------------------------------------
// 要素 → 行
// ---------------------------------------------------------------------------

fn json_to_scalar(value: Option<&Value>, data_type: FieldType) -> (Scalar, bool) {
    let Some(value) = value else {
        return (Scalar::Null, false);
    };
    match data_type {
        FieldType::Bool => match value {
            Value::Null => (Scalar::Null, false),
            Value::Bool(flag) => (Scalar::Bool(*flag), false),
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "t" | "1" | "yes" => (Scalar::Bool(true), false),
                "false" | "f" | "0" | "no" => (Scalar::Bool(false), false),
                _ => (Scalar::Null, true),
            },
            _ => (Scalar::Null, true),
        },
        FieldType::Int32 | FieldType::Int64 => {
            let integer = match value {
                Value::Null => return (Scalar::Null, false),
                Value::Number(number) => number.as_i64().or_else(|| {
                    number
                        .as_f64()
                        .filter(|real| {
                            real.is_finite()
                                && real.fract() == 0.0
                                && *real >= i64::MIN as f64
                                && *real <= i64::MAX as f64
                        })
                        .map(|real| real as i64)
                }),
                Value::String(text) => text.trim().parse::<i64>().ok(),
                _ => None,
            };
            match integer {
                Some(integer) if data_type == FieldType::Int32 => match i32::try_from(integer) {
                    Ok(value) => (Scalar::Int32(value), false),
                    Err(_) => (Scalar::Null, true),
                },
                Some(integer) => (Scalar::Int64(integer), false),
                None => (Scalar::Null, true),
            }
        }
        FieldType::Float32 | FieldType::Float64 => {
            let real = match value {
                Value::Null => return (Scalar::Null, false),
                Value::Number(number) => number.as_f64(),
                Value::String(text) => text.trim().parse::<f64>().ok(),
                _ => None,
            };
            match real.filter(|real| real.is_finite()) {
                Some(real) if data_type == FieldType::Float32 => {
                    (Scalar::Float32(real as f32), false)
                }
                Some(real) => (Scalar::Float64(real), false),
                None => (Scalar::Null, true),
            }
        }
        FieldType::Utf8 => match value {
            Value::Null => (Scalar::Null, false),
            Value::String(text) => (Scalar::Utf8(text.clone()), false),
            Value::Bool(flag) => (Scalar::Utf8(flag.to_string()), false),
            Value::Number(number) => (Scalar::Utf8(number.to_string()), false),
            other @ (Value::Array(_) | Value::Object(_)) => (
                Scalar::Utf8(serde_json::to_string(other).unwrap_or_default()),
                false,
            ),
        },
        FieldType::Binary => match value {
            Value::Null => (Scalar::Null, false),
            Value::String(text) => (Scalar::Binary(text.as_bytes().to_vec()), false),
            _ => (Scalar::Null, true),
        },
    }
}

/// 将原始要素转换为流式行（几何按 Schema 归一化、属性按推断类型转换）。
pub(crate) fn convert_feature(
    feature: RawFeature,
    layout: &GeoJsonLayout,
    row_index: u64,
    warnings: &mut Vec<String>,
) -> Row {
    let mut row = Row::new(feature.id.or(Some(row_index as i64)), None, Vec::new());
    if let Some(geometry) = feature.geometry {
        match normalize_geometry(geometry, layout.schema.geometry_type()) {
            Ok(normalized) => row.geometry = Some(normalized),
            Err(actual) => {
                row.invalid_geometry = true;
                push_warning(
                    warnings,
                    format!(
                        "要素 {row_index} 的几何类型 {actual} 与图层几何类型 {} 不一致，几何置空",
                        layout.schema.geometry_type().extension_name()
                    ),
                );
            }
        }
    }
    let fields = layout.schema.fields();
    let mut attributes = Vec::with_capacity(fields.len());
    for (field, key) in fields.iter().zip(&layout.property_keys) {
        let value = feature.properties.get(key);
        let (scalar, lossy) = json_to_scalar(value, field.data_type());
        if lossy {
            row.lossy = true;
            push_warning(
                warnings,
                format!(
                    "要素 {row_index} 字段 {} 的值无法转换为 {}，已置空",
                    field.name(),
                    field.data_type().name()
                ),
            );
        }
        attributes.push(scalar);
    }
    row.attributes = attributes;
    row
}

/// 流式 GeoJSON 行源。
pub(crate) struct GeoJsonRowSource<R: BufRead> {
    reader: GeoJsonReader<R>,
    layout: GeoJsonLayout,
    row_index: u64,
    warnings: Vec<String>,
}

impl<R: BufRead> GeoJsonRowSource<R> {
    pub(crate) fn new(reader: GeoJsonReader<R>, layout: GeoJsonLayout) -> Self {
        Self {
            reader,
            layout,
            row_index: 0,
            warnings: Vec::new(),
        }
    }
}

impl RowSource for GeoJsonRowSource<BufReader<File>> {
    fn next_row(&mut self) -> Option<Result<Row>> {
        match self.reader.next_feature()? {
            Ok(feature) => {
                let row =
                    convert_feature(feature, &self.layout, self.row_index, &mut self.warnings);
                self.row_index += 1;
                Some(Ok(row))
            }
            Err(err) => Some(Err(err)),
        }
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }
}
