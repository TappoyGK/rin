use crate::ast::{
    Datum, DatumKind, Expr, ExprKind, Param, SchemaBody, TypeExpr, TypeExprKind, children,
};
use crate::lexer::{Token, TokenKind};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub(super) enum Style {
    Call,
    Body(usize),
    If,
    Data,
    Fields,
    Bindings,
    Params,
    Arm,
    Root,
}
pub(super) struct Plan {
    pub style: Style,
    pub parts: Vec<Range<usize>>,
}
pub(super) struct Syntax<'a> {
    pub tokens: &'a [(Token, Range<usize>)],
    pub ends: Vec<usize>,
    positions: BTreeMap<(usize, usize), usize>,
    pub plans: BTreeMap<usize, Plan>,
}
impl<'a> Syntax<'a> {
    pub fn new(tokens: &'a [(Token, Range<usize>)], exprs: &[Expr]) -> Self {
        let mut ends = vec![0; tokens.len()];
        let mut stack = Vec::new();
        for (i, (token, _)) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => stack.push(i),
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    ends[stack.pop().unwrap()] = i + 1;
                }
                _ => {}
            }
        }
        let positions = tokens
            .iter()
            .enumerate()
            .map(|(i, (t, _))| ((t.span.line, t.span.col), i))
            .collect();
        let mut this = Self {
            tokens,
            ends,
            positions,
            plans: BTreeMap::new(),
        };
        let root = Plan {
            style: Style::Root,
            parts: exprs.iter().map(|e| this.range(e)).collect(),
        };
        this.plans.insert(tokens.len(), root);
        let mut work: Vec<_> = exprs.iter().collect();
        while let Some(expr) = work.pop() {
            this.plan(expr);
            if !matches!(expr.kind, ExprKind::Template(_)) {
                children(expr, &mut work);
            }
        }
        this
    }
    fn start(&self, e: &Expr) -> usize {
        self.positions[&(e.span.line, e.span.col)]
    }
    fn end(&self, e: &Expr) -> usize {
        let start = self.start(e);
        if self.ends[start] != 0 {
            return self.ends[start];
        }
        match &e.kind {
            ExprKind::Field { target, .. } => self.end(target) + 2,
            ExprKind::Index { target, .. } => self.ends[self.end(target)],
            ExprKind::Struct(s) => {
                self.ends[if s.module.is_some() {
                    start + 3
                } else {
                    start + 1
                }]
            }
            ExprKind::Some(_) | ExprKind::Ok(_) | ExprKind::Err(_) => self.ends[start + 1],
            ExprKind::Variant(v) => {
                let base = if v.module.is_some() {
                    start + 5
                } else {
                    start + 3
                };
                if v.data.is_some() {
                    self.ends[base]
                } else {
                    base
                }
            }
            ExprKind::Quote(_) | ExprKind::Quasiquote(_) => self.datum_token_end(start),
            _ => start + 1,
        }
    }
    fn datum_token_end(&self, mut pos: usize) -> usize {
        while pos < self.tokens.len()
            && matches!(
                self.tokens[pos].0.kind,
                TokenKind::Quote
                    | TokenKind::Quasiquote
                    | TokenKind::Unquote
                    | TokenKind::UnquoteSplicing
            )
        {
            pos += 1;
        }
        if pos >= self.tokens.len() {
            return pos;
        }
        let mut end = if self.ends[pos] != 0 {
            self.ends[pos]
        } else if let TokenKind::Ident(name) = &self.tokens[pos].0.kind {
            let is_upper = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            if (matches!(name.as_str(), "some" | "ok" | "err")
                && self
                    .tokens
                    .get(pos + 1)
                    .is_some_and(|(t, _)| t.kind == TokenKind::LParen && t.attached))
                || (is_upper
                    && self
                        .tokens
                        .get(pos + 1)
                        .is_some_and(|(t, _)| t.kind == TokenKind::LBrace))
            {
                self.ends[pos + 1]
            } else if is_upper
                && self
                    .tokens
                    .get(pos + 1)
                    .is_some_and(|(t, _)| t.kind == TokenKind::Dot)
            {
                if self
                    .tokens
                    .get(pos + 3)
                    .is_some_and(|(t, _)| t.kind == TokenKind::LParen && t.attached)
                {
                    self.ends[pos + 3]
                } else {
                    pos + 3
                }
            } else if !is_upper
                && self
                    .tokens
                    .get(pos + 1)
                    .is_some_and(|(t, _)| t.kind == TokenKind::Dot)
                && matches!(
                    self.tokens.get(pos + 2).map(|(t, _)| &t.kind),
                    Some(TokenKind::Ident(tn)) if tn.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                )
            {
                if self
                    .tokens
                    .get(pos + 3)
                    .is_some_and(|(t, _)| t.kind == TokenKind::LBrace)
                {
                    self.ends[pos + 3]
                } else if self
                    .tokens
                    .get(pos + 3)
                    .is_some_and(|(t, _)| t.kind == TokenKind::Dot)
                {
                    if self
                        .tokens
                        .get(pos + 5)
                        .is_some_and(|(t, _)| t.kind == TokenKind::LParen && t.attached)
                    {
                        self.ends[pos + 5]
                    } else {
                        pos + 5
                    }
                } else {
                    pos + 1
                }
            } else {
                pos + 1
            }
        } else {
            pos + 1
        };
        while end < self.tokens.len() {
            let tok = &self.tokens[end].0;
            if tok.kind == TokenKind::Dot {
                end += 2;
            } else if tok.kind == TokenKind::LBracket && tok.attached {
                end = self.ends[end];
            } else {
                break;
            }
        }
        end
    }
    fn range(&self, e: &Expr) -> Range<usize> {
        self.start(e)..self.end(e)
    }
    fn add(&mut self, start: usize, style: Style, parts: Vec<Range<usize>>) {
        self.plans.insert(start, Plan { style, parts });
    }
    fn fields(&mut self, start: usize, fields: &[(crate::mem::RawStr, Expr)]) {
        self.add(
            start,
            Style::Fields,
            fields
                .iter()
                .map(|(_, e)| self.start(e) - 2..self.end(e))
                .collect(),
        );
    }
    fn plan(&mut self, e: &Expr) {
        let start = self.start(e);
        match &e.kind {
            ExprKind::List(xs) => self.add(
                start,
                Style::Data,
                xs.as_slice().iter().map(|e| self.range(e)).collect(),
            ),
            ExprKind::Tuple(xs) => self.add(
                start,
                Style::Call,
                xs.as_slice().iter().map(|e| self.range(e)).collect(),
            ),
            ExprKind::Call { callee, args } => {
                let style = if matches!(&callee.kind, ExprKind::Ident(n) if n.as_str() == "deftest")
                {
                    Style::Body(2)
                } else {
                    Style::Call
                };
                self.add(
                    start,
                    style,
                    std::iter::once(callee.as_ref())
                        .chain(args.as_slice())
                        .map(|e| self.range(e))
                        .collect(),
                );
            }
            ExprKind::Def(d) => self.add(start, Style::Call, vec![self.range(&d.value)]),
            ExprKind::DefSchema(ds) => {
                self.add(start, Style::Body(2), vec![]);
                if matches!(
                    ds.body,
                    SchemaBody::Struct { .. } | SchemaBody::Variant { .. }
                ) && self
                    .tokens
                    .get(start + 3)
                    .is_some_and(|(t, _)| t.kind == TokenKind::LParen)
                {
                    self.add(start + 3, Style::Body(2), vec![]);
                }
            }
            ExprKind::Defn(d) => {
                self.add(start + 3, Style::Params, vec![]);
                let head = if d.ret_ty.is_some() { 5 } else { 3 };
                self.add(
                    start,
                    Style::Body(head),
                    d.body.as_slice().iter().map(|e| self.range(e)).collect(),
                );
            }
            ExprKind::Fn(f) => {
                self.add(start + 2, Style::Params, vec![]);
                let head = if f.ret_ty.is_some() { 4 } else { 2 };
                self.add(
                    start,
                    Style::Body(head),
                    f.body.as_slice().iter().map(|e| self.range(e)).collect(),
                );
            }
            ExprKind::Let(l) => {
                self.add(
                    start + 2,
                    Style::Bindings,
                    l.bindings
                        .as_slice()
                        .iter()
                        .map(|(_, e)| self.start(e) - 1..self.end(e))
                        .collect(),
                );
                self.add(
                    start,
                    Style::Body(2),
                    l.body.as_slice().iter().map(|e| self.range(e)).collect(),
                );
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => self.add(
                start,
                Style::If,
                [cond.as_ref(), then_branch.as_ref(), else_branch.as_ref()]
                    .iter()
                    .map(|e| self.range(e))
                    .collect(),
            ),
            ExprKind::When { cond, body } => self.add(
                start,
                Style::Body(2),
                std::iter::once(cond.as_ref())
                    .chain(body.as_slice())
                    .map(|e| self.range(e))
                    .collect(),
            ),
            ExprKind::Match { scrutinee, arms } => {
                let arms = arms.as_slice();
                let parts = std::iter::once(self.range(scrutinee))
                    .chain(arms.iter().map(|a| {
                        let i = self.positions[&(a.span.line, a.span.col)];
                        i..self.ends[i]
                    }))
                    .collect();
                self.add(start, Style::Body(2), parts);
                for arm in arms {
                    let i = self.positions[&(arm.span.line, arm.span.col)];
                    let body = arm.body.as_slice();
                    let mut parts = Vec::with_capacity(body.len() + 1);
                    parts.push(i + 1..self.start(&body[0]));
                    parts.extend(body.iter().map(|e| self.range(e)));
                    self.add(i, Style::Arm, parts);
                }
            }
            ExprKind::Struct(s) if self.tokens[start].0.kind != TokenKind::LParen => {
                let brace = if s.module.is_some() {
                    start + 3
                } else {
                    start + 1
                };
                self.fields(brace, s.fields.as_slice())
            }
            ExprKind::With { target, fields } => {
                let brace = self.end(target);
                if self
                    .tokens
                    .get(brace)
                    .is_some_and(|(t, _)| t.kind == TokenKind::LBrace)
                {
                    self.fields(brace, fields.as_slice());
                    self.add(
                        start,
                        Style::Call,
                        vec![self.range(target), brace..self.ends[brace]],
                    );
                } else {
                    self.add(start, Style::Call, vec![self.range(target)]);
                }
            }
            ExprKind::Some(x) | ExprKind::Ok(x) | ExprKind::Err(x) => {
                let paren = if self.tokens[start].0.kind == TokenKind::LParen {
                    start
                } else {
                    start + 1
                };
                self.add(paren, Style::Call, vec![self.range(x)])
            }
            ExprKind::Variant(v)
                if v.data.is_some() && self.tokens[start].0.kind != TokenKind::LParen =>
            {
                let paren = if v.module.is_some() {
                    start + 5
                } else {
                    start + 3
                };
                self.add(
                    paren,
                    Style::Call,
                    vec![self.range(v.data.as_ref().unwrap())],
                )
            }
            ExprKind::Index { target, index } if self.tokens[start].0.kind != TokenKind::LParen => {
                self.add(self.end(target), Style::Call, vec![self.range(index)])
            }
            _ => {}
        }
    }
}

