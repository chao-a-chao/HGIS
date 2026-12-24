//! DBF（dBase III/IV/5）属性表解析：字段描述、记录解码、编码探测与容错。

use crate::error::{DataError, Result};
use crate::model::{FieldType, Scalar};
use crate::shp::encoding::{DbfEncoding, TextEncoding, detect_encoding};
use crate::shp::loss::{LossKind, LossNotice};

/// DBF 字段描述（32 字节描述符）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbfField {
    /// 字段名（已去除 NUL 与首尾空格）。
    pub name: String,
    /// 原始类型字符（`C`/`N`/`F`/`L`/`D`/`I`/`B`/`O`/`Y` 等）。
    pub field_type: u8,
    /// 字段宽度（字节）。
    pub length: u8,
    /// 小数位数。
    pub decimals: u8,
}

impl DbfField {
    /// 类型字符（不可打印字符以 `?` 表示）。
    pub fn type_char(&self) -> char {
        char::from(self.field_type)
    }

    /// 是否支持的类型（否则按原始文本读取并记录损失通知）。
    pub fn is_supported(&self) -> bool {
        matches!(
            self.field_type,
            b'C' | b'N' | b'F' | b'L' | b'D' | b'I' | b'B' | b'O' | b'Y'
        )
    }

    /// 映射到要素模型字段类型。
    pub fn data_type(&self) -> FieldType {
        match self.field_type {
            b'N' if self.decimals == 0 => FieldType::Int64,
            b'N' | b'F' | b'B' | b'O' | b'Y' => FieldType::Float64,
            b'L' => FieldType::Bool,
            b'I' => FieldType::Int32,
            _ => FieldType::Utf8,
        }
    }
}

/// 一条 DBF 记录。
#[derive(Debug, Clone, PartialEq)]
pub struct DbfRecord {
    /// 是否为已删除记录（删除标记 `*`）。
    pub deleted: bool,
    /// 与 [`DbfTable::fields`] 一一对应的属性值。
    pub values: Vec<Scalar>,
}

/// 解析后的 DBF 表。
#[derive(Debug, Clone)]
pub struct DbfTable {
    /// 字段定义。
    pub fields: Vec<DbfField>,
    /// 编码判定结果。
    pub encoding: DbfEncoding,
    /// 记录（含已删除标记的记录，保持与 SHP 记录下标对齐）。
    pub records: Vec<DbfRecord>,
    /// 解析过程中的损失通知。
    pub notices: Vec<LossNotice>,
}

impl DbfTable {
    /// 未删除记录数。
    pub fn active_count(&self) -> usize {
        self.records.iter().filter(|record| !record.deleted).count()
    }

    /// 已删除记录数。
    pub fn deleted_count(&self) -> usize {
        self.records.iter().filter(|record| record.deleted).count()
    }
}

