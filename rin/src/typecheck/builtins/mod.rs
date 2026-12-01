//! 組み込み関数（55 種）の型検査と高階関数・第一級組み込み参照の単一化。

use crate::ast::{Expr, ExprKind};
use crate::bytecode::BuiltinId;
use crate::error::{ErrRecorded, ErrorKind, Span};
use crate::mem::RawVec;

mod first_class;

use super::checker::TypeChecker;
use super::types::{TY_DATUM, TY_TEXT};
use super::work_types::{
    WTY_BOOL, WTY_CHAR, WTY_DATUM, WTY_F64, WTY_I64, WTY_IDENT, WTY_TEXT, WTY_VOID, WorkTypeId,
    WorkTypeNode, oom,
};

impl<'a> TypeChecker<'_, 'a> {
    /// 組み込み関数の直接呼び出しを型検査する。
    pub(in crate::typecheck) fn check_builtin_call(
        &mut self,
        b: BuiltinId,
        args: &[Expr],
        expected: Option<WorkTypeId>,
        span: Span,
    ) -> Result<WorkTypeId, ErrRecorded> {
        self.wpool.tick(self.core, span)?;
        match b {
            // ── 算術演算 (`op.arith`) ───────────────────────────────
            BuiltinId::Add | BuiltinId::Mul => {
                if args.len() < 2 {
                    return Err(self.type_err(
                        "op.arith",
                        span,
                        "arithmetic operator requires at least 2 arguments",
                    ));
                }
                let op_name = b.name();
                let mut pending = RawVec::<&Expr>::new();
                for arg in args.iter().rev() {
                    if pending.push_work(self.work, self.core, arg).is_none() {
                        return Err(oom(self.core, arg.span));
                    }
                }
                let mut common_ty: Option<WorkTypeId> = None;
                let mut first_span = span;
                while let Some(arg) = pending.pop() {
                    if let ExprKind::Call { callee, args: sub } = &arg.kind
                        && let ExprKind::Ident(cn) = callee.as_ref().kind
                        && cn.as_str() == op_name
                        && sub.len() >= 2
                    {
                        self.wpool.tick(self.core, arg.span)?;
                        for sa in sub.as_slice().iter().rev() {
                            if pending.push_work(self.work, self.core, sa).is_none() {
                                return Err(oom(self.core, sa.span));
                            }
                        }
                        continue;
                    }
                    let ti = self.check_expr(arg, common_ty.or(expected))?;
                    match common_ty {
                        None => {
                            common_ty = Some(ti);
                            first_span = arg.span;
                        }
                        Some(t0) => {
                            self.wpool.unify(
                                ti, t0, self.env, self.work, self.core, arg.span, "op.arith",
                            )?;
                        }
                    }
                }
                let res = common_ty.unwrap();
                self.require_numeric(res, first_span, "op.arith")?;
                Ok(res)
            }
            BuiltinId::Sub => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.type_err("op.arith", span, "'-' takes 1 or 2 arguments"));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                if args.len() == 2 {
                    let t1 = self.check_expr(&args[1], Some(t0))?;
                    self.wpool.unify(
                        t1,
                        t0,
                        self.env,
                        self.work,
                        self.core,
                        args[1].span,
                        "op.arith",
                    )?;
                }
                self.require_numeric(t0, args[0].span, "op.arith")?;
                Ok(t0)
            }
            BuiltinId::Div | BuiltinId::Rem => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "op.arith",
                        span,
                        "division/remainder requires 2 arguments",
                    ));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                let t1 = self.check_expr(&args[1], Some(t0))?;
                self.wpool.unify(
                    t1,
                    t0,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "op.arith",
                )?;
                self.require_numeric(t0, args[0].span, "op.arith")?;
                Ok(t0)
            }

            // ── テストアサーション (`test.assert`) ──────────────────
            BuiltinId::TestAssert => {
                if args.len() != 1 {
                    return Err(self.type_err("test.assert", span, "'assert' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_BOOL))?;
                self.wpool.unify(
                    t0,
                    WTY_BOOL,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "test.assert",
                )?;
                Ok(WTY_VOID)
            }
            BuiltinId::TestAssertEq => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "test.assert",
                        span,
                        "'assert_eq' takes 2 arguments",
                    ));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let r0 = self.wpool.resolve(t0, self.core, args[0].span)?;
                if matches!(self.wpool.get(r0), WorkTypeNode::Perm(TY_DATUM)) {
                    let _ = self.check_expr(&args[1], Some(WTY_DATUM))?;
                    return Ok(WTY_VOID);
                }
                let t1 = self.check_expr(&args[1], None)?;
                let r1 = self.wpool.resolve(t1, self.core, args[1].span)?;
                if matches!(self.wpool.get(r1), WorkTypeNode::Perm(TY_DATUM)) {
                    if matches!(args[0].kind, ExprKind::None)
                        || self
                            .wpool
                            .is_datum_compatible(r0, self.core, args[0].span)?
                    {
                        return Ok(WTY_VOID);
                    }
                    return Err(self.type_err(
                        "test.assert",
                        args[0].span,
                        "cannot compare this type with datum",
                    ));
                }
                self.wpool
                    .unify(r0, r1, self.env, self.work, self.core, span, "test.assert")?;
                Ok(WTY_VOID)
            }

            // ── 等値比較 (`op.cmp`) ─────────────────────────────────
            BuiltinId::Eq | BuiltinId::Ne => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "op.cmp",
                        span,
                        "equality operator requires 2 arguments",
                    ));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let r0 = self.wpool.resolve(t0, self.core, args[0].span)?;
                if matches!(self.wpool.get(r0), WorkTypeNode::Perm(TY_DATUM)) {
                    let _ = self.check_expr(&args[1], Some(WTY_DATUM))?;
                    return Ok(WTY_BOOL);
                }
                let t1 = self.check_expr(&args[1], None)?;
                let r1 = self.wpool.resolve(t1, self.core, args[1].span)?;
                if matches!(self.wpool.get(r1), WorkTypeNode::Perm(TY_DATUM)) {
                    if matches!(args[0].kind, ExprKind::None)
                        || self
                            .wpool
                            .is_datum_compatible(r0, self.core, args[0].span)?
                    {
                        return Ok(WTY_BOOL);
                    }
                    return Err(self.type_err(
                        "op.cmp",
                        args[0].span,
                        "cannot compare this type with datum",
                    ));
                }
                self.wpool
                    .unify(r0, r1, self.env, self.work, self.core, span, "op.cmp")?;
                Ok(WTY_BOOL)
            }

            // ── 順序比較 (`op.cmp`) ─────────────────────────────────
            BuiltinId::Lt | BuiltinId::Le | BuiltinId::Gt | BuiltinId::Ge => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "op.cmp",
                        span,
                        "ordering operator requires 2 arguments",
                    ));
                }
                let t0 = self.check_expr(&args[0], None)?;
                self.require_orderable(t0, args[0].span, "op.cmp")?;
                let t1 = self.check_expr(&args[1], Some(t0))?;
                self.wpool.unify(
                    t1,
                    t0,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "op.cmp",
                )?;
                Ok(WTY_BOOL)
            }

            // ── 論理演算 (`op.logic`) ───────────────────────────────
            BuiltinId::And | BuiltinId::Or => {
                if args.is_empty() {
                    return Err(self.type_err(
                        "op.logic",
                        span,
                        "logical operator requires at least 1 argument",
                    ));
                }
                for arg in args {
                    let ti = self.check_expr(arg, Some(WTY_BOOL))?;
                    self.wpool.unify(
                        ti, WTY_BOOL, self.env, self.work, self.core, arg.span, "op.logic",
                    )?;
                }
                Ok(WTY_BOOL)
            }
            BuiltinId::Not => {
                if args.len() != 1 {
                    return Err(self.type_err("op.logic", span, "'not' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_BOOL))?;
                self.wpool.unify(
                    t0,
                    WTY_BOOL,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "op.logic",
                )?;
                Ok(WTY_BOOL)
            }

            // ── 型変換 (`fn.convert`) ───────────────────────────────
            BuiltinId::AsF64 => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.convert", span, "'as_f64' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                self.require_numeric(t0, args[0].span, "fn.convert")?;
                Ok(WTY_F64)
            }
            BuiltinId::AsI64 => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.convert", span, "'as_i64' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                self.require_numeric(t0, args[0].span, "fn.convert")?;
                Ok(WTY_I64)
            }
            BuiltinId::IdentToText => {
                if args.len() != 1 {
                    return Err(self.type_err(
                        "fn.convert",
                        span,
                        "'ident->text' takes 1 argument",
                    ));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_IDENT))?;
                self.wpool.unify(
                    t0,
                    WTY_IDENT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.convert",
                )?;
                Ok(WTY_TEXT)
            }
            BuiltinId::TextToIdent => {
                if args.len() != 1 {
                    return Err(self.type_err(
                        "fn.convert",
                        span,
                        "'text->ident' takes 1 argument",
                    ));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.convert",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(WTY_IDENT), span)
            }

            // ── 数学関数 (`fn.math`) ────────────────────────────────
            BuiltinId::Sin
            | BuiltinId::Cos
            | BuiltinId::Sqrt
            | BuiltinId::Floor
            | BuiltinId::Ceil => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.math", span, "math function takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_F64))?;
                self.wpool.unify(
                    t0,
                    WTY_F64,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.math",
                )?;
                Ok(WTY_F64)
            }
            BuiltinId::Abs => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.abs", span, "'abs' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                self.require_numeric(t0, args[0].span, "fn.abs")?;
                Ok(t0)
            }

            // ── リスト構築・参照 (`fn.list`) ────────────────────────
            BuiltinId::List => self.check_list_elements(args, expected, span),
            BuiltinId::Len => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'len' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                match self
                    .wpool
                    .unwrap_perm(t0, self.env, self.work, self.core, args[0].span)?
                {
                    WorkTypeNode::List(_)
                    | WorkTypeNode::Array(_)
                    | WorkTypeNode::Perm(TY_TEXT) => Ok(WTY_I64),
                    _ => Err(self.type_err(
                        "fn.list",
                        args[0].span,
                        "'len' expects list, array, or text",
                    )),
                }
            }
            BuiltinId::IsEmpty => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'is_empty' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let _ = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                Ok(WTY_BOOL)
            }
            BuiltinId::Get => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'get' takes 2 arguments"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let ti = self.check_expr(&args[1], Some(WTY_I64))?;
                self.wpool.unify(
                    ti,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                let elem = match self.wpool.unwrap_perm(
                    t0,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                )? {
                    WorkTypeNode::List(e) | WorkTypeNode::Array(e) => e,
                    WorkTypeNode::Perm(TY_TEXT) => WTY_CHAR,
                    _ => {
                        return Err(self.type_err(
                            "fn.list",
                            args[0].span,
                            "'get' expects list, array, or text",
                        ));
                    }
                };
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(elem), span)
            }
            BuiltinId::Car | BuiltinId::Last => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "function takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(elem), span)
            }
            BuiltinId::Cdr | BuiltinId::Reverse | BuiltinId::Unique => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "function takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }
            BuiltinId::Cons => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'cons' takes 2 arguments"));
                }
                let exp_elem = self.expected_list_elem(expected, span)?;
                let t_list = self.check_expr(&args[1], expected)?;
                let elem = self.expect_list_elem(t_list, args[1].span, "fn.list")?;
                if let Some(ee) = exp_elem {
                    self.wpool
                        .unify(elem, ee, self.env, self.work, self.core, span, "fn.list")?;
                }
                let t_head = self.check_expr(&args[0], Some(elem))?;
                let _ = self.wpool.coerce_to_expected(
                    t_head,
                    elem,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.list",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }
            BuiltinId::Push => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'push' takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[0], expected)?;
                let elem = self.expect_list_elem(t_list, args[0].span, "fn.list")?;
                let t_item = self.check_expr(&args[1], Some(elem))?;
                let _ = self.wpool.coerce_to_expected(
                    t_item,
                    elem,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }
            BuiltinId::Append => {
                let elem = match self.expected_list_elem(expected, span)? {
                    Some(e) => e,
                    None => self.wpool.fresh_var(self.work, self.core, span)?,
                };
                let list_ty =
                    self.wpool
                        .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)?;
                for arg in args {
                    let ta = self.check_expr(arg, Some(list_ty))?;
                    let _ = self.wpool.coerce_to_expected(
                        ta, list_ty, self.env, self.work, self.core, arg.span, "fn.list",
                    )?;
                }
                Ok(list_ty)
            }
            BuiltinId::Flatten => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'flatten' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let mid = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                let inner = self.expect_list_elem(mid, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(inner), span)
            }
            BuiltinId::Slice => {
                if args.len() != 3 {
                    return Err(self.type_err("fn.list", span, "'slice' takes 3 arguments"));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                let t1 = self.check_expr(&args[1], Some(WTY_I64))?;
                let t2 = self.check_expr(&args[2], Some(WTY_I64))?;
                self.wpool.unify(
                    t1,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                self.wpool.unify(
                    t2,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[2].span,
                    "fn.list",
                )?;
                match self
                    .wpool
                    .unwrap_perm(t0, self.env, self.work, self.core, args[0].span)?
                {
                    WorkTypeNode::List(_) | WorkTypeNode::Perm(TY_TEXT) => Ok(t0),
                    _ => {
                        Err(self.type_err("fn.list", args[0].span, "'slice' expects list or text"))
                    }
                }
            }
            BuiltinId::Take | BuiltinId::Drop => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "function takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[0], expected)?;
                let elem = self.expect_list_elem(t_list, args[0].span, "fn.list")?;
                let tn = self.check_expr(&args[1], Some(WTY_I64))?;
                self.wpool.unify(
                    tn,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }
            BuiltinId::Range => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'range' takes 2 arguments"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_I64))?;
                let t1 = self.check_expr(&args[1], Some(WTY_I64))?;
                self.wpool.unify(
                    t0,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.list",
                )?;
                self.wpool.unify(
                    t1,
                    WTY_I64,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(WTY_I64), span)
            }
            BuiltinId::Contains => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'contains' takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[0], None)?;
                let elem = self.expect_list_elem(t_list, args[0].span, "fn.list")?;
                let t_val = self.check_expr(&args[1], Some(elem))?;
                let _ = self.wpool.coerce_to_expected(
                    t_val,
                    elem,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.list",
                )?;
                Ok(WTY_BOOL)
            }
            BuiltinId::Zip => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'zip' takes 2 arguments"));
                }
                let ta = self.check_expr(&args[0], None)?;
                let tb = self.check_expr(&args[1], None)?;
                let ea = self.expect_list_elem(ta, args[0].span, "fn.list")?;
                let eb = self.expect_list_elem(tb, args[1].span, "fn.list")?;
                let mut pair = RawVec::new();
                if pair.push_work(self.work, self.core, ea).is_none()
                    || pair.push_work(self.work, self.core, eb).is_none()
                {
                    return Err(oom(self.core, span));
                }
                let tup =
                    self.wpool
                        .alloc_node(self.work, self.core, WorkTypeNode::Tuple(pair), span)?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(tup), span)
            }
            BuiltinId::Enumerate => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'enumerate' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                let mut pair = RawVec::new();
                if pair.push_work(self.work, self.core, WTY_I64).is_none()
                    || pair.push_work(self.work, self.core, elem).is_none()
                {
                    return Err(oom(self.core, span));
                }
                let tup =
                    self.wpool
                        .alloc_node(self.work, self.core, WorkTypeNode::Tuple(pair), span)?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(tup), span)
            }
            BuiltinId::Sort => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'sort' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], expected)?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                self.require_orderable(elem, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }
            BuiltinId::ListToArray => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'list->array' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Array(elem), span)
            }
            BuiltinId::ArrayToList => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.list", span, "'array->list' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                let elem = match self.wpool.unwrap_perm(
                    t0,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                )? {
                    WorkTypeNode::Array(e) => e,
                    _ => {
                        return Err(self.type_err(
                            "fn.list",
                            args[0].span,
                            "'array->list' expects array",
                        ));
                    }
                };
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }

            // ── 高階組み込み関数（リスト・初期値を先に検査しコールバックへ期待型伝播） ──
            BuiltinId::Find | BuiltinId::Any | BuiltinId::All | BuiltinId::Filter => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "fn.list",
                        span,
                        "higher-order function takes 2 arguments",
                    ));
                }
                let list_exp = if matches!(b, BuiltinId::Filter) {
                    expected
                } else {
                    None
                };
                let t_list = self.check_expr(&args[1], list_exp)?;
                let elem = self.expect_list_elem(t_list, args[1].span, "fn.list")?;
                let exp_fn = self.make_fn_type(&[elem], WTY_BOOL, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "fn.list")?;
                match b {
                    BuiltinId::Find => self.wpool.alloc_node(
                        self.work,
                        self.core,
                        WorkTypeNode::Option(elem),
                        span,
                    ),
                    BuiltinId::Any | BuiltinId::All => Ok(WTY_BOOL),
                    BuiltinId::Filter => {
                        self.wpool
                            .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
                    }
                    _ => unreachable!(),
                }
            }
            BuiltinId::Map => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'map' takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[1], None)?;
                let elem_a = self.expect_list_elem(t_list, args[1].span, "fn.list")?;
                let elem_b = match self.expected_list_elem(expected, span)? {
                    Some(eb) => eb,
                    None => self.wpool.fresh_var(self.work, self.core, span)?,
                };
                let exp_fn = self.make_fn_type(&[elem_a], elem_b, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem_b), span)
            }
            BuiltinId::FlatMap => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'flat_map' takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[1], None)?;
                let elem_a = self.expect_list_elem(t_list, args[1].span, "fn.list")?;
                let elem_b = match self.expected_list_elem(expected, span)? {
                    Some(eb) => eb,
                    None => self.wpool.fresh_var(self.work, self.core, span)?,
                };
                let ret_list = self.wpool.alloc_node(
                    self.work,
                    self.core,
                    WorkTypeNode::List(elem_b),
                    span,
                )?;
                let exp_fn = self.make_fn_type(&[elem_a], ret_list, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "fn.list")?;
                Ok(ret_list)
            }
            BuiltinId::Fold => {
                if args.len() != 3 {
                    return Err(self.type_err("fn.list", span, "'fold' takes 3 arguments"));
                }
                let t_init = self.check_expr(&args[1], expected)?;
                let t_list = self.check_expr(&args[2], None)?;
                let elem = self.expect_list_elem(t_list, args[2].span, "fn.list")?;
                let exp_fn = self.make_fn_type(&[t_init, elem], t_init, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "fn.list")?;
                Ok(t_init)
            }
            BuiltinId::SortBy => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.list", span, "'sort_by' takes 2 arguments"));
                }
                let t_list = self.check_expr(&args[1], expected)?;
                let elem = self.expect_list_elem(t_list, args[1].span, "fn.list")?;
                let key_ty = self.wpool.fresh_var(self.work, self.core, span)?;
                let exp_fn = self.make_fn_type(&[elem], key_ty, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "fn.list")?;
                self.require_orderable(key_ty, args[0].span, "fn.list")?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(elem), span)
            }

            // ── 基本型の文字列化 (`fn.convert`) ─────────────────────
            BuiltinId::ToText => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.convert", span, "'to_text' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], None)?;
                if !self.wpool.is_basic6(t0, self.core, args[0].span)? {
                    return Err(self.type_err(
                        "fn.convert",
                        args[0].span,
                        "'to_text' expects i64, f64, bool, char, text, or ident",
                    ));
                }
                Ok(WTY_TEXT)
            }

            // ── 文字列操作・数値変換 (`fn.text`) ────────────────────
            BuiltinId::TextConcat => {
                for arg in args {
                    let ta = self.check_expr(arg, Some(WTY_TEXT))?;
                    self.wpool.unify(
                        ta, WTY_TEXT, self.env, self.work, self.core, arg.span, "fn.text",
                    )?;
                }
                Ok(WTY_TEXT)
            }
            BuiltinId::TextJoin => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.text", span, "'join' takes 2 arguments"));
                }
                let list_text = self.wpool.alloc_node(
                    self.work,
                    self.core,
                    WorkTypeNode::List(WTY_TEXT),
                    span,
                )?;
                let t0 = self.check_expr(&args[0], Some(list_text))?;
                let elem = self.expect_list_elem(t0, args[0].span, "fn.text")?;
                self.wpool.unify(
                    elem,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                let t1 = self.check_expr(&args[1], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t1,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.text",
                )?;
                Ok(WTY_TEXT)
            }
            BuiltinId::TextSplit => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.text", span, "'split' takes 2 arguments"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                let t1 = self.check_expr(&args[1], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t1,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.text",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(WTY_TEXT), span)
            }
            BuiltinId::TextTrim
            | BuiltinId::TextTrimStart
            | BuiltinId::TextTrimEnd
            | BuiltinId::TextAsciiUpper
            | BuiltinId::TextAsciiLower => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.text", span, "function takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                Ok(WTY_TEXT)
            }
            BuiltinId::TextIncludes | BuiltinId::TextStartsWith | BuiltinId::TextEndsWith => {
                if args.len() != 2 {
                    return Err(self.type_err("fn.text", span, "function takes 2 arguments"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                let t1 = self.check_expr(&args[1], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t1,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[1].span,
                    "fn.text",
                )?;
                Ok(WTY_BOOL)
            }
            BuiltinId::TextParseI64 => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.text", span, "'parse_i64' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(WTY_I64), span)
            }
            BuiltinId::TextParseF64 => {
                if args.len() != 1 {
                    return Err(self.type_err("fn.text", span, "'parse_f64' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "fn.text",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(WTY_F64), span)
            }

            // ── テスト入出力スコープ (`test.assert`) ────────────────
            BuiltinId::TestCaptureOutput => {
                if args.len() != 1 {
                    return Err(self.type_err(
                        "test.assert",
                        span,
                        "'capture_output' takes 1 argument",
                    ));
                }
                let ret_var = self.wpool.fresh_var(self.work, self.core, span)?;
                let exp_fn = self.make_fn_type(&[], ret_var, span)?;
                let tf = self.check_expr(&args[0], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[0].span, "test.assert")?;
                Ok(WTY_TEXT)
            }
            BuiltinId::TestWithStdin => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "test.assert",
                        span,
                        "'with_stdin' takes 2 arguments",
                    ));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "test.assert",
                )?;
                let ret_ty = match expected {
                    Some(e) => e,
                    None => self.wpool.fresh_var(self.work, self.core, span)?,
                };
                let exp_fn = self.make_fn_type(&[], ret_ty, span)?;
                let tf = self.check_expr(&args[1], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[1].span, "test.assert")?;
                Ok(ret_ty)
            }
            BuiltinId::TestWithArgs => {
                if args.len() != 2 {
                    return Err(self.type_err(
                        "test.assert",
                        span,
                        "'with_args' takes 2 arguments",
                    ));
                }
                let list_text = self.wpool.alloc_node(
                    self.work,
                    self.core,
                    WorkTypeNode::List(WTY_TEXT),
                    span,
                )?;
                let t0 = self.check_expr(&args[0], Some(list_text))?;
                let elem = self.expect_list_elem(t0, args[0].span, "test.assert")?;
                self.wpool.unify(
                    elem,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "test.assert",
                )?;
                let ret_ty = match expected {
                    Some(e) => e,
                    None => self.wpool.fresh_var(self.work, self.core, span)?,
                };
                let exp_fn = self.make_fn_type(&[], ret_ty, span)?;
                let tf = self.check_expr(&args[1], Some(exp_fn))?;
                self.unify_callback(tf, exp_fn, args[1].span, "test.assert")?;
                Ok(ret_ty)
            }

            // ── 標準入出力・引数 (`rin:io`) ─────────────────────────
            BuiltinId::IoPrint | BuiltinId::IoPrintln => {
                for arg in args {
                    let _ = self.check_expr(arg, None)?;
                }
                Ok(WTY_VOID)
            }
            BuiltinId::IoStdin => {
                if !args.is_empty() {
                    return Err(self.type_err("io.stdin", span, "'stdin' takes 0 arguments"));
                }
                Ok(WTY_TEXT)
            }
            BuiltinId::IoArgs => {
                if !args.is_empty() {
                    return Err(self.type_err("io.args", span, "'args' takes 0 arguments"));
                }
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(WTY_TEXT), span)
            }
            BuiltinId::IoFlag => {
                if args.len() != 1 {
                    return Err(self.type_err("io.args-parse", span, "'flag' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "io.args-parse",
                )?;
                Ok(WTY_BOOL)
            }
            BuiltinId::IoOpt => {
                if args.len() != 1 {
                    return Err(self.type_err("io.args-parse", span, "'opt' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "io.args-parse",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(WTY_TEXT), span)
            }
            BuiltinId::IoOpts => {
                if args.len() != 1 {
                    return Err(self.type_err("io.args-parse", span, "'opts' takes 1 argument"));
                }
                let t0 = self.check_expr(&args[0], Some(WTY_TEXT))?;
                self.wpool.unify(
                    t0,
                    WTY_TEXT,
                    self.env,
                    self.work,
                    self.core,
                    args[0].span,
                    "io.args-parse",
                )?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(WTY_TEXT), span)
            }
            BuiltinId::IoPositional => {
                if !args.is_empty() {
                    return Err(self.type_err(
                        "io.args-parse",
                        span,
                        "'positional' takes 0 arguments",
                    ));
                }
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(WTY_TEXT), span)
            }
        }
    }

    /// コールバック位置（例: `(map not xs)`, `(fold + 0 xs)`）で第一級組み込み関数が渡された場合に
    /// 期待関数型 `exp_fn` と照合する。
    pub(in crate::typecheck) fn unify_callback(
        &mut self,
        actual: WorkTypeId,
        exp_fn: WorkTypeId,
        span: Span,
        rule: &'static str,
    ) -> Result<(), ErrRecorded> {
        let act_r = self.wpool.resolve(actual, self.core, span)?;
        if let WorkTypeNode::Builtin(b) = self.wpool.get(act_r) {
            return self.instantiate_builtin_as_fn(b, exp_fn, span, rule);
        }
        self.wpool
            .unify(act_r, exp_fn, self.env, self.work, self.core, span, rule)
    }
}
