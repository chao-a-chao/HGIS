//! GeoTIFF 读取：地理变换、GeoKey/CRS、NoData、多波段、分块按需解码、概览层与瓦片缓存。
//!
//! 读取口径详见 `docs/08-GeoTIFF与栅格读取口径.md`：
//! - 基础层为 TIFF 首个 IFD，后续 IFD 中尺寸小于基础层或带 `NewSubfileType` 降采样标记的作为内嵌概览层；
//! - 每次读取窗口只解码与窗口相交的瓦片/条带，解码结果进入有容量上限的 LRU 缓存；
//! - 概览缓存（`<文件>.hgisovr`）与内存生成的概览层以原始交错字节保存，按行块读取。

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use hgis_geom::Extent;
use tiff::TiffError;
use tiff::decoder::ifd::Value;
use tiff::decoder::{ChunkType, Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::error::{DataError, Result};
use crate::raster::overview::{
    CacheFingerprint, CacheLevel, GeneratedLevel, OverviewInfo, OverviewLevelSummary,
    OverviewOptions, cache_path_for, downsample, fnv1a64, raw_chunk_layout, read_overview_cache,
    write_overview_cache,
};
use crate::raster::range::{ByteRangeSource, FileRangeSource, RangeReader};
use crate::raster::{
    ChunkKind, ChunkLayout, LevelStorage, RasterData, RasterDataType, RasterTile, RasterWindow,
};

/// 默认瓦片缓存容量（64 MiB）。
pub const DEFAULT_TILE_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// 栅格层级元数据（全分辨率基础层或概览层）。
#[derive(Debug, Clone)]
pub struct RasterLevelInfo {
    /// 宽度（列数）。
    pub width: u32,
    /// 高度（行数）。
    pub height: u32,
    /// 波段数。
    pub bands: u16,
    /// 样本数据类型。
    pub data_type: RasterDataType,
    /// 该层仿射变换（像素坐标 → 世界坐标）。
    pub transform: GeoTransform,
    /// 相对全分辨率的分辨率比例（`width / 基础层 width`，基础层为 1.0）。
    pub scale: f64,
    /// NoData 值。
    pub nodata: Option<f64>,
    /// 分块布局。
    pub chunk_layout: ChunkLayout,
    /// 是否内嵌于 TIFF 文件（基础层或 TIFF 内嵌概览）。
    pub embedded: bool,
    /// 是否来自概览缓存文件（`<文件>.hgisovr`）。
    pub from_cache: bool,
    /// 是否按波段平面存储（TIFF PlanarConfiguration = 2）。
    pub(crate) planar: bool,
    pub(crate) storage: LevelStorage,
}

impl RasterLevelInfo {
    /// 是否为概览层（分辨率低于基础层）。
    pub fn is_overview(&self) -> bool {
        self.scale < 1.0 - 1e-12
    }

    /// 该层地理范围（像素坐标四角转换后外包矩形）。
    pub fn extent(&self) -> Option<Extent> {
        self.transform.extent(self.width, self.height)
    }
}

/// GeoTIFF 仿射地理变换（像素坐标 → 世界坐标）。
///
/// 与 GDAL 六参数一致：
/// `x = origin_x + col * pixel_width + row * x_skew`；
/// `y = origin_y + col * y_skew + row * pixel_height`。
/// 北朝上栅格通常满足 `pixel_width > 0`、`pixel_height < 0`、`x_skew = y_skew = 0`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoTransform {
    /// 左上角原点 X（`gt[0]`）。
    pub origin_x: f64,
    /// 左上角原点 Y（`gt[3]`）。
    pub origin_y: f64,
    /// 列方向每像素 X 增量（`gt[1]`，通常为正）。
    pub pixel_width: f64,
    /// 行方向每像素 Y 增量（`gt[5]`，北朝上时为负）。
    pub pixel_height: f64,
    /// 行方向每行 X 增量（`gt[2]`，旋转/斜切，通常为 0）。
    pub x_skew: f64,
    /// 列方向每列 Y 增量（`gt[4]`，旋转/斜切，通常为 0）。
    pub y_skew: f64,
}

impl Default for GeoTransform {
    fn default() -> Self {
        Self::new(0.0, 0.0, 1.0, -1.0, 0.0, 0.0)
    }
}

impl GeoTransform {
    /// 由原始参数构造。
    pub const fn new(
        origin_x: f64,
        origin_y: f64,
        pixel_width: f64,
        pixel_height: f64,
        x_skew: f64,
        y_skew: f64,
    ) -> Self {
        Self {
            origin_x,
            origin_y,
            pixel_width,
            pixel_height,
            x_skew,
            y_skew,
        }
    }

    /// 北朝上构造：`pixel_width` 与 `pixel_height` 均为正的像素地面尺寸，行方向向下存为负值。
    pub fn north_up(origin_x: f64, origin_y: f64, pixel_width: f64, pixel_height: f64) -> Self {
        Self::new(
            origin_x,
            origin_y,
            pixel_width,
            -pixel_height.abs(),
            0.0,
            0.0,
        )
    }

    /// 由 GDAL 六参数 `[origin_x, pixel_width, x_skew, origin_y, y_skew, pixel_height]` 构造。
    pub const fn from_gdal(gt: [f64; 6]) -> Self {
        Self::new(gt[0], gt[3], gt[1], gt[5], gt[2], gt[4])
    }

    /// 转为 GDAL 六参数 `[origin_x, pixel_width, x_skew, origin_y, y_skew, pixel_height]`。
    pub const fn to_gdal(&self) -> [f64; 6] {
        [
            self.origin_x,
            self.pixel_width,
            self.x_skew,
            self.origin_y,
            self.y_skew,
            self.pixel_height,
        ]
    }

    /// 像素坐标（列、行，可为小数）转世界坐标。
    pub fn pixel_to_world(&self, col: f64, row: f64) -> (f64, f64) {
        (
            self.origin_x + col * self.pixel_width + row * self.x_skew,
            self.origin_y + col * self.y_skew + row * self.pixel_height,
        )
    }

