//! Shapefile 数据提供者：将 [`ShapefileLayer`] 接入统一的 [`DataProvider`] 扫描接口。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hgis_geom::Extent;

use crate::error::Result;
use crate::model::Schema;
use crate::provider::{BoxStream, DataProvider, FeatureBatch, InMemoryProvider, ScanRequest};
use crate::shp::encoding::DbfEncoding;
use crate::shp::loss::LossNotice;
use crate::shp::{ShapefileLayer, read_shapefile};

/// Shapefile 图层提供者（过滤下推、取消、进度由内嵌 [`InMemoryProvider`] 提供）。
#[derive(Debug, Clone)]
pub struct ShapefileProvider {
    inner: InMemoryProvider,
    layer: Arc<ShapefileLayer>,
    source: PathBuf,
}

impl ShapefileProvider {
    /// 打开并读取 Shapefile，构造提供者。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let source = path.as_ref().to_path_buf();
        let layer = read_shapefile(&source)?;
        Ok(Self::from_layer(layer, source))
    }

    /// 由已读取的图层构造提供者。
    pub fn from_layer(layer: ShapefileLayer, source: impl Into<PathBuf>) -> Self {
        let collection = Arc::new(layer.collection().clone());
        let inner = InMemoryProvider::from_shared(collection);
        Self {
            inner,
            layer: Arc::new(layer),
            source: source.into(),
        }
    }

    /// 底层图层（要素集合、损失通知、编码、CRS 等）。
    pub fn layer(&self) -> &ShapefileLayer {
        &self.layer
    }

    /// 读取损失通知。
    pub fn loss_notices(&self) -> &[LossNotice] {
        self.layer.loss_notices()
    }

    /// DBF 编码判定结果。
    pub fn encoding(&self) -> Option<DbfEncoding> {
        self.layer.encoding()
    }

    /// 数据源路径。
    pub fn source(&self) -> &Path {
        &self.source
    }
}

impl DataProvider for ShapefileProvider {
    fn schema(&self) -> &Schema {
        self.inner.schema()
    }

    fn extent(&self) -> Option<Extent> {
        self.inner.extent()
    }

    fn crs(&self) -> Option<&str> {
        self.inner.crs()
    }

    fn row_count(&self) -> Option<u64> {
        self.inner.row_count()
    }

    fn scan(&self, request: ScanRequest) -> BoxStream<Result<FeatureBatch>> {
        self.inner.scan(request)
    }
}
