//! 栅格数据（GeoTIFF 读取、地理变换、NoData、波段、概览金字塔与瓦片缓存）。
//!
//! 读取口径详见 `docs/08-GeoTIFF与栅格读取口径.md`：
//! - 使用 `tiff` crate 解码经典 TIFF / BigTIFF（条带或瓦片、Deflate/LZW/JPEG 等压缩、预测器）；
//! - 按视口只读取与窗口相交的瓦片/条带，解码后的块进入有容量上限的 LRU 瓦片缓存；
//! - 解析 GeoTIFF 标签（ModelPixelScale / ModelTiepoint / ModelTransformation / GeoKeyDirectory /
//!   GDAL_NODATA），支持内嵌概览（后续 IFD）与自生成概览缓存（`<文件>.hgisovr`）；
//! - 底层字节访问经 [`ByteRangeSource`] 抽象，本地文件与 COG Range 占位共用同一解码路径。

pub mod geotiff;
pub mod overview;
pub mod range;
#[cfg(test)]
mod tests;

pub use geotiff::{
    DEFAULT_TILE_CACHE_BYTES, GeoTiff, GeoTransform, RasterLevelInfo, RasterView, TileCacheStats,
};
pub use overview::{OverviewInfo, OverviewLevelSummary, OverviewOptions, Resampling};
pub use range::{ByteRangeSource, FileRangeSource, HttpRangeSource, RangeReader};

use crate::error::{DataError, Result};

/// 栅格像素数据类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RasterDataType {
    /// 8 位无符号整数。
    UInt8,
    /// 8 位有符号整数。
    Int8,
    /// 16 位无符号整数。
    UInt16,
    /// 16 位有符号整数。
    Int16,
    /// 32 位无符号整数。
    UInt32,
    /// 32 位有符号整数。
    Int32,
    /// 32 位 IEEE 浮点。
    Float32,
    /// 64 位 IEEE 浮点。
    Float64,
}

impl RasterDataType {
    /// 单样本字节数。
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::UInt8 | Self::Int8 => 1,
            Self::UInt16 | Self::Int16 => 2,
            Self::UInt32 | Self::Int32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    /// 类型名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::UInt8 => "uint8",
            Self::Int8 => "int8",
            Self::UInt16 => "uint16",
            Self::Int16 => "int16",
            Self::UInt32 => "uint32",
            Self::Int32 => "int32",
            Self::Float32 => "float32",
            Self::Float64 => "float64",
        }
    }

    /// 是否浮点类型。
    pub const fn is_float(self) -> bool {
        matches!(self, Self::Float32 | Self::Float64)
    }

    /// 缓存文件中的类型编码。
    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::UInt8 => 1,
            Self::Int8 => 2,
            Self::UInt16 => 3,
            Self::Int16 => 4,
            Self::UInt32 => 5,
            Self::Int32 => 6,
            Self::Float32 => 7,
            Self::Float64 => 8,
        }
    }

    /// 由缓存类型编码还原。
    pub(crate) const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::UInt8),
            2 => Some(Self::Int8),
            3 => Some(Self::UInt16),
            4 => Some(Self::Int16),
            5 => Some(Self::UInt32),
            6 => Some(Self::Int32),
            7 => Some(Self::Float32),
            8 => Some(Self::Float64),
            _ => None,
        }
    }
}

/// 类型化栅格样本缓冲（行优先、波段交错：`index = (row * width + col) * bands + band`）。
#[derive(Debug, Clone, PartialEq)]
pub enum RasterData {
    /// 8 位无符号。
    U8(Vec<u8>),
    /// 8 位有符号。
    I8(Vec<i8>),
    /// 16 位无符号。
    U16(Vec<u16>),
    /// 16 位有符号。
    I16(Vec<i16>),
    /// 32 位无符号。
    U32(Vec<u32>),
    /// 32 位有符号。
    I32(Vec<i32>),
    /// 32 位浮点。
    F32(Vec<f32>),
    /// 64 位浮点。
    F64(Vec<f64>),
}

impl RasterData {
    /// 构造全 0 缓冲。
    pub fn zeros(data_type: RasterDataType, len: usize) -> Self {
        match data_type {
            RasterDataType::UInt8 => Self::U8(vec![0; len]),
            RasterDataType::Int8 => Self::I8(vec![0; len]),
            RasterDataType::UInt16 => Self::U16(vec![0; len]),
            RasterDataType::Int16 => Self::I16(vec![0; len]),
            RasterDataType::UInt32 => Self::U32(vec![0; len]),
            RasterDataType::Int32 => Self::I32(vec![0; len]),
            RasterDataType::Float32 => Self::F32(vec![0.0; len]),
            RasterDataType::Float64 => Self::F64(vec![0.0; len]),
        }
    }

