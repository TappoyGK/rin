//! Rin ソース文字列を位置付きの字句トークン列へ分解する。

use std::fmt::{self, Write as _};

#[cfg(feature = "std-value")]
use crate::error::Error;
use crate::error::Span;

mod multiline;
mod number;
mod unicode;
mod work;

use multiline::BraceEntry;
#[cfg(feature = "std-value")]
use multiline::{MultilineCtx, MultilineScanErr};
pub(crate) use number::check_invalid_number_at;
pub(crate) use work::{WorkLexer, WorkToken, WorkTokenKind};

#[cfg(feature = "std-value")]
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Dot,
    Colon,
    Quote,
    Quasiquote,
    Unquote,
    UnquoteSplicing,
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    TemplateStart(String),
    TemplateMid(String),
    TemplateEnd(String),
    Char(char),
    Eof,
}

#[cfg(feature = "std-value")]
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// 直前に空白やコメントがない場合に true となる。
    pub attached: bool,
}

/// 対話環境（REPL）向けに、行をまたいで状態を保持しながら未完入力を O(入力長) で判定するスキャナ。
///
/// 閉じられていない括弧 `(`・`[`・`{`、複数行文字列リテラル `"""..."""`、または
/// テンプレート埋め込み `${...}` の途中で EOF に達した場合に `feed` が `true` を返す。
/// 通常文字列 `"..."` の行末未閉鎖や括弧不一致など確定したエラーは `false` を返す。
#[cfg(feature = "std-value")]
pub struct IncompleteScanner {
    pos: usize,
    line: usize,
    col: usize,
    braces: Vec<BraceEntry>,
    delims: Vec<u8>,
    multiline_wait: Option<MultilineWait>,
}

#[cfg(feature = "std-value")]
#[derive(Clone, Copy)]
enum WaitFrame {
    MultiStr { at_line_start: bool },
    Expr { braces: u16 },
    SingleStr,
}

#[cfg(feature = "std-value")]
struct MultilineWait {
    resume_pos: usize,
    resume_line: usize,
    resume_col: usize,
    scanned_up_to: usize,
    frames: Vec<WaitFrame>,
}

#[cfg(feature = "std-value")]
enum WaitStep {
    /// まだ複数行文字列が閉じていない（未完）。
    StillIncomplete,
    /// 最外の複数行文字列が閉じたので `resume_pos` から本物の字句解析を再開する。
    Closed,
    /// 確定した字句エラー（行途中の未エスケープ `"""`、通常文字列内の生改行、単独 CR 等）。
    DefiniteError,
}

#[cfg(feature = "std-value")]
impl MultilineWait {
    fn new(resume_pos: usize, resume_line: usize, resume_col: usize, open_end: usize) -> Self {
        Self {
            resume_pos,
            resume_line,
            resume_col,
            scanned_up_to: open_end,
            frames: vec![WaitFrame::MultiStr {
                at_line_start: true,
            }],
        }
    }

