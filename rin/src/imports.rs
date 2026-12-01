//! ソース先頭の `import` 宣言列をゼロヒープで抽出する API。

use std::fmt::{self, Write as _};

use crate::error::{ErrorKind, InlineBuf, Span};
use crate::lexer::{
    is_ident_continue, is_ident_start, is_keyword, is_valid_module_path, is_valid_module_segment,
    module_path_tail,
};

/// ゼロヒープ `parse_imports_iter` が返すエラー。
#[derive(Clone)]
pub struct ImportParseError {
    pub kind: ErrorKind,
    pub at: Span,
    rule: &'static str,
    message: InlineBuf<64>,
}

impl fmt::Debug for ImportParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportParseError")
            .field("kind", &self.kind)
            .field("at", &self.at)
            .field("rule", &self.rule)
            .field("message", &self.message.as_str())
            .finish()
    }
}

impl ImportParseError {
    fn new(rule: &'static str, kind: ErrorKind, at: Span, msg: &str) -> Self {
        let mut message = InlineBuf::new();
        message.push_str(msg);
        Self {
            kind,
            at,
            rule,
            message,
        }
    }

    fn fmt(rule: &'static str, kind: ErrorKind, at: Span, args: fmt::Arguments<'_>) -> Self {
        let mut message = InlineBuf::new();
        let _ = message.write_fmt(args);
        Self {
            kind,
            at,
            rule,
            message,
        }
    }

    fn invalid_num_at(src: &str, pos: usize, span: Span) -> Option<Self> {
        let (rule, msg) = crate::lexer::check_invalid_number_at(src, pos)?;
        Some(match rule {
            "src.int" => Self::new("src.int", ErrorKind::Lex, span, msg),
            _ => Self::new("src.float", ErrorKind::Lex, span, msg),
        })
    }

    /// 根拠となる仕様の規則名（角括弧なし）。
    pub fn rule(&self) -> &'static str {
        self.rule
    }

    /// エラーメッセージ本文。
    pub fn message(&self) -> &str {
        self.message.as_str()
    }

    /// `std-value` 有効時に所有型 [`crate::Error`] へ変換する。
    #[cfg(feature = "std-value")]
    pub fn to_error(&self) -> crate::Error {
        let msg = self.message.as_str();
        match self.rule {
            "src.ident" => crate::Error::new("src.ident", self.kind, self.at, msg),
            "src.int" => crate::Error::new("src.int", self.kind, self.at, msg),
            "src.float" => crate::Error::new("src.float", self.kind, self.at, msg),
            "src.keywords" => crate::Error::new("src.keywords", self.kind, self.at, msg),
            "expr.module" => crate::Error::new("expr.module", self.kind, self.at, msg),
            _ => crate::Error::new("src.syntax", self.kind, self.at, msg),
        }
    }
}

impl fmt::Display for ImportParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {} [{}]",
            self.at.line,
            self.at.col,
            self.message.as_str(),
            self.rule
        )
    }
}

impl std::error::Error for ImportParseError {}

/// 列挙取り込み `(import path (a b ...))` の 1 要素（ゼロヒープ借用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportNameRef<'a> {
    pub name: &'a str,
    pub range: (usize, usize),
    pub span: Span,
}

/// 列挙取り込みの名前一覧をゼロヒープで走査する反復子。
#[derive(Debug, Clone, Copy)]
pub struct ImportNamesIter<'a> {
    source: &'a str,
    pos: usize,
    end: usize,
    line: usize,
    col: usize,
}

impl<'a> Iterator for ImportNamesIter<'a> {
    type Item = ImportNameRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut sc = Scanner {
            src: self.source,
            pos: self.pos,
            end: self.end,
            line: self.line,
            col: self.col,
        };
        sc.skip_ws_and_comments();
        if sc.pos >= sc.end {
            self.pos = sc.pos;
            self.line = sc.line;
            self.col = sc.col;
            return None;
        }
        let span = sc.span();
        let start = sc.pos;
        let _ = sc.read_ident();
        let end = sc.pos;
        self.pos = sc.pos;
        self.line = sc.line;
        self.col = sc.col;
        Some(ImportNameRef {
            name: &self.source[start..end],
            range: (start, end),
            span,
        })
    }
}

