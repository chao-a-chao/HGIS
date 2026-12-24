//! GDAL 兼容层（`feature = "gdal"`）：基于静态内置的 GDAL 源码（`gdal-src` + `gdal`/`gdal-sys`），
//! 不依赖系统 GDAL 动态库。
//!
//! 能力：
//! - 版本与驱动探测（OpenFileGDB / GTiff / GeoJSON / Shapefile / FlatGeobuf 等）；
//! - 矢量数据集读取（FileGDB 等 OGR 驱动）：图层枚举、Schema、CRS、范围、要素属性（映射为 [`Scalar`]）
//!   与几何（经 WKB 解析为 [`Geometry`]），支持矩形空间过滤；
//! - 栅格数据集读取（GeoTIFF 等 GDAL 栅格驱动）：元数据（尺寸、波段、类型、地理变换、CRS、NoData、块大小）
//!   与按窗口读取（转换为 [`RasterTile`]），用于与纯 Rust 的 [`GeoTiff`](crate::raster::GeoTiff) 路径交叉验证。

use std::path::{Path, PathBuf};

use ::gdal::raster::GdalDataType;
use ::gdal::spatial_ref::SpatialRef;
use ::gdal::vector::{Layer, LayerAccess, field_type_to_name, geometry_type_to_name};
use ::gdal::{
    Dataset, DatasetOptions, DriverManager, GdalOpenFlags, GeoTransform as GdalGeoTransform,
};
use hgis_geom::{Extent, Geometry};

use crate::error::{DataError, Result};
use crate::gpkg::parse_wkb;
use crate::model::Scalar;
use crate::raster::{GeoTransform, RasterData, RasterDataType, RasterTile, RasterWindow};

fn gdal_err(err: ::gdal::errors::GdalError) -> DataError {
    DataError::Gdal(err.to_string())
}

/// 内置 GDAL 版本摘要（如 `GDAL 3.12.1, released ...`）。
pub fn gdal_version() -> String {
    ::gdal::version_info("--version")
}

/// 内置 GDAL 发行版本号（如 `3.12.1`）。
pub fn gdal_release_name() -> String {
    ::gdal::version_info("RELEASE_NAME")
}

/// 当前注册的全部驱动短名（排序后返回）。
pub fn driver_names() -> Vec<String> {
    let mut names: Vec<String> = DriverManager::all()
        .map(|driver| driver.short_name())
        .collect();
    names.sort();
    names
}

/// 是否存在指定短名的驱动。
pub fn has_driver(name: &str) -> bool {
    DriverManager::get_driver_by_name(name).is_ok()
}

fn crs_from_spatial_ref(srs: &SpatialRef) -> (Option<String>, Option<u32>) {
    let auth_name = srs.auth_name();
    let auth_code = srs.auth_code().ok();
    match (auth_name.as_deref(), auth_code) {
        (Some("EPSG"), Some(code)) if code > 0 => {
            let code = u32::try_from(code).unwrap_or(0);
            (Some(format!("EPSG:{code}")), Some(code))
        }
        _ => {
            let wkt = srs.to_wkt().ok().filter(|wkt| !wkt.trim().is_empty());
            (wkt, None)
        }
    }
}

/// 矢量字段元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GdalFieldInfo {
    /// 字段名。
    pub name: String,
    /// OGR 字段类型名（如 `String`、`Integer`、`Real`）。
    pub field_type: String,
    /// 是否可空。
    pub nullable: bool,
    /// 字段宽度。
    pub width: i32,
    /// 小数位数。
    pub precision: i32,
}

/// 矢量图层元数据。
#[derive(Debug, Clone, PartialEq)]
pub struct GdalLayerInfo {
    /// 图层名。
    pub name: String,
    /// 要素数量（未设置过滤）。
    pub feature_count: u64,
    /// 几何类型名（如 `Point`、`Polygon`、`3D Polygon`）。
    pub geometry_type: String,
    /// 坐标参考系（可归一化为 `EPSG:xxxx`，否则为 WKT）。
    pub crs: Option<String>,
    /// EPSG 代码（可识别时）。
    pub epsg: Option<u32>,
    /// 图层范围（无几何或计算失败时为 `None`）。
    pub extent: Option<Extent>,
    /// 字段列表（按 OGR 顺序）。
    pub fields: Vec<GdalFieldInfo>,
}

