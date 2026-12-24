//! CSV 流式读取：编码/分隔符识别、类型推断与 [`DataProvider`](crate::provider::DataProvider) 适配。
//!
//! 读取口径详见 `docs/07-GeoJSON与CSV读取口径.md`：
//! - 编码：BOM 优先（UTF-8 / UTF-16LE / UTF-16BE），否则使用显式编码，缺省 UTF-8；
//! - 分隔符自动探测（`,`、`\t`、`;`、`|`），可显式指定；
//! - 前 N 行（默认 1000）推断列类型：Bool / Int64 / Float64 / Utf8，前导零数字保持文本；
//! - CSV 不含几何，几何类型固定为 `Point` 且所有行几何为空值。

pub mod provider;
mod reader;
#[cfg(test)]
mod tests;

pub use provider::CsvProvider;
pub use reader::CsvEncoding;

use std::path::Path;

use crate::error::Result;
use crate::model::{FeatureCollection, Schema};
use crate::provider::streaming::{RowSource, collect_rows};

use reader::{CsvRowSource, sample_layout};

/// CSV 读取选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    delimiter: Option<u8>,
    has_header: bool,
    encoding: Option<CsvEncoding>,
    sample_size: usize,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: None,
            has_header: true,
            encoding: None,
            sample_size: 1000,
        }
    }
}

impl CsvOptions {
    /// 默认选项（自动分隔符、首行为表头、自动编码、抽样 1000 行）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定分隔符字节（如 `b';'`、`b'\t'`）；未指定时自动探测。
    pub fn with_delimiter(mut self, delimiter: u8) -> Self {
        self.delimiter = Some(delimiter);
        self
    }

    /// 指定首行是否为表头（默认 `true`；`false` 时列名为 `column_1`、`column_2`…）。
    pub fn with_has_header(mut self, has_header: bool) -> Self {
        self.has_header = has_header;
        self
    }

    /// 指定文本编码（无 BOM 时生效；有 BOM 时以 BOM 为准）。
    pub fn with_encoding(mut self, encoding: CsvEncoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

    /// 设置类型推断抽样行数（至少按 1 处理）。
    pub fn with_sample_size(mut self, sample_size: usize) -> Self {
        self.sample_size = sample_size;
        self
    }

    /// 分隔符（`None` 表示自动探测）。
    pub fn delimiter(&self) -> Option<u8> {
        self.delimiter
    }

    /// 首行是否为表头。
    pub fn has_header(&self) -> bool {
        self.has_header
    }

    /// 指定编码。
    pub fn encoding(&self) -> Option<CsvEncoding> {
        self.encoding
    }

    /// 类型推断抽样行数。
    pub fn sample_size(&self) -> usize {
        self.sample_size
    }
}

/// 整层读取结果。
#[derive(Debug, Clone)]
pub struct CsvLayer {
    /// 推断出的 Schema（几何类型固定 `Point`）。
    pub schema: Schema,
    /// 全部数据行（跳过表头）。
    pub collection: FeatureCollection,
    /// 读取警告（表头重命名、编码替换、字段数不一致、类型转换失败等，最多 100 条）。
    pub warnings: Vec<String>,
    /// 实际使用的分隔符字节。
    pub delimiter: u8,
    /// 首行是否为表头。
    pub has_header: bool,
    /// 实际使用的文本编码（BOM 优先）。
    pub encoding: CsvEncoding,
    /// 类型推断抽样的数据行数。
    pub sampled_rows: usize,
}

/// 以默认选项整层读取 CSV 文件。
pub fn read_csv(path: impl AsRef<Path>) -> Result<CsvLayer> {
    read_csv_with(path, &CsvOptions::default())
}

/// 以指定选项整层读取 CSV 文件（先抽样推断 Schema，再逐行读取全部数据）。
pub fn read_csv_with(path: impl AsRef<Path>, options: &CsvOptions) -> Result<CsvLayer> {
    let path = path.as_ref();
    let layout = sample_layout(path, options)?;
    let mut source = CsvRowSource::open(
        path,
        layout.schema.clone(),
        layout.delimiter,
        layout.has_header,
        layout.encoding,
    )?;
    let collection = collect_rows(&mut source, &layout.schema, None)?;
    let mut warnings = layout.warnings.clone();
    warnings.extend(source.take_warnings());
    Ok(CsvLayer {
        schema: layout.schema.clone(),
        collection,
        warnings,
        delimiter: layout.delimiter,
        has_header: layout.has_header,
        encoding: layout.encoding,
        sampled_rows: layout.sampled_rows,
    })
}

/// 供 Provider 复用的布局访问（crate 内部）。
pub(crate) fn layout_of(path: &Path, options: &CsvOptions) -> Result<reader::CsvLayout> {
    sample_layout(path, options)
}
