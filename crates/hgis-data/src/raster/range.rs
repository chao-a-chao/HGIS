//! 字节范围数据源：统一本地文件与 COG Range 远程读取占位。
//!
//! [`ByteRangeSource`] 是 TIFF 解码器与概览缓存读取的底层字节访问抽象：
//! - [`FileRangeSource`]：本地文件（互斥文件句柄 + 定位读取）；
//! - [`HttpRangeSource`]：COG HTTP Range 读取占位（当前返回 [`DataError::UnsupportedRaster`]，
//!   后续接入网络层时只需实现 `size` 与 `read_range`）；
//! - [`RangeReader`]：将 [`ByteRangeSource`] 适配为 `Read + Seek`，供 `tiff::decoder::Decoder` 使用，
//!   按需只读取解码器实际请求的字节范围（大图只读视口所需瓦片）。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::{DataError, Result};

/// 随机字节范围读取源。
pub trait ByteRangeSource: Send + Sync {
    /// 数据源总字节数（未知时返回 `None`，例如远程源尚未探测）。
    fn size(&self) -> Option<u64>;

    /// 读取 `[offset, offset + len)` 字节；越过末尾时返回实际可读的较短切片。
    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>>;

    /// 数据源描述（用于日志/错误信息）。
    fn label(&self) -> String {
        "byte range source".to_string()
    }
}

/// 本地文件字节范围源（基于互斥文件句柄的定位读取，跨平台）。
pub struct FileRangeSource {
    file: Mutex<File>,
    len: u64,
}

impl FileRangeSource {
    /// 打开本地文件并记录长度。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = File::open(path).map_err(|err| {
            DataError::InvalidRaster(format!("无法打开 {}: {err}", path.display()))
        })?;
        let len = file.metadata()?.len();
        Ok(Self {
            file: Mutex::new(file),
            len,
        })
    }

    /// 文件字节数。
    pub fn len(&self) -> u64 {
        self.len
    }

    /// 是否为空文件。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl ByteRangeSource for FileRangeSource {
    fn size(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 || offset >= self.len {
            return Ok(Vec::new());
        }
        let available = (self.len - offset).min(len as u64) as usize;
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        file.seek(SeekFrom::Start(offset))?;
        let mut buffer = vec![0u8; available];
        file.read_exact(&mut buffer)?;
        Ok(buffer)
    }

    fn label(&self) -> String {
        "file".to_string()
    }
}

/// COG HTTP Range 读取占位：保留 URL 与接口形态，网络接入前读取返回不支持错误。
#[derive(Debug, Clone)]
pub struct HttpRangeSource {
    url: String,
}

impl HttpRangeSource {
    /// 由 URL 构造占位数据源。
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }

    /// 目标 URL。
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl ByteRangeSource for HttpRangeSource {
    fn size(&self) -> Option<u64> {
        None
    }

    fn read_range(&self, _offset: u64, _len: usize) -> Result<Vec<u8>> {
        Err(DataError::UnsupportedRaster(format!(
            "COG Range 远程读取尚未接入: {}",
            self.url
        )))
    }

    fn label(&self) -> String {
        self.url.clone()
    }
}

/// 将 [`ByteRangeSource`] 适配为 `Read + Seek`（按需读取范围字节）。
pub struct RangeReader {
    source: Arc<dyn ByteRangeSource>,
    pos: u64,
}

impl RangeReader {
    /// 从偏移 0 开始读取指定数据源。
    pub fn new(source: Arc<dyn ByteRangeSource>) -> Self {
        Self { source, pos: 0 }
    }

    /// 当前偏移。
    pub fn position(&self) -> u64 {
        self.pos
    }
}

fn io_error(err: DataError) -> io::Error {
    match err {
        DataError::UnsupportedRaster(message) => {
            io::Error::new(io::ErrorKind::Unsupported, message)
        }
        other => io::Error::other(other.to_string()),
    }
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let bytes = self
            .source
            .read_range(self.pos, buf.len())
            .map_err(io_error)?;
        let count = bytes.len().min(buf.len());
        buf[..count].copy_from_slice(&bytes[..count]);
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
            SeekFrom::End(delta) => match self.source.size() {
                Some(size) => i128::from(size) + i128::from(delta),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "数据源长度未知，无法从末尾定位",
                    ));
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "定位偏移不能为负",
            ));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}
