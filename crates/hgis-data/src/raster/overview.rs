//! 概览金字塔：重采样生成、`<文件>.hgisovr` 缓存读写与失效判定。
//!
//! 缓存文件（小端）布局：
//! - 8 字节魔数 `HGISOVR1`；
//! - `u16` 版本号（当前为 1）、`u16` 标志位（保留 0）；
//! - 源指纹：`u64` 源文件字节数、`u64` 修改时间（Unix 纳秒）、`u64` 头部样本 FNV-1a 哈希、
//!   `u32` 基础层宽、`u32` 基础层高、`u16` 波段数、`u8` 数据类型编码、`u8` 保留；
//! - `u32` 概览层数；
//! - 每层 44 字节元数据：`u32` 宽、`u32` 高、`u16` 波段数、`u8` 数据类型编码、`u8` 是否有 NoData、
//!   `f64` 相对基础层比例、`f64` NoData 值、`u64` 数据偏移、`u64` 数据字节数；
//! - 各层原始交错样本数据（小端，行优先，`index = (row * width + col) * bands + band`）。

use std::path::{Path, PathBuf};

use crate::error::{DataError, Result};
use crate::raster::{ChunkKind, ChunkLayout, RasterData, RasterDataType};

/// 缓存文件魔数。
const CACHE_MAGIC: &[u8; 8] = b"HGISOVR1";
/// 缓存文件版本。
const CACHE_VERSION: u16 = 1;
/// 缓存文件固定头长度（字节）。
const CACHE_HEADER_LEN: usize = 52;
/// 单个概览层元数据长度（字节）。
const CACHE_LEVEL_LEN: usize = 44;
/// 原始交错数据层每个行块的默认行数。
const RAW_CHUNK_ROWS: u32 = 256;

/// 概览重采样方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resampling {
    /// 最近邻：取源窗口左上角像素。
    Nearest,
    /// 均值：对源窗口内非 NoData、有限样本求平均；窗口内全为 NoData 时写 NoData。
    Average,
}

impl Resampling {
    /// 名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Average => "average",
        }
    }
}

/// 概览生成选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewOptions {
    resampling: Resampling,
    factor: u32,
    min_size: u32,
    max_levels: usize,
    cache_enabled: bool,
    cache_path: Option<PathBuf>,
    cache_bytes: usize,
}

impl Default for OverviewOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl OverviewOptions {
    /// 默认选项：均值重采样、因子 2、最小边长 256、最多 8 层、启用默认缓存路径。
    pub fn new() -> Self {
        Self {
            resampling: Resampling::Average,
            factor: 2,
            min_size: 256,
            max_levels: 8,
            cache_enabled: true,
            cache_path: None,
            cache_bytes: crate::raster::DEFAULT_TILE_CACHE_BYTES,
        }
    }

    /// 设置重采样方式。
    pub fn with_resampling(mut self, resampling: Resampling) -> Self {
        self.resampling = resampling;
        self
    }

    /// 设置每层缩小因子（必须 >= 2）。
    pub fn with_factor(mut self, factor: u32) -> Self {
        self.factor = factor;
        self
    }

    /// 设置停止生成的最小边长：当前层最大边不大于该值后不再继续缩小。
    pub fn with_min_size(mut self, min_size: u32) -> Self {
        self.min_size = min_size;
        self
    }

    /// 设置最多生成的概览层数。
    pub fn with_max_levels(mut self, max_levels: usize) -> Self {
        self.max_levels = max_levels;
        self
    }

    /// 是否启用 `.hgisovr` 磁盘缓存。
    pub fn with_cache(mut self, enabled: bool) -> Self {
        self.cache_enabled = enabled;
        self
    }