/// 读取出的矢量要素。
#[derive(Debug, Clone, PartialEq)]
pub struct GdalFeature {
    /// 要素 ID（驱动未提供时为 `None`）。
    pub fid: Option<u64>,
    /// OGR 几何类型名（无几何时为 `None`）。
    pub geometry_type: Option<String>,
    /// 解析后的二维几何（空几何或解析失败为 `None`）。
    pub geometry: Option<Geometry>,
    /// OGR 导出的 WKB 字节（无几何时为 `None`）。
    pub wkb: Option<Vec<u8>>,
    /// 属性值（与 [`GdalLayerData::info`] 的字段顺序一致）。
    pub attributes: Vec<Scalar>,
}

/// 完整读取的图层数据。
#[derive(Debug, Clone, PartialEq)]
pub struct GdalLayerData {
    /// 图层元数据。
    pub info: GdalLayerInfo,
    /// 要素列表。
    pub features: Vec<GdalFeature>,
}

/// GDAL 矢量数据集（FileGDB 等 OGR 格式）。
pub struct GdalVectorDataset {
    dataset: Dataset,
    path: PathBuf,
}

impl GdalVectorDataset {
    /// 打开矢量数据集（由 GDAL 自动选择驱动）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let dataset = Dataset::open(path).map_err(gdal_err)?;
        Ok(Self {
            dataset,
            path: path.to_path_buf(),
        })
    }

    /// 以指定驱动打开矢量数据集。
    pub fn open_with_driver(driver: &str, path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let drivers = [driver];
        let options = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_VECTOR | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
            allowed_drivers: Some(&drivers),
            ..Default::default()
        };
        let dataset = Dataset::open_ex(path, options).map_err(gdal_err)?;
        Ok(Self {
            dataset,
            path: path.to_path_buf(),
        })
    }

    /// 文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 实际打开数据集的驱动短名（如 `OpenFileGDB`）。
    pub fn driver_name(&self) -> String {
        self.dataset.driver().short_name()
    }

    /// 图层数量。
    pub fn layer_count(&self) -> usize {
        self.dataset.layer_count()
    }

    /// 全部图层名（按索引顺序）。
    pub fn layer_names(&self) -> Vec<String> {
        (0..self.layer_count())
            .filter_map(|index| self.dataset.layer(index).ok().map(|layer| layer.name()))
            .collect()
    }

    /// 指定索引图层的元数据。
    pub fn layer_info(&self, index: usize) -> Result<GdalLayerInfo> {
        let layer = self.dataset.layer(index).map_err(gdal_err)?;
        layer_info(&layer)
    }

    /// 全部图层的元数据。
    pub fn layers(&self) -> Result<Vec<GdalLayerInfo>> {
        (0..self.layer_count())
            .map(|index| self.layer_info(index))
            .collect()
    }

    /// 按名称查找图层元数据。
    pub fn layer_info_by_name(&self, name: &str) -> Result<GdalLayerInfo> {
        let layer = self.layer_by_name(name)?;
        layer_info(&layer)
    }

    fn layer_by_name(&self, name: &str) -> Result<Layer<'_>> {
        for index in 0..self.layer_count() {
            let layer = self.dataset.layer(index).map_err(gdal_err)?;
            if layer.name() == name {
                return Ok(layer);
            }
        }
        Err(DataError::Gdal(format!("找不到矢量图层: {name}")))
    }

    /// 读取指定索引图层的全部要素。
    pub fn read_layer(&self, index: usize) -> Result<GdalLayerData> {
        self.read_layer_filtered(index, None)
    }

    /// 按名称读取图层的全部要素。
    pub fn read_layer_by_name(&self, name: &str) -> Result<GdalLayerData> {
        let index = (0..self.layer_count())
            .find(|index| {
                self.dataset
                    .layer(*index)
                    .is_ok_and(|layer| layer.name() == name)
            })
            .ok_or_else(|| DataError::Gdal(format!("找不到矢量图层: {name}")))?;
        self.read_layer(index)
    }

    /// 读取指定索引图层的要素，可选矩形空间过滤（由驱动下推）。
    pub fn read_layer_filtered(
        &self,
        index: usize,
        filter: Option<Extent>,
    ) -> Result<GdalLayerData> {
        let mut layer = self.dataset.layer(index).map_err(gdal_err)?;
        let info = layer_info(&layer)?;
        if let Some(extent) = filter {
            layer.set_spatial_filter_rect(extent.min_x, extent.min_y, extent.max_x, extent.max_y);
        }
        let mut features = Vec::new();
        for feature in layer.features() {
            let fid = feature.fid();
            let (geometry_type, wkb, geometry) = match feature.geometry() {
                Some(geom) => {
                    let geometry_type = Some(geometry_type_to_name(geom.geometry_type()));
                    match geom.wkb() {
                        Ok(wkb) => {
                            let parsed = parse_wkb(&wkb).unwrap_or_default();
                            (geometry_type, Some(wkb), parsed)
                        }
                        Err(_) => (geometry_type, None, None),
                    }
                }
                None => (None, None, None),
            };
            let attributes = feature
                .fields()
                .map(|(_name, value)| match value {
                    Some(value) => field_value_to_scalar(value),
                    None => Scalar::Null,
                })
                .collect();
            features.push(GdalFeature {
                fid,
                geometry_type,
                geometry,
                wkb,
                attributes,
            });
        }
        Ok(GdalLayerData { info, features })
    }
}

