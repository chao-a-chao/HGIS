//! `shp` 模块测试：二进制夹具覆盖点/线/面/多点、Z/M、GBK/UTF-8 编码探测、脏数据容错、
//! 几何修复、损失通知与 DataProvider 集成。

use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hgis_core::CancellationToken;
use hgis_geom::{Coord, Extent, GeoArrowType, Geometry, Point};

use crate::error::{DataError, Result};
use crate::model::{FieldType, Scalar};
use crate::provider::{BoxStream, DataProvider, FeatureBatch, Predicate, ScanFilter, ScanRequest};
use crate::shp::dbf::parse_dbf;
use crate::shp::encoding::{DbfEncoding, EncodingSource, TextEncoding};
use crate::shp::loss::LossKind;
use crate::shp::{
    ShapeType, ShapefileLayer, ShapefileOptions, ShapefileProvider, read_shapefile,
    read_shapefile_with,
};

// ---------------------------------------------------------------------------
// 临时目录与夹具写入
// ---------------------------------------------------------------------------

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hgis-shp-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const WGS84_PRJ: &str = r#"GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]]"#;

fn push_i32_le(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_f64_le(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn points_bbox(points: &[(f64, f64)]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in points {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if !min_x.is_finite() {
        return [0.0; 4];
    }
    [min_x, min_y, max_x, max_y]
}

fn shape_point(x: f64, y: f64) -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 1);
    push_f64_le(&mut out, x);
    push_f64_le(&mut out, y);
    out
}

fn shape_point_z(x: f64, y: f64, z: f64, m: Option<f64>) -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 11);
    push_f64_le(&mut out, x);
    push_f64_le(&mut out, y);
    push_f64_le(&mut out, z);
    if let Some(m) = m {
        push_f64_le(&mut out, m);
    }
    out
}

fn shape_point_m(x: f64, y: f64, m: f64) -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 21);
    push_f64_le(&mut out, x);
    push_f64_le(&mut out, y);
    push_f64_le(&mut out, m);
    out
}

fn shape_null() -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 0);
    out
}

fn shape_multipatch() -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 31);
    out.extend_from_slice(&[0u8; 32]);
    out
}

fn poly_content(code: i32, parts: &[Vec<(f64, f64)>]) -> Vec<u8> {
    let all: Vec<(f64, f64)> = parts.iter().flatten().copied().collect();
    let mut out = Vec::new();
    push_i32_le(&mut out, code);
    for value in points_bbox(&all) {
        push_f64_le(&mut out, value);
    }
    push_i32_le(&mut out, parts.len() as i32);
    push_i32_le(&mut out, all.len() as i32);
    let mut offset = 0i32;
    for part in parts {
        push_i32_le(&mut out, offset);
        offset += part.len() as i32;
    }
    for (x, y) in all {
        push_f64_le(&mut out, x);
        push_f64_le(&mut out, y);
    }
    out
}

fn append_z(out: &mut Vec<u8>, z_values: &[f64], m_values: Option<&[f64]>) {
    let z_min = z_values.iter().copied().fold(f64::INFINITY, f64::min);
    let z_max = z_values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    push_f64_le(out, z_min);
    push_f64_le(out, z_max);
    for value in z_values {
        push_f64_le(out, *value);
    }
    if let Some(m_values) = m_values {
        append_m(out, m_values);
    }
}

fn append_m(out: &mut Vec<u8>, m_values: &[f64]) {
    let m_min = m_values.iter().copied().fold(f64::INFINITY, f64::min);
    let m_max = m_values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    push_f64_le(out, m_min);
    push_f64_le(out, m_max);
    for value in m_values {
        push_f64_le(out, *value);
    }
}

fn shape_polyline(parts: &[Vec<(f64, f64)>]) -> Vec<u8> {
    poly_content(3, parts)
}

fn shape_polygon(rings: &[Vec<(f64, f64)>]) -> Vec<u8> {
    poly_content(5, rings)
}

fn shape_polyline_z(
    parts: &[Vec<(f64, f64)>],
    z_values: &[f64],
    m_values: Option<&[f64]>,
) -> Vec<u8> {
    let mut out = poly_content(13, parts);
    append_z(&mut out, z_values, m_values);
    out
}

fn shape_polygon_z(rings: &[Vec<(f64, f64)>], z_values: &[f64]) -> Vec<u8> {
    let mut out = poly_content(15, rings);
    append_z(&mut out, z_values, None);
    out
}

fn shape_polyline_m(parts: &[Vec<(f64, f64)>], m_values: &[f64]) -> Vec<u8> {
    let mut out = poly_content(23, parts);
    append_m(&mut out, m_values);
    out
}

fn shape_multipoint(points: &[(f64, f64)]) -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 8);
    for value in points_bbox(points) {
        push_f64_le(&mut out, value);
    }
    push_i32_le(&mut out, points.len() as i32);
    for &(x, y) in points {
        push_f64_le(&mut out, x);
        push_f64_le(&mut out, y);
    }
    out
}

fn shape_multipoint_z(
    points: &[(f64, f64)],
    z_values: &[f64],
    m_values: Option<&[f64]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 18);
    for value in points_bbox(points) {
        push_f64_le(&mut out, value);
    }
    push_i32_le(&mut out, points.len() as i32);
    for &(x, y) in points {
        push_f64_le(&mut out, x);
        push_f64_le(&mut out, y);
    }
    append_z(&mut out, z_values, m_values);
    out
}