    /// 指定缓存文件路径（默认 `<源文件>.hgisovr`）。
    pub fn with_cache_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.cache_path = Some(path.into());
        self
    }

    /// 重采样方式。
    pub fn resampling(&self) -> Resampling {
        self.resampling
    }

    /// 缩小因子。
    pub fn factor(&self) -> u32 {
        self.factor
    }

    /// 停止生成的最小边长。
    pub fn min_size(&self) -> u32 {
        self.min_size
    }

    /// 最多生成的层数。
    pub fn max_levels(&self) -> usize {
        self.max_levels
    }

    /// 是否启用磁盘缓存。
    pub fn cache_enabled(&self) -> bool {
        self.cache_enabled
    }

    /// 自定义缓存路径。
    pub fn cache_path(&self) -> Option<&Path> {
        self.cache_path.as_deref()
    }

    /// 生成缓存时瓦片缓存容量（保留字段，供后续调优）。
    pub fn cache_bytes(&self) -> usize {
        self.cache_bytes
    }
}

/// 单个概览层摘要。
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewLevelSummary {
    /// 宽度（列数）。
    pub width: u32,
    /// 高度（行数）。
    pub height: u32,
    /// 相对基础层的比例（`width / 基础层 width`）。
    pub scale: f64,
    /// 是否来自 `.hgisovr` 缓存文件。
    pub from_cache: bool,
}

/// 概览确保结果。
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewInfo {
    /// 概览缓存文件路径（未启用缓存或无概览时为 `None`）。
    pub cache_path: Option<PathBuf>,
    /// 是否直接命中已有缓存（未重新生成）。
    pub from_cache: bool,
    /// 本次调用新生成的概览层数。
    pub generated: usize,
    /// 栅格当前总层数（含基础层）。
    pub total_levels: usize,
    /// 各层摘要（含基础层）。
    pub levels: Vec<OverviewLevelSummary>,
}

/// 缓存指纹（源文件与基础层特征）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheFingerprint {
    pub(crate) source_len: u64,
    pub(crate) mtime_nanos: u64,
    pub(crate) sample_hash: u64,
    pub(crate) base_width: u32,
    pub(crate) base_height: u32,
    pub(crate) bands: u16,
    pub(crate) data_type: RasterDataType,
}

impl CacheFingerprint {
    /// 构造指纹。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source_len: u64,
        mtime_nanos: u64,
        sample_hash: u64,
        base_width: u32,
        base_height: u32,
        bands: u16,
        data_type: RasterDataType,
    ) -> Self {
        Self {
            source_len,
            mtime_nanos,
            sample_hash,
            base_width,
            base_height,
            bands,
            data_type,
        }
    }
}

/// 缓存文件中一层概览的元数据。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CacheLevel {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bands: u16,
    pub(crate) data_type: RasterDataType,
    pub(crate) scale: f64,
    pub(crate) nodata: Option<f64>,
    pub(crate) offset: u64,
    pub(crate) byte_len: u64,
}

/// 待写入缓存（或仅驻留内存）的概览层。
#[derive(Debug, Clone)]
pub(crate) struct GeneratedLevel {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bands: u16,
    pub(crate) data_type: RasterDataType,
    pub(crate) scale: f64,
    pub(crate) nodata: Option<f64>,
    pub(crate) data: RasterData,
}

/// 源文件对应的默认概览缓存路径：`<源文件>.hgisovr`。
pub(crate) fn cache_path_for(source: &Path) -> PathBuf {
    let mut name = source.as_os_str().to_os_string();
    name.push(".hgisovr");
    PathBuf::from(name)
}

/// 原始交错数据层的分块布局（按行块读取，每块最多 [`RAW_CHUNK_ROWS`] 行）。
pub(crate) fn raw_chunk_layout(width: u32, height: u32) -> ChunkLayout {
    ChunkLayout {
        kind: ChunkKind::Strip,
        chunk_width: width.max(1),
        chunk_height: RAW_CHUNK_ROWS,
        chunks_across: 1,
        chunks_down: height.div_ceil(RAW_CHUNK_ROWS).max(1),
    }
}

/// FNV-1a 64 位哈希（用于缓存指纹的源文件头部采样）。
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 判断样本是否为 NoData。
fn is_nodata(value: f64, nodata: Option<f64>) -> bool {
    match nodata {
        Some(nodata) if nodata.is_nan() => value.is_nan(),
        Some(nodata) => value == nodata,
        None => false,
    }
}