    /// 世界坐标转像素坐标（列、行）；变换不可逆（行列式非有限或为 0）时返回 `None`。
    pub fn world_to_pixel(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let det = self.pixel_width * self.pixel_height - self.x_skew * self.y_skew;
        if !det.is_finite() || det == 0.0 {
            return None;
        }
        let dx = x - self.origin_x;
        let dy = y - self.origin_y;
        let col = (dx * self.pixel_height - dy * self.x_skew) / det;
        let row = (dy * self.pixel_width - dx * self.y_skew) / det;
        Some((col, row))
    }

    /// 像素地面分辨率（X、Y 绝对值）。
    pub fn resolution(&self) -> (f64, f64) {
        (self.pixel_width.abs(), self.pixel_height.abs())
    }

    /// 是否为标准北朝上无旋转变换。
    pub fn is_north_up(&self) -> bool {
        self.x_skew == 0.0
            && self.y_skew == 0.0
            && self.pixel_width > 0.0
            && self.pixel_height < 0.0
    }

    /// 宽 `width` × 高 `height` 栅格的地理范围（四角转换后外包矩形）；尺寸为 0 或非有限时返回 `None`。
    pub fn extent(&self, width: u32, height: u32) -> Option<Extent> {
        if width == 0 || height == 0 {
            return None;
        }
        let w = f64::from(width);
        let h = f64::from(height);
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (col, row) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)] {
            let (x, y) = self.pixel_to_world(col, row);
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        Extent::new(min_x, min_y, max_x, max_y).ok()
    }

    /// 生成概览层变换：`sx = 基础层宽 / 概览层宽`，`sy = 基础层高 / 概览层高`。
    pub(crate) fn for_overview(&self, sx: f64, sy: f64) -> Self {
        Self::new(
            self.origin_x,
            self.origin_y,
            self.pixel_width * sx,
            self.pixel_height * sy,
            self.x_skew * sy,
            self.y_skew * sx,
        )
    }
}

/// 瓦片缓存统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TileCacheStats {
    /// 命中次数。
    pub hits: u64,
    /// 未命中次数。
    pub misses: u64,
    /// 因容量上限淘汰的块数。
    pub evictions: u64,
    /// 当前缓存的块数。
    pub cached_chunks: usize,
    /// 当前缓存占用字节数。
    pub cached_bytes: usize,
    /// 缓存容量上限（字节）。
    pub capacity_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ChunkKey {
    level: usize,
    plane: u16,
    chunk_x: u32,
    chunk_y: u32,
}

#[derive(Debug)]
struct CachedChunk {
    width: u32,
    height: u32,
    data: RasterData,
}

impl CachedChunk {
    fn byte_len(&self) -> usize {
        self.data.len() * self.data.data_type().bytes_per_sample()
    }
}

struct CacheEntry {
    tick: u64,
    bytes: usize,
    chunk: Arc<CachedChunk>,
}

struct TileCache {
    capacity: usize,
    used: usize,
    tick: u64,
    entries: HashMap<ChunkKey, CacheEntry>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl TileCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            used: 0,
            tick: 0,
            entries: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn get(&mut self, key: &ChunkKey) -> Option<Arc<CachedChunk>> {
        if let Some(entry) = self.entries.get_mut(key) {
            self.tick += 1;
            entry.tick = self.tick;
            self.hits += 1;
            Some(entry.chunk.clone())
        } else {
            self.misses += 1;
            None
        }
    }

    fn insert(&mut self, key: ChunkKey, chunk: Arc<CachedChunk>) {
        let bytes = chunk.byte_len();
        if bytes > self.capacity {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.used -= old.bytes;
        }
        self.evict_until_fits(bytes);
        self.tick += 1;
        self.entries.insert(
            key,
            CacheEntry {
                tick: self.tick,
                bytes,
                chunk,
            },
        );
        self.used += bytes;
    }

    fn evict_until_fits(&mut self, incoming: usize) {
        while self.used + incoming > self.capacity {
            let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&lru_key) {
                self.used -= entry.bytes;
                self.evictions += 1;
            }
        }
    }

    fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.evict_until_fits(0);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }

    fn stats(&self) -> TileCacheStats {
        TileCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            cached_chunks: self.entries.len(),
            cached_bytes: self.used,
            capacity_bytes: self.capacity,
        }
    }
}

/// 已打开的 GeoTIFF 栅格（基础层 + 内嵌/缓存/内存概览层 + 瓦片缓存）。
pub struct GeoTiff {
    source: Arc<dyn ByteRangeSource>,
    path: Option<PathBuf>,
    decoder: Mutex<Decoder<RangeReader>>,
    levels: Vec<RasterLevelInfo>,
    crs: Option<String>,
    epsg: Option<u32>,
    nodata: Option<f64>,
    cache: Mutex<TileCache>,
    cache_source: Option<Arc<dyn ByteRangeSource>>,
    overview_cache_path: Option<PathBuf>,
}

impl std::fmt::Debug for GeoTiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeoTiff")
            .field("path", &self.path)
            .field("levels", &self.levels.len())
            .field("crs", &self.crs)
            .field("nodata", &self.nodata)
            .field("cache", &self.cache_stats())
            .finish()
    }
}

struct IfdShape {
    width: u32,
    height: u32,
    bands: u16,
    data_type: RasterDataType,
    chunk_layout: ChunkLayout,
    planar: bool,
    nodata: Option<f64>,
    new_subfile_type: u32,
}

struct GeoKeys {
    pixel_is_point: bool,
    epsg: Option<u32>,
}