fn shp_bytes(shape_type: i32, records: &[Vec<u8>], header_bbox: [f64; 4]) -> Vec<u8> {
    let total: usize = 100 + records.iter().map(|record| 8 + record.len()).sum::<usize>();
    let mut out = vec![0u8; 100];
    out[0..4].copy_from_slice(&9994i32.to_be_bytes());
    out[24..28].copy_from_slice(&((total / 2) as i32).to_be_bytes());
    out[28..32].copy_from_slice(&1000i32.to_le_bytes());
    out[32..36].copy_from_slice(&shape_type.to_le_bytes());
    for (index, value) in header_bbox.iter().enumerate() {
        let offset = 36 + index * 8;
        out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    for (index, record) in records.iter().enumerate() {
        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(&((index + 1) as i32).to_be_bytes());
        header[4..8].copy_from_slice(&((record.len() / 2) as i32).to_be_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(record);
    }
    out
}

fn shx_bytes(records: &[Vec<u8>]) -> Vec<u8> {
    let total = 100 + records.len() * 8;
    let mut out = vec![0u8; 100];
    out[0..4].copy_from_slice(&9994i32.to_be_bytes());
    out[24..28].copy_from_slice(&((total / 2) as i32).to_be_bytes());
    let mut offset = 100usize;
    for record in records {
        out.extend_from_slice(&((offset / 2) as i32).to_be_bytes());
        out.extend_from_slice(&((record.len() / 2) as i32).to_be_bytes());
        offset += 8 + record.len();
    }
    out
}

struct DbfSpec {
    name: &'static str,
    field_type: u8,
    length: u8,
    decimals: u8,
}

const fn spec(name: &'static str, field_type: u8, length: u8, decimals: u8) -> DbfSpec {
    DbfSpec {
        name,
        field_type,
        length,
        decimals,
    }
}

fn dbf_bytes(fields: &[DbfSpec], records: &[Vec<u8>], ldid: u8) -> Vec<u8> {
    let header_len = 32 + fields.len() * 32 + 1;
    let record_len = 1 + fields
        .iter()
        .map(|field| field.length as usize)
        .sum::<usize>();
    let mut out = vec![0u8; header_len];
    out[0] = 0x03;
    out[1..4].copy_from_slice(&[126, 1, 1]);
    out[4..8].copy_from_slice(&(records.len() as u32).to_le_bytes());
    out[8..10].copy_from_slice(&(header_len as u16).to_le_bytes());
    out[10..12].copy_from_slice(&(record_len as u16).to_le_bytes());
    out[29] = ldid;
    for (index, field) in fields.iter().enumerate() {
        let base = 32 + index * 32;
        let name = field.name.as_bytes();
        let count = name.len().min(11);
        out[base..base + count].copy_from_slice(&name[..count]);
        out[base + 11] = field.field_type;
        out[base + 16] = field.length;
        out[base + 17] = field.decimals;
    }
    out[32 + fields.len() * 32] = 0x0D;
    for record in records {
        assert_eq!(record.len(), record_len, "DBF 记录长度与字段定义不一致");
        out.extend_from_slice(record);
    }
    out
}

fn pad_right(bytes: &[u8], len: usize) -> Vec<u8> {
    assert!(bytes.len() <= len, "字段内容超过宽度: {bytes:?} > {len}");
    let mut out = bytes.to_vec();
    out.resize(len, b' ');
    out
}

fn pad_left(text: &str, len: usize) -> Vec<u8> {
    let bytes = text.as_bytes();
    assert!(bytes.len() <= len, "数值内容超过宽度: {text:?} > {len}");
    let mut out = vec![b' '; len - bytes.len()];
    out.extend_from_slice(bytes);
    out
}

fn gbk(text: &str) -> Vec<u8> {
    let (bytes, _, had_errors) = encoding_rs::GBK.encode(text);
    assert!(!had_errors);
    bytes.into_owned()
}

fn dbf_record(flag: u8, values: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![flag];
    for value in values {
        out.extend_from_slice(value);
    }
    out
}

fn active(values: &[Vec<u8>]) -> Vec<u8> {
    dbf_record(b' ', values)
}

fn standard_fields() -> Vec<DbfSpec> {
    vec![
        spec("NAME", b'C', 12, 0),
        spec("POP", b'N', 10, 0),
        spec("SCORE", b'F', 8, 2),
        spec("ACTIVE", b'L', 1, 0),
        spec("BORN", b'D', 8, 0),
        spec("CNT", b'I', 4, 0),
        spec("RATIO", b'N', 8, 3),
    ]
}

fn standard_record(
    name: &[u8],
    pop: &str,
    score: &str,
    active_flag: &[u8],
    born: &str,
    cnt: i32,
    ratio: &str,
) -> Vec<u8> {
    active(&[
        pad_right(name, 12),
        pad_left(pop, 10),
        pad_left(score, 8),
        pad_right(active_flag, 1),
        pad_right(born.as_bytes(), 8),
        cnt.to_le_bytes().to_vec(),
        pad_left(ratio, 8),
    ])
}

fn point_records(points: &[(f64, f64)]) -> Vec<Vec<u8>> {
    points.iter().map(|&(x, y)| shape_point(x, y)).collect()
}

fn write_point_fixture(dir: &TempDir, stem: &str) -> Vec<Vec<u8>> {
    let records = point_records(&[
        (116.4, 39.9),
        (121.47, 31.23),
        (113.26, 23.13),
        (114.06, 22.54),
    ]);
    let shp = shp_bytes(1, &records, points_bbox(&[(113.26, 22.54), (121.47, 39.9)]));
    dir.write(&format!("{stem}.shp"), &shp);
    dir.write(&format!("{stem}.shx"), &shx_bytes(&records));
    dir.write(&format!("{stem}.prj"), WGS84_PRJ.as_bytes());
    dir.write(&format!("{stem}.cpg"), b"UTF-8");
    let dbf_records = vec![
        standard_record(b"alpha", "2154", "9.50", b"T", "19900115", 7, "0.500"),
        standard_record(b"beta", "2487", "8.25", b"F", "", 42, "1.250"),
        standard_record(b"gamma", "1868", "7.50", b"T", "20230230", 0, "0.125"),
        standard_record(
            b"delta",
            "**********",
            "6.00",
            b"?",
            "20000229",
            -5,
            "2.000",
        ),
    ];
    dir.write(
        &format!("{stem}.dbf"),
        &dbf_bytes(&standard_fields(), &dbf_records, 0),
    );
    records
}

fn attr(layer: &ShapefileLayer, row: usize, name: &str) -> Scalar {
    layer.collection().row(row).unwrap().get(name).unwrap()
}

/// 断言没有几何/记录/属性类损失通知（允许缺少 .shx / .prj 等可选文件）。
fn assert_no_data_losses(layer: &ShapefileLayer) {
    let unexpected: Vec<_> = layer
        .loss_notices()
        .iter()
        .filter(|notice| !matches!(notice.kind, LossKind::MissingShx | LossKind::MissingPrj))
        .collect();
    assert!(unexpected.is_empty(), "不应有数据损失通知: {unexpected:?}");
}

fn point_at(layer: &ShapefileLayer, row: usize) -> Point {
    match layer.collection().row(row).unwrap().geometry() {
        Some(Geometry::Point(point)) => point,
        other => panic!("第 {row} 行不是点: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[test]
fn shp_read_point_layer_with_all_field_types() {
    let dir = TempDir::new("points");
    let records = write_point_fixture(&dir, "cities");
    let layer = read_shapefile(dir.path().join("cities.shp")).unwrap();

    assert_eq!(layer.len(), 4);
    assert_eq!(layer.shape_type(), ShapeType::Point);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Point);
    let names: Vec<&str> = layer
        .schema()
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(
        names,
        vec!["NAME", "POP", "SCORE", "ACTIVE", "BORN", "CNT", "RATIO"]
    );
    let types: Vec<FieldType> = layer
        .schema()
        .fields()
        .iter()
        .map(|field| field.data_type())
        .collect();
    assert_eq!(
        types,
        vec![
            FieldType::Utf8,
            FieldType::Int64,
            FieldType::Float64,
            FieldType::Bool,
            FieldType::Utf8,
            FieldType::Int32,
            FieldType::Float64,
        ]
    );

    assert_eq!(point_at(&layer, 0), Point::new(116.4, 39.9));
    assert_eq!(point_at(&layer, 1), Point::new(121.47, 31.23));
    assert_eq!(point_at(&layer, 2), Point::new(113.26, 23.13));
    assert_eq!(point_at(&layer, 3), Point::new(114.06, 22.54));

    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("alpha".to_string()));
    assert_eq!(attr(&layer, 0, "POP"), Scalar::Int64(2154));
    assert_eq!(attr(&layer, 0, "SCORE"), Scalar::Float64(9.5));
    assert_eq!(attr(&layer, 0, "ACTIVE"), Scalar::Bool(true));
    assert_eq!(
        attr(&layer, 0, "BORN"),
        Scalar::Utf8("1990-01-15".to_string())
    );
    assert_eq!(attr(&layer, 0, "CNT"), Scalar::Int32(7));
    assert_eq!(attr(&layer, 0, "RATIO"), Scalar::Float64(0.5));

    assert_eq!(attr(&layer, 1, "ACTIVE"), Scalar::Bool(false));
    assert_eq!(attr(&layer, 1, "BORN"), Scalar::Null);
    assert_eq!(attr(&layer, 1, "CNT"), Scalar::Int32(42));

    // 非法日期 → 空值 + InvalidDate
    assert_eq!(attr(&layer, 2, "BORN"), Scalar::Null);
    assert_eq!(layer.notices_of(LossKind::InvalidDate).count(), 1);
    assert_eq!(
        layer
            .notices_of(LossKind::InvalidDate)
            .next()
            .unwrap()
            .record,
        Some(2)
    );

    // 数值溢出 → 空值 + NumericOverflow；'?' 逻辑值 → 空值；闰年日期有效
    assert_eq!(attr(&layer, 3, "POP"), Scalar::Null);
    assert_eq!(attr(&layer, 3, "ACTIVE"), Scalar::Null);
    assert_eq!(
        attr(&layer, 3, "BORN"),
        Scalar::Utf8("2000-02-29".to_string())
    );
    assert_eq!(attr(&layer, 3, "CNT"), Scalar::Int32(-5));
    assert_eq!(attr(&layer, 3, "RATIO"), Scalar::Float64(2.0));
    assert_eq!(layer.notices_of(LossKind::NumericOverflow).count(), 1);

    // 元数据
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Utf8,
            source: EncodingSource::Cpg
        })
    );
    assert_eq!(layer.crs_string(), Some("EPSG:4326"));
    assert!(layer.crs().unwrap().is_geographic());
    assert_eq!(layer.collection().crs(), Some("EPSG:4326"));
    assert_eq!(
        layer.extent(),
        Some(Extent::new(113.26, 22.54, 121.47, 39.9).unwrap())
    );
    let header = layer.header().unwrap();
    assert_eq!(header.shape_type, ShapeType::Point);
    assert_eq!(header.version, 1000);
    assert_eq!(
        header.file_length,
        100 + records.iter().map(|r| 8 + r.len()).sum::<usize>()
    );
    assert_eq!(
        header.bbox,
        Some(Extent::new(113.26, 22.54, 121.47, 39.9).unwrap())
    );

    let shx = layer.shx_entries().unwrap();
    assert_eq!(shx.len(), 4);
    assert_eq!(shx[0].offset, 100);
    assert_eq!(shx[0].content_length, 20);
    assert_eq!(shx[1].offset, 128);
    assert_eq!(shx[3].offset, 184);

    // 要素 ID 为 0 基行号
    assert_eq!(layer.collection().fid(0), Some(0));
    assert_eq!(layer.collection().fid(3), Some(3));
    // 只有两类预期损失
    assert!(layer.has_losses());
    assert_eq!(layer.loss_notices().len(), 2);
}

