//! 数据层错误类型。

use hgis_core::HgisError;
use hgis_geom::GeomError;

/// 数据层错误。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DataError {
    #[error("Schema 无效: {0}")]
    InvalidSchema(String),
    #[error("属性列无效: {0}")]
    InvalidColumn(String),
    #[error("几何数组无效: {0}")]
    InvalidGeometry(String),
    #[error("选择位图无效: {0}")]
    InvalidSelection(String),
    #[error("追加要素失败: {0}")]
    Append(String),
    #[error("扫描过滤无效: {0}")]
    InvalidFilter(String),
    #[error("扫描请求无效: {0}")]
    InvalidRequest(String),
    #[error("Shapefile 无效: {0}")]
    InvalidShapefile(String),
    #[error("GeoPackage 无效: {0}")]
    InvalidGeoPackage(String),
    #[error("GeoJSON 无效: {0}")]
    InvalidGeoJson(String),
    #[error("CSV 无效: {0}")]
    InvalidCsv(String),
    #[error("栅格数据无效: {0}")]
    InvalidRaster(String),
    #[error("不支持的栅格特性: {0}")]
    UnsupportedRaster(String),
    #[error("GDAL 错误: {0}")]
    Gdal(String),
    #[error("SQLite 错误: {0}")]
    Sqlite(String),
    #[error("I/O 错误: {0}")]
    Io(String),
    #[error("操作已取消")]
    Cancelled,
    #[error("几何错误: {0}")]
    Geom(#[from] GeomError),
}

impl From<rusqlite::Error> for DataError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err.to_string())
    }
}

impl From<std::io::Error> for DataError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<DataError> for HgisError {
    fn from(value: DataError) -> Self {
        match value {
            DataError::Cancelled => HgisError::Cancelled,
            other => HgisError::InvalidInput(other.to_string()),
        }
    }
}

/// 数据层统一 `Result` 别名。
pub type Result<T> = std::result::Result<T, DataError>;