/// ゼロヒープ `import` 形態の借用表現。
#[derive(Debug, Clone, Copy)]
pub enum ImportKindRef<'a> {
    /// `(import mod_path)` — 末尾セグメントを別名として束縛
    Tail {
        alias: &'a str,
        alias_range: (usize, usize),
    },
    /// `(import mod_path as alias)` — 指定別名を束縛
    Alias {
        alias: &'a str,
        alias_range: (usize, usize),
        alias_span: Span,
    },
    /// `(import mod_path (name ...))` — 指定した公開シンボルを非修飾束縛
    Names(ImportNamesIter<'a>),
    /// `(import mod_path as *)` — 全公開シンボルを非修飾束縛
    Glob,
}

/// ゼロヒープ `parse_imports_iter` が返す 1 件の `import` 宣言。
#[derive(Debug, Clone, Copy)]
pub struct ImportRef<'a> {
    pub path: &'a str,
    pub path_range: (usize, usize),
    pub span: Span,
    pub path_span: Span,
    pub kind: ImportKindRef<'a>,
}

/// 所有型 `parse_imports` が返す取り込み形態（`std-value` フィーチャ）。
#[cfg(feature = "std-value")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSpecKind {
    Tail { alias: String },
    Alias { alias: String },
    Names(Vec<String>),
    Glob,
}

/// 所有型 `parse_imports` が返す 1 件の `import` 宣言（`std-value` フィーチャ）。
#[cfg(feature = "std-value")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSpec {
    pub path: String,
    pub span: Span,
    pub kind: ImportSpecKind,
}

/// ソース先頭の `import` 宣言列をゼロヒープで抽出する反復子を返す。
///
/// 空白・コメントを飛ばして先頭に連続する `(import ...)` のみを返し、
/// 最初の非 `import` トップレベル項目に達した時点で走査を終える（後続本体の構文・型検査や依存先の存在確認は行わない）。
pub fn parse_imports_iter(source: &str) -> ImportsIter<'_> {
    ImportsIter {
        scanner: Scanner {
            src: source,
            pos: 0,
            end: source.len(),
            line: 1,
            col: 1,
        },
        done: false,
    }
}

/// ソース先頭の `import` 宣言列を所有型 `Vec<ImportSpec>` として抽出する（`std-value` フィーチャ）。
#[cfg(feature = "std-value")]
pub fn parse_imports(source: &str) -> Result<Vec<ImportSpec>, crate::Error> {
    let mut out = Vec::new();
    for item in parse_imports_iter(source) {
        let imp = item.map_err(|e| e.to_error())?;
        let kind = match imp.kind {
            ImportKindRef::Tail { alias, .. } => ImportSpecKind::Tail {
                alias: alias.to_owned(),
            },
            ImportKindRef::Alias { alias, .. } => ImportSpecKind::Alias {
                alias: alias.to_owned(),
            },
            ImportKindRef::Names(iter) => {
                ImportSpecKind::Names(iter.map(|n| n.name.to_owned()).collect())
            }
            ImportKindRef::Glob => ImportSpecKind::Glob,
        };
        out.push(ImportSpec {
            path: imp.path.to_owned(),
            span: imp.span,
            kind,
        });
    }
    Ok(out)
}

/// ソース先頭の `import` 宣言列を順に返すゼロヒープ反復子。
pub struct ImportsIter<'a> {
    scanner: Scanner<'a>,
    done: bool,
}

