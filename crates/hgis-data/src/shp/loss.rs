//! 读取损失通知（loss notice）：记录脏数据、降级与不支持的要素，不中断读取。

/// 损失类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LossKind {
    /// 缺少 .shp 文件（仅读取属性）。
    MissingShp,
    /// 缺少 .dbf 文件（仅读取几何）。
    MissingDbf,
    /// 缺少 .shx 索引文件。
    MissingShx,
    /// 缺少 .prj 坐标系文件。
    MissingPrj,
    /// .prj 解析失败。
    CrsParseFailed,
    /// 文件头字段异常（版本、范围等）。
    InvalidHeader,
    /// 文件头声明的文件长度与实际不一致。
    FileLengthMismatch,
    /// .shx 记录数与 .shp 不一致。
    ShxMismatch,
    /// 记录被截断（数据不完整）。
    TruncatedRecord,
    /// 记录头非法。
    InvalidRecordHeader,
    /// 几何内容非法（计数越界、非有限坐标等）。
    InvalidGeometry,
    /// 几何经过修复，或检测到可容错保留的拓扑问题（闭合环、裁剪分片偏移、归属洞环、自相交环等）。
    GeometryRepair,
    /// 不支持的几何类型（如 MultiPatch）。
    UnsupportedShapeType,
    /// 不支持的 DBF 字段类型（按文本读取）。
    UnsupportedFieldType,
    /// 记录包含 Z/M 维度，降级为二维几何。
    DroppedZM,
    /// 同一文件中出现多种几何类型，无法容纳的记录被置空。
    GeometryTypeMismatch,
    /// .shp 与 .dbf 记录数不一致。
    RecordCountMismatch,
    /// 跳过已删除（标记 `*`）的记录。
    DeletedRecord,
    /// .dbf 记录被截断。
    TruncatedDbfRecord,
    /// .dbf 头部或字段描述被截断。
    TruncatedDbfHeader,
    /// 编码无法识别，回退到默认编码。
    EncodingFallback,
    /// 解码时遇到非法字节（以替换字符替代）。
    EncodingLoss,
    /// 字段值无法解析（置空）。
    InvalidFieldValue,
    /// 数值溢出（置空）。
    NumericOverflow,
    /// 日期值非法（置空）。
    InvalidDate,
    /// 字段名重复（已重命名）。
    DuplicateFieldName,
    /// 字段名为空或与保留名冲突（已重命名）。
    RenamedField,
}

impl LossKind {
    /// 稳定标识（用于日志与测试断言）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingShp => "missing_shp",
            Self::MissingDbf => "missing_dbf",
            Self::MissingShx => "missing_shx",
            Self::MissingPrj => "missing_prj",
            Self::CrsParseFailed => "crs_parse_failed",
            Self::InvalidHeader => "invalid_header",
            Self::FileLengthMismatch => "file_length_mismatch",
            Self::ShxMismatch => "shx_mismatch",
            Self::TruncatedRecord => "truncated_record",
            Self::InvalidRecordHeader => "invalid_record_header",
            Self::InvalidGeometry => "invalid_geometry",
            Self::GeometryRepair => "geometry_repair",
            Self::UnsupportedShapeType => "unsupported_shape_type",
            Self::UnsupportedFieldType => "unsupported_field_type",
            Self::DroppedZM => "dropped_zm",
            Self::GeometryTypeMismatch => "geometry_type_mismatch",
            Self::RecordCountMismatch => "record_count_mismatch",
            Self::DeletedRecord => "deleted_record",
            Self::TruncatedDbfRecord => "truncated_dbf_record",
            Self::TruncatedDbfHeader => "truncated_dbf_header",
            Self::EncodingFallback => "encoding_fallback",
            Self::EncodingLoss => "encoding_loss",
            Self::InvalidFieldValue => "invalid_field_value",
            Self::NumericOverflow => "numeric_overflow",
            Self::InvalidDate => "invalid_date",
            Self::DuplicateFieldName => "duplicate_field_name",
            Self::RenamedField => "renamed_field",
        }
    }
}

/// 损失通知：读取过程中发现的数据丢失/降级/修复记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossNotice {
    /// 类别。
    pub kind: LossKind,
    /// 相关记录下标（0 基；按要素序号，仅当定位到具体记录时填写）。
    pub record: Option<usize>,
    /// 相关字段名（属性字段问题时填写）。
    pub field: Option<String>,
    /// 可读说明。
    pub message: String,
}

impl LossNotice {
    /// 构造层级级通知（不针对具体记录/字段）。
    pub fn new(kind: LossKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            record: None,
            field: None,
            message: message.into(),
        }
    }

    /// 构造针对具体记录的通知。
    pub fn with_record(kind: LossKind, record: usize, message: impl Into<String>) -> Self {
        Self {
            kind,
            record: Some(record),
            field: None,
            message: message.into(),
        }
    }

    /// 构造针对具体字段的通知。
    pub fn with_field(
        kind: LossKind,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            record: None,
            field: Some(field.into()),
            message: message.into(),
        }
    }

    /// 补充记录下标。
    pub fn at_record(mut self, record: usize) -> Self {
        self.record = Some(record);
        self
    }

    /// 补充字段名。
    pub fn at_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }
}
