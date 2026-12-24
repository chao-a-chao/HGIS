//! Shapefile 读取：`.shp` / `.dbf` / `.shx` / `.prj` / `.cpg`。
//!
//! 读取口径：
//! - 几何：支持 Null / Point / PolyLine / Polygon / MultiPoint 及其 Z/M 变体（Z/M 维度解析校验后
//!   降级为二维几何并记录 [`LossKind::DroppedZM`] 通知）；MultiPatch 暂不支持（记录通知并置空几何）；
//!   PolyLine 单分片映射为 `LineString`、多分片映射为 `MultiLineString`；Polygon 单面映射为 `Polygon`、
//!   多面映射为 `MultiPolygon`；环按环绕向识别外环/洞环并容错归属；
//! - 属性：DBF 字段映射为 `Utf8`/`Int64`/`Float64`/`Bool`/`Int32`，日期转为 `YYYY-MM-DD` 文本；
//!   空白字符字段为空串，空值（空白数值/逻辑/日期）为 `Null`；非法值置空并记录损失通知；
//! - 编码：覆盖值 > `.cpg` > DBF LDID > UTF-8 嗅探 > GBK 嗅探 > Windows-1252 回退；
//! - 脏数据：头部长度/版本异常、记录截断、记录数不一致、已删除记录、字段值非法等均尽量保留可读数据，
//!   并通过 [`ShapefileLayer::loss_notices`] 暴露损失通知，不 panic；
//! - 要素 ID：启用 fid 列（0 基行号）；已删除（`*`）的 DBF 记录与对应几何一并跳过。

pub mod dbf;
pub mod encoding;
pub mod loss;
pub mod prj;
pub mod provider;
pub mod shape;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hgis_geom::{Crs, Extent, GeoArrowType, Geometry};

use crate::error::{DataError, Result};
use crate::model::{FeatureCollection, FeatureCollectionBuilder, Field, Scalar, Schema};
use crate::shp::dbf::parse_dbf;
use crate::shp::prj::{crs_definition, parse_prj_bytes};
use crate::shp::shape::{GeometryFamily, parse_shp_header, parse_shp_records, parse_shx};

pub use dbf::{DbfField, DbfRecord, DbfTable};
pub use encoding::{DbfEncoding, EncodingSource, TextEncoding, detect_encoding};
pub use loss::{LossKind, LossNotice};
pub use provider::ShapefileProvider;
pub use shape::{ShapeType, ShpHeader, ShpRecord, ShxEntry};

/// Shapefile 读取选项。
#[derive(Debug, Clone, Default)]
pub struct ShapefileOptions {
    /// 显式指定 DBF 文本编码（优先级最高，覆盖 `.cpg` 与 LDID）。
    pub encoding: Option<TextEncoding>,
}

/// 读取后的 Shapefile 图层。
#[derive(Debug, Clone)]
pub struct ShapefileLayer {
    collection: FeatureCollection,
    shape_type: ShapeType,
    header: Option<ShpHeader>,
    encoding: Option<DbfEncoding>,
    crs: Option<Crs>,
    crs_string: Option<String>,
    shx: Option<Vec<ShxEntry>>,
    notices: Vec<LossNotice>,
}

impl ShapefileLayer {
    /// 要素集合（几何 + 属性 + 要素 ID + CRS）。
    pub fn collection(&self) -> &FeatureCollection {
        &self.collection
    }

    /// 取出要素集合。
    pub fn into_collection(self) -> FeatureCollection {
        self.collection
    }

    /// Schema。
    pub fn schema(&self) -> &Schema {
        self.collection.schema()
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.collection.len()
    }

    /// 是否没有要素。
    pub fn is_empty(&self) -> bool {
        self.collection.is_empty()
    }

    /// 实际要素范围（无几何时返回 `None`）。
    pub fn extent(&self) -> Option<Extent> {
        self.collection.extent()
    }

    /// SHP 头部声明的几何类型。
    pub fn shape_type(&self) -> ShapeType {
        self.shape_type
    }

    /// SHP 文件头（缺少 `.shp` 时为 `None`）。
    pub fn header(&self) -> Option<&ShpHeader> {
        self.header.as_ref()
    }

    /// DBF 编码判定结果（缺少 `.dbf` 时为 `None`）。
    pub fn encoding(&self) -> Option<DbfEncoding> {
        self.encoding
    }

    /// 解析出的坐标系（缺少 `.prj` 或解析失败时为 `None`）。
    pub fn crs(&self) -> Option<&Crs> {
        self.crs.as_ref()
    }

    /// 归一化的 CRS 定义字符串（优先 `EPSG:xxxx`）。
    pub fn crs_string(&self) -> Option<&str> {
        self.crs_string.as_deref()
    }