const HEADER_SIZE: usize = 32;
const FIELD_DESCRIPTOR_SIZE: usize = 32;

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 解析 DBF 字节内容。
///
/// - `cpg`：`.cpg` 文件文本（可选）；
/// - `override_encoding`：调用方显式指定的编码（优先级最高）；
/// - 容错：头部/字段描述/记录截断时尽量保留可读数据并记录损失通知；完全无法识别头部时返回错误。
pub fn parse_dbf(
    bytes: &[u8],
    cpg: Option<&str>,
    override_encoding: Option<TextEncoding>,
) -> Result<DbfTable> {
    if bytes.len() < HEADER_SIZE {
        return Err(DataError::InvalidShapefile(format!(
            "DBF 头部不足 {HEADER_SIZE} 字节（实际 {} 字节）",
            bytes.len()
        )));
    }
    let mut notices = Vec::new();
    let declared_records = read_u32(bytes, 4).unwrap_or(0) as usize;
    let mut header_len = read_u16(bytes, 8).unwrap_or(0) as usize;
    let declared_record_len = read_u16(bytes, 10).unwrap_or(0) as usize;
    let ldid = bytes[29];

    if header_len < HEADER_SIZE {
        notices.push(LossNotice::new(
            LossKind::InvalidHeader,
            format!("DBF 头部长度 {header_len} 小于 {HEADER_SIZE}，按 {HEADER_SIZE} 处理"),
        ));
        header_len = HEADER_SIZE;
    }
    if header_len > bytes.len() {
        notices.push(LossNotice::new(
            LossKind::TruncatedDbfHeader,
            format!("DBF 头部声明长度 {header_len} 超过文件长度 {}", bytes.len()),
        ));
    }
    let header_end = header_len.min(bytes.len());

    // 字段描述符
    let mut fields = Vec::new();
    let mut pos = HEADER_SIZE;
    let mut terminated = false;
    while pos < header_end {
        if bytes[pos] == 0x0D {
            terminated = true;
            break;
        }
        if pos + FIELD_DESCRIPTOR_SIZE > header_end {
            break;
        }
        let descriptor = &bytes[pos..pos + FIELD_DESCRIPTOR_SIZE];
        let raw_name = &descriptor[0..11];
        let name_end = raw_name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(raw_name.len());
        let name = String::from_utf8_lossy(&raw_name[..name_end])
            .trim()
            .to_string();
        fields.push(DbfField {
            name,
            field_type: descriptor[11],
            length: descriptor[16],
            decimals: descriptor[17],
        });
        pos += FIELD_DESCRIPTOR_SIZE;
    }
    if !terminated {
        notices.push(LossNotice::new(
            LossKind::TruncatedDbfHeader,
            "DBF 字段描述缺少 0x0D 结束符",
        ));
    }

    // 记录布局
    let expected_record_len = 1usize
        + fields
            .iter()
            .map(|field| field.length as usize)
            .sum::<usize>();
    let mut record_len = declared_record_len;
    if record_len == 0 {
        notices.push(LossNotice::new(
            LossKind::InvalidHeader,
            format!("DBF 记录长度声明为 0，按字段宽度计算为 {expected_record_len}"),
        ));
        record_len = expected_record_len;
    } else if record_len != expected_record_len {
        notices.push(LossNotice::new(
            LossKind::InvalidHeader,
            format!("DBF 记录长度声明 {record_len} 与字段宽度之和 {expected_record_len} 不一致"),
        ));
    }

    // 不支持的字段类型：一次性提示
    for field in &fields {
        if !field.is_supported() {
            notices.push(LossNotice::with_field(
                LossKind::UnsupportedFieldType,
                field.name.clone(),
                format!(
                    "字段 {} 的类型 {:?} 不受支持，按原始文本读取",
                    field.name,
                    field.type_char()
                ),
            ));
        }
    }

    // 记录区
    let data_start = header_len.min(bytes.len());
    let available_records = bytes
        .len()
        .saturating_sub(data_start)
        .checked_div(record_len)
        .unwrap_or(0);
    let count = declared_records.min(available_records);
    if available_records < declared_records {
        notices.push(LossNotice::new(
            LossKind::TruncatedDbfRecord,
            format!("DBF 声明 {declared_records} 条记录，实际仅 {available_records} 条完整可读"),
        ));
    }

    // 编码探测：采样文本字段原始字节
    let sample = collect_text_sample(bytes, data_start, record_len, &fields, count);
    let (encoding, encoding_notices) = detect_encoding(override_encoding, cpg, ldid, &sample);
    notices.extend(encoding_notices);

    // 记录解码
    let mut records = Vec::with_capacity(count);
    for index in 0..count {
        let start = data_start + index * record_len;
        let record_bytes = &bytes[start..start + record_len];
        let deleted = record_bytes[0] == b'*';
        if deleted {
            records.push(DbfRecord {
                deleted: true,
                values: vec![Scalar::Null; fields.len()],
            });
            continue;
        }
        let mut values = Vec::with_capacity(fields.len());
        let mut offset = 1usize;
        for field in &fields {
            let length = field.length as usize;
            let raw = if offset + length <= record_len {
                &record_bytes[offset..offset + length]
            } else {
                &record_bytes[record_len.min(offset)..record_len.min(offset + length)]
            };
            let truncated = offset + length > record_len;
            if truncated {
                notices.push(
                    LossNotice::with_record(
                        LossKind::TruncatedDbfRecord,
                        index,
                        format!("记录 {index} 的字段 {} 超出记录长度，置空", field.name),
                    )
                    .at_field(field.name.clone()),
                );
            }
            let value = if truncated {
                Scalar::Null
            } else {
                decode_field(field, raw, encoding, index, &mut notices)
            };
            values.push(value);
            offset += length;
        }
        records.push(DbfRecord {
            deleted: false,
            values,
        });
    }

    Ok(DbfTable {
        fields,
        encoding,
        records,
        notices,
    })
}

/// 采样前若干条记录的文本字段原始字节用于编码嗅探。
fn collect_text_sample(
    bytes: &[u8],
    data_start: usize,
    record_len: usize,
    fields: &[DbfField],
    count: usize,
) -> Vec<u8> {
    const SAMPLE_RECORDS: usize = 64;
    const SAMPLE_BYTES: usize = 64 * 1024;
    let mut sample = Vec::new();
    if record_len == 0 {
        return sample;
    }
    for index in 0..count.min(SAMPLE_RECORDS) {
        let start = data_start + index * record_len;
        let record_bytes = &bytes[start..start + record_len];
        if record_bytes[0] == b'*' {
            continue;
        }
        let mut offset = 1usize;
        for field in fields {
            let length = field.length as usize;
            if offset + length > record_len {
                break;
            }
            if matches!(field.field_type, b'C') || !field.is_supported() {
                sample.extend_from_slice(&record_bytes[offset..offset + length]);
                if sample.len() >= SAMPLE_BYTES {
                    return sample;
                }
            }
            offset += length;
        }
    }
    sample
}

