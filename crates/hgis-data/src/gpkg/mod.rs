//! GeoPackage（`.gpkg`）只读访问：图层枚举、元数据快路径、R-tree 查询、分页扫描与 WAL 只读。
//!
//! 读取口径：
//! - 只读打开（`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`），不修改数据库（兼容 WAL 模式）；
//! - 图层枚举来自 `gpkg_contents`（`data_type = 'features'`）与 `gpkg_geometry_columns`，元数据路径只做
//!   少量 SQL 查询（不扫描要素表）；只有声明为 `GEOMETRY`/未知类型时才探测首条非空几何以确定几何类型；
//! - 属性字段来自 `PRAGMA table_info`（排除几何列与整型主键 fid 列），SQLite 类型映射为模型类型；
//! - 几何：解析 GPB（含包络）与 WKB（Point/LineString/Polygon/Multi* /GeometryCollection 与 Z/M 变体，
//!   Z/M 降级为二维）；几何按图层几何类型归一化（单/多同族互转，跨族或解析失败置空并记录警告）；
//! - 扫描：`ScanFilter` 的 bbox 在存在 R-tree 索引（`rtree_<table>_<geom>`）时下推为 R-tree 连接查询，
//!   再在 Rust 侧做精确外包框判断（与内存 provider 语义一致）；属性谓词在 Rust 侧按相同语义求值；
//!   字段裁剪只读取并输出所需列（谓词引用但未输出的列会额外读取）；limit 在过滤后生效；
//!   分页采用 `fid > ? ORDER BY fid LIMIT page_size` 的键集分页，避免大偏移开销。

pub mod gpb;
pub mod provider;
#[cfg(test)]
mod tests;

pub use gpb::{GpbGeometry, parse_gpb, parse_wkb};
pub use provider::{GeoPackageProvider, GpkgScanPlan, GpkgScanStats};

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hgis_geom::{Extent, GeoArrowType, Geometry, MultiLineString, MultiPoint, MultiPolygon};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::error::{DataError, Result};
use crate::model::{
    Feature, FeatureCollection, FeatureCollectionBuilder, Field, FieldType, Scalar, Schema,
};

/// GeoPackage 图层元数据。
#[derive(Debug, Clone, PartialEq)]
pub struct GeoPackageLayerInfo {
    /// 要素表名。
    pub table_name: String,
    /// 图层标识（`gpkg_contents.identifier`）。
    pub identifier: String,
    /// 描述。
    pub description: Option<String>,
    /// 几何列名。
    pub geometry_column: String,
    /// `gpkg_geometry_columns.geometry_type_name` 原始值（如 `POINT`、`MULTIPOLYGON`、`GEOMETRY`）。
    pub geometry_type_name: String,
    /// SRS ID。
    pub srs_id: i32,
    /// 是否声明带 Z。
    pub has_z: bool,
    /// 是否声明带 M。
    pub has_m: bool,
    /// `gpkg_contents` 中的图层范围。
    pub extent: Option<Extent>,
    /// 归一化的 CRS 定义字符串（`EPSG:xxxx`）。
    pub crs: Option<String>,
    /// 要素 ID 列（整型主键列名；无整型主键时为 `rowid`）。
    pub fid_column: String,
    /// 是否存在 `rtree_<table>_<geom>` R-tree 索引表。
    pub has_rtree: bool,
    /// 完整 Schema（属性字段 + 几何类型）。
    pub schema: Schema,
}

impl GeoPackageLayerInfo {
    /// 属性字段数量。
    pub fn field_count(&self) -> usize {
        self.schema.fields().len()
    }

    /// 要素 ID 查询表达式（表别名 `t`）。
    pub(crate) fn fid_expr(&self) -> String {
        if self.fid_column == "rowid" {
            "t.rowid".to_string()
        } else {
            format!("t.{}", quote_ident(&self.fid_column))
        }
    }

    /// R-tree 索引表名。
    pub(crate) fn rtree_table(&self) -> String {
        format!("rtree_{}_{}", self.table_name, self.geometry_column)
    }
}

/// 读取整个图层的结果。
#[derive(Debug, Clone)]
pub struct GeoPackageLayerData {
    /// 图层元数据。
    pub info: GeoPackageLayerInfo,
    /// 要素集合。
    pub collection: FeatureCollection,
    /// 读取警告（非法几何、字段值类型不匹配等）。
    pub warnings: Vec<String>,
}

