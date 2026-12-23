//! 几何层错误类型。

use hgis_core::HgisError;

/// 几何/坐标层错误。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GeomError {
    #[error("坐标无效: {0}")]
    InvalidCoord(String),
    #[error("范围无效: {0}")]
    InvalidExtent(String),
    #[error("几何无效: {0}")]
    InvalidGeometry(String),
    #[error("单位换算无效: {0}")]
    InvalidUnit(String),
    #[error("PROJ 错误: {0}")]
    Proj(String),
    #[error("CRS 错误: {0}")]
    Crs(String),
}

impl From<GeomError> for HgisError {
    fn from(value: GeomError) -> Self {
        HgisError::InvalidInput(value.to_string())
    }
}

/// 几何层统一 `Result` 别名。
pub type Result<T> = std::result::Result<T, GeomError>;
