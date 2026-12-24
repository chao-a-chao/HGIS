//! CSV 流式解析、编码/分隔符识别、类型推断与行转换。
//!
//! 读取口径：
//! - 编码：BOM（UTF-8 / UTF-16LE / UTF-16BE）优先；无 BOM 时使用显式指定编码，缺省 UTF-8；
//!   非 UTF-8 编码经 `encoding_rs` 增量解码为 UTF-8（非法字节以 U+FFFD 替换并告警）；
//! - 分隔符：`,`、`\t`、`;`、`|` 自动探测（首行引号外出现次数最多者），可用选项覆盖；
//! - 记录：RFC 4180（引号字段、`""` 转义、字段内换行、CRLF/LF/CR），空行跳过；
//! - 表头：首行作为字段名（空名 → `column_{i}`，`geometry` → `geometry_1`，重复追加 `_2`…）；
//! - 类型推断：前 N 行（默认 1000）逐列合并：空单元格忽略；`true/false` → Bool；
//!   整数（**前导零保持文本**，如 `00123`）→ Int64；小数/科学计数 → Float64；
//!   Int64 + Float64 → Float64；其他冲突 → Utf8；全空列 → Utf8；
//! - 几何：CSV 不含几何，所有行几何为空值，Schema 几何类型为 `Point`。

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use encoding_rs::{
    BIG5, Decoder, EUC_KR, Encoding, GBK, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252,
};
use hgis_geom::GeoArrowType;

use crate::csv::CsvOptions;
use crate::error::{DataError, Result};
use crate::model::{Field, FieldType, Scalar, Schema};
use crate::provider::streaming::{Row, RowSource};
use crate::shp::TextEncoding;

/// 读取警告上限（超出后不再追加）。
const MAX_WARNINGS: usize = 100;

fn invalid(message: impl Into<String>) -> DataError {
    DataError::InvalidCsv(message.into())
}

fn push_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < MAX_WARNINGS {
        warnings.push(message);
    }
}

/// CSV 文本编码（含 BOM 可识别的 UTF-16 变体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsvEncoding {
    /// UTF-8（无 BOM 或缺省）。
    Utf8,
    /// UTF-16 小端（BOM `FF FE`）。
    Utf16Le,
    /// UTF-16 大端（BOM `FE FF`）。
    Utf16Be,
    /// GBK / GB18030 兼容中文编码。
    Gbk,
    /// Big5。
    Big5,
    /// Shift_JIS。
    ShiftJis,
    /// EUC-KR。
    EucKr,
    /// Windows-1252。
    Windows1252,
}

impl CsvEncoding {
    /// 编码名称（用于日志与文档）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Gbk => "GBK",
            Self::Big5 => "Big5",
            Self::ShiftJis => "Shift_JIS",
            Self::EucKr => "EUC-KR",
            Self::Windows1252 => "Windows-1252",
        }
    }

    /// 由 Shapefile 文本编码转换。
    pub const fn from_text_encoding(encoding: TextEncoding) -> Self {
        match encoding {
            TextEncoding::Utf8 => Self::Utf8,
            TextEncoding::Gbk => Self::Gbk,
            TextEncoding::Big5 => Self::Big5,
            TextEncoding::ShiftJis => Self::ShiftJis,
            TextEncoding::EucKr => Self::EucKr,
            TextEncoding::Windows1252 => Self::Windows1252,
        }
    }

    fn encoding(self) -> &'static Encoding {
        match self {
            Self::Utf8 => UTF_8,
            Self::Utf16Le => UTF_16LE,
            Self::Utf16Be => UTF_16BE,
            Self::Gbk => GBK,
            Self::Big5 => BIG5,
            Self::ShiftJis => SHIFT_JIS,
            Self::EucKr => EUC_KR,
            Self::Windows1252 => WINDOWS_1252,
        }
    }
}

impl From<TextEncoding> for CsvEncoding {
    fn from(value: TextEncoding) -> Self {
        Self::from_text_encoding(value)
    }
}

// ---------------------------------------------------------------------------
// 增量解码读取器
// ---------------------------------------------------------------------------

struct DecodingReader<R: Read> {
    inner: R,
    decoder: Decoder,
    input: Vec<u8>,
    output: String,
    out_pos: usize,
    eof: bool,
    finished: bool,
    lossy: Arc<AtomicBool>,
}

