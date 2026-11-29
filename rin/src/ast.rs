//! 作業領域 (`WorkArena`) 上に構築する抽象構文木（AST）とパターン表現を定義する。
//!
//! すべてのノードは作業領域の巻き戻しで一括解放されるため、`Copy` かつ `Drop` 不要となる。

use crate::error::Span;
use crate::mem::{RawStr, RawVec, WorkBox};

#[derive(Debug, Clone, Copy)]
pub struct Expr {
    pub span: Span,
    pub kind: ExprKind,
}

impl Expr {
    pub fn new(span: Span, kind: ExprKind) -> Self {
        Self { span, kind }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StructExpr {
    pub module: Option<RawStr>,
    pub name: RawStr,
    pub fields: RawVec<(RawStr, Expr)>,
}

#[derive(Debug, Clone, Copy)]
pub struct VariantExpr {
    pub module: Option<RawStr>,
    pub type_name: RawStr,
    pub variant: RawStr,
    pub data: Option<WorkBox<Expr>>,
}

// 型 AST フィールドは STEP 2 の型検査器から参照する（--no-default-features では fmt が無効なため dead_code を抑制）。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct TypeExpr {
    pub span: Span,
    pub kind: TypeExprKind,
}

impl TypeExpr {
    pub fn new(span: Span, kind: TypeExprKind) -> Self {
        Self { span, kind }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum TypeExprKind {
    Void,
    I64,
    F64,
    Bool,
    Char,
    Text,
    Ident,
    Datum,
    List(WorkBox<TypeExpr>),
    Array(WorkBox<TypeExpr>),
    Option(WorkBox<TypeExpr>),
    Result {
        ok: WorkBox<TypeExpr>,
        err: WorkBox<TypeExpr>,
    },
    Tuple(RawVec<TypeExpr>),
    Fn {
        params: RawVec<TypeExpr>,
        ret: WorkBox<TypeExpr>,
    },
    Named {
        module: Option<RawStr>,
        name: RawStr,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct VariantCaseDef {
    pub span: Span,
    pub name: RawStr,
    pub payload: Option<WorkBox<TypeExpr>>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum SchemaBody {
    Struct {
        open: bool,
        type_name: RawStr,
        fields: RawVec<(RawStr, TypeExpr)>,
    },
    Variant {
        type_name: RawStr,
        cases: RawVec<VariantCaseDef>,
    },
    CloneOf {
        module: Option<RawStr>,
        name: RawStr,
    },
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct DefSchemaExpr {
    pub name: RawStr,
    pub body: SchemaBody,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Param {
    pub name: RawStr,
    pub ty: Option<WorkBox<TypeExpr>>,
}

#[derive(Debug, Clone, Copy)]
pub struct ImportName {
    pub name: RawStr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy)]
pub enum ImportKind {
    /// `(import mod_path)` — パスの末尾セグメントをモジュール別名として束縛
    Tail { alias: RawStr },
    /// `(import mod_path as alias)` — 指定別名をモジュール別名として束縛
    Alias { alias: RawStr, alias_span: Span },
    /// `(import mod_path (name ...))` — 列挙した公開シンボルを非修飾束縛（1 個以上）
    Names(RawVec<ImportName>),
    /// `(import mod_path as *)` — 全公開シンボルを非修飾束縛
    Glob,
}

#[derive(Debug, Clone, Copy)]
pub struct ImportExpr {
    pub path: RawStr,
    pub path_span: Span,
    pub kind: ImportKind,
}

#[derive(Debug, Clone, Copy)]
pub struct DefExpr {
    pub name: RawStr,
    #[allow(dead_code)]
    pub ty: Option<WorkBox<TypeExpr>>,
    pub value: WorkBox<Expr>,
}

#[derive(Debug, Clone, Copy)]
pub struct DefnExpr {
    pub name: RawStr,
    pub params: RawVec<Param>,
    #[allow(dead_code)]
    pub ret_ty: Option<WorkBox<TypeExpr>>,
    pub body: RawVec<Expr>,
}

#[derive(Debug, Clone, Copy)]
pub struct FnExpr {
    pub params: RawVec<Param>,
    #[allow(dead_code)]
    pub ret_ty: Option<WorkBox<TypeExpr>>,
    pub body: RawVec<Expr>,
}

#[derive(Debug, Clone, Copy)]
pub struct LetExpr {
    pub bindings: RawVec<(RawStr, Expr)>,
    pub body: RawVec<Expr>,
}

#[derive(Debug, Clone, Copy)]
pub struct Datum {
    pub span: Span,
    pub kind: DatumKind,
}

impl Datum {
    pub fn new(span: Span, kind: DatumKind) -> Self {
        Self { span, kind }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum DatumKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(RawStr),
    None,
    Ident(RawStr),
    List(RawVec<Datum>),
    Unquote(WorkBox<Expr>),
    UnquoteSplicing(WorkBox<Expr>),
}

#[derive(Debug, Clone, Copy)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(RawStr),
    Template(RawVec<Expr>),
    None,
    Ident(RawStr),
    Quote(WorkBox<Datum>),
    Quasiquote(WorkBox<Datum>),
    List(RawVec<Expr>),
    Tuple(RawVec<Expr>),
    Struct(WorkBox<StructExpr>),
    Variant(WorkBox<VariantExpr>),
    Some(WorkBox<Expr>),
    Ok(WorkBox<Expr>),
    Err(WorkBox<Expr>),
    Field {
        target: WorkBox<Expr>,
        field: RawStr,
    },
    Index {
        target: WorkBox<Expr>,
        index: WorkBox<Expr>,
    },
    With {
        target: WorkBox<Expr>,
        fields: RawVec<(RawStr, Expr)>,
    },
    Def(WorkBox<DefExpr>),
    DefSchema(#[allow(dead_code)] WorkBox<DefSchemaExpr>),
    Import(WorkBox<ImportExpr>),
    Export {
        names: RawVec<RawStr>,
    },
    Defn(WorkBox<DefnExpr>),
    Fn(WorkBox<FnExpr>),
    Let(WorkBox<LetExpr>),
    If {
        cond: WorkBox<Expr>,
        then_branch: WorkBox<Expr>,
        else_branch: WorkBox<Expr>,
    },
    When {
        cond: WorkBox<Expr>,
        body: RawVec<Expr>,
    },
    Match {
        scrutinee: WorkBox<Expr>,
        arms: RawVec<MatchArm>,
    },
    Call {
        callee: WorkBox<Expr>,
        args: RawVec<Expr>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct MatchArm {
    pub span: Span,
    pub pattern: Pattern,
    pub body: RawVec<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatumTypePat {
    I64,
    F64,
    Bool,
    Char,
    Text,
    Ident,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    Wildcard,
    Int(i64),
    Bool(bool),
    Char(char),
    Str(RawStr),
    Ident(RawStr),
    None,
    Some(Option<RawStr>),
    Ok(Option<RawStr>),
    Err(Option<RawStr>),
    DatumType {
        kind: DatumTypePat,
        binding: Option<RawStr>,
    },
    Variant {
        module: Option<RawStr>,
        type_name: RawStr,
        variant: RawStr,
        binding: Option<RawStr>,
    },
    Var(RawStr),
}

#[cfg(feature = "std-value")]
pub(crate) fn children<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    match &expr.kind {
        ExprKind::List(xs) | ExprKind::Tuple(xs) | ExprKind::Template(xs) => {
            out.extend(xs.as_slice())
        }
        ExprKind::Fn(f) => out.extend(f.body.as_slice()),
        ExprKind::Defn(d) => out.extend(d.body.as_slice()),
        ExprKind::Struct(s) => out.extend(s.fields.as_slice().iter().map(|(_, e)| e)),
        ExprKind::Def(d) => out.push(d.value.as_ref()),
        ExprKind::Some(x)
        | ExprKind::Ok(x)
        | ExprKind::Err(x)
        | ExprKind::Field { target: x, .. } => out.push(x.as_ref()),
        ExprKind::Variant(v) => {
            if let Some(d) = &v.data {
                out.push(d.as_ref());
            }
        }
        ExprKind::Index { target, index } => out.extend([target.as_ref(), index.as_ref()]),
        ExprKind::With { target, fields } => {
            out.push(target.as_ref());
            out.extend(fields.as_slice().iter().map(|(_, e)| e));
        }
        ExprKind::Let(l) => {
            out.extend(l.bindings.as_slice().iter().map(|(_, e)| e));
            out.extend(l.body.as_slice());
        }
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => out.extend([cond.as_ref(), then_branch.as_ref(), else_branch.as_ref()]),
        ExprKind::When { cond, body } => {
            out.push(cond.as_ref());
            out.extend(body.as_slice());
        }
        ExprKind::Match { scrutinee, arms } => {
            out.push(scrutinee.as_ref());
            for arm in arms.as_slice() {
                out.extend(arm.body.as_slice());
            }
        }
        ExprKind::Call { callee, args } => {
            out.push(callee.as_ref());
            out.extend(args.as_slice());
        }
        ExprKind::Quote(datum) | ExprKind::Quasiquote(datum) => {
            let mut stack = vec![datum.as_ref()];
            while let Some(d) = stack.pop() {
                match &d.kind {
                    DatumKind::List(items) => {
                        for item in items.as_slice().iter().rev() {
                            stack.push(item);
                        }
                    }
                    DatumKind::Unquote(e) | DatumKind::UnquoteSplicing(e) => {
                        out.push(e.as_ref());
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