    /// `.shx` 索引条目（缺少或损坏时为 `None`）。
    pub fn shx_entries(&self) -> Option<&[ShxEntry]> {
        self.shx.as_deref()
    }

    /// 读取过程中的损失通知。
    pub fn loss_notices(&self) -> &[LossNotice] {
        &self.notices
    }

    /// 是否存在损失通知。
    pub fn has_losses(&self) -> bool {
        !self.notices.is_empty()
    }

    /// 指定类别的损失通知迭代。
    pub fn notices_of(&self, kind: LossKind) -> impl Iterator<Item = &LossNotice> {
        self.notices
            .iter()
            .filter(move |notice| notice.kind == kind)
    }
}

/// 读取 Shapefile（默认选项）。
///
/// `path` 可为 `.shp` / `.dbf` 文件路径，或省略扩展名的基础路径；同目录下的 `.dbf`/`.shx`/`.prj`/`.cpg`
/// 按同主文件名（大小写不敏感）自动发现。
pub fn read_shapefile(path: impl AsRef<Path>) -> Result<ShapefileLayer> {
    read_shapefile_with(path, &ShapefileOptions::default())
}

/// 按选项读取 Shapefile。
pub fn read_shapefile_with(
    path: impl AsRef<Path>,
    options: &ShapefileOptions,
) -> Result<ShapefileLayer> {
    let path = path.as_ref();
    let (dir, stem) = resolve_target(path)?;
    let shp_path = find_sidecar(&dir, &stem, "shp");
    let dbf_path = find_sidecar(&dir, &stem, "dbf");
    let shx_path = find_sidecar(&dir, &stem, "shx");
    let prj_path = find_sidecar(&dir, &stem, "prj");
    let cpg_path = find_sidecar(&dir, &stem, "cpg");
    if shp_path.is_none() && dbf_path.is_none() {
        return Err(DataError::InvalidShapefile(format!(
            "未找到 Shapefile 文件（.shp / .dbf）: {}",
            path.display()
        )));
    }

    let mut notices = Vec::new();

    // --- .shp ---
    let mut header: Option<ShpHeader> = None;
    let mut shp_records: Vec<ShpRecord> = Vec::new();
    let mut zm_records = 0usize;
    if let Some(shp_path) = &shp_path {
        let bytes = std::fs::read(shp_path)
            .map_err(|err| DataError::Io(format!("读取 {} 失败: {err}", shp_path.display())))?;
        let parsed_header = parse_shp_header(&bytes, &mut notices)?;
        shp_records = parse_shp_records(&bytes, &mut notices, &mut zm_records);
        header = Some(parsed_header);
    } else {
        notices.push(LossNotice::new(
            LossKind::MissingShp,
            "缺少 .shp 文件，仅读取属性（几何全部为空）",
        ));
    }
    if zm_records > 0 {
        notices.push(LossNotice::new(
            LossKind::DroppedZM,
            format!("{zm_records} 条记录包含 Z/M 维度，已降级为二维几何"),
        ));
    }

    // --- .dbf ---
    let mut table: Option<DbfTable> = None;
    if let Some(dbf_path) = &dbf_path {
        let bytes = std::fs::read(dbf_path)
            .map_err(|err| DataError::Io(format!("读取 {} 失败: {err}", dbf_path.display())))?;
        let cpg_text = cpg_path.as_ref().and_then(|cpg_path| {
            std::fs::read(cpg_path)
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        });
        match parse_dbf(&bytes, cpg_text.as_deref(), options.encoding) {
            Ok(parsed) => {
                notices.extend(parsed.notices.iter().cloned());
                table = Some(parsed);
            }
            Err(err) => {
                notices.push(LossNotice::new(
                    LossKind::TruncatedDbfHeader,
                    format!("DBF 无法解析（{err}），忽略全部属性"),
                ));
            }
        }
    } else {
        notices.push(LossNotice::new(
            LossKind::MissingDbf,
            "缺少 .dbf 文件，仅读取几何（无属性字段）",
        ));
    }
    let encoding = table.as_ref().map(|table| table.encoding);

    // --- .shx ---
    let mut shx: Option<Vec<ShxEntry>> = None;
    if let Some(shx_path) = &shx_path {
        let bytes = std::fs::read(shx_path)
            .map_err(|err| DataError::Io(format!("读取 {} 失败: {err}", shx_path.display())))?;
        match parse_shx(&bytes, &mut notices) {
            Ok(entries) => {
                if shp_path.is_some() && entries.len() != shp_records.len() {
                    notices.push(LossNotice::new(
                        LossKind::ShxMismatch,
                        format!(
                            "SHX 索引 {} 条与 SHP 记录 {} 条不一致",
                            entries.len(),
                            shp_records.len()
                        ),
                    ));
                }
                shx = Some(entries);
            }
            Err(err) => {
                notices.push(LossNotice::new(
                    LossKind::ShxMismatch,
                    format!("SHX 索引无法解析（{err}），已忽略"),
                ));
            }
        }
    } else {
        notices.push(LossNotice::new(
            LossKind::MissingShx,
            "缺少 .shx 索引文件，按顺序读取 SHP 记录",
        ));
    }

    // --- .prj ---
    let mut crs: Option<Crs> = None;
    let mut crs_string: Option<String> = None;
    if let Some(prj_path) = &prj_path {
        let bytes = std::fs::read(prj_path)
            .map_err(|err| DataError::Io(format!("读取 {} 失败: {err}", prj_path.display())))?;
        match parse_prj_bytes(&bytes) {
            Ok(parsed) => {
                crs_string = Some(crs_definition(&parsed));
                crs = Some(parsed);
            }
            Err(message) => {
                notices.push(LossNotice::new(
                    LossKind::CrsParseFailed,
                    format!(".prj 坐标系解析失败: {message}"),
                ));
            }
        }
    } else {
        notices.push(LossNotice::new(
            LossKind::MissingPrj,
            "缺少 .prj 文件，图层没有坐标系定义",
        ));
    }

    // --- 字段与几何类型 ---
    let fields = table
        .as_ref()
        .map(|table| build_schema_fields(table, &mut notices))
        .unwrap_or_default();
    let geometry_type =
        determine_geometry_type(&shp_records, header.as_ref().map(|h| h.shape_type));
    let schema = Schema::new(fields, geometry_type)?;

    // 记录数对齐
    let shp_len = shp_records.len();
    let dbf_len = table.as_ref().map_or(0, |table| table.records.len());
    if shp_path.is_some() && dbf_path.is_some() && shp_len != dbf_len {
        notices.push(LossNotice::new(
            LossKind::RecordCountMismatch,
            format!("SHP 记录数 {shp_len} 与 DBF 记录数 {dbf_len} 不一致"),
        ));
    }
    let total = shp_len.max(dbf_len);

    // 几何归一化
    let mut geometries: Vec<Option<Geometry>> = Vec::with_capacity(shp_len);
    for (index, record) in shp_records.iter().enumerate() {
        match &record.geometry {
            None => geometries.push(None),
            Some(geometry) => match normalize_geometry(geometry.clone(), geometry_type) {
                Ok(normalized) => geometries.push(Some(normalized)),
                Err(actual) => {
                    notices.push(LossNotice::with_record(
                        LossKind::GeometryTypeMismatch,
                        index,
                        format!(
                            "记录 {index} 的几何类型 {actual} 与图层几何类型 {} 不一致，几何置空",
                            geometry_type.extension_name()
                        ),
                    ));
                    geometries.push(None);
                }
            },
        }
    }

    // 组装要素集合
    let mut builder = FeatureCollectionBuilder::new(schema)?.with_fids();
    if let Some(crs_string) = &crs_string {
        builder = builder.with_crs(crs_string.clone());
    }
    let field_count = table.as_ref().map_or(0, |table| table.fields.len());
    let mut skipped_deleted = 0usize;
    for index in 0..total {
        if let Some(record) = table.as_ref().and_then(|table| table.records.get(index))
            && record.deleted
        {
            skipped_deleted += 1;
            continue;
        }
        let geometry = geometries.get(index).and_then(|geometry| geometry.as_ref());
        let attributes: Vec<Scalar> =
            match table.as_ref().and_then(|table| table.records.get(index)) {
                Some(record) => record.values.clone(),
                None => vec![Scalar::Null; field_count],
            };
        builder.push(geometry, &attributes)?;
    }
    if skipped_deleted > 0 {
        notices.push(LossNotice::new(
            LossKind::DeletedRecord,
            format!("跳过 {skipped_deleted} 条已删除记录"),
        ));
    }
    let collection = builder.finish()?;

    Ok(ShapefileLayer {
        collection,
        shape_type: header.as_ref().map_or(ShapeType::Null, |h| h.shape_type),
        header,
        encoding,
        crs,
        crs_string,
        shx,
        notices,
    })
}