/// GeoPackage 连接（只读）。
pub struct GeoPackage {
    path: PathBuf,
    conn: Connection,
}

impl std::fmt::Debug for GeoPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeoPackage")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

struct RawLayerRow {
    table_name: String,
    identifier: String,
    description: Option<String>,
    srs_id: i32,
    min_x: Option<f64>,
    min_y: Option<f64>,
    max_x: Option<f64>,
    max_y: Option<f64>,
    geometry_column: Option<String>,
    geometry_type_name: Option<String>,
    has_z: bool,
    has_m: bool,
}

impl GeoPackage {
    /// 只读打开 GeoPackage 文件（校验 `gpkg_contents` 存在）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if !path.is_file() {
            return Err(DataError::InvalidGeoPackage(format!(
                "文件不存在: {}",
                path.display()
            )));
        }
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        let gpkg = Self { path, conn };
        if !gpkg.table_exists("gpkg_contents")? {
            return Err(DataError::InvalidGeoPackage(
                "缺少 gpkg_contents 表，不是有效的 GeoPackage".to_string(),
            ));
        }
        Ok(gpkg)
    }

    /// 文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 底层只读连接。
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// 是否处于只读查询模式（`PRAGMA query_only`）。
    pub fn query_only(&self) -> Result<bool> {
        let value: i64 = self
            .conn
            .query_row("PRAGMA query_only", [], |row| row.get(0))?;
        Ok(value != 0)
    }

    /// 表/视图是否存在。
    pub fn table_exists(&self, name: &str) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?1 LIMIT 1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// 枚举全部矢量图层（按表名排序）。
    pub fn layers(&self) -> Result<Vec<GeoPackageLayerInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.table_name, COALESCE(c.identifier, c.table_name), c.description, c.srs_id,
                    c.min_x, c.min_y, c.max_x, c.max_y,
                    g.column_name, g.geometry_type_name, g.z, g.m
             FROM gpkg_contents AS c
             LEFT JOIN gpkg_geometry_columns AS g ON g.table_name = c.table_name
             WHERE c.data_type = 'features'
             ORDER BY c.table_name",
        )?;
        let raw_rows: Vec<RawLayerRow> = stmt
            .query_map([], |row| {
                Ok(RawLayerRow {
                    table_name: row.get(0)?,
                    identifier: row.get(1)?,
                    description: row.get(2)?,
                    srs_id: row.get(3)?,
                    min_x: row.get(4)?,
                    min_y: row.get(5)?,
                    max_x: row.get(6)?,
                    max_y: row.get(7)?,
                    geometry_column: row.get(8)?,
                    geometry_type_name: row.get(9)?,
                    has_z: row.get::<_, Option<i64>>(10)?.unwrap_or(0) != 0,
                    has_m: row.get::<_, Option<i64>>(11)?.unwrap_or(0) != 0,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut layers = Vec::with_capacity(raw_rows.len());
        for raw in raw_rows {
            layers.push(self.build_layer_info(raw)?);
        }
        Ok(layers)
    }

    /// 按表名或图层标识查找图层元数据。
    pub fn layer(&self, name: &str) -> Result<GeoPackageLayerInfo> {
        let layers = self.layers()?;
        layers
            .into_iter()
            .find(|info| info.table_name == name || info.identifier == name)
            .ok_or_else(|| DataError::InvalidGeoPackage(format!("未找到图层: {name}")))
    }

    /// 构造图层提供者（仅读取元数据，不扫描要素）。
    pub fn provider(&self, name: &str) -> Result<GeoPackageProvider> {
        let info = self.layer(name)?;
        Ok(GeoPackageProvider::from_info(self.path.clone(), info))
    }

    /// 读取整个图层（eager，全部字段、无过滤）。
    pub fn read_layer(&self, name: &str) -> Result<GeoPackageLayerData> {
        let info = self.layer(name)?;
        let mut warnings = Vec::new();
        let mut select_parts = vec![
            format!("{} AS \"__hgis_fid\"", info.fid_expr()),
            format!(
                "t.{} AS \"__hgis_geom\"",
                quote_ident(&info.geometry_column)
            ),
        ];
        for (index, field) in info.schema.fields().iter().enumerate() {
            select_parts.push(format!(
                "t.{} AS \"__hgis_c{index}\"",
                quote_ident(field.name())
            ));
        }
        let sql = format!(
            "SELECT {} FROM {} AS t ORDER BY {}",
            select_parts.join(", "),
            quote_ident(&info.table_name),
            info.fid_expr()
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut builder = FeatureCollectionBuilder::new(info.schema.clone())?.with_fids();
        if let Some(crs) = &info.crs {
            builder = builder.with_crs(crs.clone());
        }
        let target_type = info.schema.geometry_type();
        while let Some(row) = rows.next()? {
            let fid: i64 = row.get(0)?;
            let geometry = match row.get_ref(1)? {
                ValueRef::Null => None,
                ValueRef::Blob(bytes) => match parse_gpb(bytes) {
                    Ok(gpb) => match gpb.geometry {
                        None => None,
                        Some(geometry) => match normalize_geometry(geometry, target_type) {
                            Ok(normalized) => Some(normalized),
                            Err(actual) => {
                                warnings.push(format!(
                                    "要素 {fid} 的几何类型 {actual} 与图层几何类型 {} 不一致，几何置空",
                                    target_type.extension_name()
                                ));
                                None
                            }
                        },
                    },
                    Err(err) => {
                        warnings.push(format!("要素 {fid} 的几何解析失败: {err}"));
                        None
                    }
                },
                _ => {
                    warnings.push(format!("要素 {fid} 的几何列不是 BLOB，几何置空"));
                    None
                }
            };
            let mut attributes = Vec::with_capacity(info.schema.fields().len());
            for (index, field) in info.schema.fields().iter().enumerate() {
                let (scalar, lossy) = adapt_value(row.get_ref(2 + index)?, field.data_type());
                if lossy {
                    warnings.push(format!(
                        "要素 {fid} 字段 {} 的值与声明类型 {} 不匹配，已置空",
                        field.name(),
                        field.data_type().name()
                    ));
                }
                attributes.push(scalar);
            }
            builder.push_feature(&Feature {
                fid: Some(fid),
                geometry,
                attributes,
            })?;
        }
        let collection = builder.finish()?;
        Ok(GeoPackageLayerData {
            info,
            collection,
            warnings,
        })
    }

    fn build_layer_info(&self, raw: RawLayerRow) -> Result<GeoPackageLayerInfo> {
        let geometry_column = raw.geometry_column.ok_or_else(|| {
            DataError::InvalidGeoPackage(format!(
                "图层 {} 缺少 gpkg_geometry_columns 记录",
                raw.table_name
            ))
        })?;
        let geometry_type_name = raw
            .geometry_type_name
            .unwrap_or_else(|| "GEOMETRY".to_string());
        let extent = match (raw.min_x, raw.min_y, raw.max_x, raw.max_y) {
            (Some(min_x), Some(min_y), Some(max_x), Some(max_y)) => {
                Extent::new(min_x, min_y, max_x, max_y).ok()
            }
            _ => None,
        };
        let crs = self.srs_definition(raw.srs_id)?;

        // 列信息
        let mut stmt = self.conn.prepare(
            "SELECT name, type, \"notnull\", pk FROM pragma_table_info(?1) ORDER BY cid",
        )?;
        let columns: Vec<(String, String, bool, i64)> = stmt
            .query_map(params![raw.table_name], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // 整型主键作为 fid 列
        let pk_columns: Vec<&(String, String, bool, i64)> =
            columns.iter().filter(|(_, _, _, pk)| *pk > 0).collect();
        let fid_column =
            if pk_columns.len() == 1 && pk_columns[0].1.to_ascii_uppercase().contains("INT") {
                pk_columns[0].0.clone()
            } else {
                "rowid".to_string()
            };
        let has_real_fid = fid_column != "rowid";

        let mut used_names: HashSet<String> = HashSet::new();
        let mut fields = Vec::new();
        for (name, declared_type, not_null, _) in &columns {
            if name == &geometry_column || (has_real_fid && name == &fid_column) {
                continue;
            }
            let mut field_name = name.clone();
            if field_name == Schema::DEFAULT_GEOMETRY_NAME {
                field_name = format!("{field_name}_1");
            }
            let base = field_name.clone();
            let mut suffix = 2usize;
            while used_names.contains(&field_name) {
                field_name = format!("{base}_{suffix}");
                suffix += 1;
            }
            used_names.insert(field_name.clone());
            let field = Field::new(field_name, field_type_from_decl(declared_type))
                .with_nullable(!*not_null);
            fields.push(field);
        }

        let geometry_type = match arrow_type_from_gpkg_name(&geometry_type_name) {
            Some(geometry_type) => geometry_type,
            None => self.probe_geometry_type(&raw.table_name, &geometry_column)?,
        };
        let schema = Schema::new(fields, geometry_type)?;
        let has_rtree =
            self.table_exists(&format!("rtree_{}_{}", raw.table_name, geometry_column))?;
        Ok(GeoPackageLayerInfo {
            table_name: raw.table_name,
            identifier: raw.identifier,
            description: raw.description,
            geometry_column,
            geometry_type_name,
            srs_id: raw.srs_id,
            has_z: raw.has_z,
            has_m: raw.has_m,
            extent,
            crs,
            fid_column,
            has_rtree,
            schema,
        })
    }

    /// 探测首条非空几何的类型（仅用于 `GEOMETRY`/未知声明类型）。
    fn probe_geometry_type(&self, table_name: &str, geometry_column: &str) -> Result<GeoArrowType> {
        let sql = format!(
            "SELECT {} FROM {} WHERE {} IS NOT NULL LIMIT 1",
            quote_ident(geometry_column),
            quote_ident(table_name),
            quote_ident(geometry_column)
        );
        let bytes: Option<Vec<u8>> = self
            .conn
            .query_row(&sql, [], |row| row.get::<_, Option<Vec<u8>>>(0))
            .optional()?
            .flatten();
        let Some(bytes) = bytes else {
            return Ok(GeoArrowType::Point);
        };
        let Ok(gpb) = parse_gpb(&bytes) else {
            return Ok(GeoArrowType::Point);
        };
        Ok(match gpb.geometry {
            Some(Geometry::Point(_)) | None => GeoArrowType::Point,
            Some(Geometry::LineString(_)) => GeoArrowType::LineString,
            Some(Geometry::Polygon(_)) => GeoArrowType::Polygon,
            Some(Geometry::MultiPoint(_)) => GeoArrowType::MultiPoint,
            Some(Geometry::MultiLineString(_)) => GeoArrowType::MultiLineString,
            Some(Geometry::MultiPolygon(_)) => GeoArrowType::MultiPolygon,
        })
    }

    fn srs_definition(&self, srs_id: i32) -> Result<Option<String>> {
        if srs_id <= 0 {
            return Ok(None);
        }
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT organization, organization_coordsys_id FROM gpkg_spatial_ref_sys WHERE srs_id = ?1",
                params![srs_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match row {
            Some((organization, code)) => {
                if organization.eq_ignore_ascii_case("EPSG") && code > 0 {
                    Ok(Some(format!("EPSG:{code}")))
                } else if srs_id == 4326 {
                    Ok(Some("EPSG:4326".to_string()))
                } else {
                    Ok(None)
                }
            }
            None => {
                if srs_id == 4326 {
                    Ok(Some("EPSG:4326".to_string()))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// 标识符加双引号转义。
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// SQLite 声明类型映射到模型字段类型。
pub(crate) fn field_type_from_decl(declared: &str) -> FieldType {
    let upper = declared.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return FieldType::Utf8;
    }
    if upper.contains("BOOL") {
        return FieldType::Bool;
    }
    if upper.contains("INT") {
        return FieldType::Int64;
    }
    if upper.contains("REAL")
        || upper.contains("FLOA")
        || upper.contains("DOUB")
        || upper.contains("DEC")
        || upper.contains("NUM")
    {
        return FieldType::Float64;
    }
    if upper.contains("BLOB") || upper.contains("BIN") {
        return FieldType::Binary;
    }
    FieldType::Utf8
}

/// `gpkg_geometry_columns.geometry_type_name` 映射到几何类型。
pub(crate) fn arrow_type_from_gpkg_name(name: &str) -> Option<GeoArrowType> {
    match name.trim().to_ascii_uppercase().as_str() {
        "POINT" => Some(GeoArrowType::Point),
        "LINESTRING" => Some(GeoArrowType::LineString),
        "POLYGON" => Some(GeoArrowType::Polygon),
        "MULTIPOINT" => Some(GeoArrowType::MultiPoint),
        "MULTILINESTRING" => Some(GeoArrowType::MultiLineString),
        "MULTIPOLYGON" => Some(GeoArrowType::MultiPolygon),
        _ => None,
    }
}

/// 将 SQLite 值适配为声明字段类型的标量；返回（标量，是否发生类型不匹配降级）。
pub(crate) fn adapt_value(value: ValueRef<'_>, data_type: FieldType) -> (Scalar, bool) {
    match data_type {
        FieldType::Bool => match value {
            ValueRef::Null => (Scalar::Null, false),
            ValueRef::Integer(0) => (Scalar::Bool(false), false),
            ValueRef::Integer(1) => (Scalar::Bool(true), false),
            ValueRef::Integer(_) => (Scalar::Null, true),
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "true" | "t" | "1" | "yes" => (Scalar::Bool(true), false),
                "false" | "f" | "0" | "no" => (Scalar::Bool(false), false),
                _ => (Scalar::Null, true),
            },
            _ => (Scalar::Null, true),
        },
        FieldType::Int32 | FieldType::Int64 => match value {
            ValueRef::Null => (Scalar::Null, false),
            ValueRef::Integer(integer) => {
                if data_type == FieldType::Int32 {
                    match i32::try_from(integer) {
                        Ok(value) => (Scalar::Int32(value), false),
                        Err(_) => (Scalar::Null, true),
                    }
                } else {
                    (Scalar::Int64(integer), false)
                }
            }
            ValueRef::Real(real) => {
                if real.is_finite()
                    && real.fract() == 0.0
                    && real >= i64::MIN as f64
                    && real <= i64::MAX as f64
                {
                    let integer = real as i64;
                    if data_type == FieldType::Int32 {
                        match i32::try_from(integer) {
                            Ok(value) => (Scalar::Int32(value), false),
                            Err(_) => (Scalar::Null, true),
                        }
                    } else {
                        (Scalar::Int64(integer), false)
                    }
                } else {
                    (Scalar::Null, true)
                }
            }
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.trim().parse::<i64>().ok())
            {
                Some(integer) if data_type == FieldType::Int32 => match i32::try_from(integer) {
                    Ok(value) => (Scalar::Int32(value), false),
                    Err(_) => (Scalar::Null, true),
                },
                Some(integer) => (Scalar::Int64(integer), false),
                None => (Scalar::Null, true),
            },
            _ => (Scalar::Null, true),
        },
        FieldType::Float32 | FieldType::Float64 => match value {
            ValueRef::Null => (Scalar::Null, false),
            ValueRef::Real(real) => {
                if real.is_finite() {
                    if data_type == FieldType::Float32 {
                        (Scalar::Float32(real as f32), false)
                    } else {
                        (Scalar::Float64(real), false)
                    }
                } else {
                    (Scalar::Null, true)
                }
            }
            ValueRef::Integer(integer) => {
                if data_type == FieldType::Float32 {
                    (Scalar::Float32(integer as f32), false)
                } else {
                    (Scalar::Float64(integer as f64), false)
                }
            }
            ValueRef::Text(bytes) => match std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.trim().parse::<f64>().ok())
            {
                Some(real) if real.is_finite() => {
                    if data_type == FieldType::Float32 {
                        (Scalar::Float32(real as f32), false)
                    } else {
                        (Scalar::Float64(real), false)
                    }
                }
                _ => (Scalar::Null, true),
            },
            _ => (Scalar::Null, true),
        },
        FieldType::Utf8 => match value {
            ValueRef::Null => (Scalar::Null, false),
            ValueRef::Text(bytes) => (
                Scalar::Utf8(String::from_utf8_lossy(bytes).into_owned()),
                std::str::from_utf8(bytes).is_err(),
            ),
            ValueRef::Integer(integer) => (Scalar::Utf8(integer.to_string()), false),
            ValueRef::Real(real) => (Scalar::Utf8(real.to_string()), false),
            ValueRef::Blob(bytes) => (
                Scalar::Utf8(String::from_utf8_lossy(bytes).into_owned()),
                std::str::from_utf8(bytes).is_err(),
            ),
        },
        FieldType::Binary => match value {
            ValueRef::Null => (Scalar::Null, false),
            ValueRef::Blob(bytes) => (Scalar::Binary(bytes.to_vec()), false),
            ValueRef::Text(bytes) => (Scalar::Binary(bytes.to_vec()), false),
            _ => (Scalar::Null, true),
        },
    }
}

/// 将几何归一化到图层几何类型（同族单/多互转，跨族返回实际类型名）。
pub(crate) fn normalize_geometry(
    geometry: Geometry,
    target: GeoArrowType,
) -> std::result::Result<Geometry, &'static str> {
    match target {
        GeoArrowType::Point => match geometry {
            Geometry::Point(point) => Ok(Geometry::Point(point)),
            other => Err(other.geometry_type()),
        },
        GeoArrowType::MultiPoint => match geometry {
            Geometry::MultiPoint(multi) => Ok(Geometry::MultiPoint(multi)),
            Geometry::Point(point) => Ok(Geometry::MultiPoint(MultiPoint::new(vec![point]))),
            other => Err(other.geometry_type()),
        },
        GeoArrowType::LineString => match geometry {
            Geometry::LineString(line) => Ok(Geometry::LineString(line)),
            Geometry::MultiLineString(multi) => {
                let mut lines = multi.lines;
                if lines.len() == 1 {
                    Ok(Geometry::LineString(lines.remove(0)))
                } else {
                    Err("MultiLineString")
                }
            }
            other => Err(other.geometry_type()),
        },
        GeoArrowType::MultiLineString => match geometry {
            Geometry::LineString(line) => {
                Ok(Geometry::MultiLineString(MultiLineString::new(vec![line])))
            }
            Geometry::MultiLineString(multi) => Ok(Geometry::MultiLineString(multi)),
            other => Err(other.geometry_type()),
        },
        GeoArrowType::Polygon => match geometry {
            Geometry::Polygon(polygon) => Ok(Geometry::Polygon(polygon)),
            Geometry::MultiPolygon(multi) => {
                let mut polygons = multi.polygons;
                if polygons.len() == 1 {
                    Ok(Geometry::Polygon(polygons.remove(0)))
                } else {
                    Err("MultiPolygon")
                }
            }
            other => Err(other.geometry_type()),
        },
        GeoArrowType::MultiPolygon => match geometry {
            Geometry::Polygon(polygon) => {
                Ok(Geometry::MultiPolygon(MultiPolygon::new(vec![polygon])))
            }
            Geometry::MultiPolygon(multi) => Ok(Geometry::MultiPolygon(multi)),
            other => Err(other.geometry_type()),
        },
    }
}

/// 扫描分页取回的一行（几何已归一化、属性已适配）。
pub(crate) struct FetchedRow {
    pub fid: i64,
    pub geometry: Option<Geometry>,
    pub attributes: Vec<Scalar>,
    pub invalid_geometry: bool,
}

/// 执行一次分页查询并解析行（第 0 列为 fid，第 1 列为几何 BLOB，其余为 `fetch_schema` 字段）。
pub(crate) fn fetch_page(
    conn: &Connection,
    sql: &str,
    values: &[Value],
    fetch_schema: &Schema,
    info: &GeoPackageLayerInfo,
) -> Result<Vec<FetchedRow>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
    let target_type = info.schema.geometry_type();
    let fields = fetch_schema.fields();
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let fid: i64 = row.get(0)?;
        let mut invalid_geometry = false;
        let geometry = match row.get_ref(1)? {
            ValueRef::Null => None,
            ValueRef::Blob(bytes) => match parse_gpb(bytes) {
                Ok(gpb) => match gpb.geometry {
                    None => None,
                    Some(geometry) => match normalize_geometry(geometry, target_type) {
                        Ok(normalized) => Some(normalized),
                        Err(_) => {
                            invalid_geometry = true;
                            None
                        }
                    },
                },
                Err(_) => {
                    invalid_geometry = true;
                    None
                }
            },
            _ => {
                invalid_geometry = true;
                None
            }
        };
        let mut attributes = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let (scalar, _lossy) = adapt_value(row.get_ref(2 + index)?, field.data_type());
            attributes.push(scalar);
        }
        out.push(FetchedRow {
            fid,
            geometry,
            attributes,
            invalid_geometry,
        });
    }
    Ok(out)
}

/// 由分页行构造页内要素集合（用于复用 `RowView`/`Predicate` 求值）。
pub(crate) fn build_page_collection(
    schema: &Schema,
    rows: &[FetchedRow],
) -> Result<FeatureCollection> {
    let mut builder = FeatureCollectionBuilder::new(schema.clone())?.with_fids();
    for row in rows {
        builder.push_feature(&Feature {
            fid: Some(row.fid),
            geometry: row.geometry.clone(),
            attributes: row.attributes.clone(),
        })?;
    }
    builder.finish()
}

/// 供测试与工具使用：计算 `Geometry` 的外包框（空几何为 `None`）。
pub fn geometry_extent(geometry: &Geometry) -> Option<Extent> {
    geometry.bbox()
}
