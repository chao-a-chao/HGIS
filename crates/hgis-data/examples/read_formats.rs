//! 端到端示例：按扩展名读取常见 GIS 格式并打印摘要信息。
//!
//! 用法（在仓库根目录执行）：
//!
//! ```bash
//! cargo run -p hgis-data --example read_formats -- <path>
//! ```
//!
//! 支持的扩展名（不区分大小写）：
//!
//! | 扩展名 | 读取方式 |
//! | --- | --- |
//! | `.geojson` / `.json` | `read_geojson` |
//! | `.csv` | `read_csv` |
//! | `.shp` | `read_shapefile` |
//! | `.gpkg` | `GeoPackage::open` + `layers()` 枚举图层 |
//! | `.tif` / `.tiff` | `GeoTiff::open` |
//!
//! 示例：
//!
//! ```bash
//! cargo run -p hgis-data --example read_formats -- /tmp/sample.geojson
//! cargo run -p hgis-data --example read_formats -- /tmp/sample.csv
//! cargo run -p hgis-data --example read_formats -- /tmp/sample.shp
//! cargo run -p hgis-data --example read_formats -- /tmp/sample.gpkg
//! cargo run -p hgis-data --example read_formats -- /tmp/sample.tif
//! ```
//!
//! 不同格式可用的元数据不同，缺失的信息打印 `—`。文件不存在或扩展名未知时
//! 向 stderr 输出错误信息并以非零退出码结束。

use std::path::Path;
use std::process::ExitCode;

use hgis_data::shp::read_shapefile;
use hgis_data::{
    CsvEncoding, FieldType, GeoJsonLayer, GeoPackage, GeoTiff, GeoTransform, RasterDataType,
    Schema, read_csv, read_geojson,
};
use hgis_geom::{Extent, GeoArrowType};

/// 缺失信息占位符。
const MISSING: &str = "—";

fn main() -> ExitCode {
    let Some(arg) = std::env::args_os().nth(1) else {
        eprintln!("用法: cargo run -p hgis-data --example read_formats -- <path>");
        return ExitCode::from(2);
    };
    match run(Path::new(&arg)) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("错误: {error}");
            ExitCode::FAILURE
        }
    }
}

/// 读取 `path` 并返回待打印的摘要文本；错误时返回可读的错误信息。
fn run(path: &Path) -> std::result::Result<String, String> {
    if !path.exists() {
        return Err(format!("文件不存在: {}", path.display()));
    }
    if !path.is_file() {
        return Err(format!("不是普通文件: {}", path.display()));
    }
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "geojson" | "json" => summarize_geojson(path),
        "csv" => summarize_csv(path),
        "shp" => summarize_shapefile(path),
        "gpkg" => summarize_gpkg(path),
        "tif" | "tiff" => summarize_geotiff(path),
        "" => Err(format!("无法识别的文件（缺少扩展名）: {}", path.display())),
        other => Err(format!(
            "不支持的扩展名 .{other}（支持: .geojson/.json/.csv/.shp/.gpkg/.tif/.tiff）: {}",
            path.display()
        )),
    }
}

fn summarize_geojson(path: &Path) -> std::result::Result<String, String> {
    let layer = read_geojson(path).map_err(|e| format!("读取 GeoJSON 失败: {e}"))?;
    Ok(summarize_geojson_layer(path, &layer))
}

fn summarize_geojson_layer(path: &Path, layer: &GeoJsonLayer) -> String {
    let mut out = Report::new(path, "GeoJSON");
    out.push("要素数量", layer.feature_count.to_string());
    out.push("Schema 推断抽样", layer.sampled_features.to_string());
    out.push_schema(&layer.schema);
    out.push("CRS", option_or_missing(layer.crs.as_deref()));
    out.push("Extent", extent_or_missing(layer.collection.extent()));
    out.push_warnings(&layer.warnings);
    out.finish()
}

fn summarize_csv(path: &Path) -> std::result::Result<String, String> {
    let layer = read_csv(path).map_err(|e| format!("读取 CSV 失败: {e}"))?;
    Ok(summarize_csv_layer(path, &layer))
}