    /// 样本数据类型。
    pub fn data_type(&self) -> RasterDataType {
        match self {
            Self::U8(_) => RasterDataType::UInt8,
            Self::I8(_) => RasterDataType::Int8,
            Self::U16(_) => RasterDataType::UInt16,
            Self::I16(_) => RasterDataType::Int16,
            Self::U32(_) => RasterDataType::UInt32,
            Self::I32(_) => RasterDataType::Int32,
            Self::F32(_) => RasterDataType::Float32,
            Self::F64(_) => RasterDataType::Float64,
        }
    }

    /// 样本数量。
    pub fn len(&self) -> usize {
        match self {
            Self::U8(values) => values.len(),
            Self::I8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::I16(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::I32(values) => values.len(),
            Self::F32(values) => values.len(),
            Self::F64(values) => values.len(),
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 按下标取样本并转为 `f64`。
    pub fn get_f64(&self, index: usize) -> Option<f64> {
        match self {
            Self::U8(values) => values.get(index).map(|value| f64::from(*value)),
            Self::I8(values) => values.get(index).map(|value| f64::from(*value)),
            Self::U16(values) => values.get(index).map(|value| f64::from(*value)),
            Self::I16(values) => values.get(index).map(|value| f64::from(*value)),
            Self::U32(values) => values.get(index).map(|value| f64::from(*value)),
            Self::I32(values) => values.get(index).map(|value| f64::from(*value)),
            Self::F32(values) => values.get(index).map(|value| f64::from(*value)),
            Self::F64(values) => values.get(index).copied(),
        }
    }

    /// 按下标写入样本（整数类型四舍五入并截断到类型范围；NaN 写为 0）。
    pub fn set_f64(&mut self, index: usize, value: f64) {
        match self {
            Self::U8(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, 0.0, f64::from(u8::MAX)) as u8;
                }
            }
            Self::I8(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, f64::from(i8::MIN), f64::from(i8::MAX)) as i8;
                }
            }
            Self::U16(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, 0.0, f64::from(u16::MAX)) as u16;
                }
            }
            Self::I16(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
                }
            }
            Self::U32(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, 0.0, f64::from(u32::MAX)) as u32;
                }
            }
            Self::I32(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = clamp_round(value, f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
                }
            }
            Self::F32(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = value as f32;
                }
            }
            Self::F64(values) => {
                if let Some(slot) = values.get_mut(index) {
                    *slot = value;
                }
            }
        }
    }

    /// 按小端字节序序列化为紧凑字节（用于概览缓存）。
    pub fn to_le_bytes(&self) -> Vec<u8> {
        match self {
            Self::U8(values) => values.clone(),
            Self::I8(values) => values.iter().map(|value| *value as u8).collect(),
            Self::U16(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
            Self::I16(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
            Self::U32(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
            Self::I32(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
            Self::F32(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
            Self::F64(values) => values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        }
    }

    /// 由小端字节还原类型化缓冲（字节数必须是样本大小的整数倍）。
    pub fn from_le_bytes(data_type: RasterDataType, bytes: &[u8]) -> Result<Self> {
        let sample = data_type.bytes_per_sample();
        if bytes.len() % sample != 0 {
            return Err(DataError::InvalidRaster(format!(
                "字节数 {} 不是样本大小 {} 的整数倍",
                bytes.len(),
                sample
            )));
        }
        Ok(match data_type {
            RasterDataType::UInt8 => Self::U8(bytes.to_vec()),
            RasterDataType::Int8 => Self::I8(bytes.iter().map(|byte| *byte as i8).collect()),
            RasterDataType::UInt16 => Self::U16(
                bytes
                    .chunks_exact(2)
                    .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
                    .collect(),
            ),
            RasterDataType::Int16 => Self::I16(
                bytes
                    .chunks_exact(2)
                    .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
                    .collect(),
            ),
            RasterDataType::UInt32 => Self::U32(
                bytes
                    .chunks_exact(4)
                    .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            ),
            RasterDataType::Int32 => Self::I32(
                bytes
                    .chunks_exact(4)
                    .map(|chunk| i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            ),
            RasterDataType::Float32 => Self::F32(
                bytes
                    .chunks_exact(4)
                    .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                    .collect(),
            ),
            RasterDataType::Float64 => Self::F64(
                bytes
                    .chunks_exact(8)
                    .map(|chunk| {
                        f64::from_le_bytes([
                            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6],
                            chunk[7],
                        ])
                    })
                    .collect(),
            ),
        })
    }

    /// 由 `f64` 值序列构造指定类型的缓冲（截断/四舍五入规则同 [`RasterData::set_f64`]）。
    pub fn from_f64_values(data_type: RasterDataType, values: &[f64]) -> Self {
        let mut data = Self::zeros(data_type, values.len());
        for (index, value) in values.iter().enumerate() {
            data.set_f64(index, *value);
        }
        data
    }

    /// 全量转 `f64` 向量（便于测试与概览计算）。
    pub fn to_f64_vec(&self) -> Vec<f64> {
        (0..self.len())
            .map(|index| self.get_f64(index).unwrap_or(f64::NAN))
            .collect()
    }
}

fn clamp_round(value: f64, min: f64, max: f64) -> f64 {
    if value.is_nan() {
        return 0.0;
    }
    value.round().clamp(min, max)
}

/// 图像像素窗口（左上为原点，`[x, x + width) × [y, y + height)`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RasterWindow {
    /// 起始列（X，向右）。
    pub x: u32,
    /// 起始行（Y，向下）。
    pub y: u32,
    /// 宽度（列数）。
    pub width: u32,
    /// 高度（行数）。
    pub height: u32,
}

impl RasterWindow {
    /// 构造窗口。
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// 右边界（不含）。
    pub const fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// 下边界（不含）。
    pub const fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// 是否为空窗口（宽或高为 0）。
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// 读取出的栅格瓦片（窗口尺寸与请求窗口裁剪到图像范围内后一致）。
#[derive(Debug, Clone, PartialEq)]
pub struct RasterTile {
    /// 宽度（列数）。
    pub width: u32,
    /// 高度（行数）。
    pub height: u32,
    /// 波段数。
    pub bands: u16,
    /// 样本数据类型。
    pub data_type: RasterDataType,
    /// 样本数据（行优先、波段交错）。
    pub data: RasterData,
    /// NoData 值（`NaN` 表示 NaN 为 NoData）。
    pub nodata: Option<f64>,
}

impl RasterTile {
    /// 构造并校验数据长度。
    pub fn new(
        width: u32,
        height: u32,
        bands: u16,
        data_type: RasterDataType,
        data: RasterData,
        nodata: Option<f64>,
    ) -> Result<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(bands as usize))
            .ok_or_else(|| DataError::InvalidRaster("瓦片尺寸溢出".to_string()))?;
        if data.len() != expected {
            return Err(DataError::InvalidRaster(format!(
                "瓦片样本数 {} 与尺寸 {}x{}x{} 不一致",
                data.len(),
                width,
                height,
                bands
            )));
        }
        Ok(Self {
            width,
            height,
            bands,
            data_type,
            data,
            nodata,
        })
    }

    /// 像素数量（`width * height`）。
    pub fn len(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// 是否为空瓦片。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 样本下标。
    pub fn index(&self, band: u16, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height || band >= self.bands {
            return None;
        }
        Some(
            ((y as usize * self.width as usize) + x as usize) * self.bands as usize + band as usize,
        )
    }

    /// 取原始样本值（越界返回 `None`）。
    pub fn value(&self, band: u16, x: u32, y: u32) -> Option<f64> {
        self.index(band, x, y)
            .and_then(|index| self.data.get_f64(index))
    }

    /// 该样本是否为 NoData（越界返回 `false`）。
    pub fn is_nodata(&self, band: u16, x: u32, y: u32) -> bool {
        let Some(nodata) = self.nodata else {
            return false;
        };
        let Some(value) = self.value(band, x, y) else {
            return false;
        };
        if nodata.is_nan() {
            value.is_nan()
        } else {
            value == nodata
        }
    }

    /// 取掩膜后的样本值（越界或 NoData 返回 `None`）。
    pub fn masked_value(&self, band: u16, x: u32, y: u32) -> Option<f64> {
        let value = self.value(band, x, y)?;
        if self.is_nodata(band, x, y) {
            None
        } else {
            Some(value)
        }
    }
}

/// 分块方式（条带或瓦片）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkKind {
    /// 按行条带（`RowsPerStrip`）。
    Strip,
    /// 规则瓦片（`TileWidth` × `TileLength`）。
    Tile,
}

/// 分块布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkLayout {
    /// 分块方式。
    pub kind: ChunkKind,
    /// 块宽（像素）。
    pub chunk_width: u32,
    /// 块高（像素）。
    pub chunk_height: u32,
    /// 横向块数。
    pub chunks_across: u32,
    /// 纵向块数。
    pub chunks_down: u32,
}

impl ChunkLayout {
    /// 块索引（行优先）。
    pub fn chunk_index(&self, chunk_x: u32, chunk_y: u32) -> u32 {
        chunk_y * self.chunks_across + chunk_x
    }

    /// 总块数。
    pub fn chunk_count(&self) -> u32 {
        self.chunks_across * self.chunks_down
    }
}

/// 层级存储位置（TIFF IFD、概览缓存原始数据或内存概览数据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LevelStorage {
    /// 位于 TIFF 文件第 `ifd_index` 个图像目录。
    Tiff { ifd_index: usize },
    /// 位于概览缓存文件（原始交错数据，按行块分块读取）。
    Raw { offset: u64, byte_len: u64 },
    /// 位于内存中的原始交错数据（未启用磁盘缓存时生成的概览层）。
    Memory { data: std::sync::Arc<Vec<u8>> },
}

// 栅格层级元数据 `RasterLevelInfo` 定义于 `geotiff` 子模块并在上方重导出。
