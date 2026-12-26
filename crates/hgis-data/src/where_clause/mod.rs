//! 定义查询与 ArcMap 风格 where 表达式解析器（T1005）。
//!
//! 口径详见 docs/32-定义查询与where解析器口径.md：
//! - 词法/语法支持双引号与方括号字段、单引号字符串（'' 转义）、数值、布尔、NULL、
//!   DATE '...' / TIMESTAMP '...'、比较运算、AND/OR/NOT、括号、算术、
//!   LIKE [ESCAPE]、IN (...)、BETWEEN ... AND ...、IS [NOT] NULL 与常用函数；
//! - 采用 SQL 三值逻辑：与 NULL 的比较结果为 Unknown，WHERE 只保留 True；
//! - 语法错误与编译期错误（未知字段、函数参数、类型不兼容）均携带 1 基行号与列号；
//! - WhereClause::compile 将字段解析为列下标并做静态类型检查，CompiledWhere
//!   可对行视图/属性切片求值，或通过 filter_collection 过滤要素集合。

use std::cmp::Ordering;
use std::fmt;

use crate::error::{DataError, Result};
use crate::model::{FeatureCollection, FieldType, RowView, Scalar, Schema};
use crate::provider::filter::compare_scalars;

mod lexer;
mod parser;

/// 源码位置（1 基行号与列号，列按 Unicode 标量计数，制表符计 1 列）。
///
/// start / end 为输入字符串中的字节偏移，end 为开区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    /// 起始字节偏移。
    pub start: usize,
    /// 结束字节偏移（开区间）。
    pub end: usize,
    /// 起始行号（1 基）。
    pub line: usize,
    /// 起始列号（1 基）。
    pub column: usize,
}

impl Span {
    pub(crate) const fn new(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }

    pub(crate) const fn cover(left: Self, right: Self) -> Self {
        Self {
            start: left.start,
            end: right.end,
            line: left.line,
            column: left.column,
        }
    }
}

/// where 子句解析/编译错误（含 1 基行号与列号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhereClauseError {
    message: String,
    span: Span,
}

impl WhereClauseError {
    pub(crate) fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }

    /// 错误所在行号（1 基）。
    pub fn line(&self) -> usize {
        self.span.line
    }

    /// 错误所在列号（1 基，按 Unicode 字符计）。
    pub fn column(&self) -> usize {
        self.span.column
    }

    /// 错误起始字节偏移。
    pub fn offset(&self) -> usize {
        self.span.start
    }

    /// 错误描述（不含行列前缀）。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 错误源码位置。
    pub fn span(&self) -> Span {
        self.span
    }
}

impl fmt::Display for WhereClauseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "第 {} 行第 {} 列: {}",
            self.span.line, self.span.column, self.message
        )
    }
}

impl std::error::Error for WhereClauseError {}

impl From<WhereClauseError> for DataError {
    fn from(value: WhereClauseError) -> Self {
        Self::InvalidFilter(value.to_string())
    }
}

/// SQL 三值布尔结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlBool {
    /// 真。
    True,
    /// 假。
    False,
    /// 未知（涉及 NULL）。
    Unknown,
}

impl SqlBool {
    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, Self::False) => Self::False,
            _ => Self::Unknown,
        }
    }

    fn from_scalar(value: Scalar) -> Self {
        match value {
            Scalar::Bool(true) => Self::True,
            Scalar::Bool(false) => Self::False,
            _ => Self::Unknown,
        }
    }

    /// 是否为 True。
    pub fn is_true(self) -> bool {
        matches!(self, Self::True)
    }
}

/// 一元运算符。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// 逻辑非 NOT。
    Not,
    /// 算术负号 -。
    Neg,
    /// 算术正号 +。
    Plus,
}

/// 二元运算符。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// AND。
    And,
    /// OR。
    Or,
    /// =。
    Eq,
    /// <> / !=。
    Ne,
    /// <。
    Lt,
    /// <=。
    Le,
    /// >。
    Gt,
    /// >=。
    Ge,
    /// +（数值相加，或两侧均为文本时拼接）。
    Add,
    /// -。
    Sub,
    /// *。
    Mul,
    /// /（两侧均为整数时整除，否则浮点除）。
    Div,
    /// %（取模）。
    Mod,
    /// ||（字符串拼接）。
    Concat,
}

/// 支持的函数（大小写不敏感）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Function {
    /// UPPER(s)。
    Upper,
    /// LOWER(s)。
    Lower,
    /// TRIM(s)。
    Trim,
    /// LTRIM(s)。
    LTrim,
    /// RTRIM(s)。
    RTrim,
    /// LENGTH(s) / LEN(s) / CHAR_LENGTH(s)。
    Length,
    /// LEFT(s, n)。
    Left,
    /// RIGHT(s, n)。
    Right,
    /// SUBSTRING(s, start[, len]) / SUBSTR / MID（1 基起始）。
    Substring,
    /// REPLACE(s, from, to)。
    Replace,
    /// CONCAT(a, b, ...)（NULL 视为空串）。
    Concat,
    /// ABS(x)。
    Abs,
    /// ROUND(x[, digits])。
    Round,
    /// FLOOR(x)。
    Floor,
    /// CEIL(x) / CEILING(x)。
    Ceil,
    /// SQRT(x)。
    Sqrt,
    /// POWER(x, y)。
    Power,
    /// MOD(x, y)。
    Mod,
    /// COALESCE(a, b, ...)。
    Coalesce,
    /// IFNULL(a, b)。
    IfNull,
}