impl<'a> Iterator for ImportsIter<'a> {
    type Item = Result<ImportRef<'a>, ImportParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        self.scanner.skip_ws_and_comments();
        if self.scanner.peek() != Some(b'(') {
            self.done = true;
            return None;
        }
        let start_span = self.scanner.span();
        // `(` の次が `import` か先読みする。
        let mut probe = self.scanner;
        probe.bump_byte(); // (
        probe.skip_ws_and_comments();
        let head_span = probe.span();
        let Some((head, _)) = probe.read_ident() else {
            self.done = true;
            return None;
        };
        if head != "import" {
            self.done = true;
            return None;
        }
        if probe.peek() == Some(b'\'') {
            self.done = true;
            return Some(Err(ImportParseError::new(
                "src.ident",
                ErrorKind::Lex,
                head_span,
                "single quote '\\'' is not allowed in identifier",
            )));
        }
        // 確定したので `(` と `import` を消費する。
        self.scanner = probe;
        match self.parse_one(start_span) {
            Ok(imp) => Some(Ok(imp)),
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

impl<'a> ImportsIter<'a> {
    fn parse_one(&mut self, start: Span) -> Result<ImportRef<'a>, ImportParseError> {
        let src = self.scanner.src;
        self.scanner.skip_ws_and_comments();
        let path_span = self.scanner.span();
        let path_start = self.scanner.pos;
        let Some((_, first_end)) = self.scanner.read_ident() else {
            if let Some(err) = ImportParseError::invalid_num_at(src, path_start, path_span) {
                return Err(err);
            }
            return Err(ImportParseError::new(
                "src.syntax",
                ErrorKind::Parse,
                path_span,
                "expected module path",
            ));
        };
        // 識別子直後の `'` は `[src.ident]` の字句エラー（識別子開始位置で報告）
        if self.scanner.peek() == Some(b'\'') {
            return Err(ImportParseError::new(
                "src.ident",
                ErrorKind::Lex,
                path_span,
                "single quote '\\'' is not allowed in identifier",
            ));
        }

        let path_end = if self.scanner.peek() == Some(b':') {
            self.scanner.bump_byte(); // :
            let skipped = self.scanner.skip_ws_and_comments();
            let rest_span = self.scanner.span();
            let rest_start = self.scanner.pos;
            let Some((_, rest_end)) = self.scanner.read_ident() else {
                if let Some(err) = ImportParseError::invalid_num_at(src, rest_start, rest_span) {
                    return Err(err);
                }
                return Err(ImportParseError::new(
                    "expr.module",
                    ErrorKind::Parse,
                    rest_span,
                    "expected module path after ':'",
                ));
            };
            if self.scanner.peek() == Some(b'\'') {
                return Err(ImportParseError::new(
                    "src.ident",
                    ErrorKind::Lex,
                    rest_span,
                    "single quote '\\'' is not allowed in identifier",
                ));
            }
            if skipped {
                return Err(ImportParseError::new(
                    "expr.module",
                    ErrorKind::Parse,
                    rest_span,
                    "whitespace is not allowed around ':' in module path",
                ));
            }
            let mut probe = self.scanner;
            probe.skip_ws_and_comments();
            if probe.peek() == Some(b':') {
                return Err(ImportParseError::new(
                    "expr.module",
                    ErrorKind::Parse,
                    probe.span(),
                    "module path may contain at most one ':'",
                ));
            }
            rest_end
        } else {
            let mut probe = self.scanner;
            let skipped = probe.skip_ws_and_comments();
            if skipped && probe.peek() == Some(b':') {
                return Err(ImportParseError::new(
                    "expr.module",
                    ErrorKind::Parse,
                    probe.span(),
                    "whitespace is not allowed around ':' in module path",
                ));
            }
            first_end
        };

        let path = &src[path_start..path_end];
        if !is_valid_module_path(path) {
            return Err(ImportParseError::fmt(
                "expr.module",
                ErrorKind::Parse,
                path_span,
                format_args!("invalid module path '{path}'"),
            ));
        }

        self.scanner.skip_ws_and_comments();
        let kind = match self.scanner.peek() {
            Some(b')') => {
                self.scanner.bump_byte();
                let tail = module_path_tail(path);
                if is_keyword(tail) {
                    return Err(ImportParseError::fmt(
                        "src.keywords",
                        ErrorKind::Parse,
                        path_span,
                        format_args!("cannot bind reserved keyword '{tail}'"),
                    ));
                }
                let alias_start = path_end - tail.len();
                ImportKindRef::Tail {
                    alias: tail,
                    alias_range: (alias_start, path_end),
                }
            }
            Some(b'(') => {
                let list_span = self.scanner.span();
                self.scanner.bump_byte(); // (
                self.scanner.skip_ws_and_comments();
                if self.scanner.peek() == Some(b')') {
                    return Err(ImportParseError::new(
                        "expr.module",
                        ErrorKind::Parse,
                        list_span,
                        "import name list cannot be empty",
                    ));
                }
                let names_start = self.scanner.pos;
                let names_line = self.scanner.line;
                let names_col = self.scanner.col;
                loop {
                    self.scanner.skip_ws_and_comments();
                    match self.scanner.peek() {
                        Some(b')') => break,
                        None => {
                            return Err(ImportParseError::new(
                                "src.syntax",
                                ErrorKind::Parse,
                                list_span,
                                "unterminated import name list '('",
                            ));
                        }
                        _ => {
                            let nspan = self.scanner.span();
                            let nstart = self.scanner.pos;
                            let Some((name, _)) = self.scanner.read_ident() else {
                                if let Some(err) =
                                    ImportParseError::invalid_num_at(src, nstart, nspan)
                                {
                                    return Err(err);
                                }
                                return Err(ImportParseError::new(
                                    "src.syntax",
                                    ErrorKind::Parse,
                                    nspan,
                                    "expected imported symbol name",
                                ));
                            };
                            if self.scanner.peek() == Some(b'\'') {
                                return Err(ImportParseError::new(
                                    "src.ident",
                                    ErrorKind::Lex,
                                    nspan,
                                    "single quote '\\'' is not allowed in identifier",
                                ));
                            }
                            let allow_core_logic =
                                path == "rin:core" && matches!(name, "and" | "or");
                            if is_keyword(name) && !allow_core_logic {
                                return Err(ImportParseError::fmt(
                                    "src.keywords",
                                    ErrorKind::Parse,
                                    nspan,
                                    format_args!("cannot bind reserved keyword '{name}'"),
                                ));
                            }
                        }
                    }
                }
                let names_end = self.scanner.pos;
                self.scanner.bump_byte(); // )
                self.scanner.skip_ws_and_comments();
                if self.scanner.peek() != Some(b')') {
                    let sp = self.scanner.span();
                    if let Some(err) = ImportParseError::invalid_num_at(src, self.scanner.pos, sp) {
                        return Err(err);
                    }
                    return Err(ImportParseError::new(
                        "src.syntax",
                        ErrorKind::Parse,
                        sp,
                        "expected ')'",
                    ));
                }
                self.scanner.bump_byte(); // outer )
                ImportKindRef::Names(ImportNamesIter {
                    source: src,
                    pos: names_start,
                    end: names_end,
                    line: names_line,
                    col: names_col,
                })
            }
            Some(b) if is_ident_start(b) => {
                let kw_span = self.scanner.span();
                let kw_start = self.scanner.pos;
                let Some((kw, _)) = self.scanner.read_ident() else {
                    if let Some(err) = ImportParseError::invalid_num_at(src, kw_start, kw_span) {
                        return Err(err);
                    }
                    return Err(ImportParseError::new(
                        "expr.module",
                        ErrorKind::Parse,
                        kw_span,
                        "expected ')', 'as', or '(' in import",
                    ));
                };
                if self.scanner.peek() == Some(b'\'') {
                    return Err(ImportParseError::new(
                        "src.ident",
                        ErrorKind::Lex,
                        kw_span,
                        "single quote '\\'' is not allowed in identifier",
                    ));
                }
                if kw != "as" {
                    return Err(ImportParseError::new(
                        "expr.module",
                        ErrorKind::Parse,
                        kw_span,
                        "expected ')', 'as', or '(' in import",
                    ));
                }
                self.scanner.skip_ws_and_comments();
                let alias_span = self.scanner.span();
                let alias_start = self.scanner.pos;
                let Some((alias, alias_end)) = self.scanner.read_ident() else {
                    if let Some(err) =
                        ImportParseError::invalid_num_at(src, alias_start, alias_span)
                    {
                        return Err(err);
                    }
                    return Err(ImportParseError::new(
                        "src.syntax",
                        ErrorKind::Parse,
                        alias_span,
                        "expected module alias",
                    ));
                };
                if self.scanner.peek() == Some(b'\'') {
                    return Err(ImportParseError::new(
                        "src.ident",
                        ErrorKind::Lex,
                        alias_span,
                        "single quote '\\'' is not allowed in identifier",
                    ));
                }
                let kind = if alias == "*" {
                    ImportKindRef::Glob
                } else {
                    if is_keyword(alias) {
                        return Err(ImportParseError::fmt(
                            "src.keywords",
                            ErrorKind::Parse,
                            alias_span,
                            format_args!("cannot bind reserved keyword '{alias}'"),
                        ));
                    }
                    if !is_valid_module_segment(alias) {
                        return Err(ImportParseError::fmt(
                            "expr.module",
                            ErrorKind::Parse,
                            alias_span,
                            format_args!("invalid module alias '{alias}'"),
                        ));
                    }
                    ImportKindRef::Alias {
                        alias,
                        alias_range: (alias_start, alias_end),
                        alias_span,
                    }
                };
                self.scanner.skip_ws_and_comments();
                if self.scanner.peek() != Some(b')') {
                    let sp = self.scanner.span();
                    if let Some(err) = ImportParseError::invalid_num_at(src, self.scanner.pos, sp) {
                        return Err(err);
                    }
                    return Err(ImportParseError::new(
                        "src.syntax",
                        ErrorKind::Parse,
                        sp,
                        "expected ')'",
                    ));
                }
                self.scanner.bump_byte();
                kind
            }
            _ => {
                let sp = self.scanner.span();
                if let Some(err) = ImportParseError::invalid_num_at(src, self.scanner.pos, sp) {
                    return Err(err);
                }
                return Err(ImportParseError::new(
                    "expr.module",
                    ErrorKind::Parse,
                    sp,
                    "expected ')', 'as', or '(' in import",
                ));
            }
        };

        Ok(ImportRef {
            path,
            path_range: (path_start, path_end),
            span: start,
            path_span,
            kind,
        })
    }
}

#[derive(Clone, Copy)]
struct Scanner<'a> {
    src: &'a str,
    pos: usize,
    end: usize,
    line: usize,
    col: usize,
}

