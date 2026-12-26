//! where 子句递归下降语法分析（AND/OR/NOT、比较、LIKE/IN/BETWEEN/IS NULL、函数）。

use super::lexer::{Token, TokenKind};
use super::{BinaryOp, Expr, Function, Scalar, Span, UnaryOp, WhereClauseError};

pub(crate) fn parse(tokens: Vec<Token>) -> Result<Expr, WhereClauseError> {
    let mut parser = Parser { tokens, pos: 0 };
    if matches!(parser.peek().kind, TokenKind::Eof) {
        let span = parser.peek().span;
        return Err(WhereClauseError::new("表达式不能为空", span));
    }
    let expr = parser.parse_or()?;
    if !matches!(parser.peek().kind, TokenKind::Eof) {
        let token = parser.peek();
        return Err(WhereClauseError::new(
            format!("表达式末尾存在多余内容: {}", describe(&token.kind)),
            token.span,
        ));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn expect(
        &mut self,
        expected: &str,
        predicate: impl FnOnce(&TokenKind) -> bool,
    ) -> Result<Token, WhereClauseError> {
        if predicate(&self.peek().kind) {
            Ok(self.advance())
        } else {
            let token = self.peek();
            Err(WhereClauseError::new(
                format!("期望 {expected}，实际为 {}", describe(&token.kind)),
                token.span,
            ))
        }
    }

    fn parse_or(&mut self) -> Result<Expr, WhereClauseError> {
        let mut left = self.parse_and()?;
        while matches!(self.peek().kind, TokenKind::Or) {
            self.advance();
            let right = self.parse_and()?;
            let span = Span::cover(left.span(), right.span());
            left = Expr::Binary {
                op: BinaryOp::Or,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, WhereClauseError> {
        let mut left = self.parse_not()?;
        while matches!(self.peek().kind, TokenKind::And) {
            self.advance();
            let right = self.parse_not()?;
            let span = Span::cover(left.span(), right.span());
            left = Expr::Binary {
                op: BinaryOp::And,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, WhereClauseError> {
        if matches!(self.peek().kind, TokenKind::Not) {
            let token = self.advance();
            let expr = self.parse_not()?;
            Ok(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(expr),
                span: token.span,
            })
        } else {
            self.parse_predicate()
        }
    }

    fn parse_predicate(&mut self) -> Result<Expr, WhereClauseError> {
        let left = self.parse_additive()?;
        let kind = self.peek().kind.clone();
        let expr = match kind {
            TokenKind::Eq
            | TokenKind::Ne
            | TokenKind::Lt
            | TokenKind::Le
            | TokenKind::Gt
            | TokenKind::Ge => {
                let token = self.advance();
                let op = match token.kind {
                    TokenKind::Eq => BinaryOp::Eq,
                    TokenKind::Ne => BinaryOp::Ne,
                    TokenKind::Lt => BinaryOp::Lt,
                    TokenKind::Le => BinaryOp::Le,
                    TokenKind::Gt => BinaryOp::Gt,
                    TokenKind::Ge => BinaryOp::Ge,
                    _ => unreachable!(),
                };
                let right = self.parse_additive()?;
                let span = Span::cover(left.span(), right.span());
                Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                }
            }
            TokenKind::Is => {
                self.advance();
                let negated = if matches!(self.peek().kind, TokenKind::Not) {
                    self.advance();
                    true
                } else {
                    false
                };
                let null_token = self
                    .expect("NULL", |kind| matches!(kind, TokenKind::Null))
                    .map_err(|_| {
                        WhereClauseError::new("IS 后应为 NULL 或 NOT NULL", self.peek().span)
                    })?;
                let span = Span::cover(left.span(), null_token.span);
                Expr::IsNull {
                    expr: Box::new(left),
                    negated,
                    span,
                }
            }
            TokenKind::Like => {
                self.advance();
                self.parse_like(left, false)?
            }
            TokenKind::In => {
                self.advance();
                self.parse_in(left, false)?
            }
            TokenKind::Between => {
                self.advance();
                self.parse_between(left, false)?
            }
            TokenKind::Not => {
                // 仅在 NOT LIKE / NOT IN / NOT BETWEEN 语境下由比较尾部消费
                if matches!(
                    self.peek_at(1).map(|token| &token.kind),
                    Some(TokenKind::Like | TokenKind::In | TokenKind::Between)
                ) {
                    self.advance();
                    let keyword = self.advance();
                    match keyword.kind {
                        TokenKind::Like => self.parse_like(left, true)?,
                        TokenKind::In => self.parse_in(left, true)?,
                        TokenKind::Between => self.parse_between(left, true)?,
                        _ => unreachable!(),
                    }
                } else {
                    let token = self.peek();
                    return Err(WhereClauseError::new(
                        "NOT 后应为 LIKE / IN / BETWEEN",
                        token.span,
                    ));
                }
            }
            _ => return Ok(left),
        };
        if self.peek_is_tail_start() {
            let token = self.peek();
            return Err(WhereClauseError::new(
                "不支持连续比较或缺少逻辑运算符 AND / OR",
                token.span,
            ));
        }
        Ok(expr)
    }

    fn parse_like(&mut self, target: Expr, negated: bool) -> Result<Expr, WhereClauseError> {
        let pattern = self.parse_additive()?;
        let mut escape = None;
        let mut end_span = pattern.span();
        if matches!(self.peek().kind, TokenKind::Escape) {
            self.advance();
            let token = self.expect("ESCAPE 后的字符串字面量", |kind| {
                matches!(kind, TokenKind::String(_))
            })?;
            if let TokenKind::String(text) = &token.kind {
                let mut chars = text.chars();
                let first = chars.next();
                if chars.next().is_some() || first.is_none() {
                    return Err(WhereClauseError::new(
                        "ESCAPE 需要单个字符的字符串",
                        token.span,
                    ));
                }
                escape = first;
            }
            end_span = token.span;
        }
        let span = Span::cover(target.span(), end_span);
        Ok(Expr::Like {
            expr: Box::new(target),
            pattern: Box::new(pattern),
            escape,
            negated,
            span,
        })
    }

    fn parse_in(&mut self, target: Expr, negated: bool) -> Result<Expr, WhereClauseError> {
        self.expect("(", |kind| matches!(kind, TokenKind::LParen))?;
        if matches!(self.peek().kind, TokenKind::RParen) {
            let span = self.peek().span;
            return Err(WhereClauseError::new("IN 列表不能为空", span));
        }
        let mut list = Vec::new();
        loop {
            if matches!(self.peek().kind, TokenKind::Comma | TokenKind::RParen) {
                let span = self.peek().span;
                return Err(WhereClauseError::new("IN 列表元素不能为空", span));
            }
            list.push(self.parse_additive()?);
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
                continue;
            }
            break;
        }
        let close = self.expect(")", |kind| matches!(kind, TokenKind::RParen))?;
        let span = Span::cover(target.span(), close.span);
        Ok(Expr::InList {
            expr: Box::new(target),
            list,
            negated,
            span,
        })
    }

    fn parse_between(&mut self, target: Expr, negated: bool) -> Result<Expr, WhereClauseError> {
        let low = self.parse_additive()?;
        if !matches!(self.peek().kind, TokenKind::And) {
            let token = self.peek();
            return Err(WhereClauseError::new("BETWEEN 缺少 AND", token.span));
        }
        self.advance();
        let high = self.parse_additive()?;
        let span = Span::cover(target.span(), high.span());
        Ok(Expr::Between {
            expr: Box::new(target),
            low: Box::new(low),
            high: Box::new(high),
            negated,
            span,
        })
    }

    fn peek_is_tail_start(&self) -> bool {
        match &self.peek().kind {
            TokenKind::Eq
            | TokenKind::Ne
            | TokenKind::Lt
            | TokenKind::Le
            | TokenKind::Gt
            | TokenKind::Ge
            | TokenKind::Is
            | TokenKind::Like
            | TokenKind::In
            | TokenKind::Between => true,
            TokenKind::Not => matches!(
                self.peek_at(1).map(|token| &token.kind),
                Some(TokenKind::Like | TokenKind::In | TokenKind::Between)
            ),
            _ => false,
        }
    }

    fn parse_additive(&mut self) -> Result<Expr, WhereClauseError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                TokenKind::Concat => BinaryOp::Concat,
                _ => break,
            };
            self.advance();
            let right = self.parse_multiplicative()?;
            let span = Span::cover(left.span(), right.span());
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, WhereClauseError> {
        let mut left = self.parse_unary_arithmetic()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.advance();
            let right = self.parse_unary_arithmetic()?;
            let span = Span::cover(left.span(), right.span());
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
        }
        Ok(left)
    }

    fn parse_unary_arithmetic(&mut self) -> Result<Expr, WhereClauseError> {
        match self.peek().kind {
            TokenKind::Plus | TokenKind::Minus => {
                let token = self.advance();
                let op = if matches!(token.kind, TokenKind::Minus) {
                    UnaryOp::Neg
                } else {
                    UnaryOp::Plus
                };
                let expr = self.parse_unary_arithmetic()?;
                let span = Span::cover(token.span, expr.span());
                Ok(Expr::Unary {
                    op,
                    expr: Box::new(expr),
                    span,
                })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, WhereClauseError> {
        let kind = self.peek().kind.clone();
        match kind {
            TokenKind::Integer(value) => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Int64(value),
                    span: token.span,
                })
            }
            TokenKind::Float(value) => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Float64(value),
                    span: token.span,
                })
            }
            TokenKind::String(value) => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Utf8(value),
                    span: token.span,
                })
            }
            TokenKind::True => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Bool(true),
                    span: token.span,
                })
            }
            TokenKind::False => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Bool(false),
                    span: token.span,
                })
            }
            TokenKind::Null => {
                let token = self.advance();
                Ok(Expr::Literal {
                    value: Scalar::Null,
                    span: token.span,
                })
            }
            TokenKind::Date | TokenKind::Timestamp => {
                let keyword = self.advance();
                let label = if matches!(keyword.kind, TokenKind::Date) {
                    "DATE"
                } else {
                    "TIMESTAMP"
                };
                let token = self
                    .expect("日期字符串字面量", |kind| {
                        matches!(kind, TokenKind::String(_))
                    })
                    .map_err(|_| {
                        WhereClauseError::new(
                            format!("{label} 后应为字符串字面量"),
                            self.peek().span,
                        )
                    })?;
                let TokenKind::String(value) = token.kind else {
                    unreachable!();
                };
                Ok(Expr::Literal {
                    value: Scalar::Utf8(value),
                    span: Span::cover(keyword.span, token.span),
                })
            }
            TokenKind::Ident(name) => {
                let token = self.advance();
                if matches!(self.peek().kind, TokenKind::LParen) {
                    self.parse_function_call(&name, token.span)
                } else {
                    Ok(Expr::Field {
                        name,
                        span: token.span,
                    })
                }
            }
            TokenKind::QuotedIdent(name) => {
                let token = self.advance();
                if matches!(self.peek().kind, TokenKind::LParen) {
                    return Err(WhereClauseError::new(
                        "引号字段不能作为函数调用",
                        self.peek().span,
                    ));
                }
                Ok(Expr::Field {
                    name,
                    span: token.span,
                })
            }
            TokenKind::LParen => {
                self.advance();
                if matches!(self.peek().kind, TokenKind::RParen) {
                    let span = self.peek().span;
                    return Err(WhereClauseError::new("括号内表达式不能为空", span));
                }
                let expr = self.parse_or()?;
                self.expect(")", |kind| matches!(kind, TokenKind::RParen))?;
                Ok(expr)
            }
            _ => {
                let token = self.peek();
                Err(WhereClauseError::new(
                    format!("期望字段、字面量或函数，实际为 {}", describe(&token.kind)),
                    token.span,
                ))
            }
        }
    }

    fn parse_function_call(
        &mut self,
        name: &str,
        name_span: Span,
    ) -> Result<Expr, WhereClauseError> {
        self.expect("(", |kind| matches!(kind, TokenKind::LParen))?;
        let mut args = Vec::new();
        if matches!(self.peek().kind, TokenKind::RParen) {
            self.advance();
        } else {
            loop {
                if matches!(self.peek().kind, TokenKind::Comma | TokenKind::RParen) {
                    let span = self.peek().span;
                    return Err(WhereClauseError::new("函数参数不能为空", span));
                }
                args.push(self.parse_or()?);
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
            self.expect(")", |kind| matches!(kind, TokenKind::RParen))?;
        }
        let function = Function::resolve(name, args.len(), name_span)?;
        Ok(Expr::Function {
            function,
            args,
            span: name_span,
        })
    }
}