impl GeoTiff {
    /// 打开本地 GeoTIFF 文件（默认 64 MiB 瓦片缓存）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let source: Arc<dyn ByteRangeSource> = Arc::new(FileRangeSource::open(path)?);
        Self::open_source_inner(source, Some(path.to_path_buf()), DEFAULT_TILE_CACHE_BYTES)
    }

    /// 打开本地 GeoTIFF 文件并指定瓦片缓存容量（字节）。
    pub fn open_with_cache(path: impl AsRef<Path>, cache_bytes: usize) -> Result<Self> {
        let path = path.as_ref();
        let source: Arc<dyn ByteRangeSource> = Arc::new(FileRangeSource::open(path)?);
        Self::open_source_inner(source, Some(path.to_path_buf()), cache_bytes)
    }

    /// 由任意字节范围数据源打开（COG HTTP Range 占位走同一路径）。
    pub fn open_source(source: Arc<dyn ByteRangeSource>) -> Result<Self> {
        Self::open_source_inner(source, None, DEFAULT_TILE_CACHE_BYTES)
    }

    fn open_source_inner(
        source: Arc<dyn ByteRangeSource>,
        path: Option<PathBuf>,
        cache_bytes: usize,
    ) -> Result<Self> {
        let reader = RangeReader::new(source.clone());
        let mut decoder = Decoder::new(reader).map_err(map_tiff)?;

        let base_shape = parse_ifd_shape(&mut decoder, 0)?;
        let mut transform = read_geotransform(&mut decoder);
        let keys = read_geo_keys(&mut decoder);
        if keys.pixel_is_point {
            transform.origin_x -= 0.5 * transform.pixel_width;
            transform.origin_y -= 0.5 * transform.pixel_height;
        }
        let crs = keys.epsg.map(|code| format!("EPSG:{code}"));
        let base_nodata = base_shape.nodata;

        let base = RasterLevelInfo {
            width: base_shape.width,
            height: base_shape.height,
            bands: base_shape.bands,
            data_type: base_shape.data_type,
            transform,
            scale: 1.0,
            nodata: base_nodata,
            chunk_layout: base_shape.chunk_layout,
            embedded: true,
            from_cache: false,
            planar: base_shape.planar,
            storage: LevelStorage::Tiff { ifd_index: 0 },
        };
        let base_width = base.width;
        let base_height = base.height;
        let mut levels = vec![base];

        let mut ifd_index = 1usize;
        loop {
            if !decoder.more_images() {
                break;
            }
            if decoder.next_image().is_err() {
                break;
            }
            let current = ifd_index;
            ifd_index += 1;
            let Ok(shape) = parse_ifd_shape(&mut decoder, current) else {
                continue;
            };
            if shape.new_subfile_type & 4 != 0 {
                // 透明掩膜 IFD，不作为概览层
                continue;
            }
            if shape.width > base_width || shape.height > base_height {
                continue;
            }
            let reduced = shape.new_subfile_type & 1 != 0
                || shape.width < base_width
                || shape.height < base_height;
            if !reduced {
                continue;
            }
            let sx = f64::from(base_width) / f64::from(shape.width);
            let sy = f64::from(base_height) / f64::from(shape.height);
            levels.push(RasterLevelInfo {
                width: shape.width,
                height: shape.height,
                bands: shape.bands,
                data_type: shape.data_type,
                transform: transform.for_overview(sx, sy),
                scale: f64::from(shape.width) / f64::from(base_width),
                nodata: shape.nodata.or(base_nodata),
                chunk_layout: shape.chunk_layout,
                embedded: true,
                from_cache: false,
                planar: shape.planar,
                storage: LevelStorage::Tiff { ifd_index: current },
            });
        }
        // 基础层固定在 0，概览层按分辨率从高到低排序
        levels[1..].sort_by(|left, right| {
            right
                .scale
                .partial_cmp(&left.scale)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        Ok(Self {
            source,
            path,
            decoder: Mutex::new(decoder),
            levels,
            crs,
            epsg: keys.epsg,
            nodata: base_nodata,
            cache: Mutex::new(TileCache::new(cache_bytes)),
            cache_source: None,
            overview_cache_path: None,
        })
    }

    /// 本地文件路径（通过 [`GeoTiff::open_source`] 打开时为 `None`）。
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 全部层级（下标 0 为基础层，其后为概览层，按分辨率从高到低）。
    pub fn levels(&self) -> &[RasterLevelInfo] {
        &self.levels
    }

    /// 指定下标层级元数据。
    pub fn level(&self, index: usize) -> Option<&RasterLevelInfo> {
        self.levels.get(index)
    }

    /// 基础层元数据。
    pub fn base(&self) -> &RasterLevelInfo {
        &self.levels[0]
    }

    /// 坐标参考系（如 `EPSG:4326`；无 GeoKey 或用户自定义 CRS 时为 `None`）。
    pub fn crs(&self) -> Option<&str> {
        self.crs.as_deref()
    }

    /// EPSG 代码（由 GeoKeyDirectory 的 ProjectedCSType / GeographicType 解析）。
    pub fn epsg(&self) -> Option<u32> {
        self.epsg
    }

    /// 基础层 NoData 值（`NaN` 表示 NaN 为 NoData）。
    pub fn nodata(&self) -> Option<f64> {
        self.nodata
    }

    /// 基础层波段数。
    pub fn bands(&self) -> u16 {
        self.base().bands
    }

    /// 基础层样本数据类型。
    pub fn data_type(&self) -> RasterDataType {
        self.base().data_type
    }

    /// 基础层宽度（列数）。
    pub fn width(&self) -> u32 {
        self.base().width
    }

    /// 基础层高度（行数）。
    pub fn height(&self) -> u32 {
        self.base().height
    }

    /// 基础层地理范围。
    pub fn extent(&self) -> Option<Extent> {
        self.base().extent()
    }

    /// 是否包含概览层（内嵌或缓存/内存生成）。
    pub fn has_overviews(&self) -> bool {
        self.levels.len() > 1
    }

    /// 基础层分块尺寸（宽、高，像素）。
    pub fn tile_size(&self) -> (u32, u32) {
        let layout = self.base().chunk_layout;
        (layout.chunk_width, layout.chunk_height)
    }

    /// 基础层分块布局。
    pub fn chunk_layout(&self) -> ChunkLayout {
        self.base().chunk_layout
    }

    /// 当前瓦片缓存统计。
    pub fn cache_stats(&self) -> TileCacheStats {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stats()
    }

    /// 调整瓦片缓存容量（超出部分按 LRU 淘汰）。
    pub fn set_cache_capacity(&self, bytes: usize) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_capacity(bytes);
    }

    /// 清空瓦片缓存（保留命中/未命中计数）。
    pub fn clear_cache(&self) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// 读取基础层窗口（自动裁剪到图像范围内）。
    pub fn read_window(&self, window: RasterWindow) -> Result<RasterTile> {
        self.read_level_window(0, window)
    }

    /// 读取指定层级窗口（自动裁剪到该层范围内；完全越界返回 0×0 空瓦片）。
    pub fn read_level_window(&self, level: usize, window: RasterWindow) -> Result<RasterTile> {
        let info = self.levels.get(level).ok_or_else(|| {
            DataError::InvalidRaster(format!(
                "栅格层级下标越界: {level}（共 {} 层）",
                self.levels.len()
            ))
        })?;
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
        let out_w = x1 - x0;
        let out_h = y1 - y0;
        let bands = info.bands as usize;
        let mut out = RasterData::zeros(info.data_type, out_w as usize * out_h as usize * bands);
        let layout = info.chunk_layout;
        let chunk_w = layout.chunk_width.max(1);
        let chunk_h = layout.chunk_height.max(1);
        let cx0 = x0 / chunk_w;
        let cx1 = (x1 - 1) / chunk_w;
        let cy0 = y0 / chunk_h;
        let cy1 = (y1 - 1) / chunk_h;
        for cy in cy0..=cy1 {
            let chunk_top = cy * chunk_h;
            for cx in cx0..=cx1 {
                let chunk_left = cx * chunk_w;
                if info.planar {
                    for band in 0..info.bands {
                        let chunk = self.load_chunk(level, band, cx, cy)?;
                        copy_overlap(
                            &mut out,
                            out_w,
                            x0,
                            y0,
                            x1,
                            y1,
                            &chunk,
                            chunk_left,
                            chunk_top,
                            bands,
                            Some(band as usize),
                        );
                    }
                } else {
                    let chunk = self.load_chunk(level, 0, cx, cy)?;
                    copy_overlap(
                        &mut out, out_w, x0, y0, x1, y1, &chunk, chunk_left, chunk_top, bands, None,
                    );
                }
            }
        }
        RasterTile::new(out_w, out_h, info.bands, info.data_type, out, info.nodata)
    }

    /// 构造视口视图：按请求范围与输出像素尺寸自动选择层级（概览命中）并计算读取窗口。
    pub fn view(&self, extent: Extent, width: u32, height: u32) -> Result<RasterView<'_>> {
        RasterView::new(self, extent, width, height)
    }

    fn load_chunk(
        &self,
        level: usize,
        plane: u16,
        chunk_x: u32,
        chunk_y: u32,
    ) -> Result<Arc<CachedChunk>> {
        let key = ChunkKey {
            level,
            plane,
            chunk_x,
            chunk_y,
        };
        {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(chunk) = cache.get(&key) {
                return Ok(chunk);
            }
        }
        let info = self
            .levels
            .get(level)
            .ok_or_else(|| DataError::InvalidRaster(format!("栅格层级下标越界: {level}")))?;
        let chunk = Arc::new(self.decode_chunk(info, plane, chunk_x, chunk_y)?);
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(key, chunk.clone());
        Ok(chunk)
    }

    fn decode_chunk(
        &self,
        info: &RasterLevelInfo,
        plane: u16,
        chunk_x: u32,
        chunk_y: u32,
    ) -> Result<CachedChunk> {
        let layout = info.chunk_layout;
        if chunk_x >= layout.chunks_across || chunk_y >= layout.chunks_down {
            return Err(DataError::InvalidRaster(format!(
                "分块坐标越界: ({chunk_x}, {chunk_y})，布局 {}×{}",
                layout.chunks_across, layout.chunks_down
            )));
        }
        if info.planar && plane >= info.bands {
            return Err(DataError::InvalidRaster(format!(
                "波段平面下标越界: {plane}（共 {} 波段）",
                info.bands
            )));
        }
        match &info.storage {
            LevelStorage::Tiff { ifd_index } => {
                let in_plane = layout.chunk_index(chunk_x, chunk_y);
                let decoder_index = if info.planar {
                    u32::from(plane) * layout.chunk_count() + in_plane
                } else {
                    in_plane
                };
                let mut decoder = self.decoder.lock().unwrap_or_else(PoisonError::into_inner);
                decoder.seek_to_image(*ifd_index).map_err(map_tiff)?;
                let (chunk_width, chunk_height) = decoder.chunk_data_dimensions(decoder_index);
                let decoded = decoder.read_chunk(decoder_index).map_err(map_tiff)?;
                let samples_per_pixel = if info.planar { 1 } else { info.bands as usize };
                let expected = chunk_width as usize * chunk_height as usize * samples_per_pixel;
                let data = decoding_result_to_data(decoded, info.data_type, expected)?;
                Ok(CachedChunk {
                    width: chunk_width,
                    height: chunk_height,
                    data,
                })
            }
            LevelStorage::Raw { offset, byte_len } => {
                if info.planar {
                    return Err(DataError::InvalidRaster(
                        "概览缓存层不支持平面存储".to_string(),
                    ));
                }
                let source = self
                    .cache_source
                    .as_ref()
                    .ok_or_else(|| DataError::InvalidRaster("概览缓存数据源缺失".to_string()))?;
                let row_start = chunk_y * layout.chunk_height;
                let rows = layout.chunk_height.min(info.height - row_start);
                let row_bytes = u64::from(info.width)
                    * u64::from(info.bands)
                    * info.data_type.bytes_per_sample() as u64;
                let start = *offset + u64::from(row_start) * row_bytes;
                let len = u64::from(rows) * row_bytes;
                if start + len > *offset + *byte_len {
                    return Err(DataError::InvalidRaster("概览缓存数据范围越界".to_string()));
                }
                let bytes = source.read_range(start, len as usize)?;
                if bytes.len() as u64 != len {
                    return Err(DataError::InvalidRaster(format!(
                        "概览缓存读取不完整: 期望 {len} 字节，实际 {} 字节",
                        bytes.len()
                    )));
                }
                let data = RasterData::from_le_bytes(info.data_type, &bytes)?;
                Ok(CachedChunk {
                    width: info.width,
                    height: rows,
                    data,
                })
            }
            LevelStorage::Memory { data } => {
                if info.planar {
                    return Err(DataError::InvalidRaster(
                        "内存概览层不支持平面存储".to_string(),
                    ));
                }
                let row_start = chunk_y * layout.chunk_height;
                let rows = layout.chunk_height.min(info.height - row_start);
                let row_bytes =
                    info.width as usize * info.bands as usize * info.data_type.bytes_per_sample();
                let start = row_start as usize * row_bytes;
                let len = rows as usize * row_bytes;
                let end = start + len;
                if end > data.len() {
                    return Err(DataError::InvalidRaster("内存概览数据范围越界".to_string()));
                }
                let decoded = RasterData::from_le_bytes(info.data_type, &data[start..end])?;
                Ok(CachedChunk {
                    width: info.width,
                    height: rows,
                    data: decoded,
                })
            }
        }
    }

    /// 确保存在概览层：优先复用内嵌概览或已有 `.hgisovr` 缓存，否则按选项生成并写入缓存（可关闭缓存，退化为内存概览）。
    pub fn ensure_overviews(&mut self, options: &OverviewOptions) -> Result<OverviewInfo> {
        if options.factor() < 2 {
            return Err(DataError::InvalidRaster(format!(
                "概览缩小因子必须 >= 2，实际为 {}",
                options.factor()
            )));
        }
        if self.levels.len() > 1 {
            let from_cache = self.levels.iter().any(|level| level.from_cache);
            return Ok(self.overview_info(0, from_cache));
        }

        let mut cache_path: Option<PathBuf> = None;
        let mut fingerprint: Option<CacheFingerprint> = None;
        if options.cache_enabled() {
            if let Some(source_path) = &self.path {
                let path = options
                    .cache_path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| cache_path_for(source_path));
                let fp = self.cache_fingerprint()?;
                if path.exists() {
                    if let Some(cached) = read_overview_cache(&path, &fp) {
                        let added = self.attach_cache_levels(&path, &cached)?;
                        if added > 0 {
                            self.overview_cache_path = Some(path);
                            return Ok(self.overview_info(0, true));
                        }
                    }
                }
                fingerprint = Some(fp);
                cache_path = Some(path);
            }
        }

        let base = self.base().clone();
        let full = RasterWindow::new(0, 0, base.width, base.height);
        let base_tile = self.read_level_window(0, full)?;
        let mut cur = base_tile.data;
        let mut cur_w = base.width;
        let mut cur_h = base.height;
        let mut generated: Vec<GeneratedLevel> = Vec::new();
        while cur_w.max(cur_h) > options.min_size() && generated.len() < options.max_levels() {
            let next_w = cur_w.div_ceil(options.factor()).max(1);
            let next_h = cur_h.div_ceil(options.factor()).max(1);
            if next_w == cur_w && next_h == cur_h {
                break;
            }
            let next = downsample(
                &cur,
                cur_w,
                cur_h,
                next_w,
                next_h,
                base.bands,
                base.data_type,
                options.resampling(),
                base.nodata,
            );
            generated.push(GeneratedLevel {
                width: next_w,
                height: next_h,
                bands: base.bands,
                data_type: base.data_type,
                scale: f64::from(next_w) / f64::from(base.width),
                nodata: base.nodata,
                data: next,
            });
            cur_w = next_w;
            cur_h = next_h;
            if let Some(last) = generated.last() {
                cur = last.data.clone();
            }
        }
        if generated.is_empty() {
            return Ok(self.overview_info(0, false));
        }
        let generated_count = generated.len();

        if let (Some(path), Some(fp)) = (cache_path.as_ref(), fingerprint.as_ref()) {
            let cache_levels = write_overview_cache(path, fp, &generated)?;
            self.attach_cache_levels(path, &cache_levels)?;
            self.overview_cache_path = Some(path.clone());
            Ok(self.overview_info(generated_count, false))
        } else {
            for level in generated {
                let sx = f64::from(base.width) / f64::from(level.width);
                let sy = f64::from(base.height) / f64::from(level.height);
                let bytes = level.data.to_le_bytes();
                self.levels.push(RasterLevelInfo {
                    width: level.width,
                    height: level.height,
                    bands: level.bands,
                    data_type: level.data_type,
                    transform: base.transform.for_overview(sx, sy),
                    scale: level.scale,
                    nodata: level.nodata,
                    chunk_layout: raw_chunk_layout(level.width, level.height),
                    embedded: false,
                    from_cache: false,
                    planar: false,
                    storage: LevelStorage::Memory {
                        data: Arc::new(bytes),
                    },
                });
            }
            Ok(self.overview_info(generated_count, false))
        }
    }

    /// 概览缓存文件路径（仅当存在缓存时返回）。
    pub fn overview_cache_path(&self) -> Option<&Path> {
        self.overview_cache_path.as_deref()
    }

    fn overview_info(&self, generated: usize, from_cache: bool) -> OverviewInfo {
        OverviewInfo {
            cache_path: self.overview_cache_path.clone(),
            from_cache,
            generated,
            total_levels: self.levels.len(),
            levels: self
                .levels
                .iter()
                .map(|level| OverviewLevelSummary {
                    width: level.width,
                    height: level.height,
                    scale: level.scale,
                    from_cache: level.from_cache,
                })
                .collect(),
        }
    }

    fn attach_cache_levels(&mut self, cache_path: &Path, levels: &[CacheLevel]) -> Result<usize> {
        let base = self.base().clone();
        let source: Arc<dyn ByteRangeSource> = Arc::new(FileRangeSource::open(cache_path)?);
        let mut added = 0usize;
        for level in levels {
            let sx = f64::from(base.width) / f64::from(level.width);
            let sy = f64::from(base.height) / f64::from(level.height);
            self.levels.push(RasterLevelInfo {
                width: level.width,
                height: level.height,
                bands: level.bands,
                data_type: level.data_type,
                transform: base.transform.for_overview(sx, sy),
                scale: f64::from(level.width) / f64::from(base.width),
                nodata: level.nodata,
                chunk_layout: raw_chunk_layout(level.width, level.height),
                embedded: false,
                from_cache: true,
                planar: false,
                storage: LevelStorage::Raw {
                    offset: level.offset,
                    byte_len: level.byte_len,
                },
            });
            added += 1;
        }
        if added > 0 {
            self.cache_source = Some(source);
        }
        Ok(added)
    }

    fn cache_fingerprint(&self) -> Result<CacheFingerprint> {
        let path = self.path.as_ref().ok_or_else(|| {
            DataError::InvalidRaster("内存数据源无法计算概览缓存指纹".to_string())
        })?;
        let metadata = std::fs::metadata(path)?;
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        let sample = self.source.read_range(0, 4096)?;
        let base = self.base();
        Ok(CacheFingerprint::new(
            metadata.len(),
            mtime_nanos,
            fnv1a64(&sample),
            base.width,
            base.height,
            base.bands,
            base.data_type,
        ))
    }
}

