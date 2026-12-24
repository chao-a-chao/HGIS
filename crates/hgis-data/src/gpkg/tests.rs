//! `gpkg` 模块测试：元数据枚举、GPB/WKB 解析、R-tree 下推、分页扫描、取消/进度、WAL 只读与元数据性能。

use std::fs;
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use hgis_core::CancellationToken;
use hgis_geom::{Extent, GeoArrowType, Geometry, Point};
use rusqlite::{Connection, params};

use crate::error::{DataError, Result};
use crate::gpkg::provider::GeoPackageProvider;
use crate::gpkg::{GeoPackage, parse_gpb};
use crate::model::{FieldType, Scalar};
use crate::provider::{
    BoxStream, DataProvider, FeatureBatch, Predicate, ProgressCallback, ScanFilter, ScanProgress,
    ScanRequest,
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("hgis-gpkg-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// WKB / GPB 编码夹具
// ---------------------------------------------------------------------------

fn wkb_header(type_code: u32) -> Vec<u8> {
    let mut out = vec![1u8];
    out.extend_from_slice(&type_code.to_le_bytes());
    out
}

fn push_point_coords(out: &mut Vec<u8>, x: f64, y: f64) {
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
}

fn wkb_point(x: f64, y: f64) -> Vec<u8> {
    let mut out = wkb_header(1);
    push_point_coords(&mut out, x, y);
    out
}

fn wkb_point_z(x: f64, y: f64, z: f64) -> Vec<u8> {
    let mut out = wkb_header(1001);
    push_point_coords(&mut out, x, y);
    out.extend_from_slice(&z.to_le_bytes());
    out
}

fn wkb_point_m(x: f64, y: f64, m: f64) -> Vec<u8> {
    let mut out = wkb_header(2001);
    push_point_coords(&mut out, x, y);
    out.extend_from_slice(&m.to_le_bytes());
    out
}

fn wkb_point_big_endian(x: f64, y: f64) -> Vec<u8> {
    let mut out = vec![0u8];
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&x.to_be_bytes());
    out.extend_from_slice(&y.to_be_bytes());
    out
}

fn wkb_linestring(coords: &[(f64, f64)]) -> Vec<u8> {
    let mut out = wkb_header(2);
    out.extend_from_slice(&(coords.len() as u32).to_le_bytes());
    for &(x, y) in coords {
        push_point_coords(&mut out, x, y);
    }
    out
}

fn wkb_polygon(rings: &[Vec<(f64, f64)>]) -> Vec<u8> {
    let mut out = wkb_header(3);
    out.extend_from_slice(&(rings.len() as u32).to_le_bytes());
    for ring in rings {
        out.extend_from_slice(&(ring.len() as u32).to_le_bytes());
        for &(x, y) in ring {
            push_point_coords(&mut out, x, y);
        }
    }
    out
}

fn wkb_multipoint(points: &[(f64, f64)]) -> Vec<u8> {
    let mut out = wkb_header(4);
    out.extend_from_slice(&(points.len() as u32).to_le_bytes());
    for &(x, y) in points {
        out.extend_from_slice(&wkb_point(x, y));
    }
    out
}

fn wkb_multilinestring(lines: &[Vec<(f64, f64)>]) -> Vec<u8> {
    let mut out = wkb_header(5);
    out.extend_from_slice(&(lines.len() as u32).to_le_bytes());
    for line in lines {
        out.extend_from_slice(&wkb_linestring(line));
    }
    out
}

fn wkb_multipolygon(polygons: &[Vec<Vec<(f64, f64)>>]) -> Vec<u8> {
    let mut out = wkb_header(6);
    out.extend_from_slice(&(polygons.len() as u32).to_le_bytes());
    for polygon in polygons {
        out.extend_from_slice(&wkb_polygon(polygon));
    }
    out
}

fn wkb_geometry_collection(children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = wkb_header(7);
    out.extend_from_slice(&(children.len() as u32).to_le_bytes());
    for child in children {
        out.extend_from_slice(child);
    }
    out
}

fn gpb_with_flags(wkb: &[u8], srs_id: i32, bbox: Option<[f64; 4]>, flags_extra: u8) -> Vec<u8> {
    let mut flags = 0x01u8 | flags_extra;
    if bbox.is_some() {
        flags |= 0x02;
    }
    let mut out = vec![b'G', b'P', 0, flags];
    out.extend_from_slice(&srs_id.to_le_bytes());
    if let Some([min_x, min_y, max_x, max_y]) = bbox {
        out.extend_from_slice(&min_x.to_le_bytes());
        out.extend_from_slice(&max_x.to_le_bytes());
        out.extend_from_slice(&min_y.to_le_bytes());
        out.extend_from_slice(&max_y.to_le_bytes());
    }
    out.extend_from_slice(wkb);
    out
}

fn gpb(wkb: &[u8], srs_id: i32, bbox: Option<[f64; 4]>) -> Vec<u8> {
    gpb_with_flags(wkb, srs_id, bbox, 0)
}

// ---------------------------------------------------------------------------
// GeoPackage 数据库夹具
// ---------------------------------------------------------------------------

fn create_base_gpkg(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE gpkg_spatial_ref_sys (
            srs_name TEXT NOT NULL,
            srs_id INTEGER PRIMARY KEY,
            organization TEXT NOT NULL,
            organization_coordsys_id INTEGER NOT NULL,
            definition TEXT NOT NULL,
            description TEXT
        );
        CREATE TABLE gpkg_contents (
            table_name TEXT PRIMARY KEY,
            data_type TEXT NOT NULL,
            identifier TEXT UNIQUE,
            description TEXT,
            last_change DATETIME,
            min_x DOUBLE,
            min_y DOUBLE,
            max_x DOUBLE,
            max_y DOUBLE,
            srs_id INTEGER
        );
        CREATE TABLE gpkg_geometry_columns (
            table_name TEXT NOT NULL,
            column_name TEXT NOT NULL,
            geometry_type_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL,
            z TINYINT NOT NULL,
            m TINYINT NOT NULL,
            PRIMARY KEY (table_name, column_name)
        );
        INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, 'GEOGCS[\"WGS 84\"]', NULL);
        INSERT INTO gpkg_spatial_ref_sys VALUES ('Undefined', -1, 'NONE', -1, 'undefined', NULL);",
    )
    .unwrap();
    conn
}

