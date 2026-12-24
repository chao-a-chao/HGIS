//! DBF 文本编码：`.cpg` / LDID 探测、UTF-8 嗅探与 GBK 回退。

use encoding_rs::Encoding;

/// 支持的文本编码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextEncoding {
    /// UTF-8。
    Utf8,
    /// GBK / GB18030（简体中文）。
    Gbk,
    /// Big5（繁体中文）。
    Big5,
    /// Shift-JIS（日文）。
    ShiftJis,
    /// EUC-KR / CP949（韩文）。
    EucKr,
    /// Windows-1252（西欧，含 Latin-1 回退）。
    Windows1252,
}

impl TextEncoding {
    /// 对应的 `encoding_rs` 编码。
    pub fn encoding(self) -> &'static Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Gbk => encoding_rs::GBK,
            Self::Big5 => encoding_rs::BIG5,
            Self::ShiftJis => encoding_rs::SHIFT_JIS,
            Self::EucKr => encoding_rs::EUC_KR,
            Self::Windows1252 => encoding_rs::WINDOWS_1252,
        }
    }

    /// 规范名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gbk => "GBK",
            Self::Big5 => "Big5",
            Self::ShiftJis => "Shift-JIS",
            Self::EucKr => "EUC-KR",
            Self::Windows1252 => "Windows-1252",
        }
    }

    /// 由 `.cpg` 文本或用户覆盖值解析编码名（大小写、空格、下划线、连字符不敏感）。
    pub fn parse(label: &str) -> Option<Self> {
        let cleaned: String = label
            .trim_start_matches('\u{feff}')
            .chars()
            .filter(|ch| !matches!(ch, ' ' | '_' | '-' | '\t' | '\r' | '\n'))
            .flat_map(char::to_lowercase)
            .collect();
        match cleaned.as_str() {
            "utf8" | "65001" | "cp65001" | "unicode" => Some(Self::Utf8),
            "gbk" | "gb2312" | "gb18030" | "cp936" | "936" | "ms936" | "windows936" | "ansi936" => {
                Some(Self::Gbk)
            }
            "big5" | "cp950" | "950" | "windows950" => Some(Self::Big5),
            "shiftjis" | "sjis" | "cp932" | "932" | "windows932" | "ms932" => Some(Self::ShiftJis),
            "euckr" | "cp949" | "949" | "ksc5601" | "windows949" => Some(Self::EucKr),
            "cp1252" | "1252" | "windows1252" | "ansi1252" | "latin1" | "iso88591" | "88591"
            | "ansi" => Some(Self::Windows1252),
            _ => None,
        }
    }

    /// 由 DBF 头部语言驱动 ID（LDID）映射编码。
    pub fn from_ldid(ldid: u8) -> Option<Self> {
        match ldid {
            0x4D | 0x7A => Some(Self::Gbk),
            0x4F | 0x78 => Some(Self::Big5),
            0x7B => Some(Self::ShiftJis),
            0x4E | 0x79 => Some(Self::EucKr),
            0x01..=0x03 | 0x57..=0x59 | 0x64..=0x67 | 0x6A | 0x6B | 0xC8..=0xCC => {
                Some(Self::Windows1252)
            }
            _ => None,
        }
    }

    /// 按本编码解码字节，返回（文本，是否存在非法字节替换）。
    pub fn decode(self, bytes: &[u8]) -> (String, bool) {
        if bytes.is_empty() {
            return (String::new(), false);
        }
        let (text, had_errors) = self.encoding().decode_without_bom_handling(bytes);
        (text.into_owned(), had_errors)
    }

    /// 严格解码（存在非法字节时返回 `None`）。
    pub fn decode_strict(self, bytes: &[u8]) -> Option<String> {
        self.encoding()
            .decode_without_bom_handling_and_without_replacement(bytes)
            .map(|text| text.into_owned())
    }
}

/// 编码判定来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingSource {
    /// 调用方显式指定。
    Override,
    /// `.cpg` 文件。
    Cpg,
    /// DBF 头部语言驱动 ID。
    Ldid,
    /// 内容为合法 UTF-8（嗅探）。
    Utf8Sniff,
    /// 内容非 UTF-8 且可按 GBK 严格解码（嗅探）。
    GbkSniff,
    /// 无法判定，回退到 Windows-1252。
    Fallback,
}

/// DBF 编码判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbfEncoding {
    /// 实际使用的编码。
    pub encoding: TextEncoding,
    /// 判定来源。
    pub source: EncodingSource,
}

impl DbfEncoding {
    /// 解码字节（返回文本与是否存在非法字节替换）。
    pub fn decode(&self, bytes: &[u8]) -> (String, bool) {
        self.encoding.decode(bytes)
    }
}

/// 判定 DBF 文本编码：覆盖值 > `.cpg` > LDID > UTF-8 嗅探 > GBK 嗅探 > Windows-1252 回退。
///
/// `cpg` 为 `.cpg` 文件内容（已按文本读取）；`sample` 为用于嗅探的原始字节（通常为字段原始字节拼接）。
/// 返回编码结果与需要记录的损失通知。
pub fn detect_encoding(
    override_encoding: Option<TextEncoding>,
    cpg: Option<&str>,
    ldid: u8,
    sample: &[u8],
) -> (DbfEncoding, Vec<crate::shp::loss::LossNotice>) {
    use crate::shp::loss::{LossKind, LossNotice};

    let mut notices = Vec::new();
    if let Some(encoding) = override_encoding {
        return (
            DbfEncoding {
                encoding,
                source: EncodingSource::Override,
            },
            notices,
        );
    }
    if let Some(cpg_text) = cpg {
        let trimmed = cpg_text.trim();
        if !trimmed.is_empty() {
            if let Some(encoding) = TextEncoding::parse(trimmed) {
                return (
                    DbfEncoding {
                        encoding,
                        source: EncodingSource::Cpg,
                    },
                    notices,
                );
            }
            notices.push(LossNotice::new(
                LossKind::EncodingFallback,
                format!(".cpg 中的编码 {trimmed:?} 无法识别，改用其他判定方式"),
            ));
        }
    }
    if ldid != 0 {
        if let Some(encoding) = TextEncoding::from_ldid(ldid) {
            return (
                DbfEncoding {
                    encoding,
                    source: EncodingSource::Ldid,
                },
                notices,
            );
        }
        notices.push(LossNotice::new(
            LossKind::EncodingFallback,
            format!("DBF 语言驱动 ID 0x{ldid:02X} 未识别，改用内容嗅探"),
        ));
    }
    if sample.is_empty() || std::str::from_utf8(sample).is_ok() {
        return (
            DbfEncoding {
                encoding: TextEncoding::Utf8,
                source: EncodingSource::Utf8Sniff,
            },
            notices,
        );
    }
    if TextEncoding::Gbk.decode_strict(sample).is_some() {
        return (
            DbfEncoding {
                encoding: TextEncoding::Gbk,
                source: EncodingSource::GbkSniff,
            },
            notices,
        );
    }
    notices.push(LossNotice::new(
        LossKind::EncodingFallback,
        "文本内容既非合法 UTF-8 也无法按 GBK 解码，回退到 Windows-1252",
    ));
    (
        DbfEncoding {
            encoding: TextEncoding::Windows1252,
            source: EncodingSource::Fallback,
        },
        notices,
    )
}
