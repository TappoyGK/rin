//! `load_modules` における式中の入れ子宣言（`def` / `defn` / `defschema` / `import` / `export`）の先読み検査。

use super::super::*;

impl EnvState<'_> {
    /// トップレベル項目の内部（式の中）に `def` / `defn` / `defschema` / `import` / `export` が
    /// 入れ子になっていないかを非再帰・ゼロシステムヒープで先読み検査する。
    pub(super) fn preflight_check_nested_decls(
        &mut self,
        top_expr: &crate::ast::Expr,
        mod_name: &str,
    ) -> Result<(), ErrRecorded> {
        use crate::ast::{Datum, DatumKind, Expr, ExprKind};

        let mut stack: RawVec<*const Expr> = RawVec::new();
        let mut dstack: RawVec<*const Datum> = RawVec::new();
        let push_expr = |stack: &mut RawVec<*const Expr>,
                         work: &mut crate::mem::WorkArena,
                         core: &mut crate::mem::AllocCore<'_>,
                         e: &Expr|
         -> Result<(), ErrRecorded> {
            if stack.push_work(work, core, e as *const Expr).is_none() {
                core.error.resolve_module(Some(mod_name));
                return Err(core.err_oom(e.span));
            }
            Ok(())
        };
        let push_slice_rev = |stack: &mut RawVec<*const Expr>,
                              work: &mut crate::mem::WorkArena,
                              core: &mut crate::mem::AllocCore<'_>,
                              xs: &[Expr]|
         -> Result<(), ErrRecorded> {
            for e in xs.iter().rev() {
                push_expr(stack, work, core, e)?;
            }
            Ok(())
        };

        match &top_expr.kind {
            ExprKind::Def(d) => {
                push_expr(
                    &mut stack,
                    &mut self.pool.work,
                    &mut self.pool.core,
                    &d.as_ref().value,
                )?;
            }
            ExprKind::Defn(d) => {
                push_slice_rev(
                    &mut stack,
                    &mut self.pool.work,
                    &mut self.pool.core,
                    d.as_ref().body.as_slice(),
                )?;
            }
            ExprKind::DefSchema(_) | ExprKind::Import(_) | ExprKind::Export { .. } => {
                return Ok(());
            }
            _ => {
                push_expr(
                    &mut stack,
                    &mut self.pool.work,
                    &mut self.pool.core,
                    top_expr,
                )?;
            }
        }

        while let Some(ptr) = stack.pop() {
            // SAFETY: `top_expr` およびその子ノードは `WorkArena` 上で有効。
            let expr = unsafe { &*ptr };
            let span = expr.span;
            match &expr.kind {
                ExprKind::Def(_) => {
                    let e = self.pool.core.err_str(
                        "expr.def",
                        ErrorKind::Parse,
                        span,
                        "def is only allowed at top level",
                    );
                    self.pool.core.error.resolve_module(Some(mod_name));
                    return Err(e);
                }
                ExprKind::Defn(_) => {
                    let e = self.pool.core.err_str(
                        "expr.defn",
                        ErrorKind::Parse,
                        span,
                        "defn is only allowed at top level",
                    );
                    self.pool.core.error.resolve_module(Some(mod_name));
                    return Err(e);
                }
                ExprKind::DefSchema(_) => {
                    let e = self.pool.core.err_str(
                        "type.defschema",
                        ErrorKind::Parse,
                        span,
                        "defschema is only allowed at top level",
                    );
                    self.pool.core.error.resolve_module(Some(mod_name));
                    return Err(e);
                }
                ExprKind::Import(_) | ExprKind::Export { .. } => {
                    let e = self.pool.core.err_str(
                        "expr.module",
                        ErrorKind::Parse,
                        span,
                        "import/export is only allowed at top level",
                    );
                    self.pool.core.error.resolve_module(Some(mod_name));
                    return Err(e);
                }
                ExprKind::Int(_)
                | ExprKind::Float(_)
                | ExprKind::Bool(_)
                | ExprKind::Char(_)
                | ExprKind::Str(_)
                | ExprKind::None
                | ExprKind::Ident(_)
                | ExprKind::Quote(_) => {}
                ExprKind::Quasiquote(d) => {
                    if dstack
                        .push_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            d.as_ref() as *const Datum,
                        )
                        .is_none()
                    {
                        self.pool.core.error.resolve_module(Some(mod_name));
                        return Err(self.pool.core.err_oom(span));
                    }
                    while let Some(dptr) = dstack.pop() {
                        // SAFETY: `Datum` は `WorkArena` 上で有効。
                        let datum = unsafe { &*dptr };
                        match &datum.kind {
                            DatumKind::List(items) => {
                                for item in items.as_slice().iter().rev() {
                                    if dstack
                                        .push_work(
                                            &mut self.pool.work,
                                            &mut self.pool.core,
                                            item as *const Datum,
                                        )
                                        .is_none()
                                    {
                                        self.pool.core.error.resolve_module(Some(mod_name));
                                        return Err(self.pool.core.err_oom(item.span));
                                    }
                                }
                            }
                            DatumKind::Unquote(e) | DatumKind::UnquoteSplicing(e) => {
                                push_expr(
                                    &mut stack,
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    e.as_ref(),
                                )?;
                            }
                            _ => {}
                        }
                    }
                }
                ExprKind::Template(parts) | ExprKind::List(parts) | ExprKind::Tuple(parts) => {
                    push_slice_rev(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        parts.as_slice(),
                    )?;
                }
                ExprKind::Struct(s) => {
                    for (_, v) in s.as_ref().fields.as_slice().iter().rev() {
                        push_expr(&mut stack, &mut self.pool.work, &mut self.pool.core, v)?;
                    }
                }
                ExprKind::Variant(v) => {
                    if let Some(p) = &v.as_ref().data {
                        push_expr(
                            &mut stack,
                            &mut self.pool.work,
                            &mut self.pool.core,
                            p.as_ref(),
                        )?;
                    }
                }
                ExprKind::Some(e) | ExprKind::Ok(e) | ExprKind::Err(e) => {
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        e.as_ref(),
                    )?;
                }
                ExprKind::Field { target, .. } => {
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        target.as_ref(),
                    )?;
                }
                ExprKind::Index { target, index } => {
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        index.as_ref(),
                    )?;
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        target.as_ref(),
                    )?;
                }
                ExprKind::With { target, fields } => {
                    for (_, v) in fields.as_slice().iter().rev() {
                        push_expr(&mut stack, &mut self.pool.work, &mut self.pool.core, v)?;
                    }
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        target.as_ref(),
                    )?;
                }
                ExprKind::Fn(f) => {
                    push_slice_rev(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        f.as_ref().body.as_slice(),
                    )?;
                }
                ExprKind::Let(l) => {
                    push_slice_rev(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        l.as_ref().body.as_slice(),
                    )?;
                    for (_, v) in l.as_ref().bindings.as_slice().iter().rev() {
                        push_expr(&mut stack, &mut self.pool.work, &mut self.pool.core, v)?;
                    }
                }
                ExprKind::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        else_branch.as_ref(),
                    )?;
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        then_branch.as_ref(),
                    )?;
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        cond.as_ref(),
                    )?;
                }
                ExprKind::When { cond, body } => {
                    push_slice_rev(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        body.as_slice(),
                    )?;
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        cond.as_ref(),
                    )?;
                }
                ExprKind::Match { scrutinee, arms } => {
                    for arm in arms.as_slice().iter().rev() {
                        push_slice_rev(
                            &mut stack,
                            &mut self.pool.work,
                            &mut self.pool.core,
                            arm.body.as_slice(),
                        )?;
                    }
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        scrutinee.as_ref(),
                    )?;
                }
                ExprKind::Call { callee, args } => {
                    push_slice_rev(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        args.as_slice(),
                    )?;
                    push_expr(
                        &mut stack,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        callee.as_ref(),
                    )?;
                }
            }
        }
        Ok(())
    }
}
