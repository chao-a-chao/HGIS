//! L1 · 几何与坐标：坐标、几何、测地、CRS/投影、空间谓词、简化、三角化。
//!
//! 分层规则：只允许依赖 L0 `hgis-core`。
//!
//! T0010 提供基础几何模型（[`Coord`]、[`Point`]、[`LineString`]、[`Polygon`]、
//! `Multi*`、[`Geometry`]）、外包矩形 [`Extent`]、单位换算 [`units`] 与
//! GeoArrow 互转占位 [`geoarrow`]。

#[cfg(feature = "proj")]
pub mod china;
pub mod coord;
#[cfg(feature = "proj")]
pub mod crs;
pub mod error;
pub mod extent;
pub mod geoarrow;
pub mod geodesic;
pub mod geometry;
#[cfg(feature = "proj")]
pub mod proj;
#[cfg(feature = "proj")]
pub mod transform;
pub mod units;

#[cfg(feature = "proj")]
pub use china::{
    ChinaDatum, GaussKrugerBand, GaussKrugerZone, LocalGaussKruger, SevenParameter,
    gauss_kruger_epsg, normalize_zone_easting,
};
pub use coord::Coord;
#[cfg(feature = "proj")]
pub use crs::{Crs, CrsDialect, CrsKind};
pub use error::{GeomError, Result};
pub use extent::Extent;
pub use geoarrow::{CoordLayout, GeoArrowPlaceholder, GeoArrowType, ToGeoArrow};
pub use geodesic::{Ellipsoid, GeodesicArea, GeodesicDirect, GeodesicInverse, GeodesicSolver};
pub use geometry::{
    Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};
#[cfg(feature = "proj")]
pub use transform::{
    TransformInfo, TransformOutcome, TransformPipeline, TransformSession, TransformStats,
    TransformWarning,
};
pub use units::{AngleUnit, AreaUnit, LinearUnit, convert_angle, convert_area, convert_length};

/// 本 crate 在分层架构中的层级（L1）。
pub const LAYER: u8 = 1;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[hgis_core::LAYER];
