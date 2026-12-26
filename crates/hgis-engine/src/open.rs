//! 本地数据文件打开（T0053）：识别 SHP / GeoPackage / GeoJSON / GeoTIFF 并提取图层元数据。
//!
//! 本模块只负责「检查文件 → 得到可加入会话的图层描述」，不直接改会话状态：
//! - Shapefile：整层读取（要素数、范围、CRS、损失通知）；
//! - GeoPackage：只读元数据快路径（不扫描要素表，适合大文件快速打开）；
//!   一个 GeoPackage 可含多个矢量图层，`layer` 过滤按表名或图层标识匹配；
//! - GeoJSON / NDJSON：整层读取（要素数、范围、CRS、警告）；
//! - GeoTIFF：读取映像元数据（尺寸、波段、CRS、范围）；
//! - 其他扩展名返回可读的「不支持」错误；`.hgisproj` 工程文件打开由后续工程格式任务提供。

use std::path::Path;

use hgis_core::{HgisError, Result};
use hgis_data::shp::{ShapeType, read_shapefile};
use hgis_data::{GeoPackage, GeoTiff, read_geojson};
use hgis_geom::{Extent, GeoArrowType};

/// 当前 `layer.open_file` 支持的数据文件扩展名（小写，不含点）。
pub const SUPPORTED_EXTENSIONS: &[&str] =
    &["shp", "gpkg", "geojson", "json", "ndjson", "tif", "tiff"];

/// 工程文件扩展名（打开入口识别并给出可读提示）。
pub const PROJECT_EXTENSION: &str = "hgisproj";

/// 打开数据文件得到的单个图层描述（尚未写入会话）。
#[derive(Debug, Clone, PartialEq)]
pub struct OpenedLayer {
    /// 建议图层显示名。
    pub name: String,
    /// 写回 `LayerEntry::source` 的数据源引用；GeoPackage 多图层使用 `path#table_name`。
    pub source: String,
    /// 数据类型：`vector` 或 `raster`。
    pub kind: &'static str,
    /// 几何族：`point` / `line` / `polygon` / `raster`。
    pub geometry: &'static str,
    /// 要素数量（GeoPackage 元数据快速打开路径不扫描要素，为 `None`）。
    pub feature_count: Option<u64>,
    /// 归一化的坐标系定义（如 `EPSG:4326`）。
    pub crs: Option<String>,
    /// 数据范围。
    pub extent: Option<Extent>,
    /// 建议符号引用（如 `point:blue`、`line:blue`、`polygon:blue`；栅格为 `None`）。
    pub symbol: Option<String>,
    /// 读取警告/损失通知（可读文本）。
    pub warnings: Vec<String>,
}

/// 检查并打开本地数据文件，返回可加入会话的图层列表。
///
/// `layer` 仅对 GeoPackage 生效（按表名或图层标识选择单个图层）；省略时打开其中全部矢量图层。
/// `name_override` 仅在结果只有单个图层时作为显示名覆盖。
pub fn open_data(
    path: &Path,
    layer: Option<&str>,
    name_override: Option<&str>,
) -> Result<Vec<OpenedLayer>> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            HgisError::InvalidInput(format!("文件不存在：{}", path.display()))
        } else {
            HgisError::InvalidInput(format!("无法访问文件 {}：{error}", path.display()))
        }
    })?;
    if metadata.is_dir() {
        return Err(HgisError::InvalidInput(format!(
            "请选择数据文件而不是文件夹：{}",
            path.display()
        )));
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let path_text = path.to_string_lossy().into_owned();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or("未命名图层")
        .to_string();

    let layers = match extension.as_str() {
        "shp" => open_shapefile(path, &stem, &path_text)?,
        "gpkg" => open_geopackage(path, &path_text, layer)?,
        "geojson" | "json" | "ndjson" => open_geojson(path, &stem, &path_text)?,
        "tif" | "tiff" => open_geotiff(path, &stem, &path_text)?,
        PROJECT_EXTENSION => {
            return Err(HgisError::Unsupported(
                "工程文件（.hgisproj）的打开将在工程格式版本中提供；当前支持 SHP、GeoPackage、GeoJSON 与 GeoTIFF 数据文件".to_string(),
            ));
        }
        "" => {
            return Err(HgisError::Unsupported(format!(
                "无法识别文件格式（无扩展名）：{}；支持 {}",
                path.display(),
                supported_extensions_text()
            )));
        }
        other => {
            return Err(HgisError::Unsupported(format!(
                "不支持的文件格式 .{other}；支持 {}",
                supported_extensions_text()
            )));
        }
    };

    if layers.is_empty() {
        return Err(HgisError::InvalidInput(format!(
            "文件中没有可打开的数据图层：{}",
            path.display()
        )));
    }
    if layer.is_some() && !matches!(extension.as_str(), "gpkg") {
        return Err(HgisError::InvalidInput(
            "参数 layer 仅适用于 GeoPackage 文件".to_string(),
        ));
    }
    if let Some(name) = name_override {
        if layers.len() != 1 {
            return Err(HgisError::InvalidInput(
                "参数 name 仅适用于只含单个图层的数据源".to_string(),
            ));
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(HgisError::InvalidInput("图层名称不能为空".to_string()));
        }
        let mut layers = layers;
        layers[0].name = trimmed.to_string();
        return Ok(layers);
    }
    Ok(layers)
}

