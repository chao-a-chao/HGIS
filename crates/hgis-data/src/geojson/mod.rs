//! GeoJSON / NDJSON 读取：流式解析、Schema 推断与 [`DataProvider`](crate::provider::DataProvider) 适配。
//!
//! 读取口径详见 `docs/07-GeoJSON与CSV读取口径.md`：
//! - 支持 FeatureCollection、NDJSON、顶层 Feature / 要素数组与裸几何；
//! - 前 N 个要素（默认 1000）推断属性类型与几何类型，属性顺序按首次出现顺序保留；
//! - 缺省 CRS 为 `EPSG:4326`（RFC 7946），兼容旧式 `crs` 成员；
//! - 整层读取 [`read_geojson`] 一次性收集；流式扫描使用 [`GeoJsonProvider`]，按需逐要素读取。

pub mod provider;
mod reader;
#[cfg(test)]
mod tests;

pub use provider::GeoJsonProvider;

use std::path::Path;

use crate::error::Result;
use crate::model::{FeatureCollection, Schema};
use crate::provider::streaming::{RowSource, collect_rows};

use reader::{GeoJsonLayout, GeoJsonRowSource, sample_layout};

/// GeoJSON 读取选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoJsonOptions {
    sample_size: usize,
}

impl Default for GeoJsonOptions {
    fn default() -> Self {
        Self { sample_size: 1000 }
    }
}

impl GeoJsonOptions {
    /// 默认选项（抽样 1000 个要素推断 Schema）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置 Schema 推断抽样要素数量（至少按 1 处理）。
    pub fn with_sample_size(mut self, sample_size: usize) -> Self {
        self.sample_size = sample_size;
        self
    }

    /// Schema 推断抽样要素数量。
    pub fn sample_size(&self) -> usize {
        self.sample_size
    }
}

/// 整层读取结果。
#[derive(Debug, Clone)]
pub struct GeoJsonLayer {
    /// 推断出的 Schema。
    pub schema: Schema,
    /// 全部要素集合。
    pub collection: FeatureCollection,
    /// 归一化后的 CRS（缺省 `EPSG:4326`）。
    pub crs: Option<String>,
    /// 读取警告（字段重命名、混合几何类型、类型转换失败等，最多保留 100 条）。
    pub warnings: Vec<String>,
    /// 要素数量。
    pub feature_count: usize,
    /// Schema 推断抽样到的要素数量。
    pub sampled_features: usize,
}

/// 以默认选项整层读取 GeoJSON / NDJSON 文件。
pub fn read_geojson(path: impl AsRef<Path>) -> Result<GeoJsonLayer> {
    read_geojson_with(path, &GeoJsonOptions::default())
}

/// 以指定选项整层读取 GeoJSON / NDJSON 文件（先抽样推断 Schema，再逐要素读取）。
pub fn read_geojson_with(path: impl AsRef<Path>, options: &GeoJsonOptions) -> Result<GeoJsonLayer> {
    let path = path.as_ref();
    let layout = sample_layout(path, options)?;
    let reader = reader::open_reader(path)?;
    let mut source = GeoJsonRowSource::new(reader, layout.clone());
    let collection = collect_rows(&mut source, &layout.schema, layout.crs.as_deref())?;
    let mut warnings = layout.warnings.clone();
    warnings.extend(source.take_warnings());
    Ok(GeoJsonLayer {
        schema: layout.schema.clone(),
        feature_count: collection.len(),
        collection,
        crs: layout.crs,
        warnings,
        sampled_features: layout.sampled_features,
    })
}

/// 供 Provider 复用的布局访问（crate 内部）。
pub(crate) fn layout_of(path: &Path, options: &GeoJsonOptions) -> Result<GeoJsonLayout> {
    sample_layout(path, options)
}