fn trim_field_bytes(raw: &[u8]) -> &[u8] {
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], 0 | b' ') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && raw[start] == 0 {
        start += 1;
    }
    &raw[start..end]
}

fn trim_numeric_bytes(raw: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = raw.len();
    while start < end && matches!(raw[start], 0 | b' ') {
        start += 1;
    }
    while end > start && matches!(raw[end - 1], 0 | b' ') {
        end -= 1;
    }
    &raw[start..end]
}

fn decode_field(
    field: &DbfField,
    raw: &[u8],
    encoding: DbfEncoding,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
) -> Scalar {
    match field.field_type {
        b'C' => {
            let trimmed = trim_field_bytes(raw);
            if trimmed.is_empty() {
                return Scalar::Utf8(String::new());
            }
            let (text, had_errors) = encoding.decode(trimmed);
            if had_errors {
                notices.push(
                    LossNotice::with_record(
                        LossKind::EncodingLoss,
                        record_index,
                        format!(
                            "记录 {record_index} 字段 {} 含非法编码字节，已替换",
                            field.name
                        ),
                    )
                    .at_field(field.name.clone()),
                );
            }
            Scalar::Utf8(text)
        }
        b'N' => {
            let text = trim_numeric_bytes(raw);
            if text.is_empty() {
                return Scalar::Null;
            }
            let Ok(text) = std::str::from_utf8(text) else {
                notices.push(
                    LossNotice::with_record(
                        LossKind::InvalidFieldValue,
                        record_index,
                        format!("记录 {record_index} 字段 {} 数值含非法字节", field.name),
                    )
                    .at_field(field.name.clone()),
                );
                return Scalar::Null;
            };
            if text.bytes().all(|byte| byte == b'*') {
                notices.push(
                    LossNotice::with_record(
                        LossKind::NumericOverflow,
                        record_index,
                        format!("记录 {record_index} 字段 {} 为溢出占位", field.name),
                    )
                    .at_field(field.name.clone()),
                );
                return Scalar::Null;
            }
            if field.decimals == 0 {
                if let Ok(value) = text.parse::<i64>() {
                    return Scalar::Int64(value);
                }
                if let Ok(value) = text.parse::<f64>() {
                    if value.is_finite()
                        && value.fract() == 0.0
                        && value >= i64::MIN as f64
                        && value <= i64::MAX as f64
                    {
                        return Scalar::Int64(value as i64);
                    }
                    notices.push(
                        LossNotice::with_record(
                            LossKind::NumericOverflow,
                            record_index,
                            format!(
                                "记录 {record_index} 字段 {} 数值 {text} 超出范围",
                                field.name
                            ),
                        )
                        .at_field(field.name.clone()),
                    );
                    return Scalar::Null;
                }
                notices.push(
                    LossNotice::with_record(
                        LossKind::InvalidFieldValue,
                        record_index,
                        format!(
                            "记录 {record_index} 字段 {} 数值 {text:?} 无法解析",
                            field.name
                        ),
                    )
                    .at_field(field.name.clone()),
                );
                Scalar::Null
            } else {
                decode_float(text, field, record_index, notices)
            }
        }
        b'F' => {
            let text = trim_numeric_bytes(raw);
            if text.is_empty() {
                return Scalar::Null;
            }
            match std::str::from_utf8(text) {
                Ok(text) => decode_float(text, field, record_index, notices),
                Err(_) => {
                    notices.push(
                        LossNotice::with_record(
                            LossKind::InvalidFieldValue,
                            record_index,
                            format!("记录 {record_index} 字段 {} 数值含非法字节", field.name),
                        )
                        .at_field(field.name.clone()),
                    );
                    Scalar::Null
                }
            }
        }
        b'L' => {
            let trimmed = trim_field_bytes(raw);
            let Some(&first) = trimmed.first() else {
                return Scalar::Null;
            };
            match first.to_ascii_uppercase() {
                b'T' | b'Y' => Scalar::Bool(true),
                b'F' | b'N' => Scalar::Bool(false),
                b'?' => Scalar::Null,
                _ => {
                    notices.push(
                        LossNotice::with_record(
                            LossKind::InvalidFieldValue,
                            record_index,
                            format!("记录 {record_index} 字段 {} 逻辑值非法", field.name),
                        )
                        .at_field(field.name.clone()),
                    );
                    Scalar::Null
                }
            }
        }
        b'D' => {
            let trimmed = trim_field_bytes(raw);
            if trimmed.is_empty() || trimmed.iter().all(|&byte| byte == b'0') {
                return Scalar::Null;
            }
            let Ok(text) = std::str::from_utf8(trimmed) else {
                notices.push(
                    LossNotice::with_record(
                        LossKind::InvalidDate,
                        record_index,
                        format!("记录 {record_index} 字段 {} 日期含非法字节", field.name),
                    )
                    .at_field(field.name.clone()),
                );
                return Scalar::Null;
            };
            if text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_digit()) {
                let year: i32 = text[0..4].parse().unwrap_or(0);
                let month: u32 = text[4..6].parse().unwrap_or(0);
                let day: u32 = text[6..8].parse().unwrap_or(0);
                if valid_date(year, month, day) {
                    return Scalar::Utf8(format!("{year:04}-{month:02}-{day:02}"));
                }
            }
            notices.push(
                LossNotice::with_record(
                    LossKind::InvalidDate,
                    record_index,
                    format!("记录 {record_index} 字段 {} 日期 {text:?} 非法", field.name),
                )
                .at_field(field.name.clone()),
            );
            Scalar::Null
        }
        b'I' => {
            if raw.len() >= 4 {
                Scalar::Int32(i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            } else {
                notices.push(
                    LossNotice::with_record(
                        LossKind::InvalidFieldValue,
                        record_index,
                        format!("记录 {record_index} 字段 {} 整数字节不足 4", field.name),
                    )
                    .at_field(field.name.clone()),
                );
                Scalar::Null
            }
        }
        b'B' | b'O' => {
            if raw.len() >= 8 {
                let value = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]);
                if value.is_finite() {
                    Scalar::Float64(value)
                } else {
                    notices.push(
                        LossNotice::with_record(
                            LossKind::InvalidFieldValue,
                            record_index,
                            format!("记录 {record_index} 字段 {} 浮点值非有限", field.name),
                        )
                        .at_field(field.name.clone()),
                    );
                    Scalar::Null
                }
            } else {
                notices.push(
                    LossNotice::with_record(
                        LossKind::InvalidFieldValue,
                        record_index,
                        format!("记录 {record_index} 字段 {} 浮点字节不足 8", field.name),
                    )
                    .at_field(field.name.clone()),
                );
                Scalar::Null
            }
        }
        b'Y' => {
            if raw.len() >= 8 {
                let value = i64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]);
                Scalar::Float64(value as f64 / 10_000.0)
            } else {
                Scalar::Null
            }
        }
        _ => {
            // 不支持的字段类型：按原始文本读取
            let trimmed = trim_field_bytes(raw);
            if trimmed.is_empty() {
                return Scalar::Null;
            }
            let (text, had_errors) = encoding.decode(trimmed);
            if had_errors {
                notices.push(
                    LossNotice::with_record(
                        LossKind::EncodingLoss,
                        record_index,
                        format!(
                            "记录 {record_index} 字段 {} 含非法编码字节，已替换",
                            field.name
                        ),
                    )
                    .at_field(field.name.clone()),
                );
            }
            Scalar::Utf8(text)
        }
    }
}