/// 视口视图：按请求地理范围与输出像素尺寸选择最合适的层级（可能命中概览层）并给出该层读取窗口。
pub struct RasterView<'a> {
    raster: &'a GeoTiff,
    extent: Extent,
    width: u32,
    height: u32,
    level: usize,
    window: RasterWindow,
}

impl<'a> RasterView<'a> {
    /// 构造视图。
    ///
    /// 层级选择规则：令 `need = max(base_px_x * width / extent.width, base_px_y * height / extent.height)`，
    /// 在所有 `scale >= need` 的层级中选 `scale` 最小者（分辨率最粗但足够覆盖输出）；若无满足者（放大超过基础层）选基础层。
    pub fn new(raster: &'a GeoTiff, extent: Extent, width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(DataError::InvalidRaster("视图输出尺寸不能为 0".to_string()));
        }
        if extent.width() <= 0.0 || extent.height() <= 0.0 {
            return Err(DataError::InvalidRaster(
                "视图范围宽度与高度必须大于 0".to_string(),
            ));
        }
        let base = raster.base();
        let base_px_x = base.transform.pixel_width.abs();
        let base_px_y = base.transform.pixel_height.abs();
        if !base_px_x.is_finite() || !base_px_y.is_finite() || base_px_x <= 0.0 || base_px_y <= 0.0
        {
            return Err(DataError::InvalidRaster("基础层像素分辨率无效".to_string()));
        }
        let need = (base_px_x * f64::from(width) / extent.width())
            .max(base_px_y * f64::from(height) / extent.height());
        let mut chosen = 0usize;
        let mut best_scale = f64::INFINITY;
        for (index, level) in raster.levels().iter().enumerate() {
            if level.scale + 1e-9 >= need && level.scale < best_scale {
                best_scale = level.scale;
                chosen = index;
            }
        }
        let info = raster
            .level(chosen)
            .ok_or_else(|| DataError::InvalidRaster("栅格层级缺失".to_string()))?;
        let window = compute_level_window(info, &extent)?;
        Ok(Self {
            raster,
            extent,
            width,
            height,
            level: chosen,
            window,
        })
    }

    /// 选中层级下标（0 为基础层，大于 0 表示概览命中）。
    pub fn level(&self) -> usize {
        self.level
    }

    /// 选中层级元数据。
    pub fn level_info(&self) -> &RasterLevelInfo {
        &self.raster.levels[self.level]
    }

    /// 选中层级上的读取窗口（已裁剪到该层图像范围，可能为空窗口）。
    pub fn window(&self) -> RasterWindow {
        self.window
    }

    /// 请求的地理范围。
    pub fn requested_extent(&self) -> Extent {
        self.extent
    }

    /// 请求的输出像素尺寸。
    pub fn requested_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 是否命中概览层。
    pub fn is_overview_hit(&self) -> bool {
        self.level > 0
    }

    /// 读取视图窗口（返回选中层级原生分辨率的瓦片，不重采样到输出尺寸）。
    pub fn read(&self) -> Result<RasterTile> {
        self.raster.read_level_window(self.level, self.window)
    }
}