#[test]
fn shp_gbk_encoding_detection_and_override() {
    let fields = vec![spec("NAME", b'C', 12, 0)];
    let make_records = || {
        vec![
            active(&[pad_right(&gbk("北京市"), 12)]),
            active(&[pad_right(&gbk("上海市"), 12)]),
        ]
    };
    let shp = shp_bytes(
        1,
        &point_records(&[(0.0, 0.0), (1.0, 1.0)]),
        [0.0, 0.0, 1.0, 1.0],
    );

    // 1) .cpg = GBK
    let dir = TempDir::new("gbk-cpg");
    dir.write("a.shp", &shp);
    dir.write("a.dbf", &dbf_bytes(&fields, &make_records(), 0));
    dir.write("a.cpg", b"GBK");
    let layer = read_shapefile(dir.path().join("a.shp")).unwrap();
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::Cpg
        })
    );
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));
    assert_eq!(attr(&layer, 1, "NAME"), Scalar::Utf8("上海市".to_string()));

    // 2) 无 .cpg，LDID = 0x4D
    let dir = TempDir::new("gbk-ldid");
    dir.write("b.shp", &shp);
    dir.write("b.dbf", &dbf_bytes(&fields, &make_records(), 0x4D));
    let layer = read_shapefile(dir.path().join("b.shp")).unwrap();
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::Ldid
        })
    );
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));

    // 3) 无 .cpg 且 LDID = 0，按内容嗅探 GBK
    let dir = TempDir::new("gbk-sniff");
    dir.write("c.shp", &shp);
    dir.write("c.dbf", &dbf_bytes(&fields, &make_records(), 0));
    let layer = read_shapefile(dir.path().join("c.shp")).unwrap();
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::GbkSniff
        })
    );
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));

    // 4) .cpg 无法识别 + ASCII 内容 → 回退嗅探 UTF-8 并记录 EncodingFallback
    let ascii_records = vec![
        active(&[pad_right(b"alpha", 12)]),
        active(&[pad_right(b"beta", 12)]),
    ];
    let dir = TempDir::new("cpg-unknown");
    dir.write("d.shp", &shp);
    dir.write("d.dbf", &dbf_bytes(&fields, &ascii_records, 0));
    dir.write("d.cpg", b"klingon");
    let layer = read_shapefile(dir.path().join("d.shp")).unwrap();
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Utf8,
            source: EncodingSource::Utf8Sniff
        })
    );
    assert_eq!(layer.notices_of(LossKind::EncodingFallback).count(), 1);
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("alpha".to_string()));

    // 5) .cpg = UTF-8 但内容为 GBK → 替换字符 + EncodingLoss
    let dir = TempDir::new("gbk-as-utf8");
    dir.write("e.shp", &shp);
    dir.write("e.dbf", &dbf_bytes(&fields, &make_records(), 0));
    dir.write("e.cpg", b"UTF-8");
    let layer = read_shapefile(dir.path().join("e.shp")).unwrap();
    let value = attr(&layer, 0, "NAME");
    let text = value.as_str().unwrap();
    assert!(text.contains('\u{fffd}'), "应包含替换字符: {text:?}");
    assert!(layer.notices_of(LossKind::EncodingLoss).count() >= 1);

    // 6) 显式覆盖编码优先于 .cpg
    let dir = TempDir::new("override");
    dir.write("f.shp", &shp);
    dir.write("f.dbf", &dbf_bytes(&fields, &make_records(), 0));
    dir.write("f.cpg", b"UTF-8");
    let options = ShapefileOptions {
        encoding: Some(TextEncoding::Gbk),
    };
    let layer = read_shapefile_with(dir.path().join("f.shp"), &options).unwrap();
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::Override
        })
    );
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));
}

