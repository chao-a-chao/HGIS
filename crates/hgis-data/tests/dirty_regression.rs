//! 脏数据回归集（T0062）：通过公开 API 读取程序化生成的脏 Shapefile，
//! 断言“可读不 panic”且 loss notice 的类型与数量符合既定口径。
//!
//! 所有样例均在测试运行时写入临时目录、测试结束自动清理；数据全部自造，
//! 不依赖仓库内二进制夹具，也不依赖系统 locale。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use hgis_data::Scalar;
use hgis_data::shp::{
    DbfEncoding, EncodingSource, LossKind, LossNotice, ShapeType, ShapefileLayer, TextEncoding,
    read_shapefile,
};
use hgis_geom::{Coord, GeoArrowType, Geometry, Point};

// ---------------------------------------------------------------------------
// 临时目录与断言工具
// ---------------------------------------------------------------------------

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "hgis-dirty-{}-{tag}-{id}",
            std::process::id()
        ));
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

fn attr(layer: &ShapefileLayer, row: usize, name: &str) -> Scalar {
    layer.collection().row(row).unwrap().get(name).unwrap()
}

/// 断言通知总数与每个类别的条数都精确匹配（防止多出未预期的通知）。
fn assert_losses(layer: &ShapefileLayer, expected: &[(LossKind, usize)]) {
    let expected_total: usize = expected.iter().map(|(_, count)| count).sum();
    assert_eq!(
        layer.loss_notices().len(),
        expected_total,
        "损失通知总数不符：{:#?}",
        layer.loss_notices()
    );
    for &(kind, count) in expected {
        assert_eq!(
            layer.notices_of(kind).count(),
            count,
            "{kind:?} 数量不符：{:#?}",
            layer.loss_notices()
        );
    }
}

fn single_notice(layer: &ShapefileLayer, kind: LossKind) -> &LossNotice {
    let mut iter = layer.notices_of(kind);
    let notice = iter
        .next()
        .unwrap_or_else(|| panic!("缺少 {kind:?} 通知：{:#?}", layer.loss_notices()));
    assert!(
        iter.next().is_none(),
        "{kind:?} 应恰好一条：{:#?}",
        layer.loss_notices()
    );
    notice
}

// ---------------------------------------------------------------------------
// 二进制样例生成（自造数据）
// ---------------------------------------------------------------------------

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