    /// `self.scanned_up_to..input.len()` の追記分だけを O(追記長) で走査し状態を更新する。
    fn advance(&mut self, input: &str) -> WaitStep {
        let b = input.as_bytes();
        let mut p = self.scanned_up_to;

        while p < b.len() {
            let Some(&top) = self.frames.last() else {
                self.scanned_up_to = p;
                return WaitStep::Closed;
            };
            match top {
                WaitFrame::MultiStr { at_line_start } => {
                    let c = b[p];
                    if at_line_start && (c == b' ' || c == b'\t') {
                        p += 1;
                        continue;
                    }
                    if c == b'"' && b.get(p + 1) == Some(&b'"') && b.get(p + 2) == Some(&b'"') {
                        if at_line_start {
                            p += 3;
                            self.frames.pop();
                            if self.frames.is_empty() {
                                self.scanned_up_to = p;
                                return WaitStep::Closed;
                            }
                            continue;
                        }
                        self.scanned_up_to = p;
                        return WaitStep::DefiniteError;
                    }
                    if c == b'\\' {
                        if p + 1 >= b.len() || b[p + 1] == b'\n' || b[p + 1] == b'\r' {
                            p += 1;
                        } else {
                            p += 2;
                        }
                        if let Some(WaitFrame::MultiStr { at_line_start }) = self.frames.last_mut()
                        {
                            *at_line_start = false;
                        }
                        continue;
                    }
                    if c == b'$' && b.get(p + 1) == Some(&b'{') {
                        if let Some(WaitFrame::MultiStr { at_line_start }) = self.frames.last_mut()
                        {
                            *at_line_start = false;
                        }
                        p += 2;
                        self.frames.push(WaitFrame::Expr { braces: 0 });
                        continue;
                    }
                    if c == b'\n' {
                        p += 1;
                        if let Some(WaitFrame::MultiStr { at_line_start }) = self.frames.last_mut()
                        {
                            *at_line_start = true;
                        }
                        continue;
                    }
                    if c == b'\r' {
                        if b.get(p + 1) == Some(&b'\n') {
                            p += 2;
                            if let Some(WaitFrame::MultiStr { at_line_start }) =
                                self.frames.last_mut()
                            {
                                *at_line_start = true;
                            }
                            continue;
                        }
                        self.scanned_up_to = p;
                        return WaitStep::DefiniteError;
                    }
                    p += 1;
                    if let Some(WaitFrame::MultiStr { at_line_start }) = self.frames.last_mut() {
                        *at_line_start = false;
                    }
                }
                WaitFrame::SingleStr => {
                    let c = b[p];
                    if c == b'"' {
                        p += 1;
                        self.frames.pop();
                        continue;
                    }
                    if c == b'\n' || c == b'\r' {
                        self.scanned_up_to = p;
                        return WaitStep::DefiniteError;
                    }
                    if c == b'\\' {
                        if p + 1 >= b.len() || b[p + 1] == b'\n' || b[p + 1] == b'\r' {
                            self.scanned_up_to = p;
                            return WaitStep::DefiniteError;
                        }
                        p += 2;
                        continue;
                    }
                    if c == b'$' && b.get(p + 1) == Some(&b'{') {
                        p += 2;
                        self.frames.push(WaitFrame::Expr { braces: 0 });
                        continue;
                    }
                    p += 1;
                }
                WaitFrame::Expr { braces } => {
                    let c = b[p];
                    if c == b';' {
                        p += 1;
                        while p < b.len() && b[p] != b'\n' {
                            p += 1;
                        }
                        continue;
                    }
                    if c == b'\\' {
                        // 文字リテラル: `\u{...}` / 名前付き文字 / 単一文字
                        // 閉じ `"""` が見つかるまで字句解析器は「未閉鎖」を優先するため、
                        // ここでは `DefiniteError` にせず読み飛ばして待ち続ける。
                        p += 1;
                        if p >= b.len() || b[p] == b'\n' || b[p] == b'\r' {
                            continue;
                        }
                        if b[p] == b'u' && b.get(p + 1) == Some(&b'{') {
                            p += 2;
                            while p < b.len() && b[p] != b'}' && b[p] != b'\n' {
                                p += 1;
                            }
                            if b.get(p) == Some(&b'}') {
                                p += 1;
                            }
                        } else if let Some(ch) = input[p..].chars().next() {
                            p += ch.len_utf8();
                        }
                        continue;
                    }
                    if c == b'"' {
                        if b.get(p + 1) == Some(&b'"') && b.get(p + 2) == Some(&b'"') {
                            p += 3;
                            if b.get(p) == Some(&b'\n') {
                                p += 1;
                            } else if b.get(p) == Some(&b'\r') && b.get(p + 1) == Some(&b'\n') {
                                p += 2;
                            } else {
                                self.scanned_up_to = p;
                                return WaitStep::DefiniteError;
                            }
                            self.frames.push(WaitFrame::MultiStr {
                                at_line_start: true,
                            });
                            continue;
                        }
                        p += 1;
                        self.frames.push(WaitFrame::SingleStr);
                        continue;
                    }
                    if c == b'{' {
                        p += 1;
                        if let Some(WaitFrame::Expr { braces }) = self.frames.last_mut() {
                            *braces = braces.saturating_add(1);
                        }
                        continue;
                    }
                    if c == b'}' {
                        p += 1;
                        if braces == 0 {
                            self.frames.pop();
                        } else if let Some(WaitFrame::Expr { braces }) = self.frames.last_mut() {
                            *braces -= 1;
                        }
                        continue;
                    }
                    p += 1;
                }
            }
        }

        self.scanned_up_to = p;
        if self.frames.is_empty() {
            WaitStep::Closed
        } else {
            WaitStep::StillIncomplete
        }
    }
}

#[cfg(feature = "std-value")]
impl Default for IncompleteScanner {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "std-value")]
impl IncompleteScanner {
    /// 空の状態のスキャナを生成する。
    pub fn new() -> Self {
        Self {
            pos: 0,
            line: 1,
            col: 1,
            braces: Vec::new(),
            delims: Vec::new(),
            multiline_wait: None,
        }
    }

    /// 状態を初期状態へ戻す（1 単位の入力が確定した後に呼ぶ）。
    pub fn reset(&mut self) {
        self.pos = 0;
        self.line = 1;
        self.col = 1;
        self.braces.clear();
        self.delims.clear();
        self.multiline_wait = None;
    }