impl<R: Read> Read for DecodingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.out_pos < self.output.len() {
                let bytes = self.output.as_bytes();
                let available = bytes.len() - self.out_pos;
                let count = available.min(buf.len());
                buf[..count].copy_from_slice(&bytes[self.out_pos..self.out_pos + count]);
                self.out_pos += count;
                return Ok(count);
            }
            if self.finished {
                return Ok(0);
            }
            self.output.clear();
            self.out_pos = 0;
            if self.eof {
                let (_, _, had_errors) = self.decoder.decode_to_string(&[], &mut self.output, true);
                if had_errors {
                    self.lossy.store(true, Ordering::Relaxed);
                }
                self.finished = true;
                if self.output.is_empty() {
                    return Ok(0);
                }
                continue;
            }
            let mut chunk = [0u8; 16 * 1024];
            let read = self.inner.read(&mut chunk)?;
            if read == 0 {
                self.eof = true;
                continue;
            }
            let mut combined = std::mem::take(&mut self.input);
            combined.extend_from_slice(&chunk[..read]);
            // decode_to_string 只写入现有剩余容量，不会自动扩容，需预留足够空间（最坏 3 倍膨胀）
            self.output.reserve(combined.len() * 3 + 16);
            let (_, consumed, had_errors) =
                self.decoder
                    .decode_to_string(&combined, &mut self.output, false);
            if had_errors {
                self.lossy.store(true, Ordering::Relaxed);
            }
            self.input = combined[consumed..].to_vec();
        }
    }
}

struct OpenedText {
    reader: Box<dyn BufRead + Send>,
    encoding: CsvEncoding,
    lossy: Arc<AtomicBool>,
}

fn open_text(path: &Path, requested: Option<CsvEncoding>) -> Result<OpenedText> {
    let file =
        File::open(path).map_err(|err| invalid(format!("无法打开 {}: {err}", path.display())))?;
    let mut buffered = BufReader::new(file);
    let lossy = Arc::new(AtomicBool::new(false));
    let (bom_encoding, bom_len) = {
        let peeked = buffered.fill_buf()?;
        let head = peeked.get(..peeked.len().min(4)).unwrap_or(peeked);
        match Encoding::for_bom(head) {
            Some((encoding, len)) => (Some(encoding), len),
            None => (None, 0),
        }
    };
    if bom_len > 0 {
        buffered.consume(bom_len);
    }
    let resolved = match bom_encoding {
        Some(encoding) if encoding == UTF_8 => CsvEncoding::Utf8,
        Some(encoding) if encoding == UTF_16LE => CsvEncoding::Utf16Le,
        Some(encoding) if encoding == UTF_16BE => CsvEncoding::Utf16Be,
        _ => requested.unwrap_or(CsvEncoding::Utf8),
    };
    if resolved == CsvEncoding::Utf8 {
        return Ok(OpenedText {
            reader: Box::new(buffered),
            encoding: resolved,
            lossy,
        });
    }
    let decoding = DecodingReader {
        inner: buffered,
        decoder: resolved.encoding().new_decoder(),
        input: Vec::new(),
        output: String::new(),
        out_pos: 0,
        eof: false,
        finished: false,
        lossy: Arc::clone(&lossy),
    };
    Ok(OpenedText {
        reader: Box::new(BufReader::new(decoding)),
        encoding: resolved,
        lossy,
    })
}

/// 从首行（引号外）估计分隔符：`,`、`\t`、`;`、`|` 中出现次数最多者，缺省逗号。
fn detect_delimiter(reader: &mut dyn BufRead) -> u8 {
    const CANDIDATES: [u8; 4] = *b",\t;|";
    let mut counts = [0usize; 4];
    let Ok(buf) = reader.fill_buf() else {
        return b',';
    };
    let mut in_quotes = false;
    for &byte in buf.iter().take(64 * 1024) {
        if in_quotes {
            if byte == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => in_quotes = true,
            b'\n' | b'\r' => break,
            _ => {
                if let Some(index) = CANDIDATES.iter().position(|&candidate| candidate == byte) {
                    counts[index] += 1;
                }
            }
        }
    }
    let mut best = 0usize;
    for index in 1..CANDIDATES.len() {
        if counts[index] > counts[best] {
            best = index;
        }
    }
    if counts[best] > 0 {
        CANDIDATES[best]
    } else {
        b','
    }
}

// ---------------------------------------------------------------------------
// CSV 记录读取器
// ---------------------------------------------------------------------------

pub(crate) struct CsvRecordReader {
    reader: Box<dyn BufRead + Send>,
    delimiter: u8,
    peeked: Option<u8>,
    lossy: bool,
    finished: bool,
}