fn shape_null() -> Vec<u8> {
    let mut out = Vec::new();
    push_i32_le(&mut out, 0);
    out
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
    let z_max = z_values
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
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
    let m_max = m_values
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    push_f64_le(out, m_min);
    push_f64_le(out, m_max);
    for value in m_values {
        push_f64_le(out, *value);
    }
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

fn shape_polyline_m(parts: &[Vec<(f64, f64)>], m_values: &[f64]) -> Vec<u8> {
    let mut out = poly_content(23, parts);
    append_m(&mut out, m_values);
    out
}

fn shape_polygon_z(
    rings: &[Vec<(f64, f64)>],
    z_values: &[f64],
    m_values: Option<&[f64]>,
) -> Vec<u8> {
    let mut out = poly_content(15, rings);
    append_z(&mut out, z_values, m_values);
    out
}

fn shape_polygon_m(rings: &[Vec<(f64, f64)>], m_values: &[f64]) -> Vec<u8> {
    let mut out = poly_content(25, rings);
    append_m(&mut out, m_values);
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
        out[16 + base] = field.length;
        out[17 + base] = field.decimals;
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

fn id_dbf(count: usize) -> Vec<u8> {
    let fields = [spec("ID", b'N', 5, 0)];
    let records: Vec<Vec<u8>> = (1..=count)
        .map(|id| active(&[pad_left(&id.to_string(), 5)]))
        .collect();
    dbf_bytes(&fields, &records, 0)
}

/// 写入完整的一组伴随文件（.shp/.dbf/.shx/.prj，可选 .cpg），返回 .shp 路径。
fn write_layer(
    dir: &TempDir,
    stem: &str,
    shape_type: i32,
    records: &[Vec<u8>],
    header_bbox: [f64; 4],
    dbf: &[u8],
    cpg: Option<&[u8]>,
) -> PathBuf {
    dir.write(
        &format!("{stem}.shp"),
        &shp_bytes(shape_type, records, header_bbox),
    );
    dir.write(&format!("{stem}.dbf"), dbf);
    dir.write(&format!("{stem}.shx"), &shx_bytes(records));
    dir.write(&format!("{stem}.prj"), WGS84_PRJ.as_bytes());
    if let Some(cpg) = cpg {
        dir.write(&format!("{stem}.cpg"), cpg);
    }
    dir.path().join(format!("{stem}.shp"))
}

// ---------------------------------------------------------------------------
// 1. GBK 字段：中文、非法字节、截断字段
// ---------------------------------------------------------------------------

#[test]
fn dirty_gbk_fields_keep_chinese_and_replace_invalid_bytes() {
    let dir = TempDir::new("gbk-invalid");
    let fields = vec![spec("NAME", b'C', 12, 0), spec("NOTE", b'C', 8, 0)];
    let dbf_records = vec![
        active(&[
            pad_right(&gbk("北京市"), 12),
            pad_right(&gbk("东城区"), 8),
        ]),
        active(&[pad_right(&gbk("上海市"), 12), pad_right(&[0xFF, b'X'], 8)]),
    ];
    let dbf = dbf_bytes(&fields, &dbf_records, 0);
    let geom = vec![shape_point(1.0, 2.0), shape_point(3.0, 4.0)];
    let path = write_layer(
        &dir,
        "gbk_invalid",
        1,
        &geom,
        points_bbox(&[(1.0, 2.0), (3.0, 4.0)]),
        &dbf,
        Some(b"GBK".as_slice()),
    );

    let layer = read_shapefile(&path).expect("含非法 GBK 字节的 Shapefile 应可读");
    assert_eq!(layer.len(), 2);
    assert!(
        layer.collection().row(0).unwrap().geometry().is_some(),
        "有效记录几何应保留"
    );
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::Cpg,
        })
    );
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));
    assert_eq!(attr(&layer, 0, "NOTE"), Scalar::Utf8("东城区".to_string()));
    assert_eq!(attr(&layer, 1, "NAME"), Scalar::Utf8("上海市".to_string()));

    let note = match attr(&layer, 1, "NOTE") {
        Scalar::Utf8(text) => text,
        other => panic!("期望 NOTE 为 Utf8，实际 {other:?}"),
    };
    assert!(
        note.contains('\u{fffd}'),
        "非法 GBK 字节应替换为 U+FFFD：{note:?}"
    );
    assert!(note.contains('X'), "后续 ASCII 字节应保留：{note:?}");

    assert_losses(&layer, &[(LossKind::EncodingLoss, 1)]);
    let notice = single_notice(&layer, LossKind::EncodingLoss);
    assert_eq!(notice.record, Some(1));
    assert_eq!(notice.field.as_deref(), Some("NOTE"));
    assert!(notice.message.contains("NOTE"));
}

#[test]
fn dirty_gbk_truncated_dbf_field_becomes_null() {
    let dir = TempDir::new("gbk-truncated-field");
    let fields = vec![spec("NAME", b'C', 6, 0), spec("NOTE", b'C', 6, 0)];
    let mut dbf = dbf_bytes(&fields, &[], 0);
    // 头部声明记录长度为 1+6（只够 NAME），但字段描述要求 1+6+6。
    dbf[4..8].copy_from_slice(&1u32.to_le_bytes());
    dbf[10..12].copy_from_slice(&7u16.to_le_bytes());
    dbf.push(b' ');
    dbf.extend_from_slice(&gbk("北京市"));

    let geom = vec![shape_point(0.0, 0.0)];
    let path = write_layer(&dir, "gbk_short", 1, &geom, [0.0; 4], &dbf, Some(b"GBK".as_slice()));

    let layer = read_shapefile(&path).expect("字段被截断的 GBK DBF 应可读");
    assert_eq!(layer.len(), 1);
    assert!(layer.collection().row(0).unwrap().geometry().is_some());
    assert_eq!(attr(&layer, 0, "NAME"), Scalar::Utf8("北京市".to_string()));
    assert_eq!(attr(&layer, 0, "NOTE"), Scalar::Null);
    assert_eq!(
        layer.encoding(),
        Some(DbfEncoding {
            encoding: TextEncoding::Gbk,
            source: EncodingSource::Cpg,
        })
    );

    assert_losses(
        &layer,
        &[
            (LossKind::InvalidHeader, 1),
            (LossKind::TruncatedDbfRecord, 1),
        ],
    );
    let header = single_notice(&layer, LossKind::InvalidHeader);
    assert_eq!(header.record, None);
    assert_eq!(header.field, None);
    assert!(header.message.contains("记录长度"));
    let truncated = single_notice(&layer, LossKind::TruncatedDbfRecord);
    assert_eq!(truncated.record, Some(0));
    assert_eq!(truncated.field.as_deref(), Some("NOTE"));
    assert!(truncated.message.contains("NOTE"));
}