    /// 先頭から追記され続けるバッファ `input` の追記分だけを走査し、
    /// 改行を追加すれば合法になり得る未完状態かを返す。
    pub fn feed(&mut self, input: &str) -> bool {
        if let Some(wait) = &mut self.multiline_wait {
            match wait.advance(input) {
                WaitStep::StillIncomplete => return true,
                WaitStep::DefiniteError => return false,
                WaitStep::Closed => {
                    self.pos = wait.resume_pos;
                    self.line = wait.resume_line;
                    self.col = wait.resume_col;
                    self.multiline_wait = None;
                }
            }
        }

        let mut lexer = Lexer::new(input);
        lexer.pos = self.pos;
        lexer.line = self.line;
        lexer.col = self.col;

        loop {
            let before_pos = lexer.pos;
            let before_line = lexer.line;
            let before_col = lexer.col;
            match lexer.next_token(&mut self.braces) {
                Ok(tok) => match tok.kind {
                    TokenKind::LParen => self.delims.push(b')'),
                    TokenKind::LBracket => self.delims.push(b']'),
                    TokenKind::LBrace => self.delims.push(b'}'),
                    TokenKind::RParen => {
                        if self.delims.pop() != Some(b')') {
                            return false;
                        }
                    }
                    TokenKind::RBracket => {
                        if self.delims.pop() != Some(b']') {
                            return false;
                        }
                    }
                    TokenKind::RBrace => {
                        if self.delims.pop() != Some(b'}') {
                            return false;
                        }
                    }
                    TokenKind::TemplateStart(_) => self.delims.push(b'}'),
                    TokenKind::TemplateMid(_) => {}
                    TokenKind::TemplateEnd(_) => {
                        if self.delims.pop() != Some(b'}') {
                            return false;
                        }
                    }
                    TokenKind::Eof => {
                        self.pos = lexer.pos;
                        self.line = lexer.line;
                        self.col = lexer.col;
                        return !self.delims.is_empty();
                    }
                    _ => {}
                },
                Err(err) => {
                    if err.message == "unterminated multiline string literal" {
                        // `lexer.pos` は開始 `"""`＋必須改行の直後を指している。
                        let mut wait =
                            MultilineWait::new(before_pos, before_line, before_col, lexer.pos);
                        return match wait.advance(input) {
                            WaitStep::StillIncomplete => {
                                self.multiline_wait = Some(wait);
                                true
                            }
                            WaitStep::DefiniteError => false,
                            WaitStep::Closed => false,
                        };
                    }
                    return false;
                }
            }
        }
    }
}

/// 1 回の呼び出しで入力文字列が未完状態かを判定する簡易関数。
#[cfg(feature = "std-value")]
pub fn is_incomplete_input(input: &str) -> bool {
    IncompleteScanner::new().feed(input)
}

#[cfg(all(test, feature = "std-value"))]
mod incomplete_scanner_tests {
    use super::*;

    /// 毎回入力全体を字句解析する参照実装。
    fn reference_is_incomplete(input: &str) -> bool {
        let mut lexer = Lexer::new(input);
        let mut braces = Vec::new();
        let mut delims: Vec<u8> = Vec::new();
        loop {
            match lexer.next_token(&mut braces) {
                Ok(tok) => match tok.kind {
                    TokenKind::LParen => delims.push(b')'),
                    TokenKind::LBracket => delims.push(b']'),
                    TokenKind::LBrace => delims.push(b'}'),
                    TokenKind::RParen => {
                        if delims.pop() != Some(b')') {
                            return false;
                        }
                    }
                    TokenKind::RBracket => {
                        if delims.pop() != Some(b']') {
                            return false;
                        }
                    }
                    TokenKind::RBrace => {
                        if delims.pop() != Some(b'}') {
                            return false;
                        }
                    }
                    TokenKind::TemplateStart(_) => delims.push(b'}'),
                    TokenKind::TemplateMid(_) => {}
                    TokenKind::TemplateEnd(_) => {
                        if delims.pop() != Some(b'}') {
                            return false;
                        }
                    }
                    TokenKind::Eof => return !delims.is_empty(),
                    _ => {}
                },
                Err(err) => return err.message == "unterminated multiline string literal",
            }
        }
    }

    #[test]
    fn incremental_scanner_matches_full_relex_across_random_inputs() {
        let fragments = [
            "(",
            ")",
            "[",
            "]",
            "{",
            "}",
            "\"\"\"",
            "  \"\"\"",
            "ab\"\"\"",
            "a\\\"\"\"",
            "\\",
            "\\\\",
            "${(+ 1",
            "${(+ 1 \\",
            "${(+ 1 \\u{41",
            "${1}\\",
            "${\"a\"",
            "\"a",
            "\"}\"",
            "\"${\"",
            "\"\\\"}\"",
            "; } \" \"\"\"",
            "\\(",
            "\\;",
            "\\}",
            "\\u{41}",
            "1)",
            "2)}",
            "}",
            "(+ 40 2)",
            "abc",
        ];

        // 決定的な xorshift64 で 2000 件の複数行入力を生成し、各行追加ごとに参照実装と突き合わせる
        let mut state: u64 = 0x5eed_cafe_1234_5678;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for case in 0..2000 {
            let line_count = 1 + (next_u64() as usize % 8);
            let mut buf = String::new();
            let mut scanner = IncompleteScanner::new();
            for step in 0..line_count {
                let frag = fragments[next_u64() as usize % fragments.len()];
                buf.push_str(frag);
                buf.push('\n');
                let actual = scanner.feed(&buf);
                let expected = reference_is_incomplete(&buf);
                assert_eq!(
                    actual, expected,
                    "mismatch at case {case}, step {step}, input={buf:?}"
                );
                if !actual {
                    buf.clear();
                    scanner.reset();
                }
            }
        }
    }
}

#[cfg(feature = "std-value")]
pub fn tokenize(input: &str) -> Result<Vec<Token>, Error> {
    let mut tokens = Vec::new();
    tokenize_into(input, &mut tokens)?;
    Ok(tokens)
}

#[cfg(feature = "std-value")]
pub(crate) fn tokenize_into(input: &str, tokens: &mut Vec<Token>) -> Result<(), Error> {
    tokens.clear();
    let mut lexer = Lexer::new(input);
    let mut braces = Vec::new();
    loop {
        let tok = lexer.next_token(&mut braces)?;
        let is_eof = tok.kind == TokenKind::Eof;
        tokens.push(tok);
        if is_eof {
            break;
        }
    }
    Ok(())
}