fn open_shapefile(path: &Path, stem: &str, source: &str) -> Result<Vec<OpenedLayer>> {
    let layer = read_shapefile(path)?;
    let geometry = geometry_shape(layer.schema().geometry_type());
    let warnings = layer
        .loss_notices()
        .iter()
        .map(|notice| notice.message.clone())
        .collect();
    Ok(vec![OpenedLayer {
        name: stem.to_string(),
        source: source.to_string(),
        kind: "vector",
        geometry,
        feature_count: Some(layer.len() as u64),
        crs: layer.crs_string().map(str::to_string),
        extent: layer.extent(),
        symbol: Some(symbol_for(geometry)),
        warnings,
    }])
}

fn open_geopackage(
    path: &Path,
    path_text: &str,
    layer_filter: Option<&str>,
) -> Result<Vec<OpenedLayer>> {
    let gpkg = GeoPackage::open(path)?;
    let infos = gpkg.layers()?;
    let selected: Vec<_> = match layer_filter {
        Some(filter) => {
            let matched: Vec<_> = infos
                .iter()
                .filter(|info| info.table_name == filter || info.identifier == filter)
                .collect();
            if matched.is_empty() {
                return Err(HgisError::InvalidInput(format!(
                    "GeoPackage 中未找到图层：{filter}"
                )));
            }
            matched
        }
        None => infos.iter().collect(),
    };
    if selected.is_empty() {
        return Err(HgisError::InvalidInput(format!(
            "GeoPackage 中没有可打开的矢量图层：{}",
            path.display()
        )));
    }
    let layers = selected
        .into_iter()
        .map(|info| {
            let geometry = gpkg_geometry_shape(&info.geometry_type_name);
            let name = if info.identifier.trim().is_empty() {
                info.table_name.clone()
            } else {
                info.identifier.clone()
            };
            OpenedLayer {
                name,
                source: format!("{path_text}#{}", info.table_name),
                kind: "vector",
                geometry,
                feature_count: None,
                crs: info.crs.clone(),
                extent: info.extent,
                symbol: Some(symbol_for(geometry)),
                warnings: Vec::new(),
            }
        })
        .collect();
    Ok(layers)
}

fn open_geojson(path: &Path, stem: &str, source: &str) -> Result<Vec<OpenedLayer>> {
    let layer = read_geojson(path)?;
    let geometry = geometry_shape(layer.schema.geometry_type());
    Ok(vec![OpenedLayer {
        name: stem.to_string(),
        source: source.to_string(),
        kind: "vector",
        geometry,
        feature_count: Some(layer.feature_count as u64),
        crs: layer.crs.clone(),
        extent: layer.collection.extent(),
        symbol: Some(symbol_for(geometry)),
        warnings: layer.warnings.clone(),
    }])
}

fn open_geotiff(path: &Path, stem: &str, source: &str) -> Result<Vec<OpenedLayer>> {
    let raster = GeoTiff::open(path)?;
    let crs = raster
        .crs()
        .map(str::to_string)
        .or_else(|| raster.epsg().map(|code| format!("EPSG:{code}")));
    Ok(vec![OpenedLayer {
        name: stem.to_string(),
        source: source.to_string(),
        kind: "raster",
        geometry: "raster",
        feature_count: None,
        crs,
        extent: raster.extent(),
        symbol: None,
        warnings: Vec::new(),
    }])
}