impl Function {
    pub(crate) fn resolve(
        name: &str,
        argc: usize,
        span: Span,
    ) -> std::result::Result<Self, WhereClauseError> {
        let upper = name.to_ascii_uppercase();
        let (function, min_args, max_args) = match upper.as_str() {
            "UPPER" => (Self::Upper, 1, 1),
            "LOWER" => (Self::Lower, 1, 1),
            "TRIM" => (Self::Trim, 1, 1),
            "LTRIM" => (Self::LTrim, 1, 1),
            "RTRIM" => (Self::RTrim, 1, 1),
            "LENGTH" | "LEN" | "CHAR_LENGTH" => (Self::Length, 1, 1),
            "LEFT" => (Self::Left, 2, 2),
            "RIGHT" => (Self::Right, 2, 2),
            "SUBSTRING" | "SUBSTR" | "MID" => (Self::Substring, 2, 3),
            "REPLACE" => (Self::Replace, 3, 3),
            "CONCAT" => (Self::Concat, 1, usize::MAX),
            "ABS" => (Self::Abs, 1, 1),
            "ROUND" => (Self::Round, 1, 2),
            "FLOOR" => (Self::Floor, 1, 1),
            "CEIL" | "CEILING" => (Self::Ceil, 1, 1),
            "SQRT" => (Self::Sqrt, 1, 1),
            "POWER" => (Self::Power, 2, 2),
            "MOD" => (Self::Mod, 2, 2),
            "COALESCE" => (Self::Coalesce, 1, usize::MAX),
            "IFNULL" => (Self::IfNull, 2, 2),
            _ => {
                return Err(WhereClauseError::new(format!("未知函数: {name}"), span));
            }
        };
        if argc < min_args || argc > max_args {
            let expected = if min_args == max_args {
                format!("{min_args}")
            } else if max_args == usize::MAX {
                format!("至少 {min_args}")
            } else {
                format!("{min_args}~{max_args}")
            };
            return Err(WhereClauseError::new(
                format!("函数 {name} 期望 {expected} 个参数，实际 {argc} 个"),
                span,
            ));
        }
        Ok(function)
    }

    /// 规范函数名（大写）。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Upper => "UPPER",
            Self::Lower => "LOWER",
            Self::Trim => "TRIM",
            Self::LTrim => "LTRIM",
            Self::RTrim => "RTRIM",
            Self::Length => "LENGTH",
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
            Self::Substring => "SUBSTRING",
            Self::Replace => "REPLACE",
            Self::Concat => "CONCAT",
            Self::Abs => "ABS",
            Self::Round => "ROUND",
            Self::Floor => "FLOOR",
            Self::Ceil => "CEIL",
            Self::Sqrt => "SQRT",
            Self::Power => "POWER",
            Self::Mod => "MOD",
            Self::Coalesce => "COALESCE",
            Self::IfNull => "IFNULL",
        }
    }
}

/// where 表达式 AST。
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// 字段引用（保留原始名称，编译时按 Schema 解析）。
    Field {
        /// 字段名。
        name: String,
        /// 源码位置。
        span: Span,
    },
    /// 字面量。
    Literal {
        /// 值。
        value: Scalar,
        /// 源码位置。
        span: Span,
    },
    /// 一元运算。
    Unary {
        /// 运算符。
        op: UnaryOp,
        /// 操作数。
        expr: Box<Expr>,
        /// 源码位置。
        span: Span,
    },
    /// 二元运算。
    Binary {
        /// 运算符。
        op: BinaryOp,
        /// 左操作数。
        left: Box<Expr>,
        /// 右操作数。
        right: Box<Expr>,
        /// 源码位置。
        span: Span,
    },
    /// expr IS [NOT] NULL。
    IsNull {
        /// 操作数。
        expr: Box<Expr>,
        /// 是否取反。
        negated: bool,
        /// 源码位置。
        span: Span,
    },
    /// expr [NOT] LIKE pattern [ESCAPE 'c']。
    Like {
        /// 待匹配值。
        expr: Box<Expr>,
        /// 模式表达式。
        pattern: Box<Expr>,
        /// 可选转义字符。
        escape: Option<char>,
        /// 是否取反。
        negated: bool,
        /// 源码位置。
        span: Span,
    },
    /// expr [NOT] IN (a, b, ...)。
    InList {
        /// 待查找值。
        expr: Box<Expr>,
        /// 候选列表（非空）。
        list: Vec<Expr>,
        /// 是否取反。
        negated: bool,
        /// 源码位置。
        span: Span,
    },
    /// expr [NOT] BETWEEN low AND high。
    Between {
        /// 待比较值。
        expr: Box<Expr>,
        /// 下界（含）。
        low: Box<Expr>,
        /// 上界（含）。
        high: Box<Expr>,
        /// 是否取反。
        negated: bool,
        /// 源码位置。
        span: Span,
    },
    /// 函数调用。
    Function {
        /// 函数。
        function: Function,
        /// 参数。
        args: Vec<Expr>,
        /// 源码位置。
        span: Span,
    },
}

impl Expr {
    /// 表达式源码起点位置。
    pub fn span(&self) -> Span {
        match self {
            Self::Field { span, .. }
            | Self::Literal { span, .. }
            | Self::Unary { span, .. }
            | Self::Binary { span, .. }
            | Self::IsNull { span, .. }
            | Self::Like { span, .. }
            | Self::InList { span, .. }
            | Self::Between { span, .. }
            | Self::Function { span, .. } => *span,
        }
    }
}

/// 解析后的 where 子句。
#[derive(Debug, Clone, PartialEq)]
pub struct WhereClause {
    source: String,
    expr: Expr,
}

impl WhereClause {
    /// 解析 where 表达式。
    pub fn parse(input: &str) -> std::result::Result<Self, WhereClauseError> {
        let tokens = lexer::tokenize(input)?;
        let expr = parser::parse(tokens)?;
        Ok(Self {
            source: input.to_string(),
            expr,
        })
    }

    /// 原始表达式文本。
    pub fn source(&self) -> &str {
        &self.source
    }

    /// AST 根节点。
    pub fn expr(&self) -> &Expr {
        &self.expr
    }

    /// 按 Schema 编译并校验（字段存在、函数类型、表达式最终为布尔）。
    pub fn compile(&self, schema: &Schema) -> std::result::Result<CompiledWhere, WhereClauseError> {
        let mut compiler = Compiler { schema };
        let typed = compiler.compile_expr(&self.expr)?;
        if !matches!(typed.value_type, StaticType::Bool | StaticType::Null) {
            return Err(WhereClauseError::new(
                format!(
                    "where 表达式结果必须为布尔值，实际为 {}",
                    typed.value_type.label()
                ),
                self.expr.span(),
            ));
        }
        Ok(CompiledWhere {
            schema: schema.clone(),
            root: typed,
            field_count: schema.len(),
        })
    }