fn decode_float(
    text: &str,
    field: &DbfField,
    record_index: usize,
    notices: &mut Vec<LossNotice>,
) -> Scalar {
    if text.bytes().all(|byte| byte == b'*') {
        notices.push(
            LossNotice::with_record(
                LossKind::NumericOverflow,
                record_index,
                format!("记录 {record_index} 字段 {} 为溢出占位", field.name),
            )
            .at_field(field.name.clone()),
        );
        return Scalar::Null;
    }
    match text.parse::<f64>() {
        Ok(value) if value.is_finite() => Scalar::Float64(value),
        Ok(_) => {
            notices.push(
                LossNotice::with_record(
                    LossKind::NumericOverflow,
                    record_index,
                    format!("记录 {record_index} 字段 {} 数值非有限", field.name),
                )
                .at_field(field.name.clone()),
            );
            Scalar::Null
        }
        Err(_) => {
            notices.push(
                LossNotice::with_record(
                    LossKind::InvalidFieldValue,
                    record_index,
                    format!(
                        "记录 {record_index} 字段 {} 数值 {text:?} 无法解析",
                        field.name
                    ),
                )
                .at_field(field.name.clone()),
            );
            Scalar::Null
        }
    }
}

fn valid_date(year: i32, month: u32, day: u32) -> bool {
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    day <= max_day
}
