//! `import` 宣言の構文解析。

use super::*;
use crate::ast::{ImportExpr, ImportKind, ImportName};

impl Parser<'_, '_, '_> {
    pub(super) fn parse_import(&mut self, start: Span) -> Result<Expr, ErrRecorded> {
        let (first, path_span) = self.expect_ident("module path")?;
        let path = if self.peek().kind == WorkTokenKind::Colon {
            let colon = self.peek();
            if !colon.attached {
                return Err(self.parse_err(
                    "expr.module",
                    colon.span,
                    "whitespace is not allowed around ':' in module path",
                ));
            }
            self.advance()?; // :
            let next = self.bump()?;
            let WorkTokenKind::Ident(rest) = next.kind else {
                return Err(self.parse_err(
                    "expr.module",
                    next.span,
                    "expected module path after ':'",
                ));
            };
            if !next.attached {
                return Err(self.parse_err(
                    "expr.module",
                    next.span,
                    "whitespace is not allowed around ':' in module path",
                ));
            }
            if self.peek().kind == WorkTokenKind::Colon {
                return Err(self.parse_err(
                    "expr.module",
                    self.peek().span,
                    "module path may contain at most one ':'",
                ));
            }
            let Some(joined) =
                RawStr::from_work_joined(self.work, self.core, first.as_str(), b':', rest.as_str())
            else {
                return Err(self.oom(path_span));
            };
            joined
        } else {
            first
        };

        if !crate::lexer::is_valid_module_path(path.as_str()) {
            return Err(self.parse_err_fmt(
                "expr.module",
                path_span,
                format_args!("invalid module path '{}'", path.as_str()),
            ));
        }

        let kind = match self.peek().kind {
            WorkTokenKind::RParen => {
                self.advance()?;
                let tail = crate::lexer::module_path_tail(path.as_str());
                if crate::lexer::is_keyword(tail) {
                    return Err(self.parse_err_fmt(
                        "src.keywords",
                        path_span,
                        format_args!("cannot bind reserved keyword '{tail}'"),
                    ));
                }
                let Some(alias) = RawStr::from_work(self.work, self.core, tail) else {
                    return Err(self.oom(path_span));
                };
                ImportKind::Tail { alias }
            }
            WorkTokenKind::Ident(kw) if kw.as_str() == "as" => {
                self.advance()?; // as
                if let WorkTokenKind::Ident(star) = self.peek().kind
                    && star.as_str() == "*"
                {
                    self.advance()?; // *
                    self.expect(WorkTokenKind::RParen, "')'")?;
                    ImportKind::Glob
                } else {
                    let (alias, alias_span) = self.expect_ident("module alias")?;
                    self.reject_keyword_binding(alias, alias_span)?;
                    if !crate::lexer::is_valid_module_segment(alias.as_str()) {
                        return Err(self.parse_err_fmt(
                            "expr.module",
                            alias_span,
                            format_args!("invalid module alias '{}'", alias.as_str()),
                        ));
                    }
                    self.expect(WorkTokenKind::RParen, "')'")?;
                    ImportKind::Alias { alias, alias_span }
                }
            }
            WorkTokenKind::LParen => {
                let list_start = self.peek().span;
                self.advance()?; // (
                if self.peek().kind == WorkTokenKind::RParen {
                    return Err(self.parse_err(
                        "expr.module",
                        list_start,
                        "import name list cannot be empty",
                    ));
                }
                let mut names = RawVec::new();
                while self.peek().kind != WorkTokenKind::RParen {
                    if self.at_eof() {
                        return Err(self.parse_err(
                            "src.syntax",
                            list_start,
                            "unterminated import name list '('",
                        ));
                    }
                    let (name, nspan) = self.expect_ident("imported symbol name")?;
                    let allow_core_logic =
                        path.as_str() == "rin:core" && matches!(name.as_str(), "and" | "or");
                    if crate::lexer::is_keyword(name.as_str()) && !allow_core_logic {
                        return Err(self.parse_err_fmt(
                            "src.keywords",
                            nspan,
                            format_args!("cannot bind reserved keyword '{}'", name.as_str()),
                        ));
                    }
                    if names
                        .push_work(self.work, self.core, ImportName { name, span: nspan })
                        .is_none()
                    {
                        return Err(self.oom(nspan));
                    }
                }
                self.advance()?; // )
                self.expect(WorkTokenKind::RParen, "')'")?;
                ImportKind::Names(names)
            }
            _ => {
                let tok = self.peek();
                return Err(self.parse_err(
                    "expr.module",
                    tok.span,
                    "expected ')', 'as', or '(' in import",
                ));
            }
        };

        let boxed = self.alloc_box(
            ImportExpr {
                path,
                path_span,
                kind,
            },
            start,
        )?;
        Ok(Expr::new(start, ExprKind::Import(boxed)))
    }
}