/// 整形器向け。通常のTokenを大きくせず、原文の範囲を別に返す。
#[cfg(feature = "std-value")]
pub(crate) fn tokenize_lossless(
    input: &str,
) -> Result<Vec<(Token, std::ops::Range<usize>)>, Error> {
    let mut lines = vec![0];
    lines.extend(input.match_indices('\n').map(|(i, _)| i + 1));
    let mut lexer = Lexer::new(input);
    let mut braces = Vec::new();
    let mut result = Vec::new();
    loop {
        let token = lexer.next_token(&mut braces)?;
        if token.kind == TokenKind::Eof {
            break;
        }
        let start = lines[token.span.line - 1] + token.span.col - 1;
        if matches!(token.kind, TokenKind::TemplateStart(_)) {
            let mut depth = 1usize;
            while depth > 0 {
                let next = lexer.next_token(&mut braces)?;
                match next.kind {
                    TokenKind::TemplateStart(_) => depth += 1,
                    TokenKind::TemplateEnd(_) => depth -= 1,
                    TokenKind::Eof => break,
                    _ => {}
                }
            }
            let merged = Token {
                kind: TokenKind::Str(String::new()),
                span: token.span,
                attached: token.attached,
            };
            result.push((merged, start..lexer.pos));
        } else {
            result.push((token, start..lexer.pos));
        }
    }
    Ok(result)
}

const MAX_TEMPLATE_NESTING: usize = 256;

struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    work_braces: crate::mem::RawVec<BraceEntry>,
}

impl<'a> Lexer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            src: input.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            work_braces: crate::mem::RawVec::new(),
        }
    }

    fn span(&self) -> Span {
        Span::new(self.line, self.col)
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.src.get(self.pos + offset).copied()
    }

    /// `start` バイト位置から始まる 1 Unicode スカラー値を O(1) で返す。
    fn char_at(&self, start: usize) -> char {
        let slice = &self.src[start..(start + 4).min(self.src.len())];
        let valid = match std::str::from_utf8(slice) {
            Ok(s) => s,
            Err(e) => std::str::from_utf8(&slice[..e.valid_up_to()]).unwrap_or(""),
        };
        valid.chars().next().unwrap_or(char::REPLACEMENT_CHARACTER)
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.src.get(self.pos).copied()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn bump_char(&mut self) -> Option<char> {
        let b = self.peek()?;
        if b < 0x80 {
            self.bump();
            Some(b as char)
        } else {
            let ch = self.char_at(self.pos);
            for _ in 0..ch.len_utf8() {
                self.bump();
            }
            Some(ch)
        }
    }

    fn skip_ws_and_comments(&mut self) -> bool {
        let mut skipped = false;
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    skipped = true;
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b';') {
                skipped = true;
                while let Some(b) = self.bump() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
        skipped
    }
}

