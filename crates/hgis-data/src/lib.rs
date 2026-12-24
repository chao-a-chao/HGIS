//! L2 · 数据层：GeoArrow 要素模型、格式 Provider、空间索引、SQL、栅格与瓦片缓存。
//!
//! 分层规则：只允许依赖 L0–L1。

pub mod csv;
pub mod error;
pub mod geojson;
pub mod gpkg;
pub mod model;
pub mod provider;
pub mod shp;

pub use csv::{CsvEncoding, CsvLayer, CsvOptions, CsvProvider, read_csv, read_csv_with};
pub use error::{DataError, Result};
pub use geojson::{GeoJsonLayer, GeoJsonOptions, GeoJsonProvider, read_geojson, read_geojson_with};
pub use gpkg::{
    GeoPackage, GeoPackageLayerData, GeoPackageLayerInfo, GeoPackageProvider, GpbGeometry,
    GpkgScanPlan, GpkgScanStats, parse_gpb,
};
pub use model::{
    Bitmap, BitmapBuilder, Column, ColumnBuilder, CoordDim, Feature, FeatureCollection,
    FeatureCollectionBuilder, Field, FieldType, GeometryArray, GeometryArrayBuilder, RowIter,
    RowView, Scalar, Schema,
};
pub use provider::{
    BoxStream, CompareOp, DataProvider, FeatureBatch, InMemoryProvider, Predicate,
    ProgressCallback, PushdownPlan, ScanFilter, ScanProgress, ScanRequest, ScanStats,
    StreamScanPlan, StreamScanStats,
};

/// 本 crate 在分层架构中的层级（L2）。
pub const LAYER: u8 = 2;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_geom::LAYER];