// ---------------------------------------------------------------------------
// 2. Z / M：降级二维并产生 DroppedZM
// ---------------------------------------------------------------------------

#[test]
fn dirty_zm_point_polyline_polygon_are_downgraded_to_2d() {
    let dir = TempDir::new("zm");

    // PointZ + PointM：坐标只保留 XY，同一图层汇总一条 DroppedZM。
    let point_records = vec![
        shape_point_z(1.0, 2.0, 3.0, Some(4.0)),
        shape_point_m(5.0, 6.0, 7.0),
    ];
    let path = write_layer(
        &dir,
        "points_zm",
        11,
        &point_records,
        points_bbox(&[(1.0, 2.0), (5.0, 6.0)]),
        &id_dbf(2),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("PointZ/PointM 图层应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.shape_type(), ShapeType::PointZ);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Point);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Point(point) => assert_eq!(point, Point::new(1.0, 2.0)),
        other => panic!("期望 Point，实际 {other:?}"),
    }
    match layer.collection().row(1).unwrap().geometry().unwrap() {
        Geometry::Point(point) => assert_eq!(point, Point::new(5.0, 6.0)),
        other => panic!("期望 Point，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::DroppedZM, 1)]);
    let notice = single_notice(&layer, LossKind::DroppedZM);
    assert_eq!(notice.record, None);
    assert_eq!(notice.field, None);
    assert!(notice.message.contains("2 条记录"), "{}", notice.message);

    // PolyLineZ（带 M 段）+ PolyLineM。
    let line_a = vec![(0.0, 0.0), (1.0, 2.0), (2.0, 0.0)];
    let line_b = vec![(3.0, 0.0), (4.0, 1.0)];
    let line_records = vec![
        shape_polyline_z(
            std::slice::from_ref(&line_a),
            &[10.0, 20.0, 30.0],
            Some(&[1.0, 2.0, 3.0]),
        ),
        shape_polyline_m(std::slice::from_ref(&line_b), &[5.0, 6.0]),
    ];
    let path = write_layer(
        &dir,
        "lines_zm",
        13,
        &line_records,
        points_bbox(&[(0.0, 0.0), (4.0, 2.0)]),
        &id_dbf(2),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("PolyLineZ/PolyLineM 图层应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.shape_type(), ShapeType::PolyLineZ);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::LineString);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::LineString(line) => {
            assert_eq!(line.coords.len(), 3);
            assert_eq!(line.coords[1], Coord::new(1.0, 2.0));
        }
        other => panic!("期望 LineString，实际 {other:?}"),
    }
    match layer.collection().row(1).unwrap().geometry().unwrap() {
        Geometry::LineString(line) => {
            assert_eq!(line.coords.len(), 2);
            assert_eq!(line.coords[1], Coord::new(4.0, 1.0));
        }
        other => panic!("期望 LineString，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::DroppedZM, 1)]);
    let notice = single_notice(&layer, LossKind::DroppedZM);
    assert!(notice.message.contains("2 条记录"), "{}", notice.message);

    // PolygonZ + PolygonM（两个简单顺时针外环，不触发几何修复）。
    let ring_a = vec![
        (0.0, 0.0),
        (0.0, 4.0),
        (4.0, 4.0),
        (4.0, 0.0),
        (0.0, 0.0),
    ];
    let ring_b = vec![
        (10.0, 10.0),
        (10.0, 14.0),
        (14.0, 14.0),
        (14.0, 10.0),
        (10.0, 10.0),
    ];
    let polygon_records = vec![
        shape_polygon_z(
            std::slice::from_ref(&ring_a),
            &[0.0, 1.0, 2.0, 3.0, 4.0],
            None,
        ),
        shape_polygon_m(std::slice::from_ref(&ring_b), &[5.0, 6.0, 7.0, 8.0, 9.0]),
    ];
    let path = write_layer(
        &dir,
        "polygons_zm",
        15,
        &polygon_records,
        points_bbox(&[(0.0, 0.0), (14.0, 14.0)]),
        &id_dbf(2),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("PolygonZ/PolygonM 图层应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.shape_type(), ShapeType::PolygonZ);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Polygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert!(polygon.interiors.is_empty());
            assert_eq!(polygon.exterior.coords[0], Coord::new(0.0, 0.0));
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    match layer.collection().row(1).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords[0], Coord::new(10.0, 10.0));
            assert!(polygon.interiors.is_empty());
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::DroppedZM, 1)]);
    let notice = single_notice(&layer, LossKind::DroppedZM);
    assert!(notice.message.contains("2 条记录"), "{}", notice.message);
}

// ---------------------------------------------------------------------------
// 3. 几何修复：自相交、未闭合环、孤立洞环、分片偏移
// ---------------------------------------------------------------------------

#[test]
fn dirty_self_intersecting_polygon_is_readable_with_repair_notice() {
    let dir = TempDir::new("self-intersect");
    // 蝴蝶结：两条非相邻边在 (5, 5) 相交。
    let bowtie = vec![
        (0.0, 0.0),
        (0.0, 10.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 0.0),
    ];
    let path = write_layer(
        &dir,
        "bowtie",
        5,
        &[shape_polygon(&[bowtie])],
        [0.0, 0.0, 10.0, 10.0],
        &id_dbf(1),
        Some(b"UTF-8".as_slice()),
    );

    let layer = read_shapefile(&path).expect("自相交面应可读");
    assert_eq!(layer.len(), 1);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert_eq!(polygon.exterior.coords[0], polygon.exterior.coords[4]);
        }
        other => panic!("期望保留可读的 Polygon，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::GeometryRepair, 1)]);
    let notice = single_notice(&layer, LossKind::GeometryRepair);
    assert_eq!(notice.record, Some(0));
    assert_eq!(notice.field, None);
    assert!(notice.message.contains("自相交"), "{}", notice.message);
}

#[test]
fn dirty_unclosed_and_orphan_hole_rings_are_repaired() {
    let dir = TempDir::new("ring-repair");

    // 未闭合环：自动补首点。
    let unclosed = vec![(0.0, 0.0), (0.0, 10.0), (10.0, 10.0), (10.0, 0.0)];
    let path = write_layer(
        &dir,
        "unclosed",
        5,
        &[shape_polygon(&[unclosed])],
        [0.0, 0.0, 10.0, 10.0],
        &id_dbf(1),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("未闭合环应可读");
    assert_eq!(layer.len(), 1);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert_eq!(polygon.exterior.coords[0], polygon.exterior.coords[4]);
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::GeometryRepair, 1)]);
    let notice = single_notice(&layer, LossKind::GeometryRepair);
    assert_eq!(notice.record, Some(0));
    assert!(notice.message.contains("未闭合"), "{}", notice.message);

    // 孤立洞环：顺时针外环 + 落在外环之外的逆时针“洞环” → 两个独立外环。
    let outer = vec![
        (0.0, 0.0),
        (0.0, 10.0),
        (10.0, 10.0),
        (10.0, 0.0),
        (0.0, 0.0),
    ];
    let orphan_hole = vec![
        (20.0, 20.0),
        (24.0, 20.0),
        (24.0, 24.0),
        (20.0, 24.0),
        (20.0, 20.0),
    ];
    let path = write_layer(
        &dir,
        "orphan",
        5,
        &[shape_polygon(&[outer, orphan_hole])],
        [0.0, 0.0, 24.0, 24.0],
        &id_dbf(1),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("孤立洞环应可读");
    assert_eq!(layer.len(), 1);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiPolygon);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 2);
            assert!(
                multi
                    .polygons
                    .iter()
                    .all(|polygon| polygon.interiors.is_empty()),
                "孤立洞环应提升为独立外环，而不是留在 interiors"
            );
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::GeometryRepair, 1)]);
    let notice = single_notice(&layer, LossKind::GeometryRepair);
    assert_eq!(notice.record, Some(0));
    assert!(notice.message.contains("洞环"), "{}", notice.message);
}