fn summarize_csv_layer(path: &Path, layer: &hgis_data::CsvLayer) -> String {
    let mut out = Report::new(path, "CSV");
    out.push("要素数量", layer.collection.len().to_string());
    out.push("Schema 推断抽样行", layer.sampled_rows.to_string());
    out.push(
        "表头",
        if layer.has_header { "有" } else { "无" }.to_string(),
    );
    out.push("分隔符", describe_delimiter(layer.delimiter));
    out.push("编码", describe_csv_encoding(layer.encoding).to_string());
    out.push_schema(&layer.schema);
    // CSV 不带 CRS 信息，但几何集合可能带有（默认没有）。
    out.push("CRS", option_or_missing(layer.collection.crs()));
    out.push("Extent", extent_or_missing(layer.collection.extent()));
    out.push_warnings(&layer.warnings);
    out.finish()
}

fn summarize_shapefile(path: &Path) -> std::result::Result<String, String> {
    let layer = read_shapefile(path).map_err(|e| format!("读取 Shapefile 失败: {e}"))?;
    Ok(summarize_shapefile_layer(path, &layer))
}

fn summarize_shapefile_layer(path: &Path, layer: &hgis_data::shp::ShapefileLayer) -> String {
    let mut out = Report::new(path, "Shapefile");
    out.push("要素数量", layer.len().to_string());
    out.push("Shape 类型", layer.shape_type().label().to_string());
    out.push_schema(layer.schema());
    out.push(
        "CRS",
        option_or_missing(layer.crs_string().or_else(|| layer.crs().map(|c| c.name()))),
    );
    out.push("Extent", extent_or_missing(layer.extent()));
    if layer.has_losses() {
        out.push(
            "读取告警",
            format!("{} 条（存在有损转换）", layer.loss_notices().len()),
        );
    } else {
        out.push("读取告警", "0 条".to_string());
    }
    out.finish()
}

fn summarize_gpkg(path: &Path) -> std::result::Result<String, String> {
    let gpkg = GeoPackage::open(path).map_err(|e| format!("打开 GeoPackage 失败: {e}"))?;
    let layers = gpkg
        .layers()
        .map_err(|e| format!("枚举 GeoPackage 图层失败: {e}"))?;

    let mut out = Report::new(path, "GeoPackage");
    out.push("图层数量", layers.len().to_string());
    for (index, info) in layers.iter().enumerate() {
        out.blank();
        out.push(&format!("图层 #{}", index + 1), info.identifier.clone());
        out.push("表名", info.table_name.clone());
        out.push("几何列", info.geometry_column.clone());
        out.push(
            "几何类型",
            format!(
                "{}{}{}",
                info.geometry_type_name,
                if info.has_z { "Z" } else { "" },
                if info.has_m { "M" } else { "" }
            ),
        );
        out.push("字段数", info.field_count().to_string());
        out.push("CRS", option_or_missing(info.crs.as_deref()));
        out.push("Extent", extent_or_missing(info.extent));
    }
    Ok(out.finish())
}

fn summarize_geotiff(path: &Path) -> std::result::Result<String, String> {
    let tiff = GeoTiff::open(path).map_err(|e| format!("打开 GeoTIFF 失败: {e}"))?;
    let mut out = Report::new(path, "GeoTIFF");
    out.push("尺寸", format!("{} × {}", tiff.width(), tiff.height()));
    out.push("波段数", tiff.bands().to_string());
    out.push("数据类型", raster_type_label(tiff.data_type()).to_string());
    out.push("CRS", option_or_missing(tiff.crs()));
    if let Some(epsg) = tiff.epsg() {
        out.push("EPSG", epsg.to_string());
    }
    out.push(
        "NoData",
        tiff.nodata()
            .map_or_else(|| MISSING.to_string(), |v| v.to_string()),
    );
    out.push("Extent", extent_or_missing(tiff.extent()));
    out.push("概览层", tiff.levels().len().saturating_sub(1).to_string());
    out.push("分块", describe_chunk_layout(&tiff.chunk_layout()));
    out.push("仿射变换", describe_transform(&tiff.base().transform));
    Ok(out.finish())
}

fn describe_delimiter(byte: u8) -> String {
    match byte {
        b',' => "`,` (逗号)".to_string(),
        b'\t' => "`\\t` (制表符)".to_string(),
        b';' => "`;` (分号)".to_string(),
        b'|' => "`|` (竖线)".to_string(),
        other => format!("`{}` (0x{other:02X})", other as char),
    }
}

