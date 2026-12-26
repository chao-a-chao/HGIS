//! where 子句词法分析：记录每个 token 的 1 基行号/列号与字节偏移。

use super::{Span, WhereClauseError};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TokenKind {
    Ident(String),
    QuotedIdent(String),
    String(String),
    Integer(i64),
    Float(f64),
    LParen,
    RParen,
    Comma,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Concat,
    And,
    Or,
    Not,
    Like,
    In,
    Between,
    Is,
    Null,
    True,
    False,
    Escape,
    Date,
    Timestamp,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) span: Span,
}

struct Lexer<'a> {
    input: &'a str,
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            line: 1,
            column: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        let mut chars = self.input[self.pos..].chars();
        chars.next()?;
        chars.next()
    }

    fn starts_with(&self, text: &str) -> bool {
        self.input[self.pos..].starts_with(text)
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn mark(&self) -> Span {
        let end = self.peek().map_or(self.pos, |ch| self.pos + ch.len_utf8());
        Span::new(self.pos, end, self.line, self.column)
    }

    fn skip_trivia(&mut self) -> Result<(), WhereClauseError> {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            if self.starts_with("--") {
                while let Some(ch) = self.peek() {
                    self.bump();
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.starts_with("/*") {
                let start = self.mark();
                self.bump();
                self.bump();
                let mut closed = false;
                while let Some(ch) = self.bump() {
                    if ch == '*' && self.peek() == Some('/') {
                        self.bump();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(WhereClauseError::new("未闭合的块注释", start));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn lex_quoted_identifier(&mut self, close: char) -> Result<Token, WhereClauseError> {
        let start = self.mark();
        self.bump();
        let mut value = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(WhereClauseError::new("未闭合的引号字段", start));
            };
            if ch == close {
                if self.peek() == Some(close) {
                    self.bump();
                    value.push(close);
                } else {
                    break;
                }
            } else {
                value.push(ch);
            }
        }
        Ok(Token {
            kind: TokenKind::QuotedIdent(value),
            span: Span::new(start.start, self.pos, start.line, start.column),
        })
    }

    fn lex_string(&mut self, quote: char) -> Result<Token, WhereClauseError> {
        let start = self.mark();
        self.bump();
        let mut value = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(WhereClauseError::new("未闭合的字符串字面量", start));
            };
            if ch == quote {
                if self.peek() == Some(quote) {
                    self.bump();
                    value.push(quote);
                } else {
                    break;
                }
            } else {
                value.push(ch);
            }
        }
        Ok(Token {
            kind: TokenKind::String(value),
            span: Span::new(start.start, self.pos, start.line, start.column),
        })
    }

    fn lex_date_literal(&mut self) -> Result<Token, WhereClauseError> {
        let start = self.mark();
        self.bump();
        let mut value = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(WhereClauseError::new("未闭合的日期字面量", start));
            };
            if ch == '#' {
                break;
            }
            value.push(ch);
        }
        Ok(Token {
            kind: TokenKind::String(value),
            span: Span::new(start.start, self.pos, start.line, start.column),
        })
    }

    fn lex_number(&mut self) -> Result<Token, WhereClauseError> {
        let start = self.mark();
        let mut is_float = false;
        if self.peek() == Some('.') {
            is_float = true;
            self.bump();
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
        } else {
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
            if self.peek() == Some('.') {
                is_float = true;
                self.bump();
                while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    self.bump();
                }
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let digits_start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == digits_start {
                return Err(WhereClauseError::new("指数部分缺少数字", start));
            }
        }
        if self
            .peek()
            .is_some_and(|ch| ch.is_alphabetic() || ch == '_' || ch == '.')
        {
            return Err(WhereClauseError::new("无效的数字字面量", start));
        }
        let text = &self.input[start.start..self.pos];
        let kind = if is_float {
            let value: f64 = text
                .parse()
                .map_err(|_| WhereClauseError::new("无效的浮点字面量", start))?;
            if !value.is_finite() {
                return Err(WhereClauseError::new("浮点字面量超出范围", start));
            }
            TokenKind::Float(value)
        } else {
            let value: i64 = text
                .parse()
                .map_err(|_| WhereClauseError::new("整数超出 64 位范围", start))?;
            TokenKind::Integer(value)
        };
        Ok(Token {
            kind,
            span: Span::new(start.start, self.pos, start.line, start.column),
        })
    }

    fn lex_identifier(&mut self) -> Token {
        let start = self.mark();
        while self
            .peek()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        {
            self.bump();
        }
        let text = &self.input[start.start..self.pos];
        let kind = match text.to_ascii_lowercase().as_str() {
            "and" => TokenKind::And,
            "or" => TokenKind::Or,
            "not" => TokenKind::Not,
            "like" => TokenKind::Like,
            "in" => TokenKind::In,
            "between" => TokenKind::Between,
            "is" => TokenKind::Is,
            "null" => TokenKind::Null,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "escape" => TokenKind::Escape,
            "date" => TokenKind::Date,
            "timestamp" => TokenKind::Timestamp,
            _ => TokenKind::Ident(text.to_string()),
        };
        Token {
            kind,
            span: Span::new(start.start, self.pos, start.line, start.column),
        }
    }
}