    /// 校验表达式（等价于编译后丢弃结果）。
    pub fn validate(&self, schema: &Schema) -> std::result::Result<(), WhereClauseError> {
        self.compile(schema).map(|_| ())
    }

    /// 对属性切片（顺序与 Schema 字段一致）求值，返回三值结果。
    pub fn evaluate_attributes(
        &self,
        schema: &Schema,
        attributes: &[Scalar],
    ) -> std::result::Result<SqlBool, WhereClauseError> {
        Ok(self.compile(schema)?.evaluate_attributes(attributes))
    }

    /// 对行视图求值（只保留 True 时为 true）。
    pub fn matches_row(
        &self,
        schema: &Schema,
        row: &RowView<'_>,
    ) -> std::result::Result<bool, WhereClauseError> {
        Ok(self.compile(schema)?.matches_row(row))
    }

    /// 返回满足表达式的行下标（按源顺序）。
    pub fn matching_indices(
        &self,
        collection: &FeatureCollection,
    ) -> std::result::Result<Vec<usize>, WhereClauseError> {
        let compiled = self.compile(collection.schema())?;
        Ok(compiled.matching_indices_unchecked(collection))
    }
}

/// 解析 where 表达式（WhereClause::parse 的快捷函数）。
pub fn parse_where_clause(input: &str) -> std::result::Result<WhereClause, WhereClauseError> {
    WhereClause::parse(input)
}

/// 解析并编译 where 表达式（WhereClause::compile 的快捷函数）。
pub fn compile_where_clause(
    input: &str,
    schema: &Schema,
) -> std::result::Result<CompiledWhere, WhereClauseError> {
    WhereClause::parse(input)?.compile(schema)
}

/// 过滤要素集合：保留满足 where 表达式的行（顺序、Schema、CRS、fid 不变）。
///
/// 编译失败时返回 DataError::InvalidFilter（错误信息包含行列号）。
pub fn filter_collection(
    collection: &FeatureCollection,
    clause: &WhereClause,
) -> Result<FeatureCollection> {
    let compiled = clause.compile(collection.schema())?;
    compiled.filter_collection(collection)
}

#[derive(Debug, Clone)]
struct CompiledExpr {
    kind: CompiledKind,
    value_type: StaticType,
}

#[derive(Debug, Clone)]
enum CompiledKind {
    Field {
        index: usize,
    },
    Literal(Scalar),
    Unary {
        op: UnaryOp,
        expr: Box<CompiledExpr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<CompiledExpr>,
        right: Box<CompiledExpr>,
    },
    IsNull {
        expr: Box<CompiledExpr>,
        negated: bool,
    },
    Like {
        expr: Box<CompiledExpr>,
        pattern: Box<CompiledExpr>,
        escape: Option<char>,
        negated: bool,
    },
    InList {
        expr: Box<CompiledExpr>,
        list: Vec<CompiledExpr>,
        negated: bool,
    },
    Between {
        expr: Box<CompiledExpr>,
        low: Box<CompiledExpr>,
        high: Box<CompiledExpr>,
        negated: bool,
    },
    Function {
        function: Function,
        args: Vec<CompiledExpr>,
    },
}

/// 编译后的 where 表达式：字段已解析为列下标，可直接对行/属性求值。
#[derive(Debug, Clone)]
pub struct CompiledWhere {
    schema: Schema,
    root: CompiledExpr,
    field_count: usize,
}

impl CompiledWhere {
    /// 编译时使用的 Schema。
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// 对属性切片（顺序与编译时 Schema 字段一致）求三值结果。
    pub fn evaluate_attributes(&self, attributes: &[Scalar]) -> SqlBool {
        let ctx = EvalContext {
            attributes: Some(attributes),
            row: None,
            field_count: self.field_count,
        };
        SqlBool::from_scalar(eval_expr(&self.root, &ctx))
    }

    /// 对属性切片求值，仅当结果为 True 时返回 true（False 与 Unknown 均不匹配）。
    pub fn matches_attributes(&self, attributes: &[Scalar]) -> bool {
        self.evaluate_attributes(attributes).is_true()
    }

    /// 对行视图求值，仅当结果为 True 时返回 true。
    pub fn matches_row(&self, row: &RowView<'_>) -> bool {
        let ctx = EvalContext {
            attributes: None,
            row: Some(*row),
            field_count: self.field_count,
        };
        SqlBool::from_scalar(eval_expr(&self.root, &ctx)).is_true()
    }

    /// 返回满足表达式的源行下标（按源顺序）。
    pub fn matching_indices(&self, collection: &FeatureCollection) -> Result<Vec<usize>> {
        self.ensure_schema(collection)?;
        Ok(self.matching_indices_unchecked(collection))
    }

    fn matching_indices_unchecked(&self, collection: &FeatureCollection) -> Vec<usize> {
        let mut ctx = EvalContext {
            attributes: None,
            row: None,
            field_count: self.field_count,
        };
        let mut indices = Vec::new();
        for row in collection.rows() {
            ctx.row = Some(row);
            if SqlBool::from_scalar(eval_expr(&self.root, &ctx)).is_true() {
                indices.push(row.index());
            }
        }
        indices
    }

    /// 过滤要素集合：保留满足表达式的行。
    pub fn filter_collection(&self, collection: &FeatureCollection) -> Result<FeatureCollection> {
        self.ensure_schema(collection)?;
        let indices = self.matching_indices_unchecked(collection);
        collection.take(&indices)
    }

    fn ensure_schema(&self, collection: &FeatureCollection) -> Result<()> {
        if collection.schema() == &self.schema {
            Ok(())
        } else {
            Err(DataError::InvalidFilter(
                "where 表达式编译时的 Schema 与目标集合不一致".to_string(),
            ))
        }
    }
}

struct EvalContext<'a> {
    attributes: Option<&'a [Scalar]>,
    row: Option<RowView<'a>>,
    field_count: usize,
}