fn layer_info(layer: &Layer<'_>) -> Result<GdalLayerInfo> {
    let defn = layer.defn();
    let geometry_type = geometry_type_to_name(defn.geometry_type());
    let (crs, epsg) = match layer.spatial_ref() {
        Some(srs) => crs_from_spatial_ref(&srs),
        None => (None, None),
    };
    let extent = layer.try_get_extent().ok().flatten().and_then(|envelope| {
        Extent::new(envelope.MinX, envelope.MinY, envelope.MaxX, envelope.MaxY).ok()
    });
    let fields = defn
        .fields()
        .map(|field| GdalFieldInfo {
            name: field.name(),
            field_type: field_type_to_name(field.field_type()),
            nullable: field.is_nullable(),
            width: field.width(),
            precision: field.precision(),
        })
        .collect();
    Ok(GdalLayerInfo {
        name: layer.name(),
        feature_count: layer.feature_count(),
        geometry_type,
        crs,
        epsg,
        extent,
        fields,
    })
}

fn field_value_to_scalar(value: ::gdal::vector::FieldValue) -> Scalar {
    use ::gdal::vector::FieldValue;
    match value {
        FieldValue::IntegerValue(value) => Scalar::Int32(value),
        FieldValue::IntegerListValue(values) => Scalar::Utf8(join_display(values.iter())),
        FieldValue::Integer64Value(value) => Scalar::Int64(value),
        FieldValue::Integer64ListValue(values) => Scalar::Utf8(join_display(values.iter())),
        FieldValue::StringValue(value) => Scalar::Utf8(value),
        FieldValue::StringListValue(values) => Scalar::Utf8(values.join(",")),
        FieldValue::RealValue(value) => Scalar::Float64(value),
        FieldValue::RealListValue(values) => Scalar::Utf8(join_display(values.iter())),
        FieldValue::DateValue(value) => Scalar::Utf8(value.to_string()),
        FieldValue::DateTimeValue(value) => Scalar::Utf8(value.to_string()),
    }
}