impl<'a> Scanner<'a> {
    #[inline]
    fn span(&self) -> Span {
        Span {
            line: self.line,
            col: self.col,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        if self.pos < self.end {
            Some(self.src.as_bytes()[self.pos])
        } else {
            None
        }
    }

    #[inline]
    fn bump_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) -> bool {
        let start = self.pos;
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n' | b'\x0c') => {
                    self.bump_byte();
                }
                Some(b';') => {
                    while let Some(b) = self.bump_byte() {
                        if b == b'\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        self.pos > start
    }

    fn read_ident(&mut self) -> Option<(&'a str, usize)> {
        let b = self.peek()?;
        if !is_ident_start(b) {
            return None;
        }
        // `[src.int]` / `[src.float]`: `-` の直後に数字、または `.` と数字が続く場合は
        // 数値リテラル（または不正な浮動小数点リテラル `-.5`）であり識別子ではない。
        if b == b'-' {
            let bytes = self.src.as_bytes();
            if bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit)
                || (bytes.get(self.pos + 1) == Some(&b'.')
                    && bytes.get(self.pos + 2).is_some_and(u8::is_ascii_digit))
            {
                return None;
            }
        }
        let start = self.pos;
        let saved = *self;
        self.bump_byte();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.bump_byte();
            } else {
                break;
            }
        }
        let end = self.pos;
        let s = &self.src[start..end];
        if matches!(s, "-inf" | "-nan") && self.peek() != Some(b'\'') {
            *self = saved;
            return None;
        }
        Some((s, end))
    }
}