impl CsvRecordReader {
    pub(crate) fn new(reader: Box<dyn BufRead + Send>, delimiter: u8) -> Self {
        Self {
            reader,
            delimiter,
            peeked: None,
            lossy: false,
            finished: false,
        }
    }

    pub(crate) fn take_lossy(&mut self) -> bool {
        std::mem::take(&mut self.lossy)
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        if self.peeked.is_some() {
            return Ok(self.peeked);
        }
        let buf = self.reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let byte = buf[0];
        self.reader.consume(1);
        self.peeked = Some(byte);
        Ok(self.peeked)
    }

    fn next_byte(&mut self) -> Result<Option<u8>> {
        if let Some(byte) = self.peeked.take() {
            return Ok(Some(byte));
        }
        let buf = self.reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let byte = buf[0];
        self.reader.consume(1);
        Ok(Some(byte))
    }

    fn finish_record(&mut self, fields: Vec<Vec<u8>>) -> Vec<String> {
        fields
            .into_iter()
            .map(|bytes| match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(err) => {
                    self.lossy = true;
                    String::from_utf8_lossy(err.as_bytes()).into_owned()
                }
            })
            .collect()
    }

    /// 读取下一条记录（空行跳过）；文件结束返回 `None`。
    pub(crate) fn next_record(&mut self) -> Result<Option<Vec<String>>> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let mut fields: Vec<Vec<u8>> = Vec::new();
            let mut field: Vec<u8> = Vec::new();
            // 0=字段起始 1=非引号字段 2=引号内 3=闭合引号后
            let mut state = 0u8;
            let mut started = false;
            loop {
                let byte = self.next_byte()?;
                match (state, byte) {
                    (0, Some(b'"')) => {
                        state = 2;
                        started = true;
                    }
                    (0, Some(b)) if b == self.delimiter => {
                        fields.push(std::mem::take(&mut field));
                        started = true;
                    }
                    (0, Some(b'\n')) => {
                        if !started && fields.is_empty() && field.is_empty() {
                            break;
                        }
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (0, Some(b'\r')) => {
                        if self.peek()? == Some(b'\n') {
                            self.next_byte()?;
                        }
                        if !started && fields.is_empty() && field.is_empty() {
                            break;
                        }
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (0, None) => {
                        if !started && fields.is_empty() && field.is_empty() {
                            self.finished = true;
                            return Ok(None);
                        }
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (0, Some(b)) => {
                        field.push(b);
                        state = 1;
                        started = true;
                    }
                    (1, Some(b)) if b == self.delimiter => {
                        fields.push(std::mem::take(&mut field));
                        state = 0;
                    }
                    (1, Some(b'\n')) => {
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (1, Some(b'\r')) => {
                        if self.peek()? == Some(b'\n') {
                            self.next_byte()?;
                        }
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (1, Some(b)) => field.push(b),
                    (1, None) => {
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (2, Some(b'"')) => state = 3,
                    (2, Some(b)) => field.push(b),
                    (2, None) => {
                        self.finished = true;
                        return Err(invalid("CSV 引号字段未闭合"));
                    }
                    (3, Some(b'"')) => {
                        field.push(b'"');
                        state = 2;
                    }
                    (3, Some(b)) if b == self.delimiter => {
                        fields.push(std::mem::take(&mut field));
                        state = 0;
                    }
                    (3, Some(b'\n')) => {
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (3, Some(b'\r')) => {
                        if self.peek()? == Some(b'\n') {
                            self.next_byte()?;
                        }
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    (3, Some(b' ' | b'\t')) => {}
                    (3, Some(b)) => {
                        field.push(b);
                        state = 1;
                    }
                    (3, None) => {
                        fields.push(std::mem::take(&mut field));
                        return Ok(Some(self.finish_record(fields)));
                    }
                    _ => unreachable!("CSV 状态机已覆盖全部组合"),
                }
            }
            if self.finished {
                return Ok(None);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 类型推断
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellType {
    Bool,
    Int64,
    Float64,
    Utf8,
}

impl CellType {
    fn field_type(self) -> FieldType {
        match self {
            Self::Bool => FieldType::Bool,
            Self::Int64 => FieldType::Int64,
            Self::Float64 => FieldType::Float64,
            Self::Utf8 => FieldType::Utf8,
        }
    }
}

fn classify_cell(cell: &str) -> Option<CellType> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("false") {
        return Some(CellType::Bool);
    }
    let bytes = trimmed.as_bytes();
    let digits = match bytes.first() {
        Some(b'+') | Some(b'-') => &bytes[1..],
        _ => bytes,
    };
    if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
        // 前导零（如邮编 00123、编号 007）保持文本
        if digits.len() > 1 && digits[0] == b'0' {
            return Some(CellType::Utf8);
        }
        if trimmed.parse::<i64>().is_ok() {
            return Some(CellType::Int64);
        }
        if trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
            return Some(CellType::Float64);
        }
        return Some(CellType::Utf8);
    }
    if trimmed.contains(['.', 'e', 'E']) && trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
        return Some(CellType::Float64);
    }
    Some(CellType::Utf8)
}

fn merge_cell_type(current: Option<CellType>, observed: Option<CellType>) -> Option<CellType> {
    match (current, observed) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(CellType::Int64), Some(CellType::Float64))
        | (Some(CellType::Float64), Some(CellType::Int64)) => Some(CellType::Float64),
        _ => Some(CellType::Utf8),
    }
}

// ---------------------------------------------------------------------------
// 布局（Schema + 读取参数）
// ---------------------------------------------------------------------------

/// CSV 图层布局：Schema、解析出的分隔符/编码与推断警告。
#[derive(Debug, Clone)]
pub(crate) struct CsvLayout {
    pub schema: Schema,
    pub warnings: Vec<String>,
    pub delimiter: u8,
    pub has_header: bool,
    pub encoding: CsvEncoding,
    pub sampled_rows: usize,
}

fn normalize_header(header: &[String], warnings: &mut Vec<String>) -> Vec<String> {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut names = Vec::with_capacity(header.len());
    for (index, raw) in header.iter().enumerate() {
        let mut name = raw.trim().to_string();
        if name.is_empty() {
            let renamed = format!("column_{}", index + 1);
            push_warning(
                warnings,
                format!("第 {} 列表头为空，已重命名为 {renamed}", index + 1),
            );
            name = renamed;
        }
        if name == Schema::DEFAULT_GEOMETRY_NAME {
            let renamed = format!("{name}_1");
            push_warning(
                warnings,
                format!("表头 {name} 与几何字段冲突，已重命名为 {renamed}"),
            );
            name = renamed;
        }
        let base = name.clone();
        let mut suffix = 2usize;
        let mut duplicate = false;
        while !used.insert(name.clone()) {
            name = format!("{base}_{suffix}");
            suffix += 1;
            duplicate = true;
        }
        if duplicate {
            push_warning(
                warnings,
                format!("表头 {} 重复，已重命名为 {name}", raw.trim()),
            );
        }
        names.push(name);
    }
    names
}

/// 抽样前 `sample_size` 行推断 Schema 与读取参数。
pub(crate) fn sample_layout(path: &Path, options: &CsvOptions) -> Result<CsvLayout> {
    let opened = open_text(path, options.encoding())?;
    let lossy = Arc::clone(&opened.lossy);
    let mut reader = opened.reader;
    let delimiter = options
        .delimiter()
        .unwrap_or_else(|| detect_delimiter(reader.as_mut()));
    let mut records = CsvRecordReader::new(reader, delimiter);
    let first = records.next_record()?;
    let mut warnings = Vec::new();
    let (header, mut pending_first) = match first {
        None => (Vec::new(), None),
        Some(record) => {
            if options.has_header() {
                (record, None)
            } else {
                let width = record.len();
                let names = (1..=width).map(|index| format!("column_{index}")).collect();
                (names, Some(record))
            }
        }
    };
    let columns = header.len();
    let names = normalize_header(&header, &mut warnings);
    let sample_size = options.sample_size().max(1);
    let mut types: Vec<Option<CellType>> = vec![None; columns];
    let mut sampled = 0usize;
    loop {
        let record = match pending_first.take() {
            Some(record) => record,
            None => match records.next_record()? {
                Some(record) => record,
                None => break,
            },
        };
        if sampled >= sample_size {
            break;
        }
        sampled += 1;
        for (index, slot) in types.iter_mut().enumerate() {
            let cell = record.get(index).map(String::as_str).unwrap_or("");
            *slot = merge_cell_type(*slot, classify_cell(cell));
        }
    }
    if lossy.load(Ordering::Relaxed) || records.take_lossy() {
        push_warning(
            &mut warnings,
            "输入包含非法字节序列，已用 U+FFFD 替换".to_string(),
        );
    }
    let fields: Vec<Field> = names
        .into_iter()
        .zip(types)
        .map(|(name, cell_type)| {
            Field::new(
                name,
                cell_type
                    .map(CellType::field_type)
                    .unwrap_or(FieldType::Utf8),
            )
        })
        .collect();
    let schema = Schema::new(fields, GeoArrowType::Point)
        .map_err(|err| invalid(format!("Schema 构造失败: {err}")))?;
    Ok(CsvLayout {
        schema,
        warnings,
        delimiter,
        has_header: options.has_header(),
        encoding: opened.encoding,
        sampled_rows: sampled,
    })
}

// ---------------------------------------------------------------------------
// 行转换
// ---------------------------------------------------------------------------

fn cell_to_scalar(cell: Option<&str>, data_type: FieldType) -> (Scalar, bool) {
    let Some(cell) = cell else {
        return (Scalar::Null, false);
    };
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return (Scalar::Null, false);
    }
    match data_type {
        FieldType::Bool => {
            if trimmed.eq_ignore_ascii_case("true") {
                (Scalar::Bool(true), false)
            } else if trimmed.eq_ignore_ascii_case("false") {
                (Scalar::Bool(false), false)
            } else {
                (Scalar::Null, true)
            }
        }
        FieldType::Int32 | FieldType::Int64 => {
            let parsed = trimmed.parse::<i64>().ok().or_else(|| {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|real| {
                        real.is_finite()
                            && real.fract() == 0.0
                            && *real >= i64::MIN as f64
                            && *real <= i64::MAX as f64
                    })
                    .map(|real| real as i64)
            });
            match parsed {
                Some(value) if data_type == FieldType::Int32 => match i32::try_from(value) {
                    Ok(value) => (Scalar::Int32(value), false),
                    Err(_) => (Scalar::Null, true),
                },
                Some(value) => (Scalar::Int64(value), false),
                None => (Scalar::Null, true),
            }
        }
        FieldType::Float32 | FieldType::Float64 => {
            match trimmed.parse::<f64>().ok().filter(|real| real.is_finite()) {
                Some(real) if data_type == FieldType::Float32 => {
                    (Scalar::Float32(real as f32), false)
                }
                Some(real) => (Scalar::Float64(real), false),
                None => (Scalar::Null, true),
            }
        }
        // 文本列保留原始单元格（包括前导零）
        FieldType::Utf8 => (Scalar::Utf8(cell.to_string()), false),
        FieldType::Binary => (Scalar::Binary(cell.as_bytes().to_vec()), false),
    }
}

/// 流式 CSV 行源（跳过表头，按数据行 0 基编号作为 fid）。
pub(crate) struct CsvRowSource {
    reader: CsvRecordReader,
    schema: Schema,
    row_index: u64,
    warnings: Vec<String>,
}

impl CsvRowSource {
    pub(crate) fn open(
        path: &Path,
        schema: Schema,
        delimiter: u8,
        has_header: bool,
        encoding: CsvEncoding,
    ) -> Result<Self> {
        let opened = open_text(path, Some(encoding))?;
        let mut reader = CsvRecordReader::new(opened.reader, delimiter);
        if has_header {
            let _ = reader.next_record()?;
        }
        Ok(Self {
            reader,
            schema,
            row_index: 0,
            warnings: Vec::new(),
        })
    }
}

impl RowSource for CsvRowSource {
    fn next_row(&mut self) -> Option<Result<Row>> {
        let record = match self.reader.next_record() {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(err) => return Some(Err(err)),
        };
        let row_index = self.row_index;
        self.row_index += 1;
        let fields = self.schema.fields();
        let mut row = Row::new(Some(row_index as i64), None, Vec::new());
        if record.len() > fields.len() {
            row.lossy = true;
            push_warning(
                &mut self.warnings,
                format!(
                    "第 {} 行字段数 {} 多于表头 {}，多余字段已忽略",
                    row_index + 1,
                    record.len(),
                    fields.len()
                ),
            );
        }
        let mut attributes = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let cell = record.get(index).map(String::as_str);
            let (scalar, lossy) = cell_to_scalar(cell, field.data_type());
            if lossy {
                row.lossy = true;
                push_warning(
                    &mut self.warnings,
                    format!(
                        "第 {} 行字段 {} 的值无法转换为 {}，已置空",
                        row_index + 1,
                        field.name(),
                        field.data_type().name()
                    ),
                );
            }
            attributes.push(scalar);
        }
        if self.reader.take_lossy() {
            row.lossy = true;
            push_warning(
                &mut self.warnings,
                "输入包含非法字节序列，已用 U+FFFD 替换".to_string(),
            );
        }
        row.attributes = attributes;
        Some(Ok(row))
    }

    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }
}
