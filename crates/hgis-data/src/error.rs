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
    #[error("几何错误: {0}")]
    Geom(#[from] GeomError),
}

impl From<DataError> for HgisError {
    fn from(value: DataError) -> Self {
        HgisError::InvalidInput(value.to_string())
    }
}

/// 数据层统一 `Result` 别名。
pub type Result<T> = std::result::Result<T, DataError>;