fn compute_level_window(info: &RasterLevelInfo, extent: &Extent) -> Result<RasterWindow> {
    let corners = [
        (extent.min_x, extent.min_y),
        (extent.max_x, extent.min_y),
        (extent.min_x, extent.max_y),
        (extent.max_x, extent.max_y),
    ];
    let mut min_col = f64::INFINITY;
    let mut min_row = f64::INFINITY;
    let mut max_col = f64::NEG_INFINITY;
    let mut max_row = f64::NEG_INFINITY;
    for (x, y) in corners {
        let (col, row) = info.transform.world_to_pixel(x, y).ok_or_else(|| {
            DataError::InvalidRaster("栅格地理变换不可逆，无法计算视口窗口".to_string())
        })?;
        if !col.is_finite() || !row.is_finite() {
            return Err(DataError::InvalidRaster(
                "栅格地理变换结果非有限".to_string(),
            ));
        }
        min_col = min_col.min(col);
        min_row = min_row.min(row);
        max_col = max_col.max(col);
        max_row = max_row.max(row);
    }
    let width = f64::from(info.width);
    let height = f64::from(info.height);
    let x0 = min_col.floor().clamp(0.0, width) as u32;
    let y0 = min_row.floor().clamp(0.0, height) as u32;
    let x1 = max_col.ceil().clamp(0.0, width) as u32;
    let y1 = max_row.ceil().clamp(0.0, height) as u32;
    Ok(RasterWindow::new(
        x0,
        y0,
        x1.saturating_sub(x0),
        y1.saturating_sub(y0),
    ))
}