/// 解析目标路径为（目录，主文件名）。
fn resolve_target(path: &Path) -> Result<(PathBuf, String)> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| {
            DataError::InvalidShapefile(format!("Shapefile 路径缺少文件名: {}", path.display()))
        })?;
    Ok((parent, stem.to_string()))
}

/// 按主文件名与扩展名查找同目录文件（大小写不敏感）。
fn find_sidecar(dir: &Path, stem: &str, extension: &str) -> Option<PathBuf> {
    let direct = dir.join(format!("{stem}.{extension}"));
    if direct.is_file() {
        return Some(direct);
    }
    let lower_stem = stem.to_lowercase();
    let lower_extension = extension.to_lowercase();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_stem = path
            .file_stem()
            .map(|value| value.to_string_lossy().to_lowercase());
        let file_extension = path
            .extension()
            .map(|value| value.to_string_lossy().to_lowercase());
        if file_stem.as_deref() == Some(lower_stem.as_str())
            && file_extension.as_deref() == Some(lower_extension.as_str())
        {
            return Some(path);
        }
    }
    None
}

/// 由 DBF 字段生成 Schema 字段（字段名为空、与几何字段冲突或重复时重命名并记录通知）。
fn build_schema_fields(table: &DbfTable, notices: &mut Vec<LossNotice>) -> Vec<Field> {
    let geometry_name = Schema::DEFAULT_GEOMETRY_NAME;
    let mut used: HashSet<String> = HashSet::new();
    let mut fields = Vec::with_capacity(table.fields.len());
    for (index, dbf_field) in table.fields.iter().enumerate() {
        let original = dbf_field.name.trim().to_string();
        let mut base = original.clone();
        if base.is_empty() {
            base = format!("field_{index}");
            notices.push(LossNotice::with_field(
                LossKind::RenamedField,
                format!("field#{index}"),
                format!("第 {index} 个字段名为空，重命名为 {base}"),
            ));
        } else if base == geometry_name {
            base = format!("{base}_1");
            notices.push(LossNotice::with_field(
                LossKind::RenamedField,
                original.clone(),
                format!("字段名 {original} 与几何字段冲突，重命名为 {base}"),
            ));
        }
        let mut name = base.clone();
        let mut suffix = 2usize;
        while used.contains(&name) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        used.insert(name.clone());
        if name != base {
            notices.push(LossNotice::with_field(
                LossKind::DuplicateFieldName,
                original.clone(),
                format!("字段名 {original} 重复，重命名为 {name}"),
            ));
        }
        fields.push(Field::new(name, dbf_field.data_type()));
    }
    fields
}