impl EvalContext<'_> {
    fn field(&self, index: usize) -> Scalar {
        if index >= self.field_count {
            return Scalar::Null;
        }
        if let Some(row) = &self.row {
            return row.attribute(index);
        }
        self.attributes
            .and_then(|attrs| attrs.get(index).cloned())
            .unwrap_or(Scalar::Null)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaticType {
    Bool,
    Number,
    Text,
    Binary,
    Null,
}

impl StaticType {
    const fn label(self) -> &'static str {
        match self {
            Self::Bool => "布尔",
            Self::Number => "数值",
            Self::Text => "文本",
            Self::Binary => "二进制",
            Self::Null => "NULL",
        }
    }

    const fn from_field(field_type: FieldType) -> Self {
        match field_type {
            FieldType::Bool => Self::Bool,
            FieldType::Int32 | FieldType::Int64 | FieldType::Float32 | FieldType::Float64 => {
                Self::Number
            }
            FieldType::Utf8 => Self::Text,
            FieldType::Binary => Self::Binary,
        }
    }

    const fn from_scalar(value: &Scalar) -> Self {
        match value {
            Scalar::Null => Self::Null,
            Scalar::Bool(_) => Self::Bool,
            Scalar::Int32(_) | Scalar::Int64(_) | Scalar::Float32(_) | Scalar::Float64(_) => {
                Self::Number
            }
            Scalar::Utf8(_) => Self::Text,
            Scalar::Binary(_) => Self::Binary,
        }
    }

    fn compatible_with(self, other: Self) -> bool {
        self == Self::Null || other == Self::Null || self == other
    }

    fn unify(self, other: Self) -> Option<Self> {
        if self == Self::Null {
            Some(other)
        } else if other == Self::Null || self == other {
            Some(self)
        } else {
            None
        }
    }
}

struct Compiler<'a> {
    schema: &'a Schema,
}