/// 将已解码分块与输出窗口的重叠区域拷贝到输出缓冲。
#[allow(clippy::too_many_arguments)]
fn copy_overlap(
    out: &mut RasterData,
    out_w: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    chunk: &CachedChunk,
    chunk_left: u32,
    chunk_top: u32,
    out_bands: usize,
    plane_band: Option<usize>,
) {
    let sx0 = x0.max(chunk_left);
    let sx1 = x1.min(chunk_left + chunk.width);
    let sy0 = y0.max(chunk_top);
    let sy1 = y1.min(chunk_top + chunk.height);
    if sx1 <= sx0 || sy1 <= sy0 {
        return;
    }
    let run = (sx1 - sx0) as usize;
    let chunk_w = chunk.width as usize;
    for y in sy0..sy1 {
        let src_row = (y - chunk_top) as usize;
        let dst_row = (y - y0) as usize;
        match plane_band {
            Some(band) => {
                let src_start = src_row * chunk_w + (sx0 - chunk_left) as usize;
                let dst_start = (dst_row * out_w as usize + (sx0 - x0) as usize) * out_bands + band;
                for index in 0..run {
                    copy_samples(
                        out,
                        dst_start + index * out_bands,
                        &chunk.data,
                        src_start + index,
                        1,
                    );
                }
            }
            None => {
                let src_start = (src_row * chunk_w + (sx0 - chunk_left) as usize) * out_bands;
                let dst_start = (dst_row * out_w as usize + (sx0 - x0) as usize) * out_bands;
                copy_samples(out, dst_start, &chunk.data, src_start, run * out_bands);
            }
        }
    }
}

