//! 専用 S 式データ形式の字句プリミティブと `[value.display]` 値パーサ（Rin 評価なし）。

use std::collections::BTreeMap;

use crate::value::Value;

use crate::record::types::{RecordParseError, RecordedField};

pub(super) struct Parser<'a> {
    pub(super) src: &'a str,
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
    pub(super) line: usize,
    pub(super) col: usize,
}

impl<'a> Parser<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    pub(super) fn err(&self, msg: impl Into<String>) -> RecordParseError {
        RecordParseError {
            line: self.line,
            col: self.col,
            message: msg.into(),
        }
    }

    pub(super) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    pub(super) fn bump(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    pub(super) fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.bump();
            } else if b == b';' {
                while let Some(c) = self.bump() {
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn expect_byte(&mut self, expected: u8) -> Result<(), RecordParseError> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.bump();
                Ok(())
            }
            Some(b) => Err(self.err(format!(
                "expected '{}', found '{}'",
                expected as char, b as char
            ))),
            None => Err(self.err(format!("expected '{}', found EOF", expected as char))),
        }
    }

    pub(super) fn read_atom(&mut self) -> Result<&'a str, RecordParseError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace()
                || matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b';')
            {
                break;
            }
            self.bump();
        }
        if self.pos == start {
            return Err(self.err("expected atom"));
        }
        Ok(&self.src[start..self.pos])
    }

    pub(super) fn expect_atom(&mut self, expected: &str) -> Result<(), RecordParseError> {
        let atom = self.read_atom()?;
        if atom != expected {
            return Err(self.err(format!("expected '{expected}', found '{atom}'")));
        }
        Ok(())
    }

    pub(super) fn read_usize(&mut self) -> Result<usize, RecordParseError> {
        let atom = self.read_atom()?;
        atom.parse::<usize>()
            .map_err(|_| self.err(format!("invalid unsigned integer '{atom}'")))
    }

    pub(super) fn read_u32(&mut self) -> Result<u32, RecordParseError> {
        let atom = self.read_atom()?;
        atom.parse::<u32>()
            .map_err(|_| self.err(format!("invalid u32 '{atom}'")))
    }

    pub(super) fn read_string(&mut self) -> Result<String, RecordParseError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.bump();
                return Ok(out);
            }
            if b == b'\\' {
                self.bump();
                let esc = self
                    .bump()
                    .ok_or_else(|| self.err("unterminated string escape"))?;
                match esc {
                    b'0' => out.push('\0'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'$' => out.push('$'),
                    b'u' => {
                        let ch = self.read_unicode_escape()?;
                        out.push(ch);
                    }
                    other => {
                        return Err(
                            self.err(format!("invalid string escape '\\{}'", other as char))
                        );
                    }
                }
            } else if b < 0x80 {
                self.bump();
                out.push(b as char);
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("invalid UTF-8"))?;
                for _ in 0..ch.len_utf8() {
                    self.bump();
                }
                out.push(ch);
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn read_unicode_escape(&mut self) -> Result<char, RecordParseError> {
        match self.bump() {
            Some(b'{') => {}
            _ => return Err(self.err("expected '{' after '\\u'")),
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'}' {
                break;
            }
            self.bump();
        }
        let hex = &self.src[start..self.pos];
        match self.bump() {
            Some(b'}') => {}
            _ => return Err(self.err("unterminated '\\u{...}' escape")),
        }
        let code = u32::from_str_radix(hex, 16)
            .map_err(|_| self.err(format!("invalid hex in unicode escape '{hex}'")))?;
        char::from_u32(code).ok_or_else(|| self.err(format!("invalid unicode scalar 0x{code:x}")))
    }

    pub(super) fn read_str_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("omitted")?;
            let reason = self.read_atom()?.to_owned();
            self.expect_byte(b')')?;
            Ok(RecordedField::Omitted(reason))
        } else {
            Ok(RecordedField::Present(self.read_string()?))
        }
    }

    pub(super) fn read_val_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved_pos = self.pos;
            let saved_line = self.line;
            let saved_col = self.col;
            self.bump();
            self.skip_ws();
            if self.src[self.pos..].starts_with("omitted") {
                let after = self.bytes.get(self.pos + 7).copied();
                if matches!(after, Some(b) if b.is_ascii_whitespace()) {
                    let _ = self.read_atom()?;
                    let reason = self.read_atom()?.to_owned();
                    self.expect_byte(b')')?;
                    return Ok(RecordedField::Omitted(reason));
                }
            }
            self.pos = saved_pos;
            self.line = saved_line;
            self.col = saved_col;
        }
        let start = self.pos;
        let _val = self.parse_value(0)?;
        let raw = self.src[start..self.pos].trim().to_owned();
        Ok(RecordedField::Present(raw))
    }

    /// `[value.display]` 専用データ値をパースして直接 `Value` を構築する（Rin 評価なし）。
    fn parse_value(&mut self, depth: usize) -> Result<Value, RecordParseError> {
        if depth > 512 {
            return Err(self.err("value nesting depth exceeded"));
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| self.err("expected value, found EOF"))?;
        match b {
            b'"' => Ok(Value::text(self.read_string()?)),
            b'\'' => {
                self.bump();
                let ident = self.read_atom()?;
                Ok(Value::ident(ident))
            }
            b'\\' => self.parse_char_literal(),
            b'[' => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.bump();
                        return Ok(Value::list(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            b'#' => {
                self.bump();
                if self.peek() != Some(b'[') {
                    return Err(self.err("expected '[' after '#' for array literal"));
                }
                self.bump();
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.bump();
                        return Ok(Value::array(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            b'(' => {
                self.bump();
                self.expect_atom("tuple")?;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        return Ok(Value::tuple(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            _ => {
                let atom = self.read_atom()?;
                // 構造体: `Name { ... }`
                self.skip_ws();
                if self.peek() == Some(b'{') {
                    self.bump();
                    let mut fields = BTreeMap::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b'}') {
                            self.bump();
                            return Ok(Value::structure(atom, fields));
                        }
                        let key = self.read_struct_key()?;
                        let val = self.parse_value(depth + 1)?;
                        fields.insert(key, val);
                    }
                }
                match atom {
                    "void" => Ok(Value::Void),
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "none" => Ok(Value::None),
                    "inf" => Ok(Value::Float(f64::INFINITY)),
                    "-inf" => Ok(Value::Float(f64::NEG_INFINITY)),
                    "nan" => Ok(Value::Float(f64::NAN)),
                    "some" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::some(inner))
                    }
                    "ok" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::ok(inner))
                    }
                    "err" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::err(inner))
                    }
                    _ => {
                        // 数値リテラル（整数または浮動小数）
                        if atom.as_bytes()[0].is_ascii_digit()
                            || (atom.as_bytes()[0] == b'-'
                                && atom.len() > 1
                                && atom.as_bytes()[1].is_ascii_digit())
                        {
                            if atom.contains('.') || atom.contains('e') || atom.contains('E') {
                                let x = atom
                                    .parse::<f64>()
                                    .map_err(|_| self.err(format!("invalid float '{atom}'")))?;
                                return Ok(Value::Float(x));
                            }
                            let n = atom
                                .parse::<i64>()
                                .map_err(|_| self.err(format!("invalid int '{atom}'")))?;
                            return Ok(Value::Int(n));
                        }
                        // バリアント: `Type.Variant` または `Type.Variant(payload)`
                        if let Some(dot) = atom.rfind('.') {
                            let type_name = &atom[..dot];
                            let variant = &atom[dot + 1..];
                            if !type_name.is_empty() && !variant.is_empty() {
                                let data = if self.peek() == Some(b'(') {
                                    self.bump();
                                    let inner = self.parse_value(depth + 1)?;
                                    self.expect_byte(b')')?;
                                    Some(inner)
                                } else {
                                    None
                                };
                                return Ok(Value::variant(type_name, variant, data));
                            }
                        }
                        Err(self.err(format!("unexpected token in data value: '{atom}'")))
                    }
                }
            }
        }
    }

    fn read_struct_key(&mut self) -> Result<String, RecordParseError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b':' || b.is_ascii_whitespace() || matches!(b, b'}' | b'{') {
                break;
            }
            self.bump();
        }
        let key = &self.src[start..self.pos];
        if key.is_empty() {
            return Err(self.err("expected struct field name"));
        }
        if self.peek() != Some(b':') {
            return Err(self.err(format!("expected ':' after struct field '{key}'")));
        }
        self.bump();
        Ok(key.to_owned())
    }

    fn parse_char_literal(&mut self) -> Result<Value, RecordParseError> {
        self.expect_byte(b'\\')?;
        let start = self.pos;
        if self.peek() == Some(b'u') && self.bytes.get(self.pos + 1) == Some(&b'{') {
            self.bump();
            let ch = self.read_unicode_escape()?;
            return Ok(Value::Char(ch));
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace()
                || matches!(b, b')' | b']' | b'}' | b'(' | b'[' | b'{' | b'"' | b';')
            {
                break;
            }
            self.bump();
        }
        let name = &self.src[start..self.pos];
        if name.is_empty() {
            // `\ `, `\)`, `\]`, etc.
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err("unterminated char literal"))?;
            for _ in 0..ch.len_utf8() {
                self.bump();
            }
            return Ok(Value::Char(ch));
        }
        if let Some(c) = crate::lexer::named_char(name.as_bytes()) {
            return Ok(Value::Char(c));
        }
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(Value::Char(c));
        }
        Err(self.err(format!("invalid char literal '\\{name}'")))
    }
}

/// `[value.display]` 形式の単一データ値文字列を Rin 評価なしで直接 `Value` へ復元する。
pub fn parse_data_value(source: &str) -> Result<Value, RecordParseError> {
    let mut parser = Parser::new(source);
    let v = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err(parser.err("unexpected trailing tokens in data value"));
    }
    Ok(v)
}