#[allow(clippy::too_many_arguments)]
fn register_layer(
    conn: &Connection,
    table: &str,
    geom_column: &str,
    geometry_type: &str,
    srs_id: i32,
    extent: Option<[f64; 4]>,
    identifier: Option<&str>,
) {
    let (min_x, min_y, max_x, max_y) = match extent {
        Some([min_x, min_y, max_x, max_y]) => (Some(min_x), Some(min_y), Some(max_x), Some(max_y)),
        None => (None, None, None, None),
    };
    conn.execute(
        "INSERT INTO gpkg_contents (table_name, data_type, identifier, description, last_change, min_x, min_y, max_x, max_y, srs_id)
         VALUES (?1, 'features', ?2, NULL, '2026-01-01T00:00:00Z', ?3, ?4, ?5, ?6, ?7)",
        params![
            table,
            identifier.unwrap_or(table),
            min_x,
            min_y,
            max_x,
            max_y,
            srs_id
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO gpkg_geometry_columns VALUES (?1, ?2, ?3, ?4, 0, 0)",
        params![table, geom_column, geometry_type, srs_id],
    )
    .unwrap();
}

fn create_rtree(conn: &Connection, table: &str, geom_column: &str) {
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE \"rtree_{table}_{geom_column}\" USING rtree(id, minx, maxx, miny, maxy);"
    ))
    .unwrap();
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[test]
fn gpkg_metadata_enumeration_and_read_layer() {
    let dir = TempDir::new("metadata");
    let path = dir.path().join("sample.gpkg");
    let conn = create_base_gpkg(&path);
    conn.execute_batch(
        "CREATE TABLE cities (
            fid INTEGER PRIMARY KEY,
            geom POINT,
            name TEXT,
            pop INTEGER,
            score REAL,
            active BOOLEAN,
            created DATE,
            payload BLOB,
            note TEXT
        );
        CREATE TABLE roads (
            fid INTEGER PRIMARY KEY,
            geom LINESTRING,
            name TEXT
        );
        CREATE TABLE tiles_meta (id INTEGER PRIMARY KEY);
        INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id) VALUES ('tiles_meta', 'tiles', 'tiles_meta', 4326);",
    )
    .unwrap();
    register_layer(
        &conn,
        "cities",
        "geom",
        "POINT",
        4326,
        Some([116.0, 39.0, 122.0, 41.0]),
        Some("cities_layer"),
    );
    register_layer(
        &conn,
        "roads",
        "geom",
        "LINESTRING",
        4326,
        Some([0.0, 0.0, 1.0, 1.0]),
        None,
    );

    let insert = "INSERT INTO cities VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    let city_rows = [
        (
            10,
            gpb(
                &wkb_point(116.4, 39.9),
                4326,
                Some([116.4, 39.9, 116.4, 39.9]),
            ),
            "北京",
            2154i64,
            9.5f64,
            1i64,
            "2026-01-01",
            vec![1u8, 2, 3],
            "capital",
        ),
        (
            11,
            gpb(
                &wkb_point(121.47, 31.23),
                4326,
                Some([121.47, 31.23, 121.47, 31.23]),
            ),
            "上海",
            2487,
            8.25,
            0,
            "2026-01-02",
            Vec::new(),
            "port",
        ),
        (
            12,
            gpb(
                &wkb_point(113.26, 23.13),
                4326,
                Some([113.26, 23.13, 113.26, 23.13]),
            ),
            "广州",
            1868,
            7.5,
            1,
            "2026-01-03",
            vec![9],
            "south",
        ),
    ];
    for (fid, geom, name, pop, score, active, created, payload, note) in &city_rows {
        conn.execute(
            insert,
            params![fid, geom, name, pop, score, active, created, payload, note],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO roads VALUES (1, ?1, 'g107')",
        params![gpb(&wkb_linestring(&[(0.0, 0.0), (1.0, 1.0)]), 4326, None)],
    )
    .unwrap();
    drop(conn);

    let gpkg = GeoPackage::open(&path).unwrap();
    assert_eq!(gpkg.path(), path.as_path());
    assert!(gpkg.query_only().unwrap());
    assert!(gpkg.table_exists("gpkg_contents").unwrap());
    assert!(!gpkg.table_exists("missing_table").unwrap());

    let layers = gpkg.layers().unwrap();
    assert_eq!(
        layers
            .iter()
            .map(|layer| layer.table_name.as_str())
            .collect::<Vec<_>>(),
        vec!["cities", "roads"]
    );
    let cities = gpkg.layer("cities").unwrap();
    assert_eq!(cities.identifier, "cities_layer");
    assert_eq!(cities.geometry_column, "geom");
    assert_eq!(cities.geometry_type_name, "POINT");
    assert_eq!(cities.srs_id, 4326);
    assert_eq!(cities.crs.as_deref(), Some("EPSG:4326"));
    assert!(!cities.has_z);
    assert!(!cities.has_m);
    assert_eq!(
        cities.extent,
        Some(Extent::new(116.0, 39.0, 122.0, 41.0).unwrap())
    );
    assert_eq!(cities.fid_column, "fid");
    assert!(!cities.has_rtree);
    assert_eq!(cities.schema.geometry_type(), GeoArrowType::Point);
    assert_eq!(cities.field_count(), 7);
    let field_names: Vec<&str> = cities
        .schema
        .fields()
        .iter()
        .map(|field| field.name())
        .collect();
    assert_eq!(
        field_names,
        vec![
            "name", "pop", "score", "active", "created", "payload", "note"
        ]
    );
    let field_types: Vec<FieldType> = cities
        .schema
        .fields()
        .iter()
        .map(|field| field.data_type())
        .collect();
    assert_eq!(
        field_types,
        vec![
            FieldType::Utf8,
            FieldType::Int64,
            FieldType::Float64,
            FieldType::Bool,
            FieldType::Utf8,
            FieldType::Binary,
            FieldType::Utf8,
        ]
    );

    // 按 identifier 查找
    assert_eq!(gpkg.layer("cities_layer").unwrap().table_name, "cities");
    assert!(matches!(
        gpkg.layer("missing"),
        Err(DataError::InvalidGeoPackage(_))
    ));

    // 读取整个图层
    let data = gpkg.read_layer("cities").unwrap();
    assert!(data.warnings.is_empty(), "警告: {:?}", data.warnings);
    let collection = &data.collection;
    assert_eq!(collection.len(), 3);
    assert_eq!(collection.crs(), Some("EPSG:4326"));
    assert_eq!(collection.fid(0), Some(10));
    assert_eq!(collection.fid(2), Some(12));
    assert_eq!(
        collection.row(0).unwrap().geometry(),
        Some(Geometry::Point(Point::new(116.4, 39.9)))
    );
    assert_eq!(
        collection.row(0).unwrap().get("name"),
        Some(Scalar::Utf8("北京".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("pop"),
        Some(Scalar::Int64(2154))
    );
    assert_eq!(
        collection.row(0).unwrap().get("score"),
        Some(Scalar::Float64(9.5))
    );
    assert_eq!(
        collection.row(0).unwrap().get("active"),
        Some(Scalar::Bool(true))
    );
    assert_eq!(
        collection.row(0).unwrap().get("created"),
        Some(Scalar::Utf8("2026-01-01".to_string()))
    );
    assert_eq!(
        collection.row(0).unwrap().get("payload"),
        Some(Scalar::Binary(vec![1, 2, 3]))
    );
    assert_eq!(
        collection.row(1).unwrap().get("active"),
        Some(Scalar::Bool(false))
    );
    assert_eq!(
        collection.row(1).unwrap().get("payload"),
        Some(Scalar::Binary(Vec::new()))
    );
    assert_eq!(
        collection.extent(),
        Some(Extent::new(113.26, 23.13, 121.47, 39.9).unwrap())
    );

    // 只读：写入被拒绝
    assert!(gpkg.connection().execute("DELETE FROM cities", []).is_err());

    // 非 GeoPackage / 缺失文件
    let plain = dir.path().join("plain.sqlite");
    Connection::open(&plain)
        .unwrap()
        .execute_batch("CREATE TABLE t (x INTEGER);")
        .unwrap();
    assert!(matches!(
        GeoPackage::open(&plain),
        Err(DataError::InvalidGeoPackage(_))
    ));
    assert!(matches!(
        GeoPackage::open(dir.path().join("missing.gpkg")),
        Err(DataError::InvalidGeoPackage(_))
    ));

    // 图层缺少 gpkg_geometry_columns 记录
    let bad = dir.path().join("bad.gpkg");
    let conn = create_base_gpkg(&bad);
    conn.execute(
        "INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id) VALUES ('orphan', 'features', 'orphan', 4326)",
        [],
    )
    .unwrap();
    drop(conn);
    let gpkg = GeoPackage::open(&bad).unwrap();
    assert!(matches!(
        gpkg.layers(),
        Err(DataError::InvalidGeoPackage(_))
    ));
}

#[test]
fn gpkg_geometry_parsing_wkb_variants() {
    // Point + XY 包络
    let bytes = gpb(
        &wkb_point(116.4, 39.9),
        4326,
        Some([116.4, 39.9, 116.4, 39.9]),
    );
    let parsed = parse_gpb(&bytes).unwrap();
    assert_eq!(parsed.srs_id, 4326);
    assert_eq!(
        parsed.geometry,
        Some(Geometry::Point(Point::new(116.4, 39.9)))
    );
    assert_eq!(
        parsed.envelope,
        Some(Extent::from_point(hgis_geom::Coord::new(116.4, 39.9)).unwrap())
    );
    assert!(!parsed.has_z);
    assert!(!parsed.has_m);
    assert!(!parsed.empty);

    // PointZ（ISO 1001）+ XYZ 包络（48 字节）
    let mut gpb_z = vec![b'G', b'P', 0, 0x01 | 0x04]; // envelope indicator 2 (XYZ)
    gpb_z.extend_from_slice(&4326i32.to_le_bytes());
    for value in [0.0f64, 1.0, 2.0, 3.0, 4.0, 5.0] {
        gpb_z.extend_from_slice(&value.to_le_bytes());
    }
    gpb_z.extend_from_slice(&wkb_point_z(1.0, 2.0, 3.0));
    let parsed = parse_gpb(&gpb_z).unwrap();
    assert_eq!(parsed.geometry, Some(Geometry::Point(Point::new(1.0, 2.0))));
    assert!(parsed.has_z);
    assert!(!parsed.has_m);
    assert_eq!(
        parsed.envelope,
        Some(Extent::new(0.0, 2.0, 1.0, 3.0).unwrap())
    );

    // PointM（ISO 2001）
    let parsed = parse_gpb(&gpb(&wkb_point_m(5.0, 6.0, 7.0), 4326, None)).unwrap();
    assert_eq!(parsed.geometry, Some(Geometry::Point(Point::new(5.0, 6.0))));
    assert!(parsed.has_m);
    assert!(!parsed.has_z);

    // 大端 WKB
    let parsed = parse_gpb(&gpb(&wkb_point_big_endian(7.0, 8.0), 4326, None)).unwrap();
    assert_eq!(parsed.geometry, Some(Geometry::Point(Point::new(7.0, 8.0))));

    // LineString 与空 LineString
    let parsed = parse_gpb(&gpb(
        &wkb_linestring(&[(0.0, 0.0), (1.0, 1.0), (2.0, 0.0)]),
        4326,
        None,
    ))
    .unwrap();
    match parsed.geometry.unwrap() {
        Geometry::LineString(line) => assert_eq!(line.coords.len(), 3),
        other => panic!("期望 LineString，实际 {other:?}"),
    }
    let parsed = parse_gpb(&gpb(&wkb_linestring(&[]), 4326, None)).unwrap();
    assert_eq!(
        parsed.geometry,
        Some(Geometry::LineString(hgis_geom::LineString::new(Vec::new())))
    );

    // Polygon（含洞）与空 Polygon
    let outer = vec![
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ];
    let hole = vec![(2.0, 2.0), (4.0, 2.0), (4.0, 4.0), (2.0, 4.0), (2.0, 2.0)];
    let parsed = parse_gpb(&gpb(
        &wkb_polygon(&[outer.clone(), hole.clone()]),
        4326,
        None,
    ))
    .unwrap();
    match parsed.geometry.unwrap() {
        Geometry::Polygon(polygon) => {
            assert_eq!(polygon.exterior.coords.len(), 5);
            assert_eq!(polygon.interiors.len(), 1);
        }
        other => panic!("期望 Polygon，实际 {other:?}"),
    }
    let parsed = parse_gpb(&gpb(&wkb_polygon(&[]), 4326, None)).unwrap();
    assert_eq!(
        parsed.geometry,
        Some(Geometry::Polygon(hgis_geom::Polygon::empty()))
    );

    // MultiPoint / MultiLineString / MultiPolygon
    let parsed = parse_gpb(&gpb(&wkb_multipoint(&[(1.0, 2.0), (3.0, 4.0)]), 4326, None)).unwrap();
    match parsed.geometry.unwrap() {
        Geometry::MultiPoint(multi) => assert_eq!(multi.points.len(), 2),
        other => panic!("期望 MultiPoint，实际 {other:?}"),
    }
    let parsed = parse_gpb(&gpb(
        &wkb_multilinestring(&[vec![(0.0, 0.0), (1.0, 0.0)], vec![(2.0, 0.0), (3.0, 0.0)]]),
        4326,
        None,
    ))
    .unwrap();
    match parsed.geometry.unwrap() {
        Geometry::MultiLineString(multi) => assert_eq!(multi.lines.len(), 2),
        other => panic!("期望 MultiLineString，实际 {other:?}"),
    }
    let parsed = parse_gpb(&gpb(
        &wkb_multipolygon(&[vec![outer.clone()], vec![outer.clone(), hole.clone()]]),
        4326,
        None,
    ))
    .unwrap();
    match parsed.geometry.unwrap() {
        Geometry::MultiPolygon(multi) => {
            assert_eq!(multi.polygons.len(), 2);
            assert_eq!(multi.polygons[1].interiors.len(), 1);
        }
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }

    // GeometryCollection：同质点压平为 MultiPoint；混合类型报错
    let parsed = parse_gpb(&gpb(
        &wkb_geometry_collection(&[wkb_point(0.0, 0.0), wkb_point(1.0, 1.0)]),
        4326,
        None,
    ))
    .unwrap();
    match parsed.geometry.unwrap() {
        Geometry::MultiPoint(multi) => assert_eq!(multi.points.len(), 2),
        other => panic!("期望 MultiPoint，实际 {other:?}"),
    }
    let mixed = wkb_geometry_collection(&[
        wkb_point(0.0, 0.0),
        wkb_linestring(&[(0.0, 0.0), (1.0, 1.0)]),
    ]);
    assert!(parse_gpb(&gpb(&mixed, 4326, None)).is_err());

    // 空几何标志 → geometry None
    let parsed = parse_gpb(&gpb_with_flags(&wkb_point(0.0, 0.0), 4326, None, 0x10)).unwrap();
    assert!(parsed.empty);
    assert_eq!(parsed.geometry, None);

    // NaN 点 → 空几何
    let parsed = parse_gpb(&gpb(&wkb_point(f64::NAN, f64::NAN), 4326, None)).unwrap();
    assert_eq!(parsed.geometry, None);

    // 错误：过短、魔数错误、扩展标志、截断、超大计数
    assert!(parse_gpb(b"GP\x00").is_err());
    assert!(parse_gpb(b"XX\x00\x01\x00\x00\x00\x00").is_err());
    assert!(parse_gpb(&gpb_with_flags(&wkb_point(0.0, 0.0), 4326, None, 0x20)).is_err());
    let mut truncated = gpb(&wkb_linestring(&[(0.0, 0.0), (1.0, 1.0)]), 4326, None);
    truncated.truncate(truncated.len() - 6);
    assert!(parse_gpb(&truncated).is_err());
    let mut huge = wkb_header(2);
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_gpb(&gpb(&huge, 4326, None)).is_err());
}

#[test]
fn gpkg_read_layer_geometry_normalization_and_warnings() {
    let dir = TempDir::new("normalize");
    let path = dir.path().join("norm.gpkg");
    let conn = create_base_gpkg(&path);
    conn.execute_batch(
        "CREATE TABLE areas (fid INTEGER PRIMARY KEY, geom MULTIPOLYGON, label TEXT);",
    )
    .unwrap();
    register_layer(&conn, "areas", "geom", "MULTIPOLYGON", 4326, None, None);
    let outer = vec![
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ];
    let outer2 = vec![
        (20.0, 0.0),
        (30.0, 0.0),
        (30.0, 10.0),
        (20.0, 10.0),
        (20.0, 0.0),
    ];
    // 单面提升为 MultiPolygon
    conn.execute(
        "INSERT INTO areas VALUES (1, ?1, 'single')",
        params![gpb(&wkb_polygon(std::slice::from_ref(&outer)), 4326, None)],
    )
    .unwrap();
    // 多面
    conn.execute(
        "INSERT INTO areas VALUES (2, ?1, 'multi')",
        params![gpb(
            &wkb_multipolygon(&[vec![outer.clone()], vec![outer2]]),
            4326,
            None
        )],
    )
    .unwrap();
    // 空值几何
    conn.execute("INSERT INTO areas VALUES (3, NULL, 'null')", [])
        .unwrap();
    // 非法几何字节
    conn.execute(
        "INSERT INTO areas VALUES (4, ?1, 'broken')",
        params![vec![0u8, 1, 2, 3]],
    )
    .unwrap();
    // 跨族几何（点）
    conn.execute(
        "INSERT INTO areas VALUES (5, ?1, 'wrong-family')",
        params![gpb(&wkb_point(1.0, 2.0), 4326, None)],
    )
    .unwrap();
    // 属性类型不匹配（TEXT 写入 INTEGER 列 → 读取为 Null + 警告）
    conn.execute_batch(
        "CREATE TABLE weird (fid INTEGER PRIMARY KEY, geom POINT, num INTEGER, flag BOOLEAN);",
    )
    .unwrap();
    register_layer(&conn, "weird", "geom", "POINT", 4326, None, None);
    conn.execute(
        "INSERT INTO weird VALUES (1, ?1, 'not-a-number', 'maybe')",
        params![gpb(&wkb_point(1.0, 2.0), 4326, None)],
    )
    .unwrap();
    drop(conn);

    let gpkg = GeoPackage::open(&path).unwrap();
    let data = gpkg.read_layer("areas").unwrap();
    assert_eq!(data.info.schema.geometry_type(), GeoArrowType::MultiPolygon);
    assert_eq!(data.collection.len(), 5);
    match data.collection.row(0).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => assert_eq!(multi.polygons.len(), 1),
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    match data.collection.row(1).unwrap().geometry().unwrap() {
        Geometry::MultiPolygon(multi) => assert_eq!(multi.polygons.len(), 2),
        other => panic!("期望 MultiPolygon，实际 {other:?}"),
    }
    assert_eq!(data.collection.row(2).unwrap().geometry(), None);
    assert_eq!(data.collection.row(3).unwrap().geometry(), None);
    assert_eq!(data.collection.row(4).unwrap().geometry(), None);
    assert_eq!(
        data.collection.row(4).unwrap().get("label"),
        Some(Scalar::Utf8("wrong-family".to_string()))
    );
    assert_eq!(data.warnings.len(), 2, "警告: {:?}", data.warnings);
    assert!(
        data.warnings
            .iter()
            .any(|warning| warning.contains("解析失败"))
    );
    assert!(
        data.warnings
            .iter()
            .any(|warning| warning.contains("不一致"))
    );

    let weird = gpkg.read_layer("weird").unwrap();
    assert_eq!(
        weird.collection.row(0).unwrap().get("num"),
        Some(Scalar::Null)
    );
    assert_eq!(
        weird.collection.row(0).unwrap().get("flag"),
        Some(Scalar::Null)
    );
    assert_eq!(weird.warnings.len(), 2, "警告: {:?}", weird.warnings);
}

fn create_grid_layer(
    conn: &Connection,
    table: &str,
    geom_column: &str,
    columns: usize,
    rows: usize,
    with_rtree: bool,
) {
    conn.execute_batch(&format!(
        "CREATE TABLE \"{table}\" (fid INTEGER PRIMARY KEY, \"{geom_column}\" POINT, name TEXT, category TEXT, value INTEGER);"
    ))
    .unwrap();
    register_layer(
        conn,
        table,
        geom_column,
        "POINT",
        4326,
        Some([0.0, 0.0, (columns - 1) as f64, (rows - 1) as f64]),
        None,
    );
    if with_rtree {
        create_rtree(conn, table, geom_column);
    }
    conn.execute_batch("BEGIN;").unwrap();
    let mut insert = conn
        .prepare(&format!(
            "INSERT INTO \"{table}\" VALUES (?1, ?2, ?3, ?4, ?5)"
        ))
        .unwrap();
    let mut insert_rt = if with_rtree {
        Some(
            conn.prepare(&format!(
                "INSERT INTO \"rtree_{table}_{geom_column}\" VALUES (?1, ?2, ?3, ?4, ?5)"
            ))
            .unwrap(),
        )
    } else {
        None
    };
    let mut fid = 1i64;
    for row in 0..rows {
        for column in 0..columns {
            let x = column as f64;
            let y = row as f64;
            let category = if (row + column) % 2 == 0 {
                "even"
            } else {
                "odd"
            };
            let value = (row * columns + column) as i64;
            insert
                .execute(params![
                    fid,
                    gpb(&wkb_point(x, y), 4326, Some([x, y, x, y])),
                    format!("pt-{column}-{row}"),
                    category,
                    value
                ])
                .unwrap();
            if let Some(stmt) = insert_rt.as_mut() {
                stmt.execute(params![fid, x, x, y, y]).unwrap();
            }
            fid += 1;
        }
    }
    drop(insert_rt);
    drop(insert);
    conn.execute_batch("COMMIT;").unwrap();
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

fn progress_sink() -> (ProgressCallback, Arc<Mutex<Vec<ScanProgress>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let callback: ProgressCallback = Arc::new(move |progress| {
        sink.lock().unwrap().push(*progress);
    });
    (callback, log)
}

#[tokio::test]
async fn gpkg_rtree_bbox_pushdown_and_index_usage() {
    let dir = TempDir::new("rtree");
    let path = dir.path().join("grid.gpkg");
    let conn = create_base_gpkg(&path);
    create_grid_layer(&conn, "pts", "geom", 100, 20, true);
    create_grid_layer(&conn, "pts_noidx", "geom", 100, 20, false);
    drop(conn);

    let gpkg = GeoPackage::open(&path).unwrap();
    let info = gpkg.layer("pts").unwrap();
    assert!(info.has_rtree);
    assert!(!gpkg.layer("pts_noidx").unwrap().has_rtree);

    let provider = GeoPackageProvider::open(&path, "pts").unwrap();
    let bbox = Extent::new(10.0, 5.0, 12.0, 6.0).unwrap();
    let filter = ScanFilter::new().with_bbox(bbox);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.uses_rtree);
    assert!(plan.bbox_filter);
    assert!(!plan.predicate_filter);
    assert!(!plan.field_pruning);
    assert_eq!(plan.projected_fields, 3);
    assert_eq!(plan.limit, None);
    assert!(!provider.plan(&ScanFilter::new()).unwrap().uses_rtree);

    let items = drain(provider.scan(ScanRequest::new(filter.clone()))).await;
    assert_eq!(items.len(), 1);
    let batch = items[0].as_ref().unwrap();
    assert_eq!(batch.len(), 6);
    let mut coords: Vec<(f64, f64)> = Vec::new();
    for row in batch.collection().rows() {
        match row.geometry().unwrap() {
            Geometry::Point(point) => {
                assert!(bbox.contains(point.coord));
                coords.push((point.x(), point.y()));
            }
            other => panic!("期望 Point，实际 {other:?}"),
        }
    }
    coords.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(
        coords,
        vec![
            (10.0, 5.0),
            (10.0, 6.0),
            (11.0, 5.0),
            (11.0, 6.0),
            (12.0, 5.0),
            (12.0, 6.0)
        ]
    );
    let stats = provider.last_stats().unwrap();
    assert!(stats.used_rtree);
    assert_eq!(stats.pages, 1);
    assert_eq!(stats.rows_fetched, 6, "R-tree 应把候选行限制在 6 行");
    assert_eq!(stats.rows_matched, 6);
    assert_eq!(stats.rows_emitted, 6);
    assert_eq!(stats.batches_emitted, 1);
    assert_eq!(stats.invalid_geometries, 0);

    // 无 R-tree 索引：结果相同但需全表扫描
    let no_index = GeoPackageProvider::open(&path, "pts_noidx").unwrap();
    assert!(!no_index.plan(&filter).unwrap().uses_rtree);
    let items = drain(no_index.scan(ScanRequest::new(filter))).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap().len(), 6);
    let stats = no_index.last_stats().unwrap();
    assert!(!stats.used_rtree);
    assert_eq!(stats.rows_fetched, 2000);
    assert_eq!(stats.pages, 1);
}