impl Compiler<'_> {
    fn resolve_field(
        &self,
        name: &str,
        span: Span,
    ) -> std::result::Result<(String, usize, FieldType), WhereClauseError> {
        if let Some(field) = self.schema.field(name) {
            let index = self.schema.field_index(name).unwrap_or(0);
            return Ok((field.name().to_string(), index, field.data_type()));
        }
        if name == self.schema.geometry_name() {
            return Err(WhereClauseError::new(
                format!("几何字段不能用于属性过滤: {name}"),
                span,
            ));
        }
        let needle = name.to_lowercase();
        let matches: Vec<usize> = self
            .schema
            .fields()
            .iter()
            .enumerate()
            .filter(|(_, field)| field.name().to_lowercase() == needle)
            .map(|(index, _)| index)
            .collect();
        match matches.as_slice() {
            [] => Err(WhereClauseError::new(format!("未知字段: {name}"), span)),
            [index] => {
                let field = self.schema.fields()[*index].clone();
                Ok((field.name().to_string(), *index, field.data_type()))
            }
            _ => Err(WhereClauseError::new(
                format!("字段名大小写歧义: {name}"),
                span,
            )),
        }
    }

    fn compile_expr(&mut self, expr: &Expr) -> std::result::Result<CompiledExpr, WhereClauseError> {
        match expr {
            Expr::Field { name, span } => {
                let (_canonical, index, field_type) = self.resolve_field(name, *span)?;
                Ok(CompiledExpr {
                    kind: CompiledKind::Field { index },
                    value_type: StaticType::from_field(field_type),
                })
            }
            Expr::Literal { value, .. } => Ok(CompiledExpr {
                kind: CompiledKind::Literal(value.clone()),
                value_type: StaticType::from_scalar(value),
            }),
            Expr::Unary { op, expr, span } => {
                let inner = self.compile_expr(expr)?;
                let value_type = match op {
                    UnaryOp::Not => {
                        self.expect_bool(&inner, *span, "NOT")?;
                        StaticType::Bool
                    }
                    UnaryOp::Neg | UnaryOp::Plus => {
                        self.expect_number(&inner, *span, "一元 +/-")?;
                        if inner.value_type == StaticType::Null {
                            StaticType::Null
                        } else {
                            StaticType::Number
                        }
                    }
                };
                Ok(CompiledExpr {
                    kind: CompiledKind::Unary {
                        op: *op,
                        expr: Box::new(inner),
                    },
                    value_type,
                })
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => {
                let left = self.compile_expr(left)?;
                let right = self.compile_expr(right)?;
                let value_type = self.compile_binary(*op, &left, &right, *span)?;
                Ok(CompiledExpr {
                    kind: CompiledKind::Binary {
                        op: *op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    value_type,
                })
            }
            Expr::IsNull { expr, negated, .. } => {
                let inner = self.compile_expr(expr)?;
                Ok(CompiledExpr {
                    kind: CompiledKind::IsNull {
                        expr: Box::new(inner),
                        negated: *negated,
                    },
                    value_type: StaticType::Bool,
                })
            }
            Expr::Like {
                expr,
                pattern,
                escape,
                negated,
                span,
            } => {
                let target = self.compile_expr(expr)?;
                let pattern = self.compile_expr(pattern)?;
                self.expect_text(&target, *span, "LIKE 左侧")?;
                self.expect_text(&pattern, *span, "LIKE 模式")?;
                Ok(CompiledExpr {
                    kind: CompiledKind::Like {
                        expr: Box::new(target),
                        pattern: Box::new(pattern),
                        escape: *escape,
                        negated: *negated,
                    },
                    value_type: StaticType::Bool,
                })
            }
            Expr::InList {
                expr,
                list,
                negated,
                ..
            } => {
                let target = self.compile_expr(expr)?;
                let mut compiled_list = Vec::with_capacity(list.len());
                for item in list {
                    let compiled = self.compile_expr(item)?;
                    if !target.value_type.compatible_with(compiled.value_type) {
                        return Err(WhereClauseError::new(
                            format!(
                                "IN 列表元素类型 {} 与左侧类型 {} 不兼容",
                                compiled.value_type.label(),
                                target.value_type.label()
                            ),
                            item.span(),
                        ));
                    }
                    compiled_list.push(compiled);
                }
                Ok(CompiledExpr {
                    kind: CompiledKind::InList {
                        expr: Box::new(target),
                        list: compiled_list,
                        negated: *negated,
                    },
                    value_type: StaticType::Bool,
                })
            }
            Expr::Between {
                expr,
                low,
                high,
                negated,
                span,
            } => {
                let target = self.compile_expr(expr)?;
                let low = self.compile_expr(low)?;
                let high = self.compile_expr(high)?;
                if !target.value_type.compatible_with(low.value_type)
                    || !target.value_type.compatible_with(high.value_type)
                {
                    return Err(WhereClauseError::new(
                        format!(
                            "BETWEEN 边界类型（{} / {}）与左侧类型 {} 不兼容",
                            low.value_type.label(),
                            high.value_type.label(),
                            target.value_type.label()
                        ),
                        *span,
                    ));
                }
                Ok(CompiledExpr {
                    kind: CompiledKind::Between {
                        expr: Box::new(target),
                        low: Box::new(low),
                        high: Box::new(high),
                        negated: *negated,
                    },
                    value_type: StaticType::Bool,
                })
            }
            Expr::Function {
                function,
                args,
                span,
            } => {
                let compiled_args = args
                    .iter()
                    .map(|arg| self.compile_expr(arg))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let value_type = self.compile_function(*function, &compiled_args, *span)?;
                Ok(CompiledExpr {
                    kind: CompiledKind::Function {
                        function: *function,
                        args: compiled_args,
                    },
                    value_type,
                })
            }
        }
    }

    fn compile_binary(
        &self,
        op: BinaryOp,
        left: &CompiledExpr,
        right: &CompiledExpr,
        span: Span,
    ) -> std::result::Result<StaticType, WhereClauseError> {
        match op {
            BinaryOp::And | BinaryOp::Or => {
                let op_name = if op == BinaryOp::And { "AND" } else { "OR" };
                self.expect_bool(left, span, op_name)?;
                self.expect_bool(right, span, op_name)?;
                Ok(StaticType::Bool)
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                if !left.value_type.compatible_with(right.value_type) {
                    return Err(WhereClauseError::new(
                        format!(
                            "比较类型不兼容: {} 与 {}",
                            left.value_type.label(),
                            right.value_type.label()
                        ),
                        span,
                    ));
                }
                Ok(StaticType::Bool)
            }
            BinaryOp::Add => {
                if matches!(left.value_type, StaticType::Bool | StaticType::Binary)
                    || matches!(right.value_type, StaticType::Bool | StaticType::Binary)
                {
                    return Err(WhereClauseError::new(
                        format!(
                            "运算符 + 不支持类型 {} 与 {}",
                            left.value_type.label(),
                            right.value_type.label()
                        ),
                        span,
                    ));
                }
                if left.value_type.compatible_with(right.value_type) {
                    if left.value_type == StaticType::Text || right.value_type == StaticType::Text {
                        Ok(StaticType::Text)
                    } else if left.value_type == StaticType::Null
                        && right.value_type == StaticType::Null
                    {
                        Ok(StaticType::Null)
                    } else {
                        Ok(StaticType::Number)
                    }
                } else {
                    Err(WhereClauseError::new(
                        format!(
                            "运算符 + 类型不兼容: {} 与 {}",
                            left.value_type.label(),
                            right.value_type.label()
                        ),
                        span,
                    ))
                }
            }
            BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                self.expect_number(left, span, "算术运算")?;
                self.expect_number(right, span, "算术运算")?;
                if left.value_type == StaticType::Null && right.value_type == StaticType::Null {
                    Ok(StaticType::Null)
                } else {
                    Ok(StaticType::Number)
                }
            }
            BinaryOp::Concat => {
                if left.value_type == StaticType::Binary || right.value_type == StaticType::Binary {
                    return Err(WhereClauseError::new("运算符 || 不支持二进制类型", span));
                }
                Ok(StaticType::Text)
            }
        }
    }

    fn compile_function(
        &self,
        function: Function,
        args: &[CompiledExpr],
        span: Span,
    ) -> std::result::Result<StaticType, WhereClauseError> {
        match function {
            Function::Upper
            | Function::Lower
            | Function::Trim
            | Function::LTrim
            | Function::RTrim => {
                self.expect_text(&args[0], span, function.name())?;
                Ok(StaticType::Text)
            }
            Function::Length => {
                self.expect_text(&args[0], span, function.name())?;
                Ok(StaticType::Number)
            }
            Function::Left | Function::Right => {
                self.expect_text(&args[0], span, function.name())?;
                self.expect_number(&args[1], span, function.name())?;
                Ok(StaticType::Text)
            }
            Function::Substring => {
                self.expect_text(&args[0], span, function.name())?;
                self.expect_number(&args[1], span, function.name())?;
                if let Some(len) = args.get(2) {
                    self.expect_number(len, span, function.name())?;
                }
                Ok(StaticType::Text)
            }
            Function::Replace => {
                self.expect_text(&args[0], span, function.name())?;
                self.expect_text(&args[1], span, function.name())?;
                self.expect_text(&args[2], span, function.name())?;
                Ok(StaticType::Text)
            }
            Function::Concat => Ok(StaticType::Text),
            Function::Abs => {
                self.expect_number(&args[0], span, function.name())?;
                if args[0].value_type == StaticType::Null {
                    Ok(StaticType::Null)
                } else {
                    Ok(StaticType::Number)
                }
            }
            Function::Round => {
                self.expect_number(&args[0], span, function.name())?;
                if let Some(digits) = args.get(1) {
                    self.expect_number(digits, span, function.name())?;
                }
                Ok(StaticType::Number)
            }
            Function::Floor | Function::Ceil | Function::Sqrt => {
                self.expect_number(&args[0], span, function.name())?;
                Ok(StaticType::Number)
            }
            Function::Power | Function::Mod => {
                self.expect_number(&args[0], span, function.name())?;
                self.expect_number(&args[1], span, function.name())?;
                Ok(StaticType::Number)
            }
            Function::Coalesce | Function::IfNull => {
                let mut result = StaticType::Null;
                for arg in args {
                    if let Some(unified) = result.unify(arg.value_type) {
                        result = unified;
                    } else {
                        return Err(WhereClauseError::new(
                            format!(
                                "函数 {} 参数类型不一致: {} 与 {}",
                                function.name(),
                                result.label(),
                                arg.value_type.label()
                            ),
                            span,
                        ));
                    }
                }
                Ok(result)
            }
        }
    }

    fn expect_bool(
        &self,
        expr: &CompiledExpr,
        span: Span,
        context: &str,
    ) -> std::result::Result<(), WhereClauseError> {
        if matches!(expr.value_type, StaticType::Bool | StaticType::Null) {
            Ok(())
        } else {
            Err(WhereClauseError::new(
                format!(
                    "{context} 需要布尔表达式，实际为 {}",
                    expr.value_type.label()
                ),
                span,
            ))
        }
    }

    fn expect_number(
        &self,
        expr: &CompiledExpr,
        span: Span,
        context: &str,
    ) -> std::result::Result<(), WhereClauseError> {
        if matches!(expr.value_type, StaticType::Number | StaticType::Null) {
            Ok(())
        } else {
            Err(WhereClauseError::new(
                format!("{context} 需要数值参数，实际为 {}", expr.value_type.label()),
                span,
            ))
        }
    }

    fn expect_text(
        &self,
        expr: &CompiledExpr,
        span: Span,
        context: &str,
    ) -> std::result::Result<(), WhereClauseError> {
        if matches!(expr.value_type, StaticType::Text | StaticType::Null) {
            Ok(())
        } else {
            Err(WhereClauseError::new(
                format!("{context} 需要文本参数，实际为 {}", expr.value_type.label()),
                span,
            ))
        }
    }
}