/// 由全部有效几何（或文件头几何类型）确定要素集合的几何类型。
///
/// 同族单/多几何混合时提升为多几何类型（`MultiLineString` / `MultiPolygon`）。
fn determine_geometry_type(records: &[ShpRecord], header_type: Option<ShapeType>) -> GeoArrowType {
    let mut has_point = false;
    let mut has_multi_point = false;
    let mut has_line = false;
    let mut has_multi_line = false;
    let mut has_polygon = false;
    let mut has_multi_polygon = false;
    for record in records {
        let Some(geometry) = &record.geometry else {
            continue;
        };
        match geometry {
            Geometry::Point(_) => has_point = true,
            Geometry::MultiPoint(_) => has_multi_point = true,
            Geometry::LineString(_) => has_line = true,
            Geometry::MultiLineString(_) => has_multi_line = true,
            Geometry::Polygon(_) => has_polygon = true,
            Geometry::MultiPolygon(_) => has_multi_polygon = true,
        }
    }
    if has_line || has_multi_line {
        return if has_multi_line {
            GeoArrowType::MultiLineString
        } else {
            GeoArrowType::LineString
        };
    }
    if has_polygon || has_multi_polygon {
        return if has_multi_polygon {
            GeoArrowType::MultiPolygon
        } else {
            GeoArrowType::Polygon
        };
    }
    if has_point {
        return GeoArrowType::Point;
    }
    if has_multi_point {
        return GeoArrowType::MultiPoint;
    }
    match header_type.map_or(GeometryFamily::Point, ShapeType::family) {
        GeometryFamily::Point => GeoArrowType::Point,
        GeometryFamily::Line => GeoArrowType::LineString,
        GeometryFamily::Polygon => GeoArrowType::Polygon,
        GeometryFamily::MultiPoint => GeoArrowType::MultiPoint,
        GeometryFamily::Null | GeometryFamily::MultiPatch => GeoArrowType::Point,
    }
}

/// 将几何归一化到目标类型（单/多几何族内互转，跨族返回实际类型名以便记录通知）。
fn normalize_geometry(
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
            Geometry::LineString(line) => Ok(Geometry::MultiLineString(
                hgis_geom::MultiLineString::new(vec![line]),
            )),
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
                Ok(Geometry::MultiPolygon(hgis_geom::MultiPolygon::new(vec![
                    polygon,
                ])))
            }
            Geometry::MultiPolygon(multi) => Ok(Geometry::MultiPolygon(multi)),
            other => Err(other.geometry_type()),
        },
    }
}