#[tokio::test]
async fn gpkg_pagination_progress_pushdown_and_cancel() {
    let dir = TempDir::new("paging");
    let path = dir.path().join("grid.gpkg");
    let conn = create_base_gpkg(&path);
    create_grid_layer(&conn, "pts", "geom", 100, 20, true);
    drop(conn);

    let provider = GeoPackageProvider::open(&path, "pts").unwrap();
    assert_eq!(provider.row_count(), None);
    assert_eq!(provider.crs(), Some("EPSG:4326"));
    assert_eq!(
        provider.extent(),
        Some(Extent::new(0.0, 0.0, 99.0, 19.0).unwrap())
    );
    assert_eq!(provider.schema().fields().len(), 3);

    // 全量分页：2000 行 / 300 = 7 批
    let (callback, log) = progress_sink();
    let items = drain(
        provider.scan(
            ScanRequest::new(ScanFilter::new())
                .with_batch_size(300)
                .with_progress_callback(callback),
        ),
    )
    .await;
    assert_eq!(items.len(), 7);
    let batches: Vec<FeatureBatch> = items.into_iter().map(|item| item.unwrap()).collect();
    assert_eq!(
        batches.iter().map(FeatureBatch::index).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5, 6]
    );
    assert_eq!(
        batches.iter().map(FeatureBatch::len).collect::<Vec<_>>(),
        vec![300, 300, 300, 300, 300, 300, 200]
    );
    // fid 单调递增且连续（键集分页）
    let mut previous_fid = 0i64;
    for batch in &batches {
        for row in batch.collection().rows() {
            let fid = row.fid().unwrap();
            assert!(
                fid > previous_fid,
                "fid 应严格递增: {fid} <= {previous_fid}"
            );
            previous_fid = fid;
        }
    }
    assert_eq!(previous_fid, 2000);
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.pages, 7);
    assert_eq!(stats.rows_fetched, 2000);
    assert_eq!(stats.rows_emitted, 2000);
    assert_eq!(stats.batches_emitted, 7);
    assert!(!stats.used_rtree);
    let progress = log.lock().unwrap().clone();
    assert_eq!(progress.len(), 7);
    assert_eq!(
        progress.iter().map(|p| p.finished).collect::<Vec<_>>(),
        vec![false, false, false, false, false, false, true]
    );
    assert_eq!(progress.last().unwrap().rows_emitted, 2000);
    assert_eq!(progress.last().unwrap().total_rows, None);

    // bbox + 谓词（引用未输出字段）+ 字段裁剪 + limit
    let filter = ScanFilter::new()
        .with_bbox(Extent::new(0.0, 0.0, 20.0, 19.0).unwrap())
        .with_predicate(Predicate::and([
            Predicate::ge("value", Scalar::Int64(100)),
            Predicate::eq("category", Scalar::Utf8("even".to_string())),
            Predicate::is_not_null("name"),
        ]))
        .with_fields(["name"])
        .with_limit(5);
    let plan = provider.plan(&filter).unwrap();
    assert!(plan.uses_rtree);
    assert!(plan.predicate_filter);
    assert!(plan.field_pruning);
    assert_eq!(plan.projected_fields, 1);
    assert_eq!(plan.limit, Some(5));
    let items = drain(provider.scan(ScanRequest::new(filter).with_batch_size(2))).await;
    assert_eq!(items.len(), 3);
    let sizes: Vec<usize> = items
        .iter()
        .map(|item| item.as_ref().unwrap().len())
        .collect();
    assert_eq!(sizes, vec![2, 2, 1]);
    for item in &items {
        let batch = item.as_ref().unwrap();
        let collection = batch.collection();
        assert_eq!(
            collection
                .schema()
                .fields()
                .iter()
                .map(|field| field.name())
                .collect::<Vec<_>>(),
            vec!["name"]
        );
        for row in collection.rows() {
            let point = match row.geometry().unwrap() {
                Geometry::Point(point) => point,
                other => panic!("期望 Point，实际 {other:?}"),
            };
            // x in [0,20] → value = y*100 + x >= 100 → y >= 1；category 为 even 表示 (行+列) 为偶数
            assert!((0.0..=20.0).contains(&point.x()));
            let row_index = point.y() as i64;
            let column_index = point.x() as i64;
            let value = row_index * 100 + column_index;
            assert!(value >= 100);
            assert_eq!((row_index + column_index) % 2, 0);
            assert!(
                row.get("name")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .starts_with("pt-")
            );
        }
    }
    let stats = provider.last_stats().unwrap();
    assert!(stats.used_rtree);
    assert_eq!(stats.rows_emitted, 5);
    assert_eq!(stats.batches_emitted, 3);
    assert!(stats.rows_matched >= 5);
    assert_eq!(stats.fields_projected, 1);

    // limit 0
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new().with_limit(0)))).await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_fetched, 0);
    assert_eq!(stats.batches_emitted, 0);

    // 与数据范围不相交的 bbox → 范围剪枝，不查询
    let far = Extent::new(-100.0, -100.0, -90.0, -90.0).unwrap();
    let (callback, log) = progress_sink();
    let items =
        drain(provider.scan(
            ScanRequest::new(ScanFilter::new().with_bbox(far)).with_progress_callback(callback),
        ))
        .await;
    assert!(items.is_empty());
    let stats = provider.last_stats().unwrap();
    assert_eq!(stats.rows_fetched, 0);
    assert!(!stats.used_rtree);
    assert_eq!(stats.batches_emitted, 0);
    {
        let progress = log.lock().unwrap();
        assert_eq!(progress.len(), 1);
        assert!(progress[0].finished);
    }

    // 取消：扫描前
    let cancel = CancellationToken::new();
    cancel.cancel();
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_cancel(cancel))).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap_err(), &DataError::Cancelled);
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_fetched, 0);

    // 取消：批次间
    let cancel = CancellationToken::new();
    let mut stream = provider.scan(
        ScanRequest::new(ScanFilter::new())
            .with_cancel(cancel.clone())
            .with_batch_size(100),
    );
    let first = next_item(&mut stream).await.unwrap().unwrap();
    assert_eq!(first.len(), 100);
    cancel.cancel();
    let second = next_item(&mut stream).await.unwrap();
    assert_eq!(second.unwrap_err(), DataError::Cancelled);
    assert!(next_item(&mut stream).await.is_none());
    let stats = provider.last_stats().unwrap();
    assert!(stats.cancelled);
    assert_eq!(stats.rows_emitted, 100);
    assert_eq!(stats.batches_emitted, 1);

    // 取消：进度回调中触发
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let request = ScanRequest::new(ScanFilter::new())
        .with_cancel(cancel)
        .with_batch_size(50)
        .with_progress(move |progress| {
            if progress.rows_emitted >= 50 {
                trigger.cancel();
            }
        });
    let items = drain(provider.scan(request)).await;
    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    assert_eq!(items[1].as_ref().unwrap_err(), &DataError::Cancelled);
    assert!(provider.last_stats().unwrap().cancelled);

    // 非法过滤条件
    let items =
        drain(provider.scan(ScanRequest::new(ScanFilter::new().with_fields(["missing"])))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidFilter(_)
    ));
    let items = drain(provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(0))).await;
    assert!(matches!(
        items[0].as_ref().unwrap_err(),
        DataError::InvalidRequest(_)
    ));
}