/// 同类型样本连续拷贝（用于分块拼装）。
fn copy_samples(
    dst: &mut RasterData,
    dst_start: usize,
    src: &RasterData,
    src_start: usize,
    count: usize,
) {
    macro_rules! copy {
        ($d:expr, $s:expr) => {{
            $d[dst_start..dst_start + count].copy_from_slice(&$s[src_start..src_start + count]);
        }};
    }
    match (dst, src) {
        (RasterData::U8(d), RasterData::U8(s)) => copy!(d, s),
        (RasterData::I8(d), RasterData::I8(s)) => copy!(d, s),
        (RasterData::U16(d), RasterData::U16(s)) => copy!(d, s),
        (RasterData::I16(d), RasterData::I16(s)) => copy!(d, s),
        (RasterData::U32(d), RasterData::U32(s)) => copy!(d, s),
        (RasterData::I32(d), RasterData::I32(s)) => copy!(d, s),
        (RasterData::F32(d), RasterData::F32(s)) => copy!(d, s),
        (RasterData::F64(d), RasterData::F64(s)) => copy!(d, s),
        (dst_data, src_data) => {
            for index in 0..count {
                if let Some(value) = src_data.get_f64(src_start + index) {
                    dst_data.set_f64(dst_start + index, value);
                }
            }
        }
    }
}

fn decoding_result_to_data(
    decoded: DecodingResult,
    data_type: RasterDataType,
    expected: usize,
) -> Result<RasterData> {
    let data = match (decoded, data_type) {
        (DecodingResult::U8(values), RasterDataType::UInt8) => RasterData::U8(values),
        (DecodingResult::I8(values), RasterDataType::Int8) => RasterData::I8(values),
        (DecodingResult::U16(values), RasterDataType::UInt16) => RasterData::U16(values),
        (DecodingResult::I16(values), RasterDataType::Int16) => RasterData::I16(values),
        (DecodingResult::U32(values), RasterDataType::UInt32) => RasterData::U32(values),
        (DecodingResult::I32(values), RasterDataType::Int32) => RasterData::I32(values),
        (DecodingResult::F32(values), RasterDataType::Float32) => RasterData::F32(values),
        (DecodingResult::F64(values), RasterDataType::Float64) => RasterData::F64(values),
        _ => {
            return Err(DataError::InvalidRaster(format!(
                "TIFF 解码样本类型与元数据 {} 不一致",
                data_type.label()
            )));
        }
    };
    if data.len() != expected {
        return Err(DataError::InvalidRaster(format!(
            "瓦片样本数 {} 与期望 {} 不一致",
            data.len(),
            expected
        )));
    }
    Ok(data)
}

fn parse_ifd_shape(decoder: &mut Decoder<RangeReader>, ifd_index: usize) -> Result<IfdShape> {
    let (width, height) = decoder.dimensions().map_err(map_tiff)?;
    if width == 0 || height == 0 {
        return Err(DataError::InvalidRaster(format!(
            "第 {ifd_index} 个图像目录尺寸为 0"
        )));
    }
    let color = decoder.colortype().map_err(map_tiff)?;
    let bands = color.num_samples();
    let bit_depth = color.bit_depth();
    let sample_format = read_u16_tag(decoder, Tag::SampleFormat)
        .and_then(|values| values.first().copied())
        .unwrap_or(1);
    let data_type = map_sample_type(bit_depth, sample_format)?;
    let planar = read_u16_tag(decoder, Tag::PlanarConfiguration)
        .and_then(|values| values.first().copied())
        .unwrap_or(1)
        == 2;
    let (chunk_w, chunk_h) = decoder.chunk_dimensions();
    if chunk_w == 0 || chunk_h == 0 {
        return Err(DataError::InvalidRaster(format!(
            "第 {ifd_index} 个图像目录分块尺寸为 0"
        )));
    }
    let (kind, chunks_across, chunks_down) = match decoder.get_chunk_type() {
        ChunkType::Strip => (ChunkKind::Strip, 1, height.div_ceil(chunk_h)),
        ChunkType::Tile => (
            ChunkKind::Tile,
            width.div_ceil(chunk_w),
            height.div_ceil(chunk_h),
        ),
    };
    let chunk_layout = ChunkLayout {
        kind,
        chunk_width: chunk_w,
        chunk_height: chunk_h,
        chunks_across,
        chunks_down,
    };
    let nodata = read_nodata(decoder);
    let new_subfile_type = decoder
        .find_tag(Tag::NewSubfileType)
        .ok()
        .flatten()
        .and_then(|value| value_to_u32(&value))
        .unwrap_or(0);
    Ok(IfdShape {
        width,
        height,
        bands,
        data_type,
        chunk_layout,
        planar,
        nodata,
        new_subfile_type,
    })
}