#[test]
fn shp_polygon_rings_holes_and_multipolygon() {
    let outer1 = vec![
        (0.0, 0.0),
        (0.0, 10.0),
        (10.0, 10.0),
        (10.0, 0.0),
        (0.0, 0.0),
    ];
    let hole1 = vec![(2.0, 2.0), (4.0, 2.0), (4.0, 4.0), (2.0, 4.0), (2.0, 2.0)];
    let outer2 = vec![
        (20.0, 20.0),
        (20.0, 30.0),
        (30.0, 30.0),
        (30.0, 20.0),
        (20.0, 20.0),
    ];
    let outer3 = vec![
        (40.0, 40.0),
        (40.0, 50.0),
        (50.0, 50.0),
        (50.0, 40.0),
        (40.0, 40.0),
    ];

    // 单面（含洞）→ Polygon
    let dir = TempDir::new("polygon-single");
    let single = vec![shape_polygon(&[outer1.clone(), hole1.clone()])];
    dir.write("p.shp", &shp_bytes(5, &single, [0.0, 0.0, 10.0, 10.0]));
    dir.write(
        "p.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("p.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Polygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert_eq!(polygon.interiors.len(), 1);
            assert_eq!(polygon.interiors[0].coords[0], Coord::new(2.0, 2.0));
            assert_eq!(polygon.interiors[0].coords.len(), 5);
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    assert_no_data_losses(&layer);

    // 单面与双面混合 → MultiPolygon（单面提升）
    let dir = TempDir::new("polygon-multi");
    let mixed = vec![
        shape_polygon(&[outer1, hole1]),
        shape_polygon(&[outer2, outer3]),
    ];
    dir.write("m.shp", &shp_bytes(5, &mixed, [0.0, 0.0, 50.0, 50.0]));
    dir.write(
        "m.dbf",
        &dbf_bytes(
            &[spec("ID", b'N', 5, 0)],
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("m.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPolygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 1);
            assert_eq!(multi.polygons[0].exterior.coords.len(), 5);
            assert_eq!(multi.polygons[0].interiors.len(), 1);
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    match layer.collection().row(1).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 2);
            assert!(
                multi
                    .polygons
                    .iter()
                    .all(|polygon| polygon.interiors.is_empty())
            );
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    assert_eq!(
        layer.extent(),
        Some(Extent::new(0.0, 0.0, 50.0, 50.0).unwrap())
    );
    assert_no_data_losses(&layer);
}

#[test]
fn shp_polyline_multipart_and_z_m() {
    // 单分片 + 多分片 → MultiLineString
    let dir = TempDir::new("polyline");
    let line_a = vec![(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)];
    let line_b1 = vec![(0.0, 0.0), (1.0, 0.0)];
    let line_b2 = vec![(2.0, 0.0), (3.0, 0.0), (4.0, 0.0)];
    let records = vec![
        shape_polyline(std::slice::from_ref(&line_a)),
        shape_polyline(&[line_b1.clone(), line_b2.clone()]),
    ];
    dir.write("l.shp", &shp_bytes(3, &records, [0.0, 0.0, 4.0, 1.0]));
    dir.write(
        "l.dbf",
        &dbf_bytes(
            &[spec("ID", b'N', 5, 0)],
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("l.shp")).unwrap();
    assert_eq!(
        layer.schema().geometry_type(),
        GeoArrowType::MultiLineString
    );
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => {
            assert_eq!(multi.lines.len(), 1);
            assert_eq!(multi.lines[0].coords.len(), 3);
        }
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    match layer.collection().row(1).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => {
            assert_eq!(multi.lines.len(), 2);
            assert_eq!(multi.lines[0].coords.len(), 2);
            assert_eq!(multi.lines[1].coords.len(), 3);
        }
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    assert_no_data_losses(&layer);

    // PolyLineZ（含 M 段）→ 保留 XY，记录 DroppedZM
    let dir = TempDir::new("polylinez");
    let records = vec![
        shape_polyline_z(
            std::slice::from_ref(&line_a),
            &[10.0, 20.0, 30.0],
            Some(&[1.0, 2.0, 3.0]),
        ),
        shape_polyline_z(&[line_b1, line_b2], &[1.0, 2.0, 3.0, 4.0, 5.0], None),
    ];
    dir.write("lz.shp", &shp_bytes(13, &records, [0.0, 0.0, 4.0, 1.0]));
    dir.write(
        "lz.dbf",
        &dbf_bytes(
            &[spec("ID", b'N', 5, 0)],
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("lz.shp")).unwrap();
    assert_eq!(layer.shape_type(), ShapeType::PolyLineZ);
    let header = layer.header().unwrap();
    assert_eq!(header.shape_type, ShapeType::PolyLineZ);
    assert!(header.z_range.is_some());
    assert_eq!(
        layer.schema().geometry_type(),
        GeoArrowType::MultiLineString
    );
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);
    assert!(
        layer
            .notices_of(LossKind::DroppedZM)
            .next()
            .unwrap()
            .message
            .contains('2')
    );

    // PointZ（含/不含 M）与 PointM
    let dir = TempDir::new("pointz");
    let records = vec![
        shape_point_z(1.0, 2.0, 5.0, Some(6.0)),
        shape_point_z(3.0, 4.0, 7.0, None),
    ];
    dir.write("pz.shp", &shp_bytes(11, &records, [1.0, 2.0, 3.0, 4.0]));
    dir.write(
        "pz.dbf",
        &dbf_bytes(
            &[spec("ID", b'N', 5, 0)],
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("pz.shp")).unwrap();
    assert_eq!(layer.shape_type(), ShapeType::PointZ);
    assert_eq!(point_at(&layer, 0), Point::new(1.0, 2.0));
    assert_eq!(point_at(&layer, 1), Point::new(3.0, 4.0));
    assert!(
        layer
            .notices_of(LossKind::DroppedZM)
            .next()
            .unwrap()
            .message
            .contains('2')
    );

    let dir = TempDir::new("pointm");
    let records = vec![shape_point_m(5.0, 6.0, 7.5)];
    dir.write("pm.shp", &shp_bytes(21, &records, [5.0, 6.0, 5.0, 6.0]));
    dir.write(
        "pm.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("pm.shp")).unwrap();
    assert_eq!(layer.shape_type(), ShapeType::PointM);
    assert_eq!(point_at(&layer, 0), Point::new(5.0, 6.0));
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);

    // 普通 MultiPoint
    let dir = TempDir::new("multipoint");
    let records = vec![shape_multipoint(&[(1.0, 2.0), (3.0, 4.0)])];
    dir.write("mp.shp", &shp_bytes(8, &records, [1.0, 2.0, 3.0, 4.0]));
    dir.write(
        "mp.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("mp.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPoint);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPoint(multi) => {
            assert_eq!(multi.points.len(), 2);
            assert_eq!(multi.points[1], Point::new(3.0, 4.0));
        }
        other => panic!("期望 MultiPoint，实际 {other:?}"),
    }
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 0);

    // MultiPointZ 与 PolygonZ
    let dir = TempDir::new("mpz");
    let records = vec![shape_multipoint_z(
        &[(0.0, 0.0), (1.0, 1.0)],
        &[1.0, 2.0],
        Some(&[3.0, 4.0]),
    )];
    dir.write("mpz.shp", &shp_bytes(18, &records, [0.0, 0.0, 1.0, 1.0]));
    dir.write(
        "mpz.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("mpz.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPoint);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPoint(multi) => assert_eq!(multi.points.len(), 2),
        other => panic!("期望 MultiPoint，实际 {other:?}"),
    }
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);

    let dir = TempDir::new("polygonz");
    let ring = vec![
        (0.0, 0.0),
        (0.0, 10.0),
        (10.0, 10.0),
        (10.0, 0.0),
        (0.0, 0.0),
    ];
    let records = vec![shape_polygon_z(&[ring], &[1.0, 2.0, 3.0, 4.0, 5.0])];
    dir.write("pgz.shp", &shp_bytes(15, &records, [0.0, 0.0, 10.0, 10.0]));
    dir.write(
        "pgz.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("pgz.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Polygon);
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);

    // PolyLineM 缺少 M 段（脏数据）→ 保留 XY，不产生截断通知（M 段可选）
    let dir = TempDir::new("polylinem-truncated");
    let mut content = shape_polyline(&[vec![(0.0, 0.0), (1.0, 1.0)]]);
    content[0..4].copy_from_slice(&23i32.to_le_bytes());
    dir.write("lm.shp", &shp_bytes(23, &[content], [0.0, 0.0, 1.0, 1.0]));
    dir.write(
        "lm.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("lm.shp")).unwrap();
    assert_eq!(layer.len(), 1);
    assert!(layer.collection().row(0).unwrap().geometry().is_some());
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);
    assert_eq!(layer.notices_of(LossKind::TruncatedRecord).count(), 0);

    // PolyLineM 完整 M 段
    let dir = TempDir::new("polylinem");
    let records = vec![shape_polyline_m(
        &[vec![(0.0, 0.0), (1.0, 1.0)]],
        &[5.0, 6.0],
    )];
    dir.write("lm2.shp", &shp_bytes(23, &records, [0.0, 0.0, 1.0, 1.0]));
    dir.write(
        "lm2.dbf",
        &dbf_bytes(&[spec("ID", b'N', 5, 0)], &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("lm2.shp")).unwrap();
    assert_eq!(layer.len(), 1);
    assert_eq!(layer.notices_of(LossKind::DroppedZM).count(), 1);
    assert_eq!(layer.notices_of(LossKind::TruncatedRecord).count(), 0);
}

#[test]
fn shp_dirty_records_and_truncation() {
    let fields = vec![spec("ID", b'N', 5, 0)];
    let dbf3 = dbf_bytes(
        &fields,
        &[
            active(&[pad_left("1", 5)]),
            active(&[pad_left("2", 5)]),
            active(&[pad_left("3", 5)]),
        ],
        0,
    );
    let points = [(0.0, 0.0), (10.0, 10.0), (20.0, 20.0)];
    let records = point_records(&points);

    // a) 尾部记录截断：保留前两条 + 第三条几何为空 + TruncatedRecord
    let dir = TempDir::new("truncated-record");
    let mut shp = shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]);
    shp.truncate(shp.len() - 10);
    dir.write("a.shp", &shp);
    dir.write("a.dbf", &dbf3);
    let layer = read_shapefile(dir.path().join("a.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(point_at(&layer, 0), Point::new(0.0, 0.0));
    assert_eq!(point_at(&layer, 1), Point::new(10.0, 10.0));
    assert_eq!(layer.collection().row(2).unwrap().geometry(), None);
    assert_eq!(attr(&layer, 2, "ID"), Scalar::Int64(3));
    assert_eq!(layer.notices_of(LossKind::TruncatedRecord).count(), 1);
    assert_eq!(layer.notices_of(LossKind::RecordCountMismatch).count(), 0);

    // b) 头部文件长度声明错误 → FileLengthMismatch，仍读完所有记录
    let dir = TempDir::new("bad-length");
    let mut shp = shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]);
    let declared = (shp.len() / 2) as i32 + 50;
    shp[24..28].copy_from_slice(&declared.to_be_bytes());
    dir.write("b.shp", &shp);
    dir.write("b.dbf", &dbf3);
    let layer = read_shapefile(dir.path().join("b.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(layer.notices_of(LossKind::FileLengthMismatch).count(), 1);

    // c) 非法记录头（内容长度为 0）→ 停止并保留已读记录
    let dir = TempDir::new("bad-record-header");
    let mut shp = shp_bytes(1, &records[..1], [0.0, 0.0, 0.0, 0.0]);
    shp.extend_from_slice(&2i32.to_be_bytes());
    shp.extend_from_slice(&0i32.to_be_bytes());
    dir.write("c.shp", &shp);
    dir.write("c.dbf", &dbf3);
    let layer = read_shapefile(dir.path().join("c.shp")).unwrap();
    // SHP 仅 1 条可读记录，DBF 3 条 → 对齐为 3 行（后两行几何为空）
    assert_eq!(layer.len(), 3);
    assert_eq!(point_at(&layer, 0), Point::new(0.0, 0.0));
    assert_eq!(layer.collection().row(1).unwrap().geometry(), None);
    assert_eq!(layer.collection().row(2).unwrap().geometry(), None);
    assert_eq!(layer.notices_of(LossKind::InvalidRecordHeader).count(), 1);
    assert_eq!(layer.notices_of(LossKind::RecordCountMismatch).count(), 1);

    // d) SHP 3 条 vs DBF 2 条 → 第三条属性为空
    let dir = TempDir::new("count-mismatch");
    dir.write("d.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write(
        "d.dbf",
        &dbf_bytes(
            &fields,
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("d.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(attr(&layer, 2, "ID"), Scalar::Null);
    assert_eq!(point_at(&layer, 2), Point::new(20.0, 20.0));
    assert_eq!(layer.notices_of(LossKind::RecordCountMismatch).count(), 1);

    // e) 已删除记录（*）→ 与几何一并跳过
    let dir = TempDir::new("deleted");
    dir.write("e.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write(
        "e.dbf",
        &dbf_bytes(
            &fields,
            &[
                active(&[pad_left("1", 5)]),
                dbf_record(b'*', &[pad_left("2", 5)]),
                active(&[pad_left("3", 5)]),
            ],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("e.shp")).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(point_at(&layer, 0), Point::new(0.0, 0.0));
    assert_eq!(point_at(&layer, 1), Point::new(20.0, 20.0));
    assert_eq!(attr(&layer, 1, "ID"), Scalar::Int64(3));
    let deleted = layer.notices_of(LossKind::DeletedRecord).next().unwrap();
    assert!(deleted.message.contains('1'));

    // f) MultiPatch 记录 → 不支持，几何置空
    let dir = TempDir::new("multipatch");
    dir.write("f.shp", &shp_bytes(31, &[shape_multipatch()], [0.0; 4]));
    dir.write(
        "f.dbf",
        &dbf_bytes(&fields, &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("f.shp")).unwrap();
    assert_eq!(layer.len(), 1);
    assert_eq!(layer.collection().row(0).unwrap().geometry(), None);
    assert_eq!(layer.shape_type(), ShapeType::MultiPatch);
    assert_eq!(layer.notices_of(LossKind::UnsupportedShapeType).count(), 1);

    // g) 非有限坐标 → InvalidGeometry + 几何置空；空几何记录 → None（无通知）
    let dir = TempDir::new("invalid-geometry");
    dir.write(
        "g.shp",
        &shp_bytes(
            1,
            &[shape_point(f64::NAN, 1.0), shape_null()],
            [0.0, 0.0, 1.0, 1.0],
        ),
    );
    dir.write(
        "g.dbf",
        &dbf_bytes(
            &fields,
            &[active(&[pad_left("1", 5)]), active(&[pad_left("2", 5)])],
            0,
        ),
    );
    let layer = read_shapefile(dir.path().join("g.shp")).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.collection().row(0).unwrap().geometry(), None);
    assert_eq!(layer.collection().row(1).unwrap().geometry(), None);
    assert_eq!(layer.notices_of(LossKind::InvalidGeometry).count(), 1);
    assert_eq!(layer.notices_of(LossKind::GeometryTypeMismatch).count(), 0);

    // h) 多边形声明超大点数但内容不足 → 不分配、不崩溃
    let dir = TempDir::new("huge-count");
    let mut content = Vec::new();
    push_i32_le(&mut content, 5);
    content.extend_from_slice(&[0u8; 32]);
    push_i32_le(&mut content, 1);
    push_i32_le(&mut content, 1_000_000);
    push_i32_le(&mut content, 0);
    dir.write("h.shp", &shp_bytes(5, &[content], [0.0; 4]));
    dir.write(
        "h.dbf",
        &dbf_bytes(&fields, &[active(&[pad_left("1", 5)])], 0),
    );
    let layer = read_shapefile(dir.path().join("h.shp")).unwrap();
    assert_eq!(layer.len(), 1);
    assert_eq!(layer.collection().row(0).unwrap().geometry(), None);
    assert_eq!(layer.notices_of(LossKind::TruncatedRecord).count(), 1);

    // i) 损坏的 SHX → ShxMismatch，不影响读取
    let dir = TempDir::new("bad-shx");
    dir.write("i.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write("i.dbf", &dbf3);
    let mut shx = shx_bytes(&records);
    shx[0..4].copy_from_slice(&1234i32.to_be_bytes());
    dir.write("i.shx", &shx);
    let layer = read_shapefile(dir.path().join("i.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert!(layer.shx_entries().is_none());
    assert_eq!(layer.notices_of(LossKind::ShxMismatch).count(), 1);

    // j) DBF 记录截断 → 仅读取完整记录
    let dir = TempDir::new("truncated-dbf");
    let mut dbf = dbf3.clone();
    dbf.truncate(dbf.len() - 3);
    dir.write("j.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write("j.dbf", &dbf);
    let layer = read_shapefile(dir.path().join("j.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(attr(&layer, 1, "ID"), Scalar::Int64(2));
    assert_eq!(attr(&layer, 2, "ID"), Scalar::Null);
    assert_eq!(layer.notices_of(LossKind::TruncatedDbfRecord).count(), 1);
    assert_eq!(layer.notices_of(LossKind::RecordCountMismatch).count(), 1);

    // k) 非法 .prj → CrsParseFailed，无坐标系
    let dir = TempDir::new("bad-prj");
    dir.write("k.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write("k.dbf", &dbf3);
    dir.write("k.prj", b"NOT A WKT");
    let layer = read_shapefile(dir.path().join("k.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert!(layer.crs().is_none());
    assert!(layer.crs_string().is_none());
    assert_eq!(layer.notices_of(LossKind::CrsParseFailed).count(), 1);

    // l) 缺少 .dbf / 缺少 .shp / 缺少 .shx 与 .prj
    let dir = TempDir::new("missing-sidecars");
    dir.write("l.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    let layer = read_shapefile(dir.path().join("l.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(layer.schema().fields().len(), 0);
    assert!(layer.encoding().is_none());
    assert_eq!(layer.notices_of(LossKind::MissingDbf).count(), 1);
    assert_eq!(layer.notices_of(LossKind::MissingShx).count(), 1);
    assert_eq!(layer.notices_of(LossKind::MissingPrj).count(), 1);

    let dir = TempDir::new("dbf-only");
    dir.write("m.dbf", &dbf3);
    let layer = read_shapefile(dir.path().join("m.dbf")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(layer.schema().fields().len(), 1);
    assert_eq!(attr(&layer, 0, "ID"), Scalar::Int64(1));
    assert_eq!(layer.collection().row(0).unwrap().geometry(), None);
    assert_eq!(layer.notices_of(LossKind::MissingShp).count(), 1);
    assert_eq!(layer.shape_type(), ShapeType::Null);

    // m) 损坏/缺失文件 → 返回错误而非 panic
    assert!(matches!(
        read_shapefile(dir.path().join("nope.shp")),
        Err(DataError::InvalidShapefile(_))
    ));
    let dir = TempDir::new("bad-shp");
    dir.write("n.shp", b"not a shapefile");
    dir.write("n.dbf", &dbf3);
    assert!(matches!(
        read_shapefile(dir.path().join("n.shp")),
        Err(DataError::InvalidShapefile(_))
    ));
    let mut bad_code = shp_bytes(1, &records, [0.0; 4]);
    bad_code[0..4].copy_from_slice(&1234i32.to_be_bytes());
    let dir = TempDir::new("bad-code");
    dir.write("o.shp", &bad_code);
    dir.write("o.dbf", &dbf3);
    assert!(matches!(
        read_shapefile(dir.path().join("o.shp")),
        Err(DataError::InvalidShapefile(_))
    ));

    // n) DBF 头部不足 32 字节 → 忽略属性并记录通知，几何仍可读
    let dir = TempDir::new("short-dbf");
    dir.write("p.shp", &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]));
    dir.write("p.dbf", b"tiny");
    let layer = read_shapefile(dir.path().join("p.shp")).unwrap();
    assert_eq!(layer.len(), 3);
    assert_eq!(layer.schema().fields().len(), 0);
    assert_eq!(layer.notices_of(LossKind::TruncatedDbfHeader).count(), 1);
}

#[test]
fn shp_geometry_repair_cases() {
    let fields = vec![spec("ID", b'N', 5, 0)];
    let one_record = dbf_bytes(&fields, &[active(&[pad_left("1", 5)])], 0);

    // a) 未闭合环 → 自动闭合 + GeometryRepair
    let dir = TempDir::new("unclosed-ring");
    let ring = vec![(0.0, 0.0), (0.0, 10.0), (10.0, 10.0), (10.0, 0.0)];
    dir.write(
        "a.shp",
        &shp_bytes(5, &[shape_polygon(&[ring])], [0.0, 0.0, 10.0, 10.0]),
    );
    dir.write("a.dbf", &one_record);
    let layer = read_shapefile(dir.path().join("a.shp")).unwrap();
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert_eq!(polygon.exterior.coords[0], polygon.exterior.coords[4]);
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    assert_eq!(layer.notices_of(LossKind::GeometryRepair).count(), 1);

    // b) 所有环均为逆时针 → 全部按外环处理 + GeometryRepair
    let dir = TempDir::new("all-ccw");
    let ccw1 = vec![
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ];
    let ccw2 = vec![
        (20.0, 20.0),
        (30.0, 20.0),
        (30.0, 30.0),
        (20.0, 30.0),
        (20.0, 20.0),
    ];
    dir.write(
        "b.shp",
        &shp_bytes(5, &[shape_polygon(&[ccw1, ccw2])], [0.0, 0.0, 30.0, 30.0]),
    );
    dir.write("b.dbf", &one_record);
    let layer = read_shapefile(dir.path().join("b.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPolygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 2);
            assert!(
                multi
                    .polygons
                    .iter()
                    .all(|polygon| polygon.interiors.is_empty())
            );
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    assert_eq!(layer.notices_of(LossKind::GeometryRepair).count(), 1);

    // c) 洞环落在所有外环之外 → 独立外环 + GeometryRepair
    let dir = TempDir::new("orphan-hole");
    let outer = vec![
        (0.0, 0.0),
        (0.0, 10.0),
        (10.0, 10.0),
        (10.0, 0.0),
        (0.0, 0.0),
    ];
    let hole = vec![
        (20.0, 20.0),
        (24.0, 20.0),
        (24.0, 24.0),
        (20.0, 24.0),
        (20.0, 20.0),
    ];
    dir.write(
        "c.shp",
        &shp_bytes(5, &[shape_polygon(&[outer, hole])], [0.0, 0.0, 24.0, 24.0]),
    );
    dir.write("c.dbf", &one_record);
    let layer = read_shapefile(dir.path().join("c.shp")).unwrap();
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPolygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 2);
            assert!(
                multi
                    .polygons
                    .iter()
                    .all(|polygon| polygon.interiors.is_empty())
            );
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    let repair = layer.notices_of(LossKind::GeometryRepair).next().unwrap();
    assert!(repair.message.contains("洞环"));

    // d) 分片偏移非法（parts [3, 1]）→ 裁剪修复
    let dir = TempDir::new("bad-parts");
    let points = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (3.0, 0.0), (4.0, 0.0)];
    let mut content = Vec::new();
    push_i32_le(&mut content, 3);
    for value in points_bbox(&points) {
        push_f64_le(&mut content, value);
    }
    push_i32_le(&mut content, 2);
    push_i32_le(&mut content, points.len() as i32);
    push_i32_le(&mut content, 3);
    push_i32_le(&mut content, 1);
    for (x, y) in points {
        push_f64_le(&mut content, x);
        push_f64_le(&mut content, y);
    }
    dir.write("d.shp", &shp_bytes(3, &[content], [0.0, 0.0, 4.0, 0.0]));
    dir.write("d.dbf", &one_record);
    let layer = read_shapefile(dir.path().join("d.shp")).unwrap();
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => {
            assert_eq!(multi.lines.len(), 2);
            assert_eq!(multi.lines[0].coords.len(), 3);
            assert_eq!(multi.lines[1].coords.len(), 2);
        }
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    assert_eq!(layer.notices_of(LossKind::GeometryRepair).count(), 1);

    // e) 几何含非有限坐标 → InvalidGeometry + 几何置空
    let dir = TempDir::new("non-finite-line");
    let content = shape_polyline(&[vec![(0.0, 0.0), (f64::INFINITY, 1.0)]]);
    dir.write("e.shp", &shp_bytes(3, &[content], [0.0; 4]));
    dir.write("e.dbf", &one_record);
    let layer = read_shapefile(dir.path().join("e.shp")).unwrap();
    assert_eq!(layer.collection().row(0).unwrap().geometry(), None);
    assert_eq!(layer.notices_of(LossKind::InvalidGeometry).count(), 1);

    // f) 字段名冲突/重复/为空 → 重命名并记录通知
    let dir = TempDir::new("field-names");
    let weird_fields = vec![
        spec("geometry", b'C', 4, 0),
        spec("DUP", b'C', 4, 0),
        spec("DUP", b'C', 4, 0),
        spec("", b'C', 4, 0),
    ];
    let record = active(&[
        pad_right(b"aaaa", 4),
        pad_right(b"bbbb", 4),
        pad_right(b"cccc", 4),
        pad_right(b"dddd", 4),
    ]);
    dir.write(
        "f.shp",
        &shp_bytes(1, &[shape_point(0.0, 0.0)], [0.0, 0.0, 0.0, 0.0]),
    );
    dir.write("f.dbf", &dbf_bytes(&weird_fields, &[record], 0));
    let layer = read_shapefile(dir.path().join("f.shp")).unwrap();
    let names: Vec<&str> = layer
        .schema()
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(names, vec!["geometry_1", "DUP", "DUP_2", "field_3"]);
    assert_eq!(
        attr(&layer, 0, "geometry_1"),
        Scalar::Utf8("aaaa".to_string())
    );
    assert_eq!(attr(&layer, 0, "DUP_2"), Scalar::Utf8("cccc".to_string()));
    assert_eq!(attr(&layer, 0, "field_3"), Scalar::Utf8("dddd".to_string()));
    assert_eq!(layer.notices_of(LossKind::RenamedField).count(), 2);
    assert_eq!(layer.notices_of(LossKind::DuplicateFieldName).count(), 1);
}

#[test]
fn shp_dbf_values_and_header_errors() {
    let fields = vec![
        spec("TXT", b'C', 4, 0),
        spec("NUM", b'N', 4, 0),
        spec("FLAG", b'L', 1, 0),
        spec("DAY", b'D', 8, 0),
        spec("VAL", b'F', 5, 1),
        spec("MEMO", b'M', 10, 0),
    ];
    let record = active(&[
        pad_right(b"", 4),
        pad_right(b"", 4),
        pad_right(b" ", 1),
        pad_right(b"00000000", 8),
        pad_right(b"abc", 5),
        pad_right(b"memo1", 10),
    ]);
    let bytes = dbf_bytes(&fields, &[record], 0);
    let table = parse_dbf(&bytes, None, None).unwrap();
    assert_eq!(table.records.len(), 1);
    assert_eq!(table.active_count(), 1);
    assert_eq!(table.deleted_count(), 0);
    let values = &table.records[0].values;
    assert_eq!(values[0], Scalar::Utf8(String::new()));
    assert_eq!(values[1], Scalar::Null);
    assert_eq!(values[2], Scalar::Null);
    assert_eq!(values[3], Scalar::Null);
    assert_eq!(values[4], Scalar::Null);
    assert_eq!(values[5], Scalar::Utf8("memo1".to_string()));
    assert_eq!(
        table
            .notices
            .iter()
            .filter(|n| n.kind == LossKind::InvalidFieldValue)
            .count(),
        1
    );
    assert_eq!(
        table
            .notices
            .iter()
            .filter(|n| n.kind == LossKind::UnsupportedFieldType)
            .count(),
        1
    );
    // 字段类型映射
    let types: Vec<FieldType> = table.fields.iter().map(|f| f.data_type()).collect();
    assert_eq!(
        types,
        vec![
            FieldType::Utf8,
            FieldType::Int64,
            FieldType::Bool,
            FieldType::Utf8,
            FieldType::Float64,
            FieldType::Utf8,
        ]
    );
    assert!(!table.fields[5].is_supported());
    assert_eq!(table.fields[0].type_char(), 'C');

    // 头部不足 32 字节
    assert!(matches!(
        parse_dbf(b"short", None, None),
        Err(DataError::InvalidShapefile(_))
    ));
}

#[tokio::test]
async fn shp_provider_scan_pushdown() {
    let dir = TempDir::new("provider");
    write_point_fixture(&dir, "cities");
    let path = dir.path().join("cities.shp");
    let provider = ShapefileProvider::open(&path).unwrap();
    assert_eq!(provider.source(), path.as_path());
    assert_eq!(provider.schema().fields().len(), 7);
    assert_eq!(provider.crs(), Some("EPSG:4326"));
    assert_eq!(provider.row_count(), Some(4));
    assert!(provider.encoding().is_some());
    assert_eq!(
        provider.extent(),
        Some(Extent::new(113.26, 22.54, 121.47, 39.9).unwrap())
    );
    assert!(
        provider
            .loss_notices()
            .iter()
            .any(|notice| notice.kind == LossKind::InvalidDate)
    );

    // 全量扫描
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.len(), 4);

    // 下推：bbox + 谓词 + 字段裁剪 + limit
    let bbox = Extent::new(112.0, 22.0, 115.0, 24.0).unwrap();
    let filter = ScanFilter::new()
        .with_bbox(bbox)
        .with_predicate(Predicate::ge("POP", Scalar::Int64(1800)))
        .with_fields(["NAME", "POP"])
        .with_limit(1);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.len(), 1);
    let collection = batch.collection();
    assert_eq!(
        collection
            .schema()
            .fields()
            .iter()
            .map(|field| field.name())
            .collect::<Vec<_>>(),
        vec!["NAME", "POP"]
    );
    assert_eq!(
        collection.row(0).unwrap().get("NAME"),
        Some(Scalar::Utf8("gamma".to_string()))
    );
    assert_eq!(collection.crs(), Some("EPSG:4326"));
    assert_eq!(collection.fid(0), Some(2));

    // 取消响应
    let cancel = CancellationToken::new();
    cancel.cancel();
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_cancel(cancel))).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap_err(), &DataError::Cancelled);

    // 非法过滤条件
    let filter = ScanFilter::new().with_fields(["MISSING"]);
    let items = drain(provider.scan(ScanRequest::new(filter))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(_)
    ));
}

#[tokio::test]
async fn shp_base_path_and_sidecar_discovery() {
    let dir = TempDir::new("discovery");
    let records = point_records(&[(1.0, 2.0), (3.0, 4.0)]);
    let dbf = dbf_bytes(
        &[spec("NAME", b'C', 8, 0)],
        &[
            active(&[pad_right(b"first", 8)]),
            active(&[pad_right(b"second", 8)]),
        ],
        0,
    );
    dir.write("ROADS.SHP", &shp_bytes(1, &records, [1.0, 2.0, 3.0, 4.0]));
    dir.write("ROADS.DBF", &dbf);
    dir.write("ROADS.SHX", &shx_bytes(&records));
    dir.write("ROADS.PRJ", WGS84_PRJ.as_bytes());
    dir.write("ROADS.CPG", b"UTF-8");

    // 省略扩展名的基础路径
    let layer = read_shapefile(dir.path().join("ROADS")).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(attr(&layer, 1, "NAME"), Scalar::Utf8("second".to_string()));
    assert_eq!(layer.crs_string(), Some("EPSG:4326"));

    // 通过 .dbf 路径打开
    let layer = read_shapefile(dir.path().join("ROADS.DBF")).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(point_at(&layer, 0), Point::new(1.0, 2.0));

    // 小写路径（大小写不敏感匹配）
    let layer = read_shapefile(dir.path().join("roads.shp")).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Utf8,
            source: EncodingSource::Cpg
        })
    );

    // 提供者也可用基础路径打开
    let provider = ShapefileProvider::open(dir.path().join("ROADS")).unwrap();
    assert_eq!(provider.row_count(), Some(2));
}

async fn next_item(stream: &mut BoxStream<Result<FeatureBatch>>) -> Option<Result<FeatureBatch>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn drain(mut stream: BoxStream<Result<FeatureBatch>>) -> Vec<Result<FeatureBatch>> {
    let mut items = Vec::new();
    while let Some(item) = next_item(&mut stream).await {
        items.push(item);
    }
    items
}