#[test]
fn gpkg_geometry_type_probe_rowid_fid_and_metadata_speed() {
    let dir = TempDir::new("probe");
    let path = dir.path().join("misc.gpkg");
    let conn = create_base_gpkg(&path);
    conn.execute_batch("CREATE TABLE misc (geom GEOMETRY, label TEXT);")
        .unwrap();
    register_layer(&conn, "misc", "geom", "GEOMETRY", 4326, None, None);
    conn.execute("INSERT INTO misc VALUES (NULL, 'no-geom')", [])
        .unwrap();
    conn.execute(
        "INSERT INTO misc VALUES (?1, 'line')",
        params![gpb(&wkb_linestring(&[(0.0, 0.0), (1.0, 1.0)]), 4326, None)],
    )
    .unwrap();
    // 空表 GEOMETRY → 回退 Point
    conn.execute_batch("CREATE TABLE empty_geom (geom GEOMETRY, label TEXT);")
        .unwrap();
    register_layer(&conn, "empty_geom", "geom", "GEOMETRY", 4326, None, None);
    drop(conn);

    let gpkg = GeoPackage::open(&path).unwrap();
    let info = gpkg.layer("misc").unwrap();
    assert_eq!(info.fid_column, "rowid");
    assert_eq!(info.schema.geometry_type(), GeoArrowType::LineString);
    assert_eq!(info.field_count(), 1);
    assert_eq!(info.schema.fields()[0].name(), "label");
    let data = gpkg.read_layer("misc").unwrap();
    assert_eq!(data.collection.len(), 2);
    assert_eq!(data.collection.fid(0), Some(1));
    assert_eq!(data.collection.fid(1), Some(2));
    assert_eq!(data.collection.row(0).unwrap().geometry(), None);
    match data.collection.row(1).unwrap().geometry().unwrap() {
        Geometry::LineString(line) => assert_eq!(line.coords.len(), 2),
        other => panic!("期望 LineString，实际 {other:?}"),
    }
    assert_eq!(
        gpkg.layer("empty_geom").unwrap().schema.geometry_type(),
        GeoArrowType::Point
    );

    // 元数据性能：含 4000 要素的图层，打开 + 枚举 + 构造 provider 应 < 200ms
    let big_path = dir.path().join("big.gpkg");
    let conn = create_base_gpkg(&big_path);
    create_grid_layer(&conn, "big", "geom", 100, 40, true);
    drop(conn);
    let started = Instant::now();
    let gpkg = GeoPackage::open(&big_path).unwrap();
    let layers = gpkg.layers().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].field_count(), 3);
    assert!(layers[0].has_rtree);
    let provider = GeoPackageProvider::open(&big_path, "big").unwrap();
    assert_eq!(provider.schema().fields().len(), 3);
    let elapsed = started.elapsed();
    assert!(
        elapsed.as_millis() < 200,
        "首屏元数据耗时 {elapsed:?} 超过 200ms"
    );
}