/// 位置を除いた構造を、再帰せず比較する。浮動小数点はNaNと負のゼロも保持する。
pub(super) fn equivalent(a: &[Expr], b: &[Expr]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut work: Vec<_> = a.iter().zip(b).collect();
    let mut left = Vec::new();
    let mut right = Vec::new();
    while let Some((a, b)) = work.pop() {
        if std::mem::discriminant(&a.kind) != std::mem::discriminant(&b.kind) {
            return false;
        }
        let equal = match (&a.kind, &b.kind) {
            (ExprKind::Int(a), ExprKind::Int(b)) => a == b,
            (ExprKind::Float(a), ExprKind::Float(b)) => a.to_bits() == b.to_bits(),
            (ExprKind::Bool(a), ExprKind::Bool(b)) => a == b,
            (ExprKind::Char(a), ExprKind::Char(b)) => a == b,
            (ExprKind::Str(a), ExprKind::Str(b)) | (ExprKind::Ident(a), ExprKind::Ident(b)) => {
                a == b
            }
            (ExprKind::Struct(a), ExprKind::Struct(b)) => {
                a.module == b.module
                    && a.name == b.name
                    && a.fields.as_slice().iter().map(|(n, _)| n).eq(b
                        .fields
                        .as_slice()
                        .iter()
                        .map(|(n, _)| n))
            }
            (ExprKind::With { fields: a, .. }, ExprKind::With { fields: b, .. }) => a
                .as_slice()
                .iter()
                .map(|(n, _)| n)
                .eq(b.as_slice().iter().map(|(n, _)| n)),
            (ExprKind::Variant(a), ExprKind::Variant(b)) => {
                a.module == b.module && a.type_name == b.type_name && a.variant == b.variant
            }
            (ExprKind::Field { field: a, .. }, ExprKind::Field { field: b, .. }) => a == b,
            (ExprKind::Def(a), ExprKind::Def(b)) => {
                a.name == b.name && opt_type_equivalent(a.ty.as_deref(), b.ty.as_deref())
            }
            (ExprKind::DefSchema(a), ExprKind::DefSchema(b)) => {
                a.name == b.name && schema_body_equivalent(&a.body, &b.body)
            }
            (ExprKind::Import(a), ExprKind::Import(b)) => {
                let (a, b) = (a.as_ref(), b.as_ref());
                a.path == b.path
                    && match (a.kind, b.kind) {
                        (
                            crate::ast::ImportKind::Tail { alias: x },
                            crate::ast::ImportKind::Tail { alias: y },
                        ) => x == y,
                        (
                            crate::ast::ImportKind::Alias { alias: x, .. },
                            crate::ast::ImportKind::Alias { alias: y, .. },
                        ) => x == y,
                        (crate::ast::ImportKind::Names(xs), crate::ast::ImportKind::Names(ys)) => {
                            xs.len() == ys.len()
                                && xs
                                    .as_slice()
                                    .iter()
                                    .zip(ys.as_slice().iter())
                                    .all(|(x, y)| x.name == y.name)
                        }
                        (crate::ast::ImportKind::Glob, crate::ast::ImportKind::Glob) => true,
                        _ => false,
                    }
            }
            (ExprKind::Export { names: a }, ExprKind::Export { names: b }) => {
                a.as_slice() == b.as_slice()
            }
            (ExprKind::Defn(a), ExprKind::Defn(b)) => {
                a.name == b.name
                    && params_equivalent(a.params.as_slice(), b.params.as_slice())
                    && opt_type_equivalent(a.ret_ty.as_deref(), b.ret_ty.as_deref())
            }
            (ExprKind::Fn(a), ExprKind::Fn(b)) => {
                params_equivalent(a.params.as_slice(), b.params.as_slice())
                    && opt_type_equivalent(a.ret_ty.as_deref(), b.ret_ty.as_deref())
            }
            (ExprKind::Let(a), ExprKind::Let(b)) => a
                .bindings
                .as_slice()
                .iter()
                .map(|(n, _)| n)
                .eq(b.bindings.as_slice().iter().map(|(n, _)| n)),
            (ExprKind::Match { arms: a, .. }, ExprKind::Match { arms: b, .. }) => {
                let a = a.as_slice();
                let b = b.as_slice();
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(a, b)| a.pattern == b.pattern && a.body.len() == b.body.len())
            }
            (ExprKind::Quote(a), ExprKind::Quote(b))
            | (ExprKind::Quasiquote(a), ExprKind::Quasiquote(b)) => {
                datum_equivalent(a.as_ref(), b.as_ref())
            }
            _ => true,
        };
        if !equal {
            return false;
        }
        left.clear();
        right.clear();
        children(a, &mut left);
        children(b, &mut right);
        if left.len() != right.len() {
            return false;
        }
        work.extend(left.iter().copied().zip(right.iter().copied()));
    }
    true
}