/// 计算输出坐标 `out_index` 在源数据中对应的 `[start, end)` 区间。
fn source_span(out_index: u32, out_len: u32, src_len: u32, resampling: Resampling) -> (u32, u32) {
    let start = ((u64::from(out_index) * u64::from(src_len)) / u64::from(out_len)) as u32;
    let start = start.min(src_len.saturating_sub(1));
    match resampling {
        Resampling::Nearest => (start, start + 1),
        Resampling::Average => {
            let end = (((u64::from(out_index + 1) * u64::from(src_len)) / u64::from(out_len))
                as u32)
                .max(start + 1)
                .min(src_len);
            (start, end)
        }
    }
}

/// 将 `cur`（`cur_w × cur_h × bands` 交错）下采样为 `next_w × next_h × bands`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn downsample(
    cur: &RasterData,
    cur_w: u32,
    cur_h: u32,
    next_w: u32,
    next_h: u32,
    bands: u16,
    data_type: RasterDataType,
    resampling: Resampling,
    nodata: Option<f64>,
) -> RasterData {
    let bands = bands as usize;
    let cur_w_usize = cur_w as usize;
    let next_w_usize = next_w as usize;
    let mut out = RasterData::zeros(data_type, next_w_usize * next_h as usize * bands);
    if cur_w == 0 || cur_h == 0 || next_w == 0 || next_h == 0 || bands == 0 {
        return out;
    }
    for oy in 0..next_h {
        let (y0, y1) = source_span(oy, next_h, cur_h, resampling);
        for ox in 0..next_w {
            let (x0, x1) = source_span(ox, next_w, cur_w, resampling);
            let dst_pixel = (oy as usize * next_w_usize + ox as usize) * bands;
            match resampling {
                Resampling::Nearest => {
                    let src_pixel = (y0 as usize * cur_w_usize + x0 as usize) * bands;
                    for band in 0..bands {
                        if let Some(value) = cur.get_f64(src_pixel + band) {
                            out.set_f64(dst_pixel + band, value);
                        }
                    }
                }
                Resampling::Average => {
                    for band in 0..bands {
                        let mut sum = 0.0f64;
                        let mut count = 0usize;
                        for sy in y0..y1 {
                            let row_base = sy as usize * cur_w_usize * bands;
                            for sx in x0..x1 {
                                let index = row_base + sx as usize * bands + band;
                                let Some(value) = cur.get_f64(index) else {
                                    continue;
                                };
                                if !value.is_finite() || is_nodata(value, nodata) {
                                    continue;
                                }
                                sum += value;
                                count += 1;
                            }
                        }
                        let value = if count > 0 {
                            sum / count as f64
                        } else {
                            nodata.unwrap_or(f64::NAN)
                        };
                        out.set_f64(dst_pixel + band, value);
                    }
                }
            }
        }
    }
    out
}

/// 写入概览缓存文件（先写临时文件再原子重命名），返回带偏移的层级元数据。
pub(crate) fn write_overview_cache(
    path: &Path,
    fingerprint: &CacheFingerprint,
    levels: &[GeneratedLevel],
) -> Result<Vec<CacheLevel>> {
    let header_len = CACHE_HEADER_LEN + CACHE_LEVEL_LEN * levels.len();
    let mut offset = header_len as u64;
    let mut metas: Vec<CacheLevel> = Vec::with_capacity(levels.len());
    for level in levels {
        let byte_len = (level.data.len() * level.data_type.bytes_per_sample()) as u64;
        metas.push(CacheLevel {
            width: level.width,
            height: level.height,
            bands: level.bands,
            data_type: level.data_type,
            scale: level.scale,
            nodata: level.nodata,
            offset,
            byte_len,
        });
        offset += byte_len;
    }
    let mut buffer: Vec<u8> = Vec::with_capacity(offset as usize);
    buffer.extend_from_slice(CACHE_MAGIC);
    buffer.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    buffer.extend_from_slice(&0u16.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.source_len.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.mtime_nanos.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.sample_hash.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.base_width.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.base_height.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.bands.to_le_bytes());
    buffer.push(fingerprint.data_type.code());
    buffer.push(0);
    buffer.extend_from_slice(&(levels.len() as u32).to_le_bytes());
    for meta in &metas {
        buffer.extend_from_slice(&meta.width.to_le_bytes());
        buffer.extend_from_slice(&meta.height.to_le_bytes());
        buffer.extend_from_slice(&meta.bands.to_le_bytes());
        buffer.push(meta.data_type.code());
        buffer.push(u8::from(meta.nodata.is_some()));
        buffer.extend_from_slice(&meta.scale.to_le_bytes());
        buffer.extend_from_slice(&meta.nodata.unwrap_or(0.0).to_le_bytes());
        buffer.extend_from_slice(&meta.offset.to_le_bytes());
        buffer.extend_from_slice(&meta.byte_len.to_le_bytes());
    }
    debug_assert_eq!(buffer.len(), header_len);
    for level in levels {
        buffer.extend_from_slice(&level.data.to_le_bytes());
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| DataError::InvalidRaster("概览缓存路径无效".to_string()))?;
    let temp_path = path.with_file_name(format!(".{file_name}.tmp"));
    std::fs::write(&temp_path, &buffer)?;
    std::fs::rename(&temp_path, path)?;
    Ok(metas)
}