#[cfg(feature = "std-value")]
impl<'a> Lexer<'a> {
    fn next_token(&mut self, braces: &mut Vec<BraceEntry>) -> Result<Token, Error> {
        let skipped = self.skip_ws_and_comments();
        let attached = !skipped && self.pos > 0;
        let span = self.span();

        let Some(b) = self.peek() else {
            return Ok(Token {
                kind: TokenKind::Eof,
                span,
                attached: false,
            });
        };

        let kind = match b {
            b'(' => {
                self.bump();
                TokenKind::LParen
            }
            b')' => {
                self.bump();
                TokenKind::RParen
            }
            b'[' => {
                self.bump();
                TokenKind::LBracket
            }
            b']' => {
                self.bump();
                TokenKind::RBracket
            }
            b'{' => {
                self.bump();
                if let Some(top) = braces.last_mut() {
                    top.braces = top.braces.saturating_add(1);
                }
                TokenKind::LBrace
            }
            b'}' => {
                if let Some(top) = braces.last_mut() {
                    if top.braces > 0 {
                        top.braces -= 1;
                        self.bump();
                        TokenKind::RBrace
                    } else if let Some(ctx) = top.multiline {
                        self.lex_multiline_segment(span, true, ctx, braces)?
                    } else {
                        self.lex_string_segment(span, true, braces)?
                    }
                } else {
                    self.bump();
                    TokenKind::RBrace
                }
            }
            b'.' => {
                if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                    return Err(Error::lex(
                        "src.float",
                        span,
                        "float literal must have digits before '.'",
                    ));
                }
                self.bump();
                TokenKind::Dot
            }
            b':' => {
                self.bump();
                TokenKind::Colon
            }
            b',' => {
                self.bump();
                if self.peek() == Some(b'@') {
                    self.bump();
                    TokenKind::UnquoteSplicing
                } else {
                    TokenKind::Unquote
                }
            }
            b'`' => {
                self.bump();
                TokenKind::Quasiquote
            }
            b'"' => {
                if self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') {
                    self.lex_multiline_start(span, braces)?
                } else {
                    self.lex_string_segment(span, false, braces)?
                }
            }
            b'\'' => {
                self.bump();
                TokenKind::Quote
            }
            b'\\' => self.lex_char(span)?,
            b'0'..=b'9' => self.lex_number(span, false)?,
            b'-' if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => {
                self.bump();
                self.lex_number(span, true)?
            }
            b'-' if self.peek_at(1) == Some(b'.')
                && self.peek_at(2).is_some_and(|c| c.is_ascii_digit()) =>
            {
                return Err(Error::lex(
                    "src.float",
                    span,
                    "float literal must have digits before '.'",
                ));
            }
            _ if is_ident_start(b) => {
                let ident = self.lex_ident(span)?;
                match ident.as_str() {
                    "-inf" => TokenKind::Float(f64::NEG_INFINITY),
                    "-nan" => TokenKind::Float(f64::NAN),
                    _ => TokenKind::Ident(ident),
                }
            }
            _ => {
                let ch = self.char_at(self.pos);
                return Err(Error::lex(
                    "src.token",
                    span,
                    format!("unexpected character {ch:?}"),
                ));
            }
        };

        Ok(Token {
            kind,
            span,
            attached,
        })
    }

    fn lex_escape(&mut self, span: Span) -> Result<char, Error> {
        let esc_pos = self.pos;
        let Some(esc) = self.bump() else {
            return Err(Error::lex(
                "src.escape",
                span,
                "unterminated escape sequence",
            ));
        };
        match esc {
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'\\' => Ok('\\'),
            b'"' => Ok('"'),
            b'$' => Ok('$'),
            b'0' => Ok('\0'),
            b'u' => self.lex_unicode_escape(span),
            b'\n' | b'\r' => Err(Error::lex(
                "src.escape",
                span,
                "unknown escape sequence '\\' at end of line",
            )),
            _ => {
                let ch = self.char_at(esc_pos);
                for _ in 1..ch.len_utf8() {
                    self.bump();
                }
                Err(Error::lex(
                    "src.escape",
                    span,
                    format!("unknown escape sequence '\\{ch}'"),
                ))
            }
        }
    }

    fn lex_unicode_escape(&mut self, span: Span) -> Result<char, Error> {
        if self.bump() != Some(b'{') {
            return Err(Error::lex(
                "src.escape",
                span,
                "expected '{' in unicode escape sequence",
            ));
        }
        let mut val: u32 = 0;
        let mut digits = 0usize;
        loop {
            match self.bump() {
                Some(b'}') => break,
                Some(b) if b.is_ascii_hexdigit() => {
                    digits += 1;
                    if digits > 6 {
                        return Err(Error::lex(
                            "src.escape",
                            span,
                            "unicode escape sequence has too many hex digits",
                        ));
                    }
                    let d = match b {
                        b'0'..=b'9' => (b - b'0') as u32,
                        b'a'..=b'f' => (b - b'a' + 10) as u32,
                        b'A'..=b'F' => (b - b'A' + 10) as u32,
                        _ => unreachable!(),
                    };
                    val = (val << 4) | d;
                }
                _ => {
                    return Err(Error::lex(
                        "src.escape",
                        span,
                        "invalid unicode escape sequence",
                    ));
                }
            }
        }
        if digits == 0 {
            return Err(Error::lex(
                "src.escape",
                span,
                "empty unicode escape sequence",
            ));
        }
        char::from_u32(val).ok_or_else(|| {
            Error::lex(
                "src.escape",
                span,
                format!("invalid unicode scalar value U+{val:X}"),
            )
        })
    }

    fn lex_string_segment(
        &mut self,
        span: Span,
        resuming: bool,
        braces: &mut Vec<BraceEntry>,
    ) -> Result<TokenKind, Error> {
        self.bump(); // 開始の '"' または再開の '}'
        let mut out = String::new();
        loop {
            let Some(b) = self.bump() else {
                return Err(Error::lex(
                    "src.string",
                    span,
                    "unterminated string literal",
                ));
            };
            match b {
                b'"' => {
                    if resuming {
                        braces.pop();
                        return Ok(TokenKind::TemplateEnd(out));
                    }
                    return Ok(TokenKind::Str(out));
                }
                b'\n' | b'\r' => {
                    return Err(Error::lex(
                        "src.string",
                        span,
                        "raw newline is not allowed in string literal",
                    ));
                }
                b'$' if self.peek() == Some(b'{') => {
                    self.bump(); // '{'
                    if resuming {
                        return Ok(TokenKind::TemplateMid(out));
                    }
                    if braces.len() >= MAX_TEMPLATE_NESTING {
                        return Err(Error::parse(
                            "src.nesting-limit",
                            span,
                            "syntax nesting limit exceeded (256)",
                        ));
                    }
                    braces.push(BraceEntry::single());
                    return Ok(TokenKind::TemplateStart(out));
                }
                b'\\' => {
                    let esc_span = Span::new(self.line, self.col - 1);
                    out.push(self.lex_escape(esc_span)?);
                }
                _ if b < 0x80 => out.push(b as char),
                _ => {
                    let start = self.pos - 1;
                    while let Some(next) = self.peek() {
                        if (next & 0xC0) != 0x80 {
                            break;
                        }
                        self.bump();
                    }
                    let s = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| {
                        Error::lex("src.encoding", span, "invalid UTF-8 in string literal")
                    })?;
                    out.push_str(s);
                }
            }
        }
    }

    fn lex_multiline_start(
        &mut self,
        span: Span,
        braces: &mut Vec<BraceEntry>,
    ) -> Result<TokenKind, Error> {
        self.bump();
        self.bump();
        self.bump();
        if self.consume_multiline_open_newline(span).is_err() {
            return Err(Error::lex(
                "src.string",
                span,
                "opening '\"\"\"' must be immediately followed by a newline",
            ));
        }
        let ctx = self.scan_multiline_closing(span).map_err(|e| match e {
            MultilineScanErr::Unterminated(sp) => {
                Error::lex("src.string", sp, "unterminated multiline string literal")
            }
            MultilineScanErr::LoneCr(sp) => {
                Error::lex("src.string", sp, "lone CR is not allowed in string literal")
            }
            MultilineScanErr::MisplacedClosing(sp) => Error::lex(
                "src.string",
                sp,
                "unescaped '\"\"\"' is not allowed inside multiline string content",
            ),
            MultilineScanErr::MissingNewlineAfterOpen(sp) => Error::lex(
                "src.string",
                sp,
                "opening '\"\"\"' must be immediately followed by a newline",
            ),
            MultilineScanErr::RawNewlineInInnerString(sp) => Error::lex(
                "src.string",
                sp,
                "raw newline is not allowed in string literal",
            ),
            MultilineScanErr::NestingLimit(sp) => Error::parse(
                "src.nesting-limit",
                sp,
                "syntax nesting limit exceeded (256)",
            ),
        })?;
        self.lex_multiline_segment(span, false, ctx, braces)
    }

    fn lex_multiline_segment(
        &mut self,
        span: Span,
        resuming: bool,
        ctx: MultilineCtx,
        braces: &mut Vec<BraceEntry>,
    ) -> Result<TokenKind, Error> {
        let mut at_line_start = !resuming;
        if resuming {
            self.bump(); // '}'
        }
        let mut out = String::new();
        let indent = &self.src[ctx.indent_start..ctx.indent_start + ctx.indent_len];

        loop {
            if at_line_start {
                if self.pos == ctx.closing_line_start {
                    self.pos += ctx.indent_len;
                    self.col += ctx.indent_len;
                    self.bump();
                    self.bump();
                    self.bump();
                    if resuming {
                        braces.pop();
                        return Ok(TokenKind::TemplateEnd(out));
                    }
                    return Ok(TokenKind::Str(out));
                }
                let mut ws_end = self.pos;
                while let Some(&b) = self.src.get(ws_end) {
                    if b == b' ' || b == b'\t' {
                        ws_end += 1;
                    } else {
                        break;
                    }
                }
                match self.src.get(ws_end).copied() {
                    Some(b'\n') => {
                        self.pos = ws_end + 1;
                        self.line += 1;
                        self.col = 1;
                        if self.pos != ctx.closing_line_start {
                            out.push('\n');
                        }
                        continue;
                    }
                    Some(b'\r') => {
                        if self.src.get(ws_end + 1) == Some(&b'\n') {
                            self.pos = ws_end + 2;
                            self.line += 1;
                            self.col = 1;
                            if self.pos != ctx.closing_line_start {
                                out.push('\n');
                            }
                            continue;
                        }
                        return Err(Error::lex(
                            "src.string",
                            Span::new(self.line, self.col + (ws_end - self.pos)),
                            "lone CR is not allowed in string literal",
                        ));
                    }
                    _ => {
                        if !self.src[self.pos..].starts_with(indent) {
                            return Err(Error::lex(
                                "src.string",
                                self.span(),
                                "multiline string line indentation does not match closing delimiter",
                            ));
                        }
                        self.pos += ctx.indent_len;
                        self.col += ctx.indent_len;
                        at_line_start = false;
                    }
                }
            }

            let Some(b) = self.bump() else {
                return Err(Error::lex(
                    "src.string",
                    span,
                    "unterminated multiline string literal",
                ));
            };
            match b {
                b'\n' => {
                    if self.pos != ctx.closing_line_start {
                        out.push('\n');
                    }
                    at_line_start = true;
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.bump();
                        if self.pos != ctx.closing_line_start {
                            out.push('\n');
                        }
                        at_line_start = true;
                    } else {
                        return Err(Error::lex(
                            "src.string",
                            Span::new(self.line, self.col - 1),
                            "lone CR is not allowed in string literal",
                        ));
                    }
                }
                b'"' if self.peek() == Some(b'"') && self.peek_at(1) == Some(b'"') => {
                    return Err(Error::lex(
                        "src.string",
                        Span::new(self.line, self.col - 1),
                        "unescaped '\"\"\"' is not allowed inside multiline string content",
                    ));
                }
                b'$' if self.peek() == Some(b'{') => {
                    self.bump(); // '{'
                    if resuming {
                        return Ok(TokenKind::TemplateMid(out));
                    }
                    if braces.len() >= MAX_TEMPLATE_NESTING {
                        return Err(Error::parse(
                            "src.nesting-limit",
                            span,
                            "syntax nesting limit exceeded (256)",
                        ));
                    }
                    braces.push(BraceEntry::multiline(ctx));
                    return Ok(TokenKind::TemplateStart(out));
                }
                b'\\' => {
                    let esc_span = Span::new(self.line, self.col - 1);
                    out.push(self.lex_escape(esc_span)?);
                }
                _ if b < 0x80 => out.push(b as char),
                _ => {
                    let start = self.pos - 1;
                    while let Some(next) = self.peek() {
                        if (next & 0xC0) != 0x80 {
                            break;
                        }
                        self.bump();
                    }
                    let s = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| {
                        Error::lex("src.encoding", span, "invalid UTF-8 in string literal")
                    })?;
                    out.push_str(s);
                }
            }
        }
    }

    fn lex_char(&mut self, span: Span) -> Result<TokenKind, Error> {
        self.bump(); // 開始の '\\'
        let start = self.pos;
        let Some(first) = self.bump_char() else {
            return Err(Error::lex("src.char", span, "unterminated char literal"));
        };
        if unicode::is_char_forbidden_raw(first) {
            return Err(Error::lex(
                "src.char",
                span,
                "invisible or control character is not allowed directly after '\\' in char literal",
            ));
        }
        if first == 'u' && self.peek() == Some(b'{') {
            return self.lex_unicode_escape(span).map(TokenKind::Char);
        }
        // 後続が入力末尾または ASCII 非名前文字なら 1 文字で確定（非 ASCII の二分探索を省略）。
        let Some(next_b) = self.peek() else {
            return Ok(TokenKind::Char(first));
        };
        if next_b < 0x80 && !(next_b.is_ascii_alphanumeric() || next_b == b'_') {
            return Ok(TokenKind::Char(first));
        }
        if unicode::is_char_name_char(first) {
            let mut count = 1usize;
            while let Some(nb) = self.peek() {
                if nb < 0x80 {
                    if nb.is_ascii_alphanumeric() || nb == b'_' {
                        self.bump();
                        count += 1;
                    } else {
                        break;
                    }
                } else {
                    let next_ch = self.char_at(self.pos);
                    if !unicode::is_char_name_char(next_ch) {
                        break;
                    }
                    self.bump_char();
                    count += 1;
                }
            }
            if count == 1 {
                return Ok(TokenKind::Char(first));
            }
            let name = &self.src[start..self.pos];
            if let Some(ch) = named_char(name) {
                return Ok(TokenKind::Char(ch));
            }
            let name_str = std::str::from_utf8(name).unwrap_or("");
            return Err(Error::lex(
                "src.char",
                span,
                format!("unknown character name '\\{name_str}'"),
            ));
        }
        Ok(TokenKind::Char(first))
    }

    fn lex_number(&mut self, span: Span, neg: bool) -> Result<TokenKind, Error> {
        match self.lex_number_common(span, neg, number::FloatScratch::Heap) {
            Ok(number::NumToken::Int(n)) => Ok(TokenKind::Int(n)),
            Ok(number::NumToken::Float(x)) => Ok(TokenKind::Float(x)),
            Err(number::NumLexErr::Int(msg)) => Err(Error::lex("src.int", span, msg)),
            Err(number::NumLexErr::Float(msg)) => Err(Error::lex("src.float", span, msg)),
            Err(number::NumLexErr::Oom) => unreachable!(),
        }
    }

    fn lex_ident(&mut self, span: Span) -> Result<String, Error> {
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if is_ident_continue(b) {
                out.push(b as char);
                self.bump();
            } else {
                break;
            }
        }
        if self.peek() == Some(b'\'') {
            return Err(Error::lex(
                "src.ident",
                span,
                "single quote '\\'' is not allowed in identifier",
            ));
        }
        Ok(out)
    }
}