fn opt_type_equivalent(a: Option<&TypeExpr>, b: Option<&TypeExpr>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => type_expr_equivalent(a, b),
        _ => false,
    }
}

fn params_equivalent(a: &[Param], b: &[Param]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.name == y.name && opt_type_equivalent(x.ty.as_deref(), y.ty.as_deref()))
}

fn schema_body_equivalent(a: &SchemaBody, b: &SchemaBody) -> bool {
    match (a, b) {
        (
            SchemaBody::Struct {
                open: oa,
                type_name: na,
                fields: fa,
            },
            SchemaBody::Struct {
                open: ob,
                type_name: nb,
                fields: fb,
            },
        ) => {
            oa == ob
                && na == nb
                && fa.len() == fb.len()
                && fa
                    .as_slice()
                    .iter()
                    .zip(fb.as_slice())
                    .all(|((ka, ta), (kb, tb))| ka == kb && type_expr_equivalent(ta, tb))
        }
        (
            SchemaBody::Variant {
                type_name: na,
                cases: ca,
            },
            SchemaBody::Variant {
                type_name: nb,
                cases: cb,
            },
        ) => {
            na == nb
                && ca.len() == cb.len()
                && ca.as_slice().iter().zip(cb.as_slice()).all(|(x, y)| {
                    x.name == y.name
                        && opt_type_equivalent(x.payload.as_deref(), y.payload.as_deref())
                })
        }
        (
            SchemaBody::CloneOf {
                module: ma,
                name: na,
            },
            SchemaBody::CloneOf {
                module: mb,
                name: nb,
            },
        ) => ma == mb && na == nb,
        _ => false,
    }
}