fn describe_csv_encoding(encoding: CsvEncoding) -> &'static str {
    match encoding {
        CsvEncoding::Utf8 => "UTF-8",
        CsvEncoding::Utf16Le => "UTF-16LE",
        CsvEncoding::Utf16Be => "UTF-16BE",
        CsvEncoding::Gbk => "GBK/GB18030",
        CsvEncoding::Big5 => "Big5",
        CsvEncoding::ShiftJis => "Shift_JIS",
        CsvEncoding::EucKr => "EUC-KR",
        CsvEncoding::Windows1252 => "Windows-1252",
    }
}

fn raster_type_label(data_type: RasterDataType) -> &'static str {
    data_type.label()
}

fn field_type_label(field_type: FieldType) -> &'static str {
    field_type.name()
}

fn geometry_type_label(geometry_type: GeoArrowType) -> &'static str {
    match geometry_type {
        GeoArrowType::Point => "Point",
        GeoArrowType::LineString => "LineString",
        GeoArrowType::Polygon => "Polygon",
        GeoArrowType::MultiPoint => "MultiPoint",
        GeoArrowType::MultiLineString => "MultiLineString",
        GeoArrowType::MultiPolygon => "MultiPolygon",
    }
}

fn describe_chunk_layout(layout: &hgis_data::ChunkLayout) -> String {
    let kind = match layout.kind {
        hgis_data::ChunkKind::Strip => "条带",
        hgis_data::ChunkKind::Tile => "瓦片",
    };
    format!(
        "{kind} {} × {}（{} × {} 块）",
        layout.chunk_width, layout.chunk_height, layout.chunks_across, layout.chunks_down
    )
}

fn describe_transform(transform: &GeoTransform) -> String {
    format!(
        "原点 ({:.6}, {:.6})，像素 ({:.6}, {:.6}){}",
        transform.origin_x,
        transform.origin_y,
        transform.pixel_width,
        transform.pixel_height,
        if transform.is_north_up() {
            "，北朝上"
        } else {
            ""
        }
    )
}

fn option_or_missing(value: Option<&str>) -> String {
    value.unwrap_or(MISSING).to_string()
}

fn extent_or_missing(extent: Option<Extent>) -> String {
    match extent {
        Some(extent) => format!(
            "min_x={:.6}, min_y={:.6}, max_x={:.6}, max_y={:.6}",
            extent.min_x, extent.min_y, extent.max_x, extent.max_y
        ),
        None => MISSING.to_string(),
    }
}

/// 简单的键值对摘要构造器。
struct Report {
    path: String,
    format: &'static str,
    lines: Vec<(String, String)>,
}

impl Report {
    fn new(path: &Path, format: &'static str) -> Self {
        Self {
            path: path.display().to_string(),
            format,
            lines: Vec::new(),
        }
    }

    fn push(&mut self, key: &str, value: String) {
        self.lines.push((key.to_string(), value));
    }

    fn blank(&mut self) {
        self.lines.push((String::new(), String::new()));
    }

