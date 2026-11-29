use super::*;
use crate::ast::{ImportExpr, ImportKind, ImportName};

impl Parser<'_, '_, '_> {
    pub(super) fn start_primary(&mut self) -> Result<NextStep, ErrRecorded> {
        let tok = self.peek();
        let span = tok.span;
        match tok.kind {
            WorkTokenKind::Int(n) => {
                self.advance()?;
                Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Int(n)), 1))
            }
            WorkTokenKind::Float(x) => {
                self.advance()?;
                Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Float(x)), 1))
            }
            WorkTokenKind::Str(s) => {
                self.advance()?;
                Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Str(s)), 1))
            }
            WorkTokenKind::TemplateStart(s) => {
                self.advance()?;
                let mut parts = RawVec::new();
                if !s.is_empty()
                    && parts
                        .push_work(self.work, self.core, Expr::new(span, ExprKind::Str(s)))
                        .is_none()
                {
                    return Err(self.oom(span));
                }
                self.push_frame(
                    ParseFrame::Template {
                        start: span,
                        parts,
                        max_child: 0,
                    },
                    span,
                )?;
                Ok(NextStep::StartExpr)
            }
            WorkTokenKind::Char(c) => {
                self.advance()?;
                Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Char(c)), 1))
            }
            WorkTokenKind::Quote => {
                self.advance()?;
                self.push_frame(
                    ParseFrame::QuoteFinish {
                        span,
                        is_paren: false,
                        is_quasiquote: false,
                    },
                    span,
                )?;
                Ok(NextStep::StartDatum {
                    qq: QqState::QUOTE,
                    allow_splice: false,
                })
            }
            WorkTokenKind::Quasiquote => {
                self.advance()?;
                self.push_frame(
                    ParseFrame::QuoteFinish {
                        span,
                        is_paren: false,
                        is_quasiquote: true,
                    },
                    span,
                )?;
                Ok(NextStep::StartDatum {
                    qq: QqState::QUASIQUOTE,
                    allow_splice: false,
                })
            }
            WorkTokenKind::Unquote => Err(self.parse_err(
                "src.syntax",
                span,
                "unquote ',' is only allowed inside quasiquote",
            )),
            WorkTokenKind::UnquoteSplicing => Err(self.parse_err(
                "src.syntax",
                span,
                "unquote-splicing ',@' is only allowed inside quasiquote",
            )),
            WorkTokenKind::LBracket => {
                self.advance()?;
                if self.peek().kind == WorkTokenKind::RBracket {
                    self.advance()?;
                    return Ok(NextStep::HaveExpr(
                        Expr::new(span, ExprKind::List(RawVec::new())),
                        1,
                    ));
                }
                self.push_frame(
                    ParseFrame::List {
                        start: span,
                        items: RawVec::new(),
                        max_child: 0,
                    },
                    span,
                )?;
                Ok(NextStep::StartExpr)
            }
            WorkTokenKind::TemplateMid(_) | WorkTokenKind::TemplateEnd(_) => {
                Err(self.parse_err("src.syntax", span, "empty template interpolation"))
            }
            WorkTokenKind::LParen => self.start_paren(),
            WorkTokenKind::Ident(name) => self.start_ident(name, span),
            other => Err(self.parse_err_fmt(
                "src.syntax",
                span,
                format_args!("unexpected token {other:?}"),
            )),
        }
    }

    fn start_ident(&mut self, name: RawStr, span: Span) -> Result<NextStep, ErrRecorded> {
        self.advance()?;
        match name.as_str() {
            "true" => return Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Bool(true)), 1)),
            "false" => {
                return Ok(NextStep::HaveExpr(
                    Expr::new(span, ExprKind::Bool(false)),
                    1,
                ));
            }
            "none" => return Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::None), 1)),
            "inf" => {
                return Ok(NextStep::HaveExpr(
                    Expr::new(span, ExprKind::Float(f64::INFINITY)),
                    1,
                ));
            }
            "nan" => {
                return Ok(NextStep::HaveExpr(
                    Expr::new(span, ExprKind::Float(f64::NAN)),
                    1,
                ));
            }
            "some" if self.peek().kind == WorkTokenKind::LParen && self.peek().attached => {
                self.advance()?;
                self.push_frame(
                    ParseFrame::BuiltinWrap {
                        span,
                        kind: WrapKind::Some,
                    },
                    span,
                )?;
                return Ok(NextStep::StartExpr);
            }
            "ok" if self.peek().kind == WorkTokenKind::LParen && self.peek().attached => {
                self.advance()?;
                self.push_frame(
                    ParseFrame::BuiltinWrap {
                        span,
                        kind: WrapKind::Ok,
                    },
                    span,
                )?;
                return Ok(NextStep::StartExpr);
            }
            "err" if self.peek().kind == WorkTokenKind::LParen && self.peek().attached => {
                self.advance()?;
                self.push_frame(
                    ParseFrame::BuiltinWrap {
                        span,
                        kind: WrapKind::Err,
                    },
                    span,
                )?;
                return Ok(NextStep::StartExpr);
            }
            _ => {}
        }

        let is_upper = name
            .as_str()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase());
        if is_upper && self.peek().kind == WorkTokenKind::LBrace {
            return self.start_struct_braces(span, None, name);
        }

        if is_upper && self.peek().kind == WorkTokenKind::Dot {
            return self.start_variant_dot(span, None, name);
        }

        // モジュール修飾構造体 (`mod.Type { ... }`) またはバリアント (`mod.Type.Case` / `mod.Type.Case(x)`)。
        if !is_upper
            && self.peek().kind == WorkTokenKind::Dot
            && let Some(WorkToken {
                kind: WorkTokenKind::Ident(ty_name),
                ..
            }) = self.peek_next()?
            && ty_name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_uppercase)
        {
            let saved_lexer = self.lexer.save_state();
            let saved_cur = self.cur;
            let saved_next = self.next;
            self.advance()?; // '.'
            self.advance()?; // UpperIdent
            match self.peek().kind {
                WorkTokenKind::LBrace => {
                    return self.start_struct_braces(span, Some(name), ty_name);
                }
                WorkTokenKind::Dot => {
                    return self.start_variant_dot(span, Some(name), ty_name);
                }
                _ => {
                    self.lexer.restore_state(saved_lexer);
                    self.cur = saved_cur;
                    self.next = saved_next;
                }
            }
        }

        Ok(NextStep::HaveExpr(
            Expr::new(span, ExprKind::Ident(name)),
            1,
        ))
    }

    fn start_struct_braces(
        &mut self,
        span: Span,
        module: Option<RawStr>,
        name: RawStr,
    ) -> Result<NextStep, ErrRecorded> {
        let brace_start = self.peek().span;
        self.advance()?;
        if self.peek().kind == WorkTokenKind::RBrace {
            self.advance()?;
            let s = self.alloc_box(
                StructExpr {
                    module,
                    name,
                    fields: RawVec::new(),
                },
                span,
            )?;
            return Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Struct(s)), 1));
        }
        let (key, _) = self.expect_ident("field name")?;
        self.expect(WorkTokenKind::Colon, "':'")?;
        let sf = self.alloc_box(
            StructFieldFrame {
                brace_start,
                span,
                module,
                name,
                fields: RawVec::new(),
                key,
                max_child: 0,
                sexp: false,
            },
            span,
        )?;
        self.push_frame(ParseFrame::StructField(sf), span)?;
        Ok(NextStep::StartExpr)
    }

    fn start_variant_dot(
        &mut self,
        span: Span,
        module: Option<RawStr>,
        type_name: RawStr,
    ) -> Result<NextStep, ErrRecorded> {
        self.advance()?;
        let (variant, _) = self.expect_ident("variant name after '.'")?;
        if self.peek().kind == WorkTokenKind::LParen && self.peek().attached {
            self.advance()?;
            let vf = self.alloc_box(
                VariantDataFrame {
                    span,
                    module,
                    type_name,
                    variant,
                },
                span,
            )?;
            self.push_frame(ParseFrame::VariantData(vf), span)?;
            return Ok(NextStep::StartExpr);
        }
        let v = self.alloc_box(
            VariantExpr {
                module,
                type_name,
                variant,
                data: None,
            },
            span,
        )?;
        Ok(NextStep::HaveExpr(Expr::new(span, ExprKind::Variant(v)), 1))
    }

    /// `(def name ...)` の 2 つ目の要素が型注釈（3 引数形）かどうかを先読みで判定する。
    fn def_has_type_annotation(&mut self) -> Result<bool, ErrRecorded> {
        let first = self.peek().kind;
        // 型式は識別子または `(` で始まる。それ以外は 2 引数形 `(def name expr)`。
        if !matches!(first, WorkTokenKind::Ident(_) | WorkTokenKind::LParen) {
            return Ok(false);
        }
        // `UpperIdent` の直後が `{` または `.` のときは構造体・バリアント式であり型注釈ではない。
        if let WorkTokenKind::Ident(id) = first
            && id.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && matches!(
                self.peek_next()?.map(|t| t.kind),
                Some(WorkTokenKind::LBrace | WorkTokenKind::Dot)
            )
        {
            return Ok(false);
        }
        // 注意: `WorkLexer.inner.work_braces` が `WorkArena` 上に確保されるため、
        // ここでは `self.work.rewind` を行わず字句位置とトークン先読み状態のみ復元する。
        let saved_lexer = self.lexer.save_state();
        let saved_cur = self.cur;
        let saved_next = self.next;
        let res = (|| -> Result<bool, ErrRecorded> {
            match self.peek().kind {
                WorkTokenKind::LParen => {
                    self.advance()?;
                    let mut depth = 1usize;
                    while depth > 0 && !self.at_eof() {
                        match self.peek().kind {
                            WorkTokenKind::LParen => depth += 1,
                            WorkTokenKind::RParen => depth -= 1,
                            _ => {}
                        }
                        self.advance()?;
                    }
                }
                WorkTokenKind::Ident(_) => {
                    self.advance()?;
                }
                _ => return Ok(false),
            }
            // 後置アクセス（`.field`・隣接 `(...)`・隣接 `[...]`）があれば 1 式の一部として読み飛ばす。
            // また `mod.Type { ... }` のように `.UpperIdent` の直後に `{` がある場合も 2 引数形とする。
            let mut saw_dot_upper = false;
            loop {
                let tok = self.peek();
                match tok.kind {
                    WorkTokenKind::Dot => {
                        self.advance()?;
                        if let WorkTokenKind::Ident(id) = self.peek().kind {
                            saw_dot_upper =
                                id.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
                            self.advance()?;
                        }
                    }
                    WorkTokenKind::LBrace if saw_dot_upper => {
                        return Ok(false);
                    }
                    WorkTokenKind::LParen if tok.attached => {
                        saw_dot_upper = false;
                        self.advance()?;
                        let mut depth = 1usize;
                        while depth > 0 && !self.at_eof() {
                            match self.peek().kind {
                                WorkTokenKind::LParen => depth += 1,
                                WorkTokenKind::RParen => depth -= 1,
                                _ => {}
                            }
                            self.advance()?;
                        }
                    }
                    WorkTokenKind::LBracket if tok.attached => {
                        saw_dot_upper = false;
                        self.advance()?;
                        let mut depth = 1usize;
                        while depth > 0 && !self.at_eof() {
                            match self.peek().kind {
                                WorkTokenKind::LBracket => depth += 1,
                                WorkTokenKind::RBracket => depth -= 1,
                                _ => {}
                            }
                            self.advance()?;
                        }
                    }
                    _ => break,
                }
            }
            Ok(self.peek().kind != WorkTokenKind::RParen && !self.at_eof())
        })();
        self.lexer.restore_state(saved_lexer);
        self.cur = saved_cur;
        self.next = saved_next;
        res
    }

    fn start_paren(&mut self) -> Result<NextStep, ErrRecorded> {
        let start = self.expect(WorkTokenKind::LParen, "'('")?;
        if self.peek().kind == WorkTokenKind::RParen {
            return Err(self.parse_err(
                "src.syntax",
                start,
                "empty '()' is not a valid expression",
            ));
        }

        // 先頭が '.' や '[' に続かない識別子の場合は特殊形式を確認する。
        // ただし `import` に空白を挟んで '.' が続く場合（`(import ./a)` 等）は `import` 形式として読む。
        let special = if let WorkTokenKind::Ident(head) = self.peek().kind {
            let next_tok = self.peek_next()?;
            let is_plain_head = (head.as_str() == "import"
                && !matches!(
                    next_tok,
                    Some(WorkToken {
                        kind: WorkTokenKind::Dot,
                        attached: true,
                        ..
                    })
                ))
                || (!matches!(next_tok.map(|t| t.kind), Some(WorkTokenKind::Dot))
                    && !matches!(
                        next_tok,
                        Some(WorkToken {
                            kind: WorkTokenKind::LBracket,
                            attached: true,
                            ..
                        })
                    ));
            if is_plain_head { Some(head) } else { None }
        } else {
            None
        };

        if let Some(head) = special {
            if !self.test_mode && matches!(head.as_str(), "deftest" | "check" | "check_eq") {
                return Err(if head.as_str() == "deftest" {
                    self.parse_err(
                        "test.deftest",
                        start,
                        "deftest is only allowed in test files",
                    )
                } else {
                    self.parse_err(
                        "test.check",
                        start,
                        "checks are only allowed inside deftest",
                    )
                });
            }
            match head.as_str() {
                "def" => {
                    self.advance()?; // def
                    let (name, _) = self.expect_binding_ident("variable name")?;
                    // `(def name TypeExpr expr)` か `(def name expr)` かを先読みで判定する。
                    let has_type_ann = self.def_has_type_annotation()?;
                    let (ty, ty_depth) = if has_type_ann {
                        let (t, d) = self.parse_type_expr(self.frames.len() + 1)?;
                        (Some(self.alloc_box(t, start)?), d)
                    } else {
                        (None, 0)
                    };
                    self.push_frame(
                        ParseFrame::Def {
                            start,
                            name,
                            ty,
                            ty_depth,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartExpr);
                }
                "defschema" => {
                    self.advance()?; // defschema
                    let (expr, depth) = self.parse_defschema(start)?;
                    return Ok(NextStep::HaveExpr(expr, depth));
                }
                "import" => {
                    self.advance()?; // import
                    let expr = self.parse_import(start)?;
                    return Ok(NextStep::HaveExpr(expr, 1));
                }
                "export" => {
                    self.advance()?; // export
                    let mut names = RawVec::new();
                    while self.peek().kind != WorkTokenKind::RParen {
                        if self.at_eof() {
                            return Err(self.parse_err(
                                "src.syntax",
                                start,
                                "unterminated export '('",
                            ));
                        }
                        let (name, nspan) = self.expect_ident("exported symbol name")?;
                        if names.push_work(self.work, self.core, name).is_none() {
                            return Err(self.oom(nspan));
                        }
                    }
                    self.advance()?;
                    return Ok(NextStep::HaveExpr(
                        Expr::new(start, ExprKind::Export { names }),
                        1,
                    ));
                }
                "defn" => {
                    self.advance()?; // defn
                    let (name, _) = self.expect_binding_ident("function name")?;
                    let (params, p_depth) = self.parse_param_list()?;
                    let (ret_ty, r_depth) = self.parse_opt_return_type()?;
                    return self.start_nonempty_body(
                        start,
                        p_depth.max(r_depth),
                        BodyTarget::Defn {
                            name,
                            params,
                            ret_ty,
                        },
                    );
                }
                "fn" => {
                    self.advance()?; // fn
                    let (params, p_depth) = self.parse_param_list()?;
                    let (ret_ty, r_depth) = self.parse_opt_return_type()?;
                    return self.start_nonempty_body(
                        start,
                        p_depth.max(r_depth),
                        BodyTarget::Fn { params, ret_ty },
                    );
                }
                "let" => {
                    self.advance()?; // let
                    let bind_start = self.expect(WorkTokenKind::LParen, "let bindings '('")?;
                    if self.peek().kind == WorkTokenKind::RParen {
                        self.advance()?;
                        return self.start_nonempty_body(
                            start,
                            0,
                            BodyTarget::Let {
                                bindings: RawVec::new(),
                            },
                        );
                    }
                    let (key, _) = self.expect_binding_ident("binding name")?;
                    let lf = self.alloc_box(
                        LetBindFrame {
                            start,
                            bind_start,
                            bindings: RawVec::new(),
                            key,
                            max_child: 0,
                        },
                        start,
                    )?;
                    self.push_frame(ParseFrame::LetBindVal(lf), start)?;
                    return Ok(NextStep::StartExpr);
                }
                "if" => {
                    self.advance()?; // if
                    self.push_frame(ParseFrame::IfCond { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "when" => {
                    self.advance()?; // when
                    self.push_frame(ParseFrame::WhenCond { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "with" => {
                    self.advance()?; // with
                    self.push_frame(ParseFrame::WithTarget { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "match" => {
                    self.advance()?; // match
                    self.push_frame(ParseFrame::MatchScrutinee { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "quote" => {
                    self.advance()?; // quote
                    self.push_frame(
                        ParseFrame::QuoteFinish {
                            span: start,
                            is_paren: true,
                            is_quasiquote: false,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartDatum {
                        qq: QqState::QUOTE,
                        allow_splice: false,
                    });
                }
                "quasiquote" => {
                    self.advance()?; // quasiquote
                    self.push_frame(
                        ParseFrame::QuoteFinish {
                            span: start,
                            is_paren: true,
                            is_quasiquote: true,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartDatum {
                        qq: QqState::QUASIQUOTE,
                        allow_splice: false,
                    });
                }
                "unquote" => {
                    return Err(self.parse_err(
                        "src.syntax",
                        start,
                        "'unquote' is only allowed inside quasiquote",
                    ));
                }
                "unquote_splicing" => {
                    return Err(self.parse_err(
                        "src.syntax",
                        start,
                        "'unquote_splicing' is only allowed inside quasiquote",
                    ));
                }
                "tuple" => {
                    self.advance()?; // tuple
                    if self.peek().kind == WorkTokenKind::RParen {
                        return Err(self.parse_err(
                            "src.syntax",
                            start,
                            "tuple requires at least 2 elements",
                        ));
                    }
                    self.push_frame(
                        ParseFrame::Tuple {
                            start,
                            items: RawVec::new(),
                            max_child: 0,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartExpr);
                }
                "field" => {
                    self.advance()?; // field
                    self.push_frame(ParseFrame::FieldTarget { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "index" => {
                    self.advance()?; // index
                    self.push_frame(ParseFrame::IndexTarget { start }, start)?;
                    return Ok(NextStep::StartExpr);
                }
                "some" => {
                    self.advance()?; // some
                    self.push_frame(
                        ParseFrame::BuiltinWrap {
                            span: start,
                            kind: WrapKind::Some,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartExpr);
                }
                "ok" => {
                    self.advance()?; // ok
                    self.push_frame(
                        ParseFrame::BuiltinWrap {
                            span: start,
                            kind: WrapKind::Ok,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartExpr);
                }
                "err" => {
                    self.advance()?; // err
                    self.push_frame(
                        ParseFrame::BuiltinWrap {
                            span: start,
                            kind: WrapKind::Err,
                        },
                        start,
                    )?;
                    return Ok(NextStep::StartExpr);
                }
                "variant" => {
                    self.advance()?; // variant
                    let (first, _) = self.expect_ident("type name")?;
                    let (module, type_name) = if self.peek().kind == WorkTokenKind::Dot {
                        self.advance()?;
                        let (tn, _) = self.expect_ident("type name after '.'")?;
                        (Some(first), tn)
                    } else {
                        (None, first)
                    };
                    let (variant, _) = self.expect_ident("variant name")?;
                    if self.peek().kind == WorkTokenKind::RParen {
                        self.advance()?;
                        let v = self.alloc_box(
                            VariantExpr {
                                module,
                                type_name,
                                variant,
                                data: None,
                            },
                            start,
                        )?;
                        return Ok(NextStep::HaveExpr(
                            Expr::new(start, ExprKind::Variant(v)),
                            1,
                        ));
                    }
                    let vf = self.alloc_box(
                        VariantDataFrame {
                            span: start,
                            module,
                            type_name,
                            variant,
                        },
                        start,
                    )?;
                    self.push_frame(ParseFrame::VariantData(vf), start)?;
                    return Ok(NextStep::StartExpr);
                }
                "struct" => {
                    self.advance()?; // struct
                    let (first, _) = self.expect_ident("struct name")?;
                    let (module, name) = if self.peek().kind == WorkTokenKind::Dot {
                        self.advance()?;
                        let (sn, _) = self.expect_ident("struct name after '.'")?;
                        (Some(first), sn)
                    } else {
                        (None, first)
                    };
                    if self.peek().kind == WorkTokenKind::RParen {
                        self.advance()?;
                        let s = self.alloc_box(
                            StructExpr {
                                module,
                                name,
                                fields: RawVec::new(),
                            },
                            start,
                        )?;
                        return Ok(NextStep::HaveExpr(Expr::new(start, ExprKind::Struct(s)), 1));
                    }
                    self.expect(WorkTokenKind::LParen, "'('")?;
                    let (key, _) = self.expect_ident("field name")?;
                    let sf = self.alloc_box(
                        StructFieldFrame {
                            brace_start: start,
                            span: start,
                            module,
                            name,
                            fields: RawVec::new(),
                            key,
                            max_child: 0,
                            sexp: true,
                        },
                        start,
                    )?;
                    self.push_frame(ParseFrame::StructField(sf), start)?;
                    return Ok(NextStep::StartExpr);
                }
                _ => {}
            }
        }

        self.push_frame(ParseFrame::ParenFirst { start }, start)?;
        Ok(NextStep::StartExpr)
    }

    pub(super) fn start_nonempty_body(
        &mut self,
        start: Span,
        max_child: usize,
        target: BodyTarget,
    ) -> Result<NextStep, ErrRecorded> {
        if self.peek().kind == WorkTokenKind::RParen {
            return Err(self.parse_err("expr.body", start, "body cannot be empty"));
        }
        let bf = self.alloc_box(
            BodyFrame {
                start,
                body: RawVec::new(),
                max_child,
                target,
            },
            start,
        )?;
        self.push_frame(ParseFrame::Body(bf), start)?;
        Ok(NextStep::StartExpr)
    }

    pub(super) fn finish_body(
        &mut self,
        start: Span,
        body: RawVec<Expr>,
        target: BodyTarget,
    ) -> Result<Expr, ErrRecorded> {
        let kind = match target {
            BodyTarget::Defn {
                name,
                params,
                ret_ty,
            } => ExprKind::Defn(self.alloc_box(
                DefnExpr {
                    name,
                    params,
                    ret_ty,
                    body,
                },
                start,
            )?),
            BodyTarget::Fn { params, ret_ty } => ExprKind::Fn(self.alloc_box(
                FnExpr {
                    params,
                    ret_ty,
                    body,
                },
                start,
            )?),
            BodyTarget::Let { bindings } => {
                ExprKind::Let(self.alloc_box(LetExpr { bindings, body }, start)?)
            }
            BodyTarget::When { cond } => ExprKind::When { cond, body },
        };
        Ok(Expr::new(start, kind))
    }

    pub(super) fn start_next_match_arm(
        &mut self,
        start: Span,
        scrutinee: WorkBox<Expr>,
        arms: RawVec<MatchArm>,
        max_child: usize,
    ) -> Result<NextStep, ErrRecorded> {
        if self.peek().kind == WorkTokenKind::RParen {
            self.advance()?;
            return Ok(NextStep::HaveExpr(
                Expr::new(start, ExprKind::Match { scrutinee, arms }),
                1 + max_child,
            ));
        }
        if self.at_eof() {
            return Err(self.parse_err("src.syntax", start, "unterminated match"));
        }
        let arm_start = self.expect(WorkTokenKind::LParen, "match arm '('")?;
        let pattern = self.parse_pattern()?;
        if self.peek().kind == WorkTokenKind::RParen {
            return Err(self.parse_err("expr.body", arm_start, "body cannot be empty"));
        }
        let mf = self.alloc_box(
            MatchArmFrame {
                start,
                scrutinee,
                arms,
                arm_start,
                pattern,
                body: RawVec::new(),
                max_child,
            },
            arm_start,
        )?;
        self.push_frame(ParseFrame::MatchArmBody(mf), arm_start)?;
        Ok(NextStep::StartExpr)
    }

    fn parse_import(&mut self, start: Span) -> Result<Expr, ErrRecorded> {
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
                    if crate::lexer::is_keyword(name.as_str()) {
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