pub(crate) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic()
        || matches!(
            b,
            b'_' | b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'<' | b'>'
        )
}

pub(crate) fn is_ident_continue(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

pub(crate) fn is_valid_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !is_ident_start(first) || !bytes[1..].iter().copied().all(is_ident_continue) {
        return false;
    }
    if first == b'-' && bytes.get(1).is_some_and(u8::is_ascii_digit) {
        return false;
    }
    !is_literal_word(s)
}

/// `[src.ident]` がリテラルと定める綴り（識別子ではない）かどうかを判定する。
#[inline]
pub(crate) fn is_literal_word(s: &str) -> bool {
    matches!(
        s,
        "true" | "false" | "none" | "inf" | "nan" | "-inf" | "-nan"
    )
}

/// `[src.keywords]` の予約語（全 32 語）かどうかを判定する。
pub(crate) fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "def"
            | "defn"
            | "defschema"
            | "fn"
            | "let"
            | "if"
            | "when"
            | "match"
            | "with"
            | "import"
            | "export"
            | "quote"
            | "quasiquote"
            | "unquote"
            | "unquote_splicing"
            | "tuple"
            | "field"
            | "index"
            | "variant"
            | "struct"
            | "true"
            | "false"
            | "none"
            | "some"
            | "ok"
            | "err"
            | "inf"
            | "nan"
            | "and"
            | "or"
            | "deftest"
            | "->"
    )
}