fn geometry_shape(geometry_type: GeoArrowType) -> &'static str {
    match geometry_type {
        GeoArrowType::Point | GeoArrowType::MultiPoint => "point",
        GeoArrowType::LineString | GeoArrowType::MultiLineString => "line",
        GeoArrowType::Polygon | GeoArrowType::MultiPolygon => "polygon",
    }
}

fn gpkg_geometry_shape(type_name: &str) -> &'static str {
    let upper = type_name.to_ascii_uppercase();
    if upper.contains("POINT") {
        "point"
    } else if upper.contains("LINE") || upper.contains("CURVE") {
        "line"
    } else {
        "polygon"
    }
}

fn symbol_for(geometry: &str) -> String {
    format!("{geometry}:blue")
}

fn supported_extensions_text() -> String {
    SUPPORTED_EXTENSIONS
        .iter()
        .map(|extension| format!(".{extension}"))
        .collect::<Vec<_>>()
        .join("、")
}

/// 计算多个范围的并集（忽略无效范围）。
pub fn union_extents(extents: impl IntoIterator<Item = Extent>) -> Option<Extent> {
    let mut iter = extents.into_iter();
    let first = iter.next()?;
    let mut min_x = first.min_x;
    let mut min_y = first.min_y;
    let mut max_x = first.max_x;
    let mut max_y = first.max_y;
    for extent in iter {
        min_x = min_x.min(extent.min_x);
        min_y = min_y.min(extent.min_y);
        max_x = max_x.max(extent.max_x);
        max_y = max_y.max(extent.max_y);
    }
    if [min_x, min_y, max_x, max_y]
        .iter()
        .all(|value| value.is_finite())
    {
        Some(Extent::new(min_x, min_y, max_x, max_y).unwrap_or(first))
    } else {
        None
    }
}