/// 读取并校验概览缓存文件；指纹不匹配或文件损坏时返回 `None`。
pub(crate) fn read_overview_cache(
    path: &Path,
    fingerprint: &CacheFingerprint,
) -> Option<Vec<CacheLevel>> {
    let bytes = std::fs::read(path).ok()?;
    parse_overview_cache(&bytes, fingerprint)
}

fn parse_overview_cache(bytes: &[u8], fingerprint: &CacheFingerprint) -> Option<Vec<CacheLevel>> {
    if bytes.len() < CACHE_HEADER_LEN {
        return None;
    }
    if &bytes[0..8] != CACHE_MAGIC {
        return None;
    }
    let version = u16::from_le_bytes([bytes[8], bytes[9]]);
    if version != CACHE_VERSION {
        return None;
    }
    let mut cursor = CacheCursor::new(bytes, 12);
    let source_len = cursor.u64()?;
    let mtime_nanos = cursor.u64()?;
    let sample_hash = cursor.u64()?;
    let base_width = cursor.u32()?;
    let base_height = cursor.u32()?;
    let bands = cursor.u16()?;
    let data_type = RasterDataType::from_code(cursor.u8()?)?;
    cursor.u8()?;
    if source_len != fingerprint.source_len
        || mtime_nanos != fingerprint.mtime_nanos
        || sample_hash != fingerprint.sample_hash
        || base_width != fingerprint.base_width
        || base_height != fingerprint.base_height
        || bands != fingerprint.bands
        || data_type != fingerprint.data_type
    {
        return None;
    }
    let level_count = cursor.u32()? as usize;
    if level_count == 0 || level_count > 64 {
        return None;
    }
    let mut levels = Vec::with_capacity(level_count);
    for _ in 0..level_count {
        let width = cursor.u32()?;
        let height = cursor.u32()?;
        let bands = cursor.u16()?;
        let data_type = RasterDataType::from_code(cursor.u8()?)?;
        let has_nodata = cursor.u8()?;
        let scale = cursor.f64()?;
        let nodata = cursor.f64()?;
        let offset = cursor.u64()?;
        let byte_len = cursor.u64()?;
        if width == 0 || height == 0 || bands == 0 {
            return None;
        }
        let expected = u64::from(width)
            * u64::from(height)
            * u64::from(bands)
            * data_type.bytes_per_sample() as u64;
        if byte_len != expected {
            return None;
        }
        if offset.checked_add(byte_len)? > bytes.len() as u64 {
            return None;
        }
        levels.push(CacheLevel {
            width,
            height,
            bands,
            data_type,
            scale,
            nodata: if has_nodata != 0 { Some(nodata) } else { None },
            offset,
            byte_len,
        });
    }
    Some(levels)
}

struct CacheCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> CacheCursor<'a> {
    fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let slice = self.take(2)?;
        Some(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let slice = self.take(4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        let slice = self.take(8)?;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn f64(&mut self) -> Option<f64> {
        let slice = self.take(8)?;
        Some(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }
}