fn eval_expr(expr: &CompiledExpr, ctx: &EvalContext<'_>) -> Scalar {
    match &expr.kind {
        CompiledKind::Field { index, .. } => ctx.field(*index),
        CompiledKind::Literal(value) => value.clone(),
        CompiledKind::Unary { op, expr } => {
            let value = eval_expr(expr, ctx);
            match op {
                UnaryOp::Not => sql_bool_to_scalar(SqlBool::from_scalar(value).not()),
                UnaryOp::Neg => match value {
                    Scalar::Null => Scalar::Null,
                    other => match scalar_to_number(&other) {
                        Some(NumberValue::Int(v)) => {
                            v.checked_neg().map(Scalar::Int64).unwrap_or(Scalar::Null)
                        }
                        Some(NumberValue::Float(v)) => Scalar::Float64(-v),
                        None => Scalar::Null,
                    },
                },
                UnaryOp::Plus => match value {
                    Scalar::Null => Scalar::Null,
                    other => match scalar_to_number(&other) {
                        Some(NumberValue::Int(v)) => Scalar::Int64(v),
                        Some(NumberValue::Float(v)) => Scalar::Float64(v),
                        None => Scalar::Null,
                    },
                },
            }
        }
        CompiledKind::Binary { op, left, right } => {
            let left = eval_expr(left, ctx);
            let right = eval_expr(right, ctx);
            eval_binary(*op, left, right)
        }
        CompiledKind::IsNull { expr, negated } => {
            let is_null = eval_expr(expr, ctx).is_null();
            Scalar::Bool(if *negated { !is_null } else { is_null })
        }
        CompiledKind::Like {
            expr,
            pattern,
            escape,
            negated,
        } => {
            let value = eval_expr(expr, ctx);
            let pattern = eval_expr(pattern, ctx);
            match (value, pattern) {
                (Scalar::Utf8(text), Scalar::Utf8(pattern)) => {
                    let matched = like_match(&text, &pattern, *escape);
                    Scalar::Bool(if *negated { !matched } else { matched })
                }
                _ => Scalar::Null,
            }
        }
        CompiledKind::InList {
            expr,
            list,
            negated,
        } => {
            let target = eval_expr(expr, ctx);
            if target.is_null() {
                return Scalar::Null;
            }
            let mut result = SqlBool::False;
            for item in list {
                let item = eval_expr(item, ctx);
                if item.is_null() {
                    if result != SqlBool::True {
                        result = SqlBool::Unknown;
                    }
                    continue;
                }
                if compare_scalars(&target, &item) == Some(Ordering::Equal) {
                    result = SqlBool::True;
                    break;
                }
            }
            let result = if *negated { result.not() } else { result };
            match result {
                SqlBool::True => Scalar::Bool(true),
                SqlBool::False => Scalar::Bool(false),
                SqlBool::Unknown => Scalar::Null,
            }
        }
        CompiledKind::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let target = eval_expr(expr, ctx);
            let low = eval_expr(low, ctx);
            let high = eval_expr(high, ctx);
            let base = SqlBool::from_scalar(eval_binary(BinaryOp::Ge, target.clone(), low)).and(
                SqlBool::from_scalar(eval_binary(BinaryOp::Le, target, high)),
            );
            let result = if *negated { base.not() } else { base };
            match result {
                SqlBool::True => Scalar::Bool(true),
                SqlBool::False => Scalar::Bool(false),
                SqlBool::Unknown => Scalar::Null,
            }
        }
        CompiledKind::Function { function, args } => {
            let values: Vec<Scalar> = args.iter().map(|arg| eval_expr(arg, ctx)).collect();
            eval_function(*function, &values)
        }
    }
}