/// モジュールパスの接頭辞・各セグメントおよび別名の字句規則（ASCII 小文字始まり、小文字・数字・`_` のみ）。
pub(crate) fn is_valid_module_segment(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// モジュールパスの完全文法 `[接頭辞:]セグメント(/セグメント)*` を検証する。
pub(crate) fn is_valid_module_path(s: &str) -> bool {
    let rest = if let Some((prefix, after)) = s.split_once(':') {
        if !is_valid_module_segment(prefix) || after.contains(':') {
            return false;
        }
        after
    } else {
        s
    };
    !rest.is_empty() && rest.split('/').all(is_valid_module_segment)
}

/// 組み込みモジュール専用の予約接頭辞 `rin:` で始まるかを判定する。
#[inline]
pub(crate) fn is_builtin_module_path(s: &str) -> bool {
    s.starts_with("rin:")
}

/// 有効なモジュールパスから末尾セグメントを取り出す。
#[inline]
pub(crate) fn module_path_tail(s: &str) -> &str {
    let rest = s.split_once(':').map_or(s, |(_, r)| r);
    rest.rsplit_once('/').map_or(rest, |(_, tail)| tail)
}

pub(crate) fn named_char(name: &[u8]) -> Option<char> {
    match name {
        b"nul" => Some('\0'),
        b"tab" => Some('\t'),
        b"newline" => Some('\n'),
        b"return" => Some('\r'),
        b"space" => Some(' '),
        _ => None,
    }
}

/// `[value.display]` に従い `f64` 値を Suz 共通規則（最短往復・ゼロヒープ）で書き出す。
pub(crate) fn write_rin_float(f: &mut fmt::Formatter<'_>, x: f64) -> fmt::Result {
    if x.is_nan() {
        return f.write_str("nan");
    }
    if x.is_infinite() {
        return f.write_str(if x.is_sign_positive() { "inf" } else { "-inf" });
    }
    if x == 0.0 {
        return f.write_str(if x.is_sign_negative() { "-0.0" } else { "0.0" });
    }

    let abs = x.abs();
    if (1e-6..1e21).contains(&abs) {
        write!(f, "{x}")?;
        if x.fract() == 0.0 {
            f.write_str(".0")?;
        }
        return Ok(());
    }

    struct StackBuf {
        buf: [u8; 48],
        len: usize,
    }
    impl StackBuf {
        #[inline]
        fn push_bytes(&mut self, b: &[u8]) {
            let avail = self.buf.len().saturating_sub(self.len);
            let n = b.len().min(avail);
            self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
            self.len += n;
        }
        #[inline]
        fn as_str(&self) -> &str {
            // SAFETY: ASCII バイトのみ書き込む。
            unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
        }
    }
    impl fmt::Write for StackBuf {
        #[inline]
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.push_bytes(s.as_bytes());
            Ok(())
        }
    }

    let mut sb = StackBuf {
        buf: [0; 48],
        len: 0,
    };
    if x.is_sign_negative() {
        sb.push_bytes(b"-");
    }

    let _ = write!(&mut sb, "{abs:e}");
    let slice = &sb.buf[..sb.len];
    if let Some(e_pos) = slice.iter().position(|&b| b == b'e')
        && !slice[..e_pos].contains(&b'.')
    {
        // `1e21` -> `1.0e21`（指数表記でも小数点の両側に数字を置く）
        let mut out = StackBuf {
            buf: [0; 48],
            len: 0,
        };
        out.push_bytes(&slice[..e_pos]);
        out.push_bytes(b".0");
        out.push_bytes(&slice[e_pos..]);
        return f.write_str(out.as_str());
    }
    f.write_str(sb.as_str())
}