#[test]
fn gpkg_wal_mode_read_only() {
    let dir = TempDir::new("wal");
    let path = dir.path().join("wal.gpkg");
    let conn = create_base_gpkg(&path);
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    conn.execute_batch(
        "CREATE TABLE pts (fid INTEGER PRIMARY KEY, geom POINT, name TEXT);
         CREATE VIRTUAL TABLE rtree_pts_geom USING rtree(id, minx, maxx, miny, maxy);",
    )
    .unwrap();
    register_layer(
        &conn,
        "pts",
        "geom",
        "POINT",
        4326,
        Some([0.0, 0.0, 2.0, 0.0]),
        None,
    );
    for index in 0..3i64 {
        let x = index as f64;
        conn.execute(
            "INSERT INTO pts VALUES (?1, ?2, ?3)",
            params![
                index + 1,
                gpb(&wkb_point(x, 0.0), 4326, Some([x, 0.0, x, 0.0])),
                format!("p{index}")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rtree_pts_geom VALUES (?1, ?2, ?2, 0.0, 0.0)",
            params![index + 1, x],
        )
        .unwrap();
    }
    // 保持写连接打开：数据位于 WAL 中尚未 checkpoint
    let gpkg = GeoPackage::open(&path).unwrap();
    assert!(gpkg.query_only().unwrap());
    let journal: String = gpkg
        .connection()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");
    let data = gpkg.read_layer("pts").unwrap();
    assert_eq!(data.collection.len(), 3);
    assert_eq!(data.collection.fid(2), Some(3));
    assert!(gpkg.connection().execute("DELETE FROM pts", []).is_err());

    // provider 扫描（独立只读连接）也可读取 WAL 中的数据
    let provider = GeoPackageProvider::open(&path, "pts").unwrap();
    let filter = ScanFilter::new().with_bbox(Extent::new(1.0, -1.0, 2.0, 1.0).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let items = runtime.block_on(drain(provider.scan(ScanRequest::new(filter))));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_ref().unwrap().len(), 2);
    assert_eq!(provider.last_stats().unwrap().rows_fetched, 2);
    drop(conn);
}