fn eval_binary(op: BinaryOp, left: Scalar, right: Scalar) -> Scalar {
    match op {
        BinaryOp::And => {
            sql_bool_to_scalar(SqlBool::from_scalar(left).and(SqlBool::from_scalar(right)))
        }
        BinaryOp::Or => {
            sql_bool_to_scalar(SqlBool::from_scalar(left).or(SqlBool::from_scalar(right)))
        }
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            if left.is_null() || right.is_null() {
                return Scalar::Null;
            }
            let Some(ordering) = compare_scalars(&left, &right) else {
                return Scalar::Null;
            };
            let matched = match op {
                BinaryOp::Eq => ordering == Ordering::Equal,
                BinaryOp::Ne => ordering != Ordering::Equal,
                BinaryOp::Lt => ordering == Ordering::Less,
                BinaryOp::Le => ordering != Ordering::Greater,
                BinaryOp::Gt => ordering == Ordering::Greater,
                BinaryOp::Ge => ordering != Ordering::Less,
                _ => unreachable!(),
            };
            Scalar::Bool(matched)
        }
        BinaryOp::Add => {
            if let (Scalar::Utf8(left), Scalar::Utf8(right)) = (&left, &right) {
                return Scalar::Utf8(format!("{left}{right}"));
            }
            if left.is_null() || right.is_null() {
                return Scalar::Null;
            }
            match (scalar_to_number(&left), scalar_to_number(&right)) {
                (Some(NumberValue::Int(a)), Some(NumberValue::Int(b))) => {
                    a.checked_add(b).map(Scalar::Int64).unwrap_or(Scalar::Null)
                }
                (Some(a), Some(b)) => Scalar::Float64(a.as_f64() + b.as_f64()),
                _ => Scalar::Null,
            }
        }
        BinaryOp::Sub => numeric_op(
            left,
            right,
            |a, b| a.checked_sub(b).map(Scalar::Int64).unwrap_or(Scalar::Null),
            |a, b| Scalar::Float64(a - b),
        ),
        BinaryOp::Mul => numeric_op(
            left,
            right,
            |a, b| a.checked_mul(b).map(Scalar::Int64).unwrap_or(Scalar::Null),
            |a, b| Scalar::Float64(a * b),
        ),
        BinaryOp::Div => {
            if left.is_null() || right.is_null() {
                return Scalar::Null;
            }
            match (scalar_to_number(&left), scalar_to_number(&right)) {
                (Some(NumberValue::Int(a)), Some(NumberValue::Int(b))) => {
                    if b == 0 {
                        Scalar::Null
                    } else {
                        Scalar::Int64(a.wrapping_div(b))
                    }
                }
                (Some(a), Some(b)) => {
                    let b = b.as_f64();
                    if b == 0.0 {
                        Scalar::Null
                    } else {
                        Scalar::Float64(a.as_f64() / b)
                    }
                }
                _ => Scalar::Null,
            }
        }
        BinaryOp::Mod => {
            if left.is_null() || right.is_null() {
                return Scalar::Null;
            }
            match (scalar_to_number(&left), scalar_to_number(&right)) {
                (Some(NumberValue::Int(a)), Some(NumberValue::Int(b))) => {
                    if b == 0 {
                        Scalar::Null
                    } else {
                        Scalar::Int64(a.wrapping_rem(b))
                    }
                }
                (Some(a), Some(b)) => {
                    let b = b.as_f64();
                    if b == 0.0 {
                        Scalar::Null
                    } else {
                        Scalar::Float64(a.as_f64() % b)
                    }
                }
                _ => Scalar::Null,
            }
        }
        BinaryOp::Concat => {
            if left.is_null() || right.is_null() {
                return Scalar::Null;
            }
            Scalar::Utf8(format!(
                "{}{}",
                scalar_to_text(&left),
                scalar_to_text(&right)
            ))
        }
    }
}

fn numeric_op(
    left: Scalar,
    right: Scalar,
    int_op: impl Fn(i64, i64) -> Scalar,
    float_op: impl Fn(f64, f64) -> Scalar,
) -> Scalar {
    if left.is_null() || right.is_null() {
        return Scalar::Null;
    }
    match (scalar_to_number(&left), scalar_to_number(&right)) {
        (Some(NumberValue::Int(a)), Some(NumberValue::Int(b))) => int_op(a, b),
        (Some(a), Some(b)) => float_op(a.as_f64(), b.as_f64()),
        _ => Scalar::Null,
    }
}

#[derive(Debug, Clone, Copy)]
enum NumberValue {
    Int(i64),
    Float(f64),
}

impl NumberValue {
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(value) => value as f64,
            Self::Float(value) => value,
        }
    }
}

fn scalar_to_number(value: &Scalar) -> Option<NumberValue> {
    match value {
        Scalar::Int32(value) => Some(NumberValue::Int(i64::from(*value))),
        Scalar::Int64(value) => Some(NumberValue::Int(*value)),
        Scalar::Float32(value) => Some(NumberValue::Float(f64::from(*value))),
        Scalar::Float64(value) => Some(NumberValue::Float(*value)),
        _ => None,
    }
}

fn scalar_to_text(value: &Scalar) -> String {
    match value {
        Scalar::Null => String::new(),
        Scalar::Bool(value) => value.to_string(),
        Scalar::Int32(value) => value.to_string(),
        Scalar::Int64(value) => value.to_string(),
        Scalar::Float32(value) => value.to_string(),
        Scalar::Float64(value) => value.to_string(),
        Scalar::Utf8(value) => value.clone(),
        Scalar::Binary(value) => format!("{value:?}"),
    }
}

fn sql_bool_to_scalar(value: SqlBool) -> Scalar {
    match value {
        SqlBool::True => Scalar::Bool(true),
        SqlBool::False => Scalar::Bool(false),
        SqlBool::Unknown => Scalar::Null,
    }
}

fn eval_function(function: Function, args: &[Scalar]) -> Scalar {
    match function {
        Function::Coalesce | Function::IfNull => args
            .iter()
            .find(|value| !value.is_null())
            .cloned()
            .unwrap_or(Scalar::Null),
        Function::Concat => {
            let mut out = String::new();
            for value in args {
                if !value.is_null() {
                    out.push_str(&scalar_to_text(value));
                }
            }
            Scalar::Utf8(out)
        }
        _ => {
            if args.iter().any(Scalar::is_null) {
                return Scalar::Null;
            }
            eval_strict_function(function, args)
        }
    }
}