#[test]
fn dirty_bad_polyline_parts_offsets_are_repaired() {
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
    let path = write_layer(
        &dir,
        "bad_parts",
        3,
        &[content],
        [0.0, 0.0, 4.0, 0.0],
        &id_dbf(1),
        Some(b"UTF-8".as_slice()),
    );

    let layer = read_shapefile(&path).expect("分片偏移非法的折线应可读");
    assert_eq!(layer.len(), 1);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::MultiLineString);
    match layer.collection().row(0).unwrap().geometry().unwrap() {
        Geometry::MultiLineString(multi) => {
            assert_eq!(multi.lines.len(), 2);
            assert_eq!(multi.lines[0].coords.len(), 3);
            assert_eq!(multi.lines[1].coords.len(), 2);
        }
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    assert_losses(&layer, &[(LossKind::GeometryRepair, 1)]);
    let notice = single_notice(&layer, LossKind::GeometryRepair);
    assert_eq!(notice.record, Some(0));
    assert!(notice.message.contains("分片偏移"), "{}", notice.message);
}

// ---------------------------------------------------------------------------
// 4. 空几何 / Null shape / 空图层
// ---------------------------------------------------------------------------

#[test]
fn dirty_empty_geometry_null_shape_and_empty_layer_are_readable() {
    let dir = TempDir::new("empty");

    // 有效点 + Null shape 混合：Null 记录几何为 None，其余行/属性保持。
    let fields = [spec("NAME", b'C', 8, 0)];
    let dbf = dbf_bytes(
        &fields,
        &[
            active(&[pad_right(b"alpha", 8)]),
            active(&[pad_right(b"null", 8)]),
            active(&[pad_right(b"omega", 8)]),
        ],
        0,
    );
    let records = vec![shape_point(1.0, 2.0), shape_null(), shape_point(3.0, 4.0)];
    let path = write_layer(
        &dir,
        "mixed_null",
        1,
        &records,
        [1.0, 2.0, 3.0, 4.0],
        &dbf,
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("含 Null shape 的图层应可读");
    assert_eq!(layer.len(), 3);
    assert!(layer.collection().row(0).unwrap().geometry().is_some());
    assert_eq!(layer.collection().row(1).unwrap().geometry(), None);
    assert!(layer.collection().row(2).unwrap().geometry().is_some());
    assert_eq!(attr(&layer, 1, "NAME"), Scalar::Utf8("null".to_string()));
    assert!(!layer.has_losses(), "Null shape 不应产生通知");

    // 只有 Null shape 的图层：几何类型按 Point 兜底，仍然可读。
    let path = write_layer(
        &dir,
        "all_null",
        0,
        &[shape_null(), shape_null()],
        [0.0; 4],
        &id_dbf(2),
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("全 Null shape 图层应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.shape_type(), ShapeType::Null);
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Point);
    assert!(
        (0..2).all(|row| layer.collection().row(row).unwrap().geometry().is_none()),
        "全部 Null shape 的几何均应为空"
    );
    assert!(!layer.has_losses(), "全 Null shape 图层不应产生通知");

    // 空图层：0 条 SHP 记录 + 0 条 DBF 记录，只有完整头部。
    let empty_dbf = dbf_bytes(&[spec("ID", b'N', 5, 0)], &[], 0);
    let path = write_layer(
        &dir,
        "empty_layer",
        5,
        &[],
        [0.0; 4],
        &empty_dbf,
        Some(b"UTF-8".as_slice()),
    );
    let layer = read_shapefile(&path).expect("空图层应可读");
    assert!(layer.is_empty());
    assert_eq!(layer.len(), 0);
    assert!(layer.schema().fields().iter().any(|field| field.name() == "ID"));
    assert_eq!(layer.schema().geometry_type(), GeoArrowType::Polygon);
    assert_eq!(layer.extent(), None);
    assert_eq!(layer.shape_type(), ShapeType::Polygon);
    assert_eq!(layer.shx_entries().map(|entries| entries.len()), Some(0));
    assert!(!layer.has_losses(), "完整空图层不应产生通知");
}

// ---------------------------------------------------------------------------
// 5. 断线：SHP / DBF / SHX 截断、记录头非法、长度异常、缺件
// ---------------------------------------------------------------------------

#[test]
fn dirty_shp_tail_truncation_keeps_prior_records_and_nulls_last_geometry() {
    let dir = TempDir::new("shp-truncated");
    let records = vec![
        shape_point(0.0, 0.0),
        shape_point(10.0, 10.0),
        shape_point(20.0, 20.0),
    ];
    let mut shp = shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]);
    shp.truncate(shp.len() - 10); // 最后一条记录内容只剩 10 字节

    dir.write("shp_short.shp", &shp);
    dir.write("shp_short.dbf", &id_dbf(3));
    dir.write("shp_short.shx", &shx_bytes(&records));
    dir.write("shp_short.prj", WGS84_PRJ.as_bytes());
    dir.write("shp_short.cpg", b"UTF-8");

    let layer = read_shapefile(dir.path().join("shp_short.shp")).expect("截断的 SHP 应可读");
    assert_eq!(layer.len(), 3);
    assert!(
        layer.collection().row(0).unwrap().geometry().is_some(),
        "第 1 条记录几何应保留"
    );
    assert!(
        layer.collection().row(1).unwrap().geometry().is_some(),
        "第 2 条记录几何应保留"
    );
    assert_eq!(
        layer.collection().row(2).unwrap().geometry(),
        None,
        "被截断的第 3 条记录几何应置空"
    );
    assert_eq!(attr(&layer, 2, "ID"), Scalar::Int64(3));
    // 尾部截断同时导致实际文件长度小于头部声明长度。
    assert_losses(
        &layer,
        &[
            (LossKind::TruncatedRecord, 1),
            (LossKind::FileLengthMismatch, 1),
        ],
    );
    let notice = single_notice(&layer, LossKind::TruncatedRecord);
    assert_eq!(notice.record, Some(2));
    assert_eq!(notice.field, None);
    assert!(notice.message.contains("20"), "{}", notice.message);
}