/// `[value.display]` に従い `char` 値を Rin 文字リテラル形式で書き出す。
pub(crate) fn write_rin_char(f: &mut fmt::Formatter<'_>, c: char) -> fmt::Result {
    match c {
        '\0' => f.write_str("\\nul"),
        '\t' => f.write_str("\\tab"),
        '\n' => f.write_str("\\newline"),
        '\r' => f.write_str("\\return"),
        ' ' => f.write_str("\\space"),
        c if c.is_ascii_control()
            || (!c.is_ascii() && unicode::is_char_display_escaped_non_ascii(c)) =>
        {
            write!(f, "\\u{{{:x}}}", c as u32)
        }
        c => {
            f.write_char('\\')?;
            f.write_char(c)
        }
    }
}

/// `[value.display]` に従い `string` 値を Rin 文字列リテラル形式で書き出す。
pub(crate) fn write_rin_str(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_char('"')?;
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if (0x20..=0x7E).contains(&b) && b != b'\\' && b != b'"' && b != b'$' {
                i += 1;
                continue;
            }
            if start < i {
                f.write_str(&s[start..i])?;
            }
            match b {
                b'\0' => f.write_str("\\0")?,
                b'\n' => f.write_str("\\n")?,
                b'\r' => f.write_str("\\r")?,
                b'\t' => f.write_str("\\t")?,
                b'\\' => f.write_str("\\\\")?,
                b'"' => f.write_str("\\\"")?,
                b'$' => f.write_str("\\$")?,
                _ => write!(f, "\\u{{{:x}}}", b)?,
            }
            i += 1;
            start = i;
        } else {
            let ch = s[i..].chars().next().unwrap();
            let len = ch.len_utf8();
            if unicode::is_str_display_escaped_non_ascii(ch) {
                if start < i {
                    f.write_str(&s[start..i])?;
                }
                write!(f, "\\u{{{:x}}}", ch as u32)?;
                i += len;
                start = i;
            } else {
                i += len;
            }
        }
    }
    if start < bytes.len() {
        f.write_str(&s[start..])?;
    }
    f.write_char('"')
}