pub(crate) fn tokenize(input: &str) -> Result<Vec<Token>, WhereClauseError> {
    let mut lexer = Lexer::new(input);
    let mut tokens = Vec::new();
    loop {
        lexer.skip_trivia()?;
        let Some(ch) = lexer.peek() else {
            break;
        };
        let start = lexer.mark();
        let kind = match ch {
            '"' => {
                tokens.push(lexer.lex_quoted_identifier('"')?);
                continue;
            }
            '[' => {
                tokens.push(lexer.lex_quoted_identifier(']')?);
                continue;
            }
            '\'' => {
                tokens.push(lexer.lex_string('\'')?);
                continue;
            }
            '#' => {
                tokens.push(lexer.lex_date_literal()?);
                continue;
            }
            '0'..='9' => {
                tokens.push(lexer.lex_number()?);
                continue;
            }
            '.' if lexer
                .peek_second()
                .is_some_and(|next| next.is_ascii_digit()) =>
            {
                tokens.push(lexer.lex_number()?);
                continue;
            }
            ch if ch.is_alphabetic() || ch == '_' => {
                tokens.push(lexer.lex_identifier());
                continue;
            }
            '(' => {
                lexer.bump();
                TokenKind::LParen
            }
            ')' => {
                lexer.bump();
                TokenKind::RParen
            }
            ',' => {
                lexer.bump();
                TokenKind::Comma
            }
            '+' => {
                lexer.bump();
                TokenKind::Plus
            }
            '-' => {
                lexer.bump();
                TokenKind::Minus
            }
            '*' => {
                lexer.bump();
                TokenKind::Star
            }
            '/' => {
                lexer.bump();
                TokenKind::Slash
            }
            '%' => {
                lexer.bump();
                TokenKind::Percent
            }
            '=' => {
                lexer.bump();
                TokenKind::Eq
            }
            '<' => {
                lexer.bump();
                if lexer.peek() == Some('>') {
                    lexer.bump();
                    TokenKind::Ne
                } else if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::Le
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                lexer.bump();
                if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::Ge
                } else {
                    TokenKind::Gt
                }
            }
            '!' => {
                if lexer.peek_second() == Some('=') {
                    lexer.bump();
                    lexer.bump();
                    TokenKind::Ne
                } else {
                    return Err(WhereClauseError::new("非法字符: !", start));
                }
            }
            '|' => {
                if lexer.peek_second() == Some('|') {
                    lexer.bump();
                    lexer.bump();
                    TokenKind::Concat
                } else {
                    return Err(WhereClauseError::new("非法字符: |", start));
                }
            }
            other => {
                return Err(WhereClauseError::new(format!("非法字符: {other}"), start));
            }
        };
        tokens.push(Token {
            kind,
            span: Span::new(start.start, lexer.pos, start.line, start.column),
        });
    }
    let eof = Span::new(lexer.pos, lexer.pos, lexer.line, lexer.column);
    tokens.push(Token {
        kind: TokenKind::Eof,
        span: eof,
    });
    Ok(tokens)
}