#[test]
fn dirty_shp_invalid_record_header_and_bad_declared_length() {
    let dir = TempDir::new("bad-record-header");
    let records = vec![shape_point(1.0, 2.0), shape_point(3.0, 4.0)];
    let mut shp = shp_bytes(1, &records[..1], [1.0, 2.0, 1.0, 2.0]);
    // 追加一条内容长度为 0 的非法记录头；DBF 仍声明 2 条记录。
    shp.extend_from_slice(&2i32.to_be_bytes());
    shp.extend_from_slice(&0i32.to_be_bytes());
    dir.write("bad_header.shp", &shp);
    dir.write("bad_header.dbf", &id_dbf(2));
    // SHX 只登记实际解析出的第一条记录，避免额外触发 ShxMismatch。
    dir.write("bad_header.shx", &shx_bytes(&records[..1]));
    dir.write("bad_header.prj", WGS84_PRJ.as_bytes());
    dir.write("bad_header.cpg", b"UTF-8");

    let layer =
        read_shapefile(dir.path().join("bad_header.shp")).expect("记录头非法的 SHP 应可读");
    assert_eq!(layer.len(), 2);
    assert!(layer.collection().row(0).unwrap().geometry().is_some());
    assert_eq!(layer.collection().row(1).unwrap().geometry(), None);
    assert_eq!(attr(&layer, 1, "ID"), Scalar::Int64(2));
    assert_losses(
        &layer,
        &[
            (LossKind::FileLengthMismatch, 1),
            (LossKind::InvalidRecordHeader, 1),
            (LossKind::RecordCountMismatch, 1),
        ],
    );
    let header = single_notice(&layer, LossKind::InvalidRecordHeader);
    assert_eq!(header.record, Some(1));
    assert_eq!(header.field, None);
    let mismatch = single_notice(&layer, LossKind::RecordCountMismatch);
    assert_eq!(mismatch.record, None);
    assert!(mismatch.message.contains('1') && mismatch.message.contains('2'));

    // 文件头声明的长度与实际长度不一致：记录仍全部可读。
    let dir = TempDir::new("bad-file-length");
    let records = vec![shape_point(0.0, 0.0), shape_point(1.0, 1.0)];
    let mut shp = shp_bytes(1, &records, [0.0, 0.0, 1.0, 1.0]);
    let declared_words = (shp.len() / 2) as i32 + 50;
    shp[24..28].copy_from_slice(&declared_words.to_be_bytes());
    dir.write("bad_length.shp", &shp);
    dir.write("bad_length.dbf", &id_dbf(2));
    dir.write("bad_length.shx", &shx_bytes(&records));
    dir.write("bad_length.prj", WGS84_PRJ.as_bytes());
    dir.write("bad_length.cpg", b"UTF-8");

    let layer =
        read_shapefile(dir.path().join("bad_length.shp")).expect("文件长度声明异常的 SHP 应可读");
    assert_eq!(layer.len(), 2);
    assert!(
        (0..2).all(|row| layer.collection().row(row).unwrap().geometry().is_some()),
        "长度声明错误不应丢失可见记录"
    );
    assert_losses(&layer, &[(LossKind::FileLengthMismatch, 1)]);
    let notice = single_notice(&layer, LossKind::FileLengthMismatch);
    assert_eq!(notice.record, None);
    assert!(notice.message.contains("声明文件长度"), "{}", notice.message);
}