fn join_display<'a, T: std::fmt::Display + 'a>(values: impl Iterator<Item = &'a T>) -> String {
    values
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// GDAL 栅格数据集元数据。
#[derive(Debug, Clone, PartialEq)]
pub struct GdalRasterInfo {
    /// 宽度（列数）。
    pub width: u32,
    /// 高度（行数）。
    pub height: u32,
    /// 波段数。
    pub bands: u16,
    /// 首波段样本数据类型。
    pub data_type: RasterDataType,
    /// 仿射地理变换。
    pub transform: GeoTransform,
    /// 坐标参考系（`EPSG:xxxx` 或 WKT）。
    pub crs: Option<String>,
    /// EPSG 代码（可识别时）。
    pub epsg: Option<u32>,
    /// 首波段 NoData。
    pub nodata: Option<f64>,
    /// 驱动短名（如 `GTiff`）。
    pub driver: String,
    /// 首波段块大小（宽、高）。
    pub block_size: (u32, u32),
}

/// GDAL 栅格数据集（GeoTIFF 等栅格驱动）。
pub struct GdalRaster {
    dataset: Dataset,
    path: PathBuf,
}

impl GdalRaster {
    /// 打开栅格数据集。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let dataset = Dataset::open(path).map_err(gdal_err)?;
        Ok(Self {
            dataset,
            path: path.to_path_buf(),
        })
    }

    /// 文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 实际打开数据集的驱动短名。
    pub fn driver_name(&self) -> String {
        self.dataset.driver().short_name()
    }

    /// 读取栅格元数据。
    pub fn info(&self) -> Result<GdalRasterInfo> {
        let (width, height) = self.dataset.raster_size();
        let bands = self.dataset.raster_count();
        if bands == 0 {
            return Err(DataError::InvalidRaster(format!(
                "{} 不含栅格波段",
                self.path.display()
            )));
        }
        let band = self.dataset.rasterband(1).map_err(gdal_err)?;
        let data_type = map_gdal_data_type(band.band_type())?;
        let transform_values: GdalGeoTransform = self.dataset.geo_transform().map_err(gdal_err)?;
        let transform = GeoTransform::from_gdal(transform_values);
        let (crs, epsg) = match self.dataset.spatial_ref() {
            Ok(srs) => crs_from_spatial_ref(&srs),
            Err(_) => {
                let wkt = self.dataset.projection();
                let crs = if wkt.trim().is_empty() {
                    None
                } else {
                    Some(wkt)
                };
                (crs, None)
            }
        };
        let nodata = band.no_data_value();
        let block = band.block_size();
        Ok(GdalRasterInfo {
            width: u32::try_from(width).unwrap_or(u32::MAX),
            height: u32::try_from(height).unwrap_or(u32::MAX),
            bands: u16::try_from(bands).unwrap_or(u16::MAX),
            data_type,
            transform,
            crs,
            epsg,
            nodata,
            driver: self.dataset.driver().short_name(),
            block_size: (
                u32::try_from(block.0).unwrap_or(u32::MAX),
                u32::try_from(block.1).unwrap_or(u32::MAX),
            ),
        })
    }

    /// 按窗口读取栅格（窗口自动裁剪到图像范围，输出波段交错、行优先的 [`RasterTile`]）。
    pub fn read_window(&self, window: RasterWindow) -> Result<RasterTile> {
        let info = self.info()?;
        let x0 = window.x.min(info.width);
        let y0 = window.y.min(info.height);
        let x1 = window.right().min(info.width);
        let y1 = window.bottom().min(info.height);
        if x1 <= x0 || y1 <= y0 {
            return RasterTile::new(
                0,
                0,
                info.bands,
                info.data_type,
                RasterData::zeros(info.data_type, 0),
                info.nodata,
            );
        }
        let out_w = (x1 - x0) as usize;
        let out_h = (y1 - y0) as usize;
        let bands = info.bands as usize;
        let mut values = vec![0.0f64; out_w * out_h * bands];
        for band_index in 0..bands {
            let band = self.dataset.rasterband(band_index + 1).map_err(gdal_err)?;
            let buffer = band
                .read_as::<f64>(
                    (x0 as isize, y0 as isize),
                    (out_w, out_h),
                    (out_w, out_h),
                    None,
                )
                .map_err(gdal_err)?;
            let data = buffer.data();
            if data.len() != out_w * out_h {
                return Err(DataError::InvalidRaster(format!(
                    "GDAL 读取样本数 {} 与窗口 {}x{} 不一致",
                    data.len(),
                    out_w,
                    out_h
                )));
            }
            for pixel in 0..out_w * out_h {
                values[pixel * bands + band_index] = data[pixel];
            }
        }
        let data = RasterData::from_f64_values(info.data_type, &values);
        RasterTile::new(
            x1 - x0,
            y1 - y0,
            info.bands,
            info.data_type,
            data,
            info.nodata,
        )
    }
}