/// Shapefile 几何族辅助（供测试断言）。
pub fn shape_type_shape(shape_type: ShapeType) -> &'static str {
    match shape_type {
        ShapeType::Point
        | ShapeType::PointZ
        | ShapeType::PointM
        | ShapeType::MultiPoint
        | ShapeType::MultiPointZ
        | ShapeType::MultiPointM => "point",
        ShapeType::PolyLine | ShapeType::PolyLineZ | ShapeType::PolyLineM => "line",
        ShapeType::Polygon
        | ShapeType::PolygonZ
        | ShapeType::PolygonM
        | ShapeType::MultiPatch
        | ShapeType::Null => "polygon",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn opens_shapefile_metadata() {
        let layers = open_data(&fixture("sample.shp"), None, None).expect("打开 SHP");
        assert_eq!(layers.len(), 1);
        let layer = &layers[0];
        assert_eq!(layer.name, "sample");
        assert_eq!(layer.kind, "vector");
        assert_eq!(layer.geometry, "point");
        assert_eq!(layer.feature_count, Some(2));
        assert_eq!(layer.crs.as_deref(), Some("EPSG:4326"));
        assert_eq!(layer.symbol.as_deref(), Some("point:blue"));
        let extent = layer.extent.expect("SHP 范围");
        assert!((extent.min_x - 116.4).abs() < 1e-9);
        assert!((extent.max_y - 39.9).abs() < 1e-9);
    }

    #[test]
    fn opens_geojson_metadata_and_warnings() {
        let layers =
            open_data(&fixture("sample.geojson"), None, Some("测试点")).expect("打开 GeoJSON");
        assert_eq!(layers.len(), 1);
        let layer = &layers[0];
        assert_eq!(layer.name, "测试点");
        assert_eq!(layer.feature_count, Some(2));
        assert_eq!(layer.crs.as_deref(), Some("EPSG:4326"));
        assert_eq!(layer.geometry, "point");
        assert!(layer.extent.is_some());
        assert!(layer.warnings.is_empty());
    }

    #[test]
    fn opens_geopackage_layers_via_metadata_fast_path() {
        // 未指定 layer：打开全部矢量图层，顺序按表名排序
        let layers = open_data(&fixture("sample.gpkg"), None, None).expect("打开 GPKG");
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].name, "Cities");
        assert_eq!(layers[0].geometry, "point");
        assert_eq!(layers[0].feature_count, None, "元数据快路径不扫描要素");
        assert_eq!(layers[0].crs.as_deref(), Some("EPSG:4326"));
        assert!(layers[0].source.ends_with("sample.gpkg#cities"));
        assert_eq!(layers[1].name, "Roads");
        assert_eq!(layers[1].geometry, "line");
        assert_eq!(layers[1].symbol.as_deref(), Some("line:blue"));
        let extent = layers[0].extent.expect("GPKG 范围");
        assert!((extent.min_x - 116.4).abs() < 1e-9);

        // 指定图层：按表名或图层标识匹配
        let single = open_data(&fixture("sample.gpkg"), Some("Roads"), None).expect("指定图层");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].name, "Roads");
        let by_table = open_data(&fixture("sample.gpkg"), Some("roads"), None).expect("按表名");
        assert_eq!(by_table.len(), 1);
        assert_eq!(by_table[0].name, "Roads");
        // 多图层不允许 name 覆盖
        let err = open_data(&fixture("sample.gpkg"), None, Some("改名")).unwrap_err();
        assert!(err.to_string().contains("单个图层"));
    }

    #[test]
    fn opens_geotiff_metadata() {
        let layers = open_data(&fixture("sample.tif"), None, None).expect("打开 GeoTIFF");
        assert_eq!(layers.len(), 1);
        let layer = &layers[0];
        assert_eq!(layer.name, "sample");
        assert_eq!(layer.kind, "raster");
        assert_eq!(layer.geometry, "raster");
        assert_eq!(layer.feature_count, None);
        assert_eq!(layer.crs, None, "夹具无地理标签");
        // 无地理标签时按像素范围给出默认范围（2x2 像素）
        let extent = layer.extent.expect("默认像素范围");
        assert!((extent.max_x - extent.min_x - 2.0).abs() < 1e-9);
        assert_eq!(layer.symbol, None);
    }

    #[test]
    fn readable_errors_for_unsupported_missing_and_project_files() {
        let dir = std::env::temp_dir().join(format!("hgis-open-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let err = open_data(&txt, None, None).unwrap_err();
        assert!(matches!(err, HgisError::Unsupported(_)));
        assert!(err.to_string().contains(".txt"), "{err}");
        assert!(err.to_string().contains(".shp"), "{err}");

        let project = dir.join("demo.hgisproj");
        std::fs::write(&project, b"x").unwrap();
        let err = open_data(&project, None, None).unwrap_err();
        assert!(matches!(err, HgisError::Unsupported(_)));
        assert!(err.to_string().contains("hgisproj"), "{err}");

        let missing = dir.join("missing.gpkg");
        let err = open_data(&missing, None, None).unwrap_err();
        assert!(err.to_string().contains("文件不存在"), "{err}");

        let err = open_data(&dir, None, None).unwrap_err();
        assert!(err.to_string().contains("文件夹"), "{err}");

        // 损坏的 GPKG / TIFF 给出可读错误而非 panic
        let bad_gpkg = dir.join("bad.gpkg");
        std::fs::write(&bad_gpkg, b"not a database").unwrap();
        let err = open_data(&bad_gpkg, None, None).unwrap_err();
        assert!(!err.to_string().is_empty());

        let bad_tif = dir.join("bad.tif");
        std::fs::write(&bad_tif, b"not a tiff").unwrap();
        let err = open_data(&bad_tif, None, None).unwrap_err();
        assert!(!err.to_string().is_empty());

        // 非 GeoPackage 传入 layer 参数被拒绝
        let err = open_data(&fixture("sample.geojson"), Some("x"), None).unwrap_err();
        assert!(err.to_string().contains("GeoPackage"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn union_extents_merges_and_ignores_invalid() {
        let a = Extent::new(0.0, 0.0, 10.0, 10.0).unwrap();
        let b = Extent::new(-5.0, 2.0, 4.0, 20.0).unwrap();
        let merged = union_extents([a, b]).unwrap();
        assert_eq!(merged, Extent::new(-5.0, 0.0, 10.0, 20.0).unwrap());
        assert_eq!(union_extents(std::iter::empty()), None);
    }
}