#[test]
fn dirty_dbf_and_shx_tail_truncation_are_reported() {
    let dir = TempDir::new("dbf-shx-truncated");
    let points = [(0.0, 0.0), (10.0, 10.0), (20.0, 20.0)];
    let records: Vec<Vec<u8>> = points.iter().map(|&(x, y)| shape_point(x, y)).collect();

    // DBF 尾部截断：只读取完整记录，SHP 多出的记录属性为空。
    let mut dbf = id_dbf(3);
    dbf.truncate(dbf.len() - 3);
    dir.write(
        "dbf_short.shp",
        &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]),
    );
    dir.write("dbf_short.dbf", &dbf);
    dir.write("dbf_short.shx", &shx_bytes(&records));
    dir.write("dbf_short.prj", WGS84_PRJ.as_bytes());
    dir.write("dbf_short.cpg", b"UTF-8");

    let layer =
        read_shapefile(dir.path().join("dbf_short.shp")).expect("截断的 DBF 应可读");
    assert_eq!(layer.len(), 3);
    assert_eq!(attr(&layer, 0, "ID"), Scalar::Int64(1));
    assert_eq!(attr(&layer, 1, "ID"), Scalar::Int64(2));
    assert_eq!(attr(&layer, 2, "ID"), Scalar::Null);
    assert!(
        (0..3).all(|row| layer.collection().row(row).unwrap().geometry().is_some()),
        "DBF 截断不应影响 SHP 几何读取"
    );
    assert_losses(
        &layer,
        &[
            (LossKind::TruncatedDbfRecord, 1),
            (LossKind::RecordCountMismatch, 1),
        ],
    );
    let truncated = single_notice(&layer, LossKind::TruncatedDbfRecord);
    assert_eq!(truncated.record, None);
    assert_eq!(truncated.field, None);
    assert!(truncated.message.contains("3") && truncated.message.contains("2"));

    // SHX 尾部少 4 字节：已解析索引被保留，尾部残字节 + 索引条数不一致各一条通知。
    let mut shx = shx_bytes(&records);
    shx.truncate(shx.len() - 4);
    dir.write(
        "shx_short.shp",
        &shp_bytes(1, &records, [0.0, 0.0, 20.0, 20.0]),
    );
    dir.write("shx_short.dbf", &id_dbf(3));
    dir.write("shx_short.shx", &shx);
    dir.write("shx_short.prj", WGS84_PRJ.as_bytes());
    dir.write("shx_short.cpg", b"UTF-8");

    let layer =
        read_shapefile(dir.path().join("shx_short.shp")).expect("截断的 SHX 不应阻塞读取");
    assert_eq!(layer.len(), 3);
    assert_eq!(
        layer.shx_entries().map(|entries| entries.len()),
        Some(2),
        "尾部残字节前的 2 条索引应保留"
    );
    assert!(
        (0..3).all(|row| layer.collection().row(row).unwrap().geometry().is_some()),
        "SHX 截断不应影响按顺序读取 SHP"
    );
    assert_losses(
        &layer,
        &[
            (LossKind::TruncatedRecord, 1),
            (LossKind::ShxMismatch, 1),
        ],
    );
    let tail = single_notice(&layer, LossKind::TruncatedRecord);
    assert_eq!(tail.record, None);
    assert_eq!(tail.field, None);
    assert!(tail.message.contains("SHX"), "{}", tail.message);
    let mismatch = single_notice(&layer, LossKind::ShxMismatch);
    assert_eq!(mismatch.record, None);
    assert!(
        mismatch.message.contains("2") && mismatch.message.contains("3"),
        "{}",
        mismatch.message
    );
}