    fn push_schema(&mut self, schema: &Schema) {
        let geometry = geometry_type_label(schema.geometry_type());
        self.push("几何类型", geometry.to_string());
        self.push("字段数", schema.fields().len().to_string());
        if schema.fields().is_empty() {
            self.push("字段", MISSING.to_string());
            return;
        }
        let fields = schema
            .fields()
            .iter()
            .map(|field| {
                format!(
                    "{}: {}{}",
                    field.name(),
                    field_type_label(field.data_type()),
                    if field.is_nullable() { "" } else { " NOT NULL" }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.push("字段", fields);
    }

    fn push_warnings(&mut self, warnings: &[String]) {
        if warnings.is_empty() {
            self.push("读取告警", "0 条".to_string());
            return;
        }
        let preview = warnings
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        let suffix = if warnings.len() > 3 { " …" } else { "" };
        self.push(
            "读取告警",
            format!("{} 条: {preview}{suffix}", warnings.len()),
        );
    }

    fn finish(self) -> String {
        let mut out = String::new();
        out.push_str(&format!("文件: {}\n", self.path));
        out.push_str(&format!("格式: {}\n", self.format));
        let width = self
            .lines
            .iter()
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, _)| k.chars().count())
            .max()
            .unwrap_or(0);
        for (key, value) in self.lines {
            if key.is_empty() {
                out.push('\n');
            } else {
                let pad = width - key.chars().count();
                out.push_str(&format!("{key}{}: {value}\n", " ".repeat(pad)));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    /// 最小临时目录：Drop 时清理（不依赖第三方 crate）。
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "hgis-read-formats-{tag}-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("创建临时目录");
            Self { path }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.path.join(name);
            std::fs::write(&path, bytes).expect("写入临时文件");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn has_line(report: &str, prefix: &str) -> bool {
        report.lines().any(|line| line.starts_with(prefix))
    }

    fn line_with<'a>(report: &'a str, key: &str) -> &'a str {
        report
            .lines()
            .find(|line| line.starts_with(&format!("{key} ")))
            .unwrap_or_else(|| panic!("摘要中缺少 {key}: {report}"))
    }

    #[test]
    fn read_formats_geojson_summary() {
        let dir = TempDir::new("geojson");
        let path = dir.write(
            "places.geojson",
            br#"{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"name":"a","pop":10},"geometry":{"type":"Point","coordinates":[116.4,39.9]}},
                {"type":"Feature","properties":{"name":"b","pop":20},"geometry":{"type":"Point","coordinates":[121.5,31.2]}}
            ]}"#,
        );
        let report = run(&path).expect("读取 GeoJSON");
        assert!(has_line(&report, "格式: GeoJSON"), "{report}");
        assert!(has_line(&report, "要素数量"), "{report}");
        assert!(
            line_with(&report, "字段").contains("name: utf8"),
            "{report}"
        );
        assert!(
            line_with(&report, "字段").contains("pop: int64"),
            "{report}"
        );
        assert!(
            line_with(&report, "Extent").contains("min_x=116.400000"),
            "{report}"
        );
        assert!(line_with(&report, "读取告警").contains("0 条"), "{report}");
    }

    #[test]
    fn read_formats_csv_summary_uses_missing_marker() {
        let dir = TempDir::new("csv");
        let path = dir.write("points.csv", b"id,name,lon\n1,a,116.4\n2,b,121.5\n");
        let report = run(&path).expect("读取 CSV");
        assert!(has_line(&report, "格式: CSV"), "{report}");
        assert!(line_with(&report, "要素数量").ends_with(": 2"), "{report}");
        assert!(line_with(&report, "CRS").ends_with(MISSING), "{report}");
        assert!(line_with(&report, "Extent").ends_with(MISSING), "{report}");
        assert!(line_with(&report, "分隔符").contains("逗号"), "{report}");
        assert!(line_with(&report, "编码").ends_with(": UTF-8"), "{report}");
    }

    #[test]
    fn read_formats_csv_layer_without_crs_or_extent() {
        let dir = TempDir::new("csv-layer");
        let path = dir.write("plain.csv", b"a,b\n1,2\n");
        let layer = read_csv(&path).expect("读取 CSV 图层");
        let report = summarize_csv_layer(&path, &layer);
        assert!(line_with(&report, "CRS").ends_with(MISSING));
        assert!(line_with(&report, "Extent").ends_with(MISSING));
    }

    #[test]
    fn read_formats_rejects_missing_and_unknown_inputs() {
        let dir = TempDir::new("errors");
        let missing = dir.path.join("missing.geojson");
        let error = run(&missing).expect_err("缺失文件应报错");
        assert!(error.contains("文件不存在"), "{error}");

        let unknown = dir.write("notes.xyz", b"x");
        let error = run(&unknown).expect_err("未知扩展名应报错");
        assert!(error.contains("不支持的扩展名 .xyz"), "{error}");

        let no_ext = dir.write("README", b"x");
        let error = run(&no_ext).expect_err("无扩展名应报错");
        assert!(error.contains("缺少扩展名"), "{error}");

        // 目录不是普通文件。
        let error = run(&dir.path).expect_err("目录应报错");
        assert!(error.contains("不是普通文件"), "{error}");
    }

    #[test]
    fn read_formats_warning_summary_truncates_long_lists() {
        let mut out = Report::new(Path::new("x"), "测试");
        out.push_warnings(&[]);
        assert_eq!(out.lines[0].1, "0 条");

        let mut out = Report::new(Path::new("x"), "测试");
        let warnings = vec![
            "w1".to_string(),
            "w2".to_string(),
            "w3".to_string(),
            "w4".to_string(),
        ];
        out.push_warnings(&warnings);
        assert_eq!(out.lines[0].1, "4 条: w1；w2；w3 …");
    }
}