fn map_gdal_data_type(data_type: GdalDataType) -> Result<RasterDataType> {
    Ok(match data_type {
        GdalDataType::UInt8 => RasterDataType::UInt8,
        GdalDataType::Int8 => RasterDataType::Int8,
        GdalDataType::UInt16 => RasterDataType::UInt16,
        GdalDataType::Int16 => RasterDataType::Int16,
        GdalDataType::UInt32 => RasterDataType::UInt32,
        GdalDataType::Int32 => RasterDataType::Int32,
        GdalDataType::Float32 => RasterDataType::Float32,
        GdalDataType::Float64 => RasterDataType::Float64,
        other => {
            return Err(DataError::UnsupportedRaster(format!(
                "GDAL 数据类型不受支持: {other:?}"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::raster::GeoTiff;
    use ::gdal::raster::Buffer;

    /// GDAL 全局状态在多测试并发时可能有竞争（文件写入与打开），串行化测试。
    static GDAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("hgis-gdal-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).expect("创建临时目录");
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

    fn fixture_fgdb() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/fixtures/filegdb/test3005.gdb")
    }

    #[test]
    fn gdal_bundled_runtime_and_drivers() {
        let _guard = GDAL_TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let version = gdal_version();
        assert!(version.contains("GDAL 3."), "版本: {version}");
        let release = gdal_release_name();
        let major = release
            .split('.')
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .unwrap_or(0);
        assert!(major >= 3, "发行版本: {release}");
        for driver in [
            "OpenFileGDB",
            "GTiff",
            "GeoJSON",
            "ESRI Shapefile",
            "FlatGeobuf",
            "CSV",
            "MEM",
            "VRT",
        ] {
            assert!(has_driver(driver), "缺少驱动 {driver}");
        }
        assert!(!has_driver("不存在的驱动"));
        let names = driver_names();
        assert!(names.iter().any(|name| name == "OpenFileGDB"));
        assert!(names.iter().any(|name| name == "GTiff"));
        assert!(names.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn fgdb_reads_layers_schema_crs_and_geometries() {
        let _guard = GDAL_TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let path = fixture_fgdb();
        assert!(path.exists(), "缺少 FileGDB 样例: {}", path.display());
        let dataset = GdalVectorDataset::open(&path).expect("打开 FileGDB");
        assert_eq!(dataset.driver_name(), "OpenFileGDB");
        assert_eq!(dataset.path(), path.as_path());
        assert!(dataset.layer_count() >= 1);
        let names = dataset.layer_names();
        assert_eq!(names.len(), dataset.layer_count());
        assert!(!names[0].is_empty());

        let layers = dataset.layers().expect("枚举图层");
        let info = &layers[0];
        assert!(!info.name.is_empty());
        assert!(info.feature_count >= 1, "图层 {} 无要素", info.name);
        assert!(!info.geometry_type.is_empty());
        assert_eq!(info.epsg, Some(3005), "CRS: {:?}", info.crs);
        assert_eq!(info.crs.as_deref(), Some("EPSG:3005"));
        assert!(!info.fields.is_empty());
        assert!(info.fields.iter().all(|field| !field.name.is_empty()));
        assert!(info.fields.iter().all(|field| !field.field_type.is_empty()));
        let extent = info.extent.expect("图层范围");
        assert!(extent.width() >= 0.0 && extent.height() >= 0.0);
        assert!(extent.min_x.is_finite() && extent.max_y.is_finite());

        let data = dataset.read_layer(0).expect("读取图层");
        assert_eq!(data.info, *info);
        assert_eq!(data.features.len() as u64, info.feature_count);
        let field_count = data.info.fields.len();
        let mut geometry_count = 0usize;
        for feature in &data.features {
            assert_eq!(feature.attributes.len(), field_count);
            assert!(feature.fid.is_some());
            if let Some(wkb) = &feature.wkb {
                geometry_count += 1;
                assert!(!wkb.is_empty());
                assert!(
                    feature.geometry.is_some(),
                    "WKB 解析失败: {:?}",
                    feature.geometry_type
                );
                assert!(
                    feature
                        .geometry_type
                        .as_deref()
                        .is_some_and(|name| !name.is_empty())
                );
            } else {
                assert!(feature.geometry.is_none());
            }
        }
        assert!(geometry_count >= 1, "样例图层应包含几何");

        // 按名称读取与按索引一致
        let by_name = dataset.read_layer_by_name(&info.name).expect("按名称读取");
        assert_eq!(by_name, data);
        let info_by_name = dataset
            .layer_info_by_name(&info.name)
            .expect("按名称查询元数据");
        assert_eq!(info_by_name, *info);
        assert!(matches!(
            dataset.layer_info_by_name("不存在的图层"),
            Err(DataError::Gdal(_))
        ));
    }

    #[test]
    fn fgdb_spatial_filter_and_error_paths() {
        let _guard = GDAL_TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let path = fixture_fgdb();
        let dataset = GdalVectorDataset::open(&path).expect("打开 FileGDB");
        let data = dataset.read_layer(0).expect("读取图层");
        let total = data.features.len();
        let extent = data.info.extent.expect("范围");

        // 覆盖全范围的过滤结果与全量一致
        let all = dataset
            .read_layer_filtered(0, Some(extent))
            .expect("全范围过滤");
        assert_eq!(all.features.len(), total);

        // 以首个带几何要素的包络过滤：至少命中该要素且不超过全量
        let first_bbox = data
            .features
            .iter()
            .find_map(|feature| feature.geometry.as_ref().and_then(|geom| geom.bbox()))
            .expect("首个几何范围");
        let tiny = Extent::new(
            first_bbox.min_x - 1e-6,
            first_bbox.min_y - 1e-6,
            first_bbox.max_x + 1e-6,
            first_bbox.max_y + 1e-6,
        )
        .expect("过滤范围");
        let filtered = dataset
            .read_layer_filtered(0, Some(tiny))
            .expect("局域过滤");
        assert!(!filtered.features.is_empty());
        assert!(filtered.features.len() <= total);
        assert_eq!(filtered.info, data.info);

        // 与范围完全不相交的过滤结果为空
        let outside = Extent::new(1.0e9, 1.0e9, 1.0e9 + 1.0, 1.0e9 + 1.0).expect("外部范围");
        let none = dataset
            .read_layer_filtered(0, Some(outside))
            .expect("外部过滤");
        assert!(none.features.is_empty());

        // 指定驱动打开
        let explicit =
            GdalVectorDataset::open_with_driver("OpenFileGDB", &path).expect("指定驱动打开");
        assert_eq!(explicit.driver_name(), "OpenFileGDB");
        assert!(
            matches!(
                GdalVectorDataset::open_with_driver("GTiff", &path),
                Err(DataError::Gdal(_))
            ),
            "以栅格驱动打开矢量数据应失败"
        );

        // 错误路径
        assert!(matches!(
            GdalVectorDataset::open(fixture_fgdb().join("missing.gdb")),
            Err(DataError::Gdal(_))
        ));
        let dir = TempDir::new("invalid");
        let invalid = dir.path().join("bad.gdb");
        fs::write(&invalid, b"not a filegdb").expect("写入非法文件");
        assert!(matches!(
            GdalVectorDataset::open(&invalid),
            Err(DataError::Gdal(_))
        ));
        assert!(matches!(dataset.layer_info(99), Err(DataError::Gdal(_))));
        assert!(matches!(dataset.read_layer(99), Err(DataError::Gdal(_))));
        assert!(matches!(
            dataset.read_layer_by_name("不存在"),
            Err(DataError::Gdal(_))
        ));
    }

    #[test]
    fn gdal_raster_reads_geotiff_and_matches_pure_rust_geotiff() {
        let _guard = GDAL_TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner());
        let dir = TempDir::new("raster");
        let path = dir.path().join("dem.tif");
        let width = 6usize;
        let height = 4usize;
        let band0: Vec<f32> = (0..height)
            .flat_map(|row| (0..width).map(move |col| (row * 10 + col) as f32))
            .collect();
        let band1: Vec<f32> = (0..height)
            .flat_map(|row| (0..width).map(move |col| (1000 + row * 10 + col) as f32))
            .collect();
        let transform: GdalGeoTransform = [100.0, 2.0, 0.0, 200.0, 0.0, -2.0];
        {
            let driver = DriverManager::get_driver_by_name("GTiff").expect("GTiff 驱动");
            let mut dataset = driver
                .create_with_band_type::<f32, _>(&path, width, height, 2)
                .expect("创建 GeoTIFF");
            dataset.set_geo_transform(&transform).expect("设置地理变换");
            let srs = SpatialRef::from_epsg(32650).expect("EPSG:32650");
            dataset.set_spatial_ref(&srs).expect("设置 CRS");
            {
                let mut band = dataset.rasterband(1).expect("波段 1");
                band.set_no_data_value(Some(-9999.0)).expect("设置 NoData");
                let mut buffer = Buffer::new((width, height), band0.clone());
                band.write((0, 0), (width, height), &mut buffer)
                    .expect("写入波段 1");
            }
            {
                let mut band = dataset.rasterband(2).expect("波段 2");
                band.set_no_data_value(Some(-9999.0)).expect("设置 NoData");
                let mut buffer = Buffer::new((width, height), band1.clone());
                band.write((0, 0), (width, height), &mut buffer)
                    .expect("写入波段 2");
            }
            dataset.flush_cache().expect("刷盘");
        }
        assert!(path.exists());

        // GDAL 侧读取
        let gdal_raster = GdalRaster::open(&path).expect("GDAL 打开 GeoTIFF");
        assert_eq!(gdal_raster.path(), path.as_path());
        assert_eq!(gdal_raster.driver_name(), "GTiff");
        let info = gdal_raster.info().expect("GDAL 元数据");
        assert_eq!((info.width, info.height, info.bands), (6, 4, 2));
        assert_eq!(info.data_type, RasterDataType::Float32);
        assert_eq!(info.transform.to_gdal(), transform);
        assert_eq!(info.epsg, Some(32650));
        assert_eq!(info.crs.as_deref(), Some("EPSG:32650"));
        assert_eq!(info.nodata, Some(-9999.0));
        assert_eq!(info.driver, "GTiff");
        assert!(info.block_size.0 >= 1 && info.block_size.1 >= 1);

        let full = gdal_raster
            .read_window(RasterWindow::new(0, 0, 6, 4))
            .expect("GDAL 读取全图");
        assert_eq!((full.width, full.height, full.bands), (6, 4, 2));
        for row in 0..4u32 {
            for col in 0..6u32 {
                let index = (row * 6 + col) as usize;
                assert_eq!(full.value(0, col, row), Some(f64::from(band0[index])));
                assert_eq!(full.value(1, col, row), Some(f64::from(band1[index])));
            }
        }
        let partial = gdal_raster
            .read_window(RasterWindow::new(1, 1, 3, 2))
            .expect("GDAL 读取部分窗口");
        assert_eq!((partial.width, partial.height, partial.bands), (3, 2, 2));
        assert_eq!(partial.value(0, 0, 0), Some(11.0));
        assert_eq!(partial.value(1, 2, 1), Some(1023.0));
        let clipped = gdal_raster
            .read_window(RasterWindow::new(5, 3, 10, 10))
            .expect("GDAL 越界裁剪");
        assert_eq!((clipped.width, clipped.height), (1, 1));
        assert_eq!(clipped.value(0, 0, 0), Some(35.0));
        let outside = gdal_raster
            .read_window(RasterWindow::new(10, 10, 2, 2))
            .expect("GDAL 越界窗口");
        assert!(outside.is_empty());

        // 纯 Rust GeoTIFF 路径交叉验证
        let rust_raster = GeoTiff::open(&path).expect("纯 Rust 打开 GeoTIFF");
        assert_eq!(rust_raster.width(), info.width);
        assert_eq!(rust_raster.height(), info.height);
        assert_eq!(rust_raster.bands(), info.bands);
        assert_eq!(rust_raster.data_type(), info.data_type);
        assert_eq!(rust_raster.base().transform.to_gdal(), transform);
        assert_eq!(rust_raster.epsg(), info.epsg);
        assert_eq!(rust_raster.crs(), info.crs.as_deref());
        assert_eq!(rust_raster.nodata(), info.nodata);
        let rust_full = rust_raster
            .read_window(RasterWindow::new(0, 0, 6, 4))
            .expect("纯 Rust 读取全图");
        assert_eq!(rust_full.data, full.data);
        let rust_partial = rust_raster
            .read_window(RasterWindow::new(1, 1, 3, 2))
            .expect("纯 Rust 读取部分窗口");
        assert_eq!(rust_partial.data, partial.data);

        // 错误路径
        assert!(matches!(
            GdalRaster::open(dir.path().join("missing.tif")),
            Err(DataError::Gdal(_))
        ));
        let invalid = dir.path().join("invalid.tif");
        fs::write(&invalid, b"not a tiff").expect("写入非法文件");
        assert!(matches!(
            GdalRaster::open(&invalid),
            Err(DataError::Gdal(_))
        ));
    }
}