#[test]
fn dirty_missing_sidecars_are_reported_and_remaining_data_is_readable() {
    let dir = TempDir::new("missing-sidecars");
    let points = [(1.0, 2.0), (3.0, 4.0)];
    let records: Vec<Vec<u8>> = points.iter().map(|&(x, y)| shape_point(x, y)).collect();
    let shp = shp_bytes(1, &records, [1.0, 2.0, 3.0, 4.0]);
    let shx = shx_bytes(&records);
    let dbf = id_dbf(2);

    // 只有 .shp（缺 .dbf/.shx/.prj）：仅几何，3 条缺件通知。
    dir.write("only_shp.shp", &shp);
    let layer = read_shapefile(dir.path().join("only_shp.shp")).expect("仅有 SHP 应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.schema().fields().len(), 0);
    assert!(layer.encoding().is_none());
    assert!(layer.crs().is_none());
    assert!(
        (0..2).all(|row| layer.collection().row(row).unwrap().geometry().is_some()),
        "缺属性文件时几何应保留"
    );
    assert_losses(
        &layer,
        &[
            (LossKind::MissingDbf, 1),
            (LossKind::MissingShx, 1),
            (LossKind::MissingPrj, 1),
        ],
    );

    // 只有 .dbf（缺 .shp/.shx/.prj）：仅属性，几何为空，3 条缺件通知。
    dir.write("only_dbf.dbf", &dbf);
    let layer = read_shapefile(dir.path().join("only_dbf.dbf")).expect("仅有 DBF 应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(attr(&layer, 0, "ID"), Scalar::Int64(1));
    assert_eq!(attr(&layer, 1, "ID"), Scalar::Int64(2));
    assert_eq!(layer.shape_type(), ShapeType::Null);
    assert!(
        (0..2).all(|row| layer.collection().row(row).unwrap().geometry().is_none()),
        "缺 SHP 时几何应全部为空"
    );
    assert_losses(
        &layer,
        &[
            (LossKind::MissingShp, 1),
            (LossKind::MissingShx, 1),
            (LossKind::MissingPrj, 1),
        ],
    );

    // 有 .shp + .dbf + .shx，缺 .prj：只有 MissingPrj。
    dir.write("no_prj.shp", &shp);
    dir.write("no_prj.dbf", &dbf);
    dir.write("no_prj.shx", &shx);
    dir.write("no_prj.cpg", b"UTF-8");
    let layer = read_shapefile(dir.path().join("no_prj.shp")).expect("缺 PRJ 应可读");
    assert_eq!(layer.len(), 2);
    assert!(layer.crs().is_none());
    assert!(layer.crs_string().is_none());
    assert_losses(&layer, &[(LossKind::MissingPrj, 1)]);

    // 有 .shp + .dbf + .prj，缺 .shx：只有 MissingShx。
    dir.write("no_shx.shp", &shp);
    dir.write("no_shx.dbf", &dbf);
    dir.write("no_shx.prj", WGS84_PRJ.as_bytes());
    dir.write("no_shx.cpg", b"UTF-8");
    let layer = read_shapefile(dir.path().join("no_shx.shp")).expect("缺 SHX 应可读");
    assert_eq!(layer.len(), 2);
    assert_eq!(layer.crs_string(), Some("EPSG:4326"));
    assert!(layer.shx_entries().is_none());
    assert_losses(&layer, &[(LossKind::MissingShx, 1)]);
}