fn eval_strict_function(function: Function, args: &[Scalar]) -> Scalar {
    match function {
        Function::Upper => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Utf8(s.to_uppercase()))
        }
        Function::Lower => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Utf8(s.to_lowercase()))
        }
        Function::Trim => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Utf8(s.trim().to_string()))
        }
        Function::LTrim => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Utf8(s.trim_start().to_string()))
        }
        Function::RTrim => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Utf8(s.trim_end().to_string()))
        }
        Function::Length => {
            text_arg(&args[0]).map_or(Scalar::Null, |s| Scalar::Int64(s.chars().count() as i64))
        }
        Function::Left => {
            let (Some(text), Some(count)) = (text_arg(&args[0]), count_arg(&args[1])) else {
                return Scalar::Null;
            };
            if count <= 0 {
                return Scalar::Utf8(String::new());
            }
            Scalar::Utf8(text.chars().take(count as usize).collect())
        }
        Function::Right => {
            let (Some(text), Some(count)) = (text_arg(&args[0]), count_arg(&args[1])) else {
                return Scalar::Null;
            };
            if count <= 0 {
                return Scalar::Utf8(String::new());
            }
            let chars: Vec<char> = text.chars().collect();
            let start = chars.len().saturating_sub(count as usize);
            Scalar::Utf8(chars[start..].iter().collect())
        }
        Function::Substring => {
            let (Some(text), Some(start)) = (text_arg(&args[0]), count_arg(&args[1])) else {
                return Scalar::Null;
            };
            let length = match args.get(2) {
                Some(value) => match count_arg(value) {
                    Some(length) if length > 0 => Some(length as usize),
                    Some(_) => return Scalar::Utf8(String::new()),
                    None => return Scalar::Null,
                },
                None => None,
            };
            let skip = start.saturating_sub(1).max(0) as usize;
            let chars = text.chars().skip(skip);
            let out: String = match length {
                Some(length) => chars.take(length).collect(),
                None => chars.collect(),
            };
            Scalar::Utf8(out)
        }
        Function::Replace => {
            let (Some(text), Some(from), Some(to)) =
                (text_arg(&args[0]), text_arg(&args[1]), text_arg(&args[2]))
            else {
                return Scalar::Null;
            };
            Scalar::Utf8(text.replace(from, to))
        }
        Function::Abs => match scalar_to_number(&args[0]) {
            Some(NumberValue::Int(value)) => value
                .checked_abs()
                .map(Scalar::Int64)
                .unwrap_or(Scalar::Null),
            Some(NumberValue::Float(value)) => Scalar::Float64(value.abs()),
            None => Scalar::Null,
        },
        Function::Round => {
            let Some(value) = scalar_to_number(&args[0]) else {
                return Scalar::Null;
            };
            let digits = match args.get(1) {
                Some(value) => match count_arg(value) {
                    Some(digits) => digits,
                    None => return Scalar::Null,
                },
                None => 0,
            };
            let number = value.as_f64();
            let rounded = if (-15..=15).contains(&digits) {
                let factor = 10f64.powi(digits as i32);
                (number * factor).round() / factor
            } else {
                number
            };
            let rounded = if rounded == 0.0 { 0.0 } else { rounded };
            Scalar::Float64(rounded)
        }
        Function::Floor => scalar_to_number(&args[0]).map_or(Scalar::Null, |value| {
            Scalar::Float64(value.as_f64().floor())
        }),
        Function::Ceil => scalar_to_number(&args[0])
            .map_or(Scalar::Null, |value| Scalar::Float64(value.as_f64().ceil())),
        Function::Sqrt => scalar_to_number(&args[0]).map_or(Scalar::Null, |value| {
            let number = value.as_f64();
            if number < 0.0 {
                Scalar::Null
            } else {
                Scalar::Float64(number.sqrt())
            }
        }),
        Function::Power => {
            let (Some(base), Some(exp)) = (scalar_to_number(&args[0]), scalar_to_number(&args[1]))
            else {
                return Scalar::Null;
            };
            let value = base.as_f64().powf(exp.as_f64());
            if value.is_finite() {
                Scalar::Float64(value)
            } else {
                Scalar::Null
            }
        }
        Function::Mod => {
            let (Some(left), Some(right)) =
                (scalar_to_number(&args[0]), scalar_to_number(&args[1]))
            else {
                return Scalar::Null;
            };
            match (left, right) {
                (NumberValue::Int(a), NumberValue::Int(b)) => {
                    if b == 0 {
                        Scalar::Null
                    } else {
                        Scalar::Int64(a.wrapping_rem(b))
                    }
                }
                (a, b) => {
                    let b = b.as_f64();
                    if b == 0.0 {
                        Scalar::Null
                    } else {
                        Scalar::Float64(a.as_f64() % b)
                    }
                }
            }
        }
        Function::Coalesce | Function::IfNull | Function::Concat => unreachable!(),
    }
}

fn text_arg(value: &Scalar) -> Option<&str> {
    match value {
        Scalar::Utf8(value) => Some(value),
        _ => None,
    }
}

fn count_arg(value: &Scalar) -> Option<i64> {
    match value {
        Scalar::Int32(value) => Some(i64::from(*value)),
        Scalar::Int64(value) => Some(*value),
        Scalar::Float32(value) => Some(f64::from(*value).trunc() as i64),
        Scalar::Float64(value) => Some(value.trunc() as i64),
        _ => None,
    }
}

fn like_match(text: &str, pattern: &str, escape: Option<char>) -> bool {
    #[derive(Debug, Clone, Copy)]
    enum PatternToken {
        AnySeq,
        AnyOne,
        Char(char),
    }

    let mut tokens = Vec::new();
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        if Some(ch) == escape {
            if let Some(literal) = chars.next() {
                tokens.push(PatternToken::Char(literal));
            } else {
                tokens.push(PatternToken::Char(ch));
            }
        } else if ch == '%' {
            if !matches!(tokens.last(), Some(PatternToken::AnySeq)) {
                tokens.push(PatternToken::AnySeq);
            }
        } else if ch == '_' {
            tokens.push(PatternToken::AnyOne);
        } else {
            tokens.push(PatternToken::Char(ch));
        }
    }

    let text: Vec<char> = text.chars().collect();
    let mut ti = 0usize;
    let mut pi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() || pi < tokens.len() {
        if pi < tokens.len() {
            match tokens[pi] {
                PatternToken::AnySeq => {
                    star_pi = Some(pi);
                    star_ti = ti;
                    pi += 1;
                    continue;
                }
                PatternToken::AnyOne if ti < text.len() => {
                    ti += 1;
                    pi += 1;
                    continue;
                }
                PatternToken::Char(expected) if ti < text.len() && text[ti] == expected => {
                    ti += 1;
                    pi += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(star) = star_pi {
            if star_ti < text.len() {
                star_ti += 1;
                ti = star_ti;
                pi = star + 1;
                continue;
            }
        }
        return false;
    }
    true
}