fn map_sample_type(bits: u8, format: u16) -> Result<RasterDataType> {
    Ok(match (bits, format) {
        (8, 1) => RasterDataType::UInt8,
        (8, 2) => RasterDataType::Int8,
        (16, 1) => RasterDataType::UInt16,
        (16, 2) => RasterDataType::Int16,
        (32, 1) => RasterDataType::UInt32,
        (32, 2) => RasterDataType::Int32,
        (32, 3) => RasterDataType::Float32,
        (64, 3) => RasterDataType::Float64,
        _ => {
            return Err(DataError::UnsupportedRaster(format!(
                "不支持的栅格样本类型: {bits} 位 / 样本格式 {format}"
            )));
        }
    })
}

fn read_geotransform(decoder: &mut Decoder<RangeReader>) -> GeoTransform {
    if let Some(matrix) = read_f64_tag(decoder, Tag::ModelTransformationTag)
        .filter(|values| values.len() >= 16 && values.iter().any(|value| *value != 0.0))
    {
        return GeoTransform::new(
            matrix[3], matrix[7], matrix[0], matrix[5], matrix[1], matrix[4],
        );
    }
    let scale = read_f64_tag(decoder, Tag::ModelPixelScaleTag).filter(|values| values.len() >= 2);
    let tie = read_f64_tag(decoder, Tag::ModelTiepointTag).filter(|values| values.len() >= 6);
    if let (Some(scale), Some(tie)) = (scale, tie) {
        let sx = scale[0];
        let sy = scale[1];
        if sx > 0.0 && sy > 0.0 && sx.is_finite() && sy.is_finite() {
            let origin_x = tie[3] - tie[0] * sx;
            let origin_y = tie[4] + tie[1] * sy;
            if origin_x.is_finite() && origin_y.is_finite() {
                return GeoTransform::new(origin_x, origin_y, sx, -sy, 0.0, 0.0);
            }
        }
    }
    GeoTransform::default()
}

fn read_geo_keys(decoder: &mut Decoder<RangeReader>) -> GeoKeys {
    let Some(values) = read_u16_tag(decoder, Tag::GeoKeyDirectoryTag) else {
        return GeoKeys {
            pixel_is_point: false,
            epsg: None,
        };
    };
    if values.len() < 4 {
        return GeoKeys {
            pixel_is_point: false,
            epsg: None,
        };
    }
    let count = values[3] as usize;
    let mut raster_type = 1u16;
    let mut geographic = None;
    let mut projected = None;
    for index in 0..count {
        let base = 4 + index * 4;
        if base + 3 >= values.len() {
            break;
        }
        let key_id = values[base];
        let location = values[base + 1];
        if location != 0 {
            continue;
        }
        let value = values[base + 3];
        match key_id {
            1025 => raster_type = value,
            2048 if value != 0 && value != 32767 => geographic = Some(u32::from(value)),
            3072 if value != 0 && value != 32767 => projected = Some(u32::from(value)),
            _ => {}
        }
    }
    GeoKeys {
        pixel_is_point: raster_type == 2,
        epsg: projected.or(geographic),
    }
}

fn read_nodata(decoder: &mut Decoder<RangeReader>) -> Option<f64> {
    let value = decoder.find_tag(Tag::GdalNodata).ok().flatten()?;
    let Value::Ascii(text) = value else {
        return None;
    };
    let text = text.trim_matches(|ch: char| ch == '\0' || ch.is_whitespace());
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("nan") {
        return Some(f64::NAN);
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn read_f64_tag(decoder: &mut Decoder<RangeReader>, tag: Tag) -> Option<Vec<f64>> {
    let value = decoder.find_tag(tag).ok().flatten()?;
    let values = value_to_f64_vec(&value);
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn read_u16_tag(decoder: &mut Decoder<RangeReader>, tag: Tag) -> Option<Vec<u16>> {
    let value = decoder.find_tag(tag).ok().flatten()?;
    match value {
        Value::Short(value) => Some(vec![value]),
        Value::Unsigned(value) => u16::try_from(value).ok().map(|value| vec![value]),
        Value::List(values) => {
            let mut out = Vec::with_capacity(values.len());
            for item in &values {
                out.push(value_to_u16(item)?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn value_to_u16(value: &Value) -> Option<u16> {
    match value {
        Value::Byte(value) => Some(u16::from(*value)),
        Value::Short(value) => Some(*value),
        Value::Unsigned(value) => u16::try_from(*value).ok(),
        Value::List(values) => values.first().and_then(value_to_u16),
        _ => None,
    }
}

fn value_to_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Byte(value) => Some(u32::from(*value)),
        Value::Short(value) => Some(u32::from(*value)),
        Value::Unsigned(value) => Some(*value),
        Value::UnsignedBig(value) => u32::try_from(*value).ok(),
        Value::List(values) => values.first().and_then(value_to_u32),
        _ => None,
    }
}

fn value_to_f64_vec(value: &Value) -> Vec<f64> {
    match value {
        Value::Double(value) => vec![*value],
        Value::Float(value) => vec![f64::from(*value)],
        Value::Byte(value) => vec![f64::from(*value)],
        Value::SignedByte(value) => vec![f64::from(*value)],
        Value::Short(value) => vec![f64::from(*value)],
        Value::SignedShort(value) => vec![f64::from(*value)],
        Value::Unsigned(value) => vec![f64::from(*value)],
        Value::Signed(value) => vec![f64::from(*value)],
        Value::UnsignedBig(value) => vec![*value as f64],
        Value::SignedBig(value) => vec![*value as f64],
        Value::List(values) => values.iter().flat_map(value_to_f64_vec).collect(),
        _ => Vec::new(),
    }
}

fn map_tiff(err: TiffError) -> DataError {
    match err {
        TiffError::IoError(io_err) => match io_err.kind() {
            io::ErrorKind::Unsupported => DataError::UnsupportedRaster(io_err.to_string()),
            _ => DataError::InvalidRaster(format!("TIFF 读取失败: {io_err}")),
        },
        TiffError::UnsupportedError(inner) => {
            DataError::UnsupportedRaster(format!("TIFF 不支持: {inner}"))
        }
        other => DataError::InvalidRaster(format!("TIFF 解析失败: {other}")),
    }
}
