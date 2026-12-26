//! L2 · 数据层：GeoArrow 要素模型、格式 Provider、空间索引、SQL、栅格与瓦片缓存。
//!
//! 分层规则：只允许依赖 L0–L1。

pub mod csv;
pub mod error;
pub mod geojson;
pub mod gpkg;
pub mod index;
pub mod model;
pub mod provider;
pub mod raster;
pub mod shp;
pub mod table;
pub mod where_clause;

#[cfg(feature = "gdal")]
pub mod gdal;

pub use csv::{CsvEncoding, CsvLayer, CsvOptions, CsvProvider, read_csv, read_csv_with};
pub use error::{DataError, Result};
pub use geojson::{GeoJsonLayer, GeoJsonOptions, GeoJsonProvider, read_geojson, read_geojson_with};
pub use gpkg::{
    GeoPackage, GeoPackageLayerData, GeoPackageLayerInfo, GeoPackageProvider, GpbGeometry,
    GpkgScanPlan, GpkgScanStats, parse_gpb,
};
pub use index::{
    DEFAULT_NODE_SIZE, IndexFingerprint, IndexOptions, RTree, SpatialIndex, cache_path_for_source,
    index_cache_path, read_hgisindex, remove_index_cache, write_hgisindex,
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
pub use raster::{
    ByteRangeSource, ChunkKind, ChunkLayout, DEFAULT_TILE_CACHE_BYTES, FileRangeSource, GeoTiff,
    GeoTransform, HttpRangeSource, OverviewInfo, OverviewLevelSummary, OverviewOptions,
    RangeReader, RasterData, RasterDataType, RasterLevelInfo, RasterTile, RasterView, RasterWindow,
    Resampling, TileCacheStats,
};
pub use table::{
    Aggregate, DEFAULT_PAGE_SIZE, JoinField, JoinMode, JoinStatus, JoinedTable, MAX_SORT_CACHE,
    SortKey, Table, TablePage, TableQuery, TableRow,
};
pub use where_clause::{
    BinaryOp, CompiledWhere, Expr, Function, Span, SqlBool, UnaryOp, WhereClause, WhereClauseError,
    compile_where_clause, filter_collection, parse_where_clause,
};

/// 本 crate 在分层架构中的层级（L2）。
pub const LAYER: u8 = 2;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER, hgis_geom::LAYER];