fn type_expr_equivalent(a: &TypeExpr, b: &TypeExpr) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        if std::mem::discriminant(&a.kind) != std::mem::discriminant(&b.kind) {
            return false;
        }
        match (&a.kind, &b.kind) {
            (TypeExprKind::List(x), TypeExprKind::List(y))
            | (TypeExprKind::Array(x), TypeExprKind::Array(y))
            | (TypeExprKind::Option(x), TypeExprKind::Option(y)) => {
                stack.push((x.as_ref(), y.as_ref()));
            }
            (
                TypeExprKind::Result { ok: oa, err: ea },
                TypeExprKind::Result { ok: ob, err: eb },
            ) => {
                stack.push((oa.as_ref(), ob.as_ref()));
                stack.push((ea.as_ref(), eb.as_ref()));
            }
            (TypeExprKind::Tuple(xs), TypeExprKind::Tuple(ys)) => {
                let xs = xs.as_slice();
                let ys = ys.as_slice();
                if xs.len() != ys.len() {
                    return false;
                }
                stack.extend(xs.iter().zip(ys.iter()));
            }
            (
                TypeExprKind::Fn {
                    params: pa,
                    ret: ra,
                },
                TypeExprKind::Fn {
                    params: pb,
                    ret: rb,
                },
            ) => {
                let pa = pa.as_slice();
                let pb = pb.as_slice();
                if pa.len() != pb.len() {
                    return false;
                }
                stack.extend(pa.iter().zip(pb.iter()));
                stack.push((ra.as_ref(), rb.as_ref()));
            }
            (
                TypeExprKind::Named {
                    module: ma,
                    name: na,
                },
                TypeExprKind::Named {
                    module: mb,
                    name: nb,
                },
            ) if ma != mb || na != nb => return false,
            _ => {}
        }
    }
    true
}