fn describe(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(name) => format!("标识符 {name}"),
        TokenKind::QuotedIdent(name) => format!("引号字段 {name}"),
        TokenKind::String(_) => "字符串".to_string(),
        TokenKind::Integer(value) => format!("整数 {value}"),
        TokenKind::Float(value) => format!("浮点数 {value}"),
        TokenKind::LParen => "(".to_string(),
        TokenKind::RParen => ")".to_string(),
        TokenKind::Comma => ",".to_string(),
        TokenKind::Eq => "=".to_string(),
        TokenKind::Ne => "<>".to_string(),
        TokenKind::Lt => "<".to_string(),
        TokenKind::Le => "<=".to_string(),
        TokenKind::Gt => ">".to_string(),
        TokenKind::Ge => ">=".to_string(),
        TokenKind::Plus => "+".to_string(),
        TokenKind::Minus => "-".to_string(),
        TokenKind::Star => "*".to_string(),
        TokenKind::Slash => "/".to_string(),
        TokenKind::Percent => "%".to_string(),
        TokenKind::Concat => "||".to_string(),
        TokenKind::And => "AND".to_string(),
        TokenKind::Or => "OR".to_string(),
        TokenKind::Not => "NOT".to_string(),
        TokenKind::Like => "LIKE".to_string(),
        TokenKind::In => "IN".to_string(),
        TokenKind::Between => "BETWEEN".to_string(),
        TokenKind::Is => "IS".to_string(),
        TokenKind::Null => "NULL".to_string(),
        TokenKind::True => "TRUE".to_string(),
        TokenKind::False => "FALSE".to_string(),
        TokenKind::Escape => "ESCAPE".to_string(),
        TokenKind::Date => "DATE".to_string(),
        TokenKind::Timestamp => "TIMESTAMP".to_string(),
        TokenKind::Eof => "输入结束".to_string(),
    }
}