fn datum_equivalent(a: &Datum, b: &Datum) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        if std::mem::discriminant(&a.kind) != std::mem::discriminant(&b.kind) {
            return false;
        }
        match (&a.kind, &b.kind) {
            (DatumKind::Int(x), DatumKind::Int(y)) if x != y => return false,
            (DatumKind::Float(x), DatumKind::Float(y)) if x.to_bits() != y.to_bits() => {
                return false;
            }
            (DatumKind::Bool(x), DatumKind::Bool(y)) if x != y => return false,
            (DatumKind::Char(x), DatumKind::Char(y)) if x != y => return false,
            (DatumKind::Str(x), DatumKind::Str(y)) | (DatumKind::Ident(x), DatumKind::Ident(y))
                if x != y =>
            {
                return false;
            }
            (DatumKind::List(xs), DatumKind::List(ys)) => {
                let xs = xs.as_slice();
                let ys = ys.as_slice();
                if xs.len() != ys.len() {
                    return false;
                }
                stack.extend(xs.iter().zip(ys.iter()));
            }
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::equivalent;
    use crate::parser::parse_tests;

    #[test]
    fn preservation_check_rejects_semantic_changes() {
        for (before, after) in [
            ("1", "2"),
            ("0.0", "-0.0"),
            ("[1 2]", "(tuple 1 2)"),
            ("(f 1 2)", "(f 2 1)"),
            ("(def x 1)", "(def y 1)"),
            ("(fn (x) x)", "(fn (y) x)"),
            ("(let (x 1) x)", "(let (y 1) x)"),
            ("Foo {x: 1}", "Foo {y: 1}"),
            ("Foo {x: 1}", "Bar {x: 1}"),
            ("Kind.A(1)", "Kind.B(1)"),
            ("x.a", "x.b"),
            ("(export x)", "(export y)"),
            ("(match x (some(a) a) (_ 0))", "(match x (some(b) a) (_ 0))"),
            ("(match x (1 2 3) (_ 4))", "(match x (1 2) (_ 3 4))"),
            ("(def x i64 1)", "(def x f64 1)"),
            ("(def x i64 1)", "(def x 1)"),
            ("(defn f ((x i64)) -> i64 x)", "(defn f ((x f64)) -> i64 x)"),
            ("(defn f ((x i64)) -> i64 x)", "(defn f ((x i64)) -> f64 x)"),
            ("(fn ((x i64)) -> i64 x)", "(fn (x) x)"),
            (
                "(defschema P (struct P (x i64)))",
                "(defschema P (open_struct P (x i64)))",
            ),
            (
                "(defschema P (struct P (x i64)))",
                "(defschema P (struct P (x f64)))",
            ),
            (
                "(defschema E (variant E (A) (B i64)))",
                "(defschema E (variant E (A) (B text)))",
            ),
            ("(defschema A B)", "(defschema A C)"),
            ("(match d (i64(n) n) (_ 0))", "(match d (f64(n) n) (_ 0))"),
        ] {
            assert!(
                !equivalent(
                    parse_tests(before).unwrap().exprs(),
                    parse_tests(after).unwrap().exprs()
                ),
                "{before} -> {after}"
            );
        }
        assert!(equivalent(
            parse_tests("[nan 1]").unwrap().exprs(),
            parse_tests("\n[ nan\n 1 ]\n").unwrap().exprs()
        ));
    }
}
