//! システムヒープを使わないホスト境界の評価・呼び出し・`Builder` / `Machine` 公開 API。
use std::fmt::Write;

use super::*;

impl EnvState<'_> {
    pub(super) fn record_bind_conflict(&mut self, name: &str) {
        if let Some((mod_slot, imp_span)) = self.type_env.lookup_root_import_entry(name) {
            let mpath = self
                .type_env
                .get_module(mod_slot)
                .map_or("?", |m| m.name.as_str());
            self.pool.core.err_fmt(
                "expr.def",
                ErrorKind::Runtime,
                Span::default(),
                format_args!(
                    "'{name}' conflicts with module alias for '{mpath}' imported at {}:{}",
                    imp_span.line, imp_span.col
                ),
            );
            return;
        }
        if let Some((
            _,
            crate::typecheck::BindingOrigin::Imported {
                mod_slot,
                span: imp_span,
            },
        )) = self.type_env.lookup_root_val_entry(name)
        {
            let mpath = self
                .type_env
                .get_module(mod_slot)
                .map_or("?", |m| m.name.as_str());
            self.pool.core.err_fmt(
                "expr.def",
                ErrorKind::Runtime,
                Span::default(),
                format_args!(
                    "'{name}' conflicts with symbol imported from '{mpath}' at {}:{}",
                    imp_span.line, imp_span.col
                ),
            );
            return;
        }
        self.pool.core.err_fmt(
            "expr.def",
            ErrorKind::Runtime,
            Span::default(),
            format_args!("'{name}' is already defined"),
        );
    }

    pub(super) fn value_ref(&self, v: Val) -> ValueRef<'_> {
        ValueRef::new(v.0, &self.pool)
    }

    pub(super) fn fn_sig(&self, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        let vb = self.type_env.lookup_root_val(fn_name)?;
        let sig = vb.fn_sig?;
        Some(crate::FnSigRef::new(&self.type_env, sig))
    }

    pub(super) fn fn_sig_in(&self, mod_name: &str, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        if let Some((_, menv)) = self.type_env.lookup_module(mod_name) {
            let h = crate::mem::fnv1a_bytes(fn_name.as_bytes());
            let vb = menv.exports_vals.get_by(h, |k| k.as_str() == fn_name)?;
            let sig = vb.fn_sig?;
            return Some(crate::FnSigRef::new(&self.type_env, sig));
        }
        if mod_name == "rin:math"
            && matches!(lookup_rin_math_export(fn_name), Some(RinMathExport::Fn(_)))
        {
            return Some(crate::FnSigRef::new(&self.type_env, math_unary_fn_sig()));
        }
        None
    }

    pub(super) fn type_of(&self, name: &str) -> Option<crate::TypeRef<'_>> {
        let vb = self.type_env.lookup_root_val(name)?;
        if matches!(self.type_env.get_type(vb.ty), PermTypeNode::Builtin(_)) {
            return None;
        }
        Some(crate::TypeRef::new(&self.type_env, vb.ty))
    }

    pub(super) fn type_of_in(&self, mod_name: &str, name: &str) -> Option<crate::TypeRef<'_>> {
        if let Some((_, menv)) = self.type_env.lookup_module(mod_name) {
            let h = crate::mem::fnv1a_bytes(name.as_bytes());
            let vb = menv.exports_vals.get_by(h, |k| k.as_str() == name)?;
            if matches!(self.type_env.get_type(vb.ty), PermTypeNode::Builtin(_)) {
                return None;
            }
            return Some(crate::TypeRef::new(&self.type_env, vb.ty));
        }
        if mod_name == "rin:math" {
            return match lookup_rin_math_export(name)? {
                RinMathExport::ConstF64(_) => Some(crate::TypeRef::new(&self.type_env, TY_F64)),
                RinMathExport::Fn(_) => Some(crate::TypeRef::new(
                    &self.type_env,
                    crate::typecheck::TY_FN_F64_TO_F64,
                )),
            };
        }
        None
    }

    pub(super) fn resolve_type(
        &mut self,
        type_expr: &str,
    ) -> Result<crate::TypeHandle, ErrorRef<'_>> {
        self.has_started = true;
        self.setup_resource_verified = false;
        let mark = self.pool.work.mark(&self.pool.core);
        let type_snap = self.type_env.snapshot();
        let res = (|| {
            let te = parse_type_expr_work(type_expr, &mut self.pool.work, &mut self.pool.core)?;
            let tid = resolve_type_expr_perm(
                &te,
                &mut self.type_env,
                &mut self.pool.perm,
                &mut self.pool.work,
                &mut self.pool.core,
            )?;
            reject_fn_in_perm_type(
                tid,
                &self.type_env,
                &mut self.pool.work,
                &mut self.pool.core,
                Span::default(),
            )?;
            self.type_env.mark_boundary_ok(
                &mut self.pool.perm,
                &mut self.pool.core,
                tid,
                Span::default(),
            )?;
            Ok::<_, ErrRecorded>(crate::TypeHandle {
                id: tid,
                env_id: self.type_env.env_id(),
            })
        })();
        self.pool.work.rewind(&mut self.pool.core, mark);
        match res {
            Ok(h) => Ok(h),
            Err(_) => {
                self.type_env.rollback(type_snap);
                Err(self.pool.core.error.as_ref())
            }
        }
    }

    pub(super) fn bind_typed_val(
        &mut self,
        name: &str,
        ty: crate::TypeHandle,
        val: Val,
    ) -> Result<(), ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_setup_op(false);
        let res = self.bind_typed_val_inner(name, ty, val);
        if let Some(mut rec) = self.recorder.take() {
            let rec_res = match res {
                Ok(()) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    RVal::Void,
                    &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            self.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Bind {
                    name,
                    type_expr: self.record_type_for_handle(ty),
                    value: crate::record::RecordValueRef::Pool(ValueRef::new(val.0, &self.pool)),
                },
                rec_res,
                false,
            );
            self.recorder = Some(rec);
        }
        match res {
            Ok(()) => Ok(()),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    pub(super) fn bind_typed_val_inner(
        &mut self,
        name: &str,
        ty: crate::TypeHandle,
        val: Val,
    ) -> Result<(), ErrRecorded> {
        if crate::lexer::is_keyword(name) {
            return Err(self.pool.core.err_fmt(
                "src.keywords",
                ErrorKind::Runtime,
                Span::default(),
                format_args!("cannot bind reserved keyword '{name}'"),
            ));
        }
        if !self.type_env.is_valid_handle(ty) {
            return Err(self.pool.core.err_str(
                "type.boundary",
                ErrorKind::Runtime,
                Span::default(),
                "invalid type handle",
            ));
        }
        let Some(id) = self.syms.intern(&mut self.pool, name) else {
            return Err(self.pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        };
        if self.globals.get(id).is_some() {
            self.record_bind_conflict(name);
            return Err(ErrRecorded);
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let check_res = check_rval_against_type(
            val.0,
            ty.id,
            &self.type_env,
            &mut self.pool,
            Span::default(),
        );
        self.pool.work.rewind(&mut self.pool.core, mark);
        check_res?;
        let type_snap = self.type_env.snapshot();
        if self
            .type_env
            .define_root_val(
                &mut self.pool.perm,
                &mut self.pool.core,
                name,
                ValBinding {
                    ty: ty.id,
                    fn_sig: None,
                },
                Span::default(),
            )
            .is_err()
        {
            self.type_env.rollback(type_snap);
            return Err(ErrRecorded);
        }
        self.pool.retain_val(val.0);
        match self.globals.set(&mut self.pool, id, val.0, Span::default()) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.pool.release_val(val.0);
                Err(e)
            }
        }
    }

    pub(super) fn bind_val(
        &mut self,
        name: &str,
        type_expr: &str,
        val: Val,
    ) -> Result<(), ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_setup_op(false);
        let res = self.bind_val_inner(name, type_expr, val);
        if let Some(mut rec) = self.recorder.take() {
            let rec_res = match res {
                Ok(()) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    RVal::Void,
                    &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            self.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Bind {
                    name,
                    type_expr: crate::record::RecordTypeRef::Str(type_expr),
                    value: crate::record::RecordValueRef::Pool(ValueRef::new(val.0, &self.pool)),
                },
                rec_res,
                false,
            );
            self.recorder = Some(rec);
        }
        match res {
            Ok(()) => Ok(()),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    fn bind_val_inner(&mut self, name: &str, type_expr: &str, val: Val) -> Result<(), ErrRecorded> {
        if crate::lexer::is_keyword(name) {
            return Err(self.pool.core.err_fmt(
                "src.keywords",
                ErrorKind::Runtime,
                Span::default(),
                format_args!("cannot bind reserved keyword '{name}'"),
            ));
        }
        let Some(id) = self.syms.intern(&mut self.pool, name) else {
            return Err(self.pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        };
        if self.globals.get(id).is_some() {
            self.record_bind_conflict(name);
            return Err(ErrRecorded);
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let type_snap = self.type_env.snapshot();
        let tid = match (|| {
            let te = parse_type_expr_work(type_expr, &mut self.pool.work, &mut self.pool.core)?;
            let tid = resolve_type_expr_perm(
                &te,
                &mut self.type_env,
                &mut self.pool.perm,
                &mut self.pool.work,
                &mut self.pool.core,
            )?;
            reject_fn_in_perm_type(
                tid,
                &self.type_env,
                &mut self.pool.work,
                &mut self.pool.core,
                Span::default(),
            )?;
            check_rval_against_type(val.0, tid, &self.type_env, &mut self.pool, Span::default())?;
            Ok::<_, ErrRecorded>(tid)
        })() {
            Ok::<_, ErrRecorded>(tid) => tid,
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(e);
            }
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        if self
            .type_env
            .define_root_val(
                &mut self.pool.perm,
                &mut self.pool.core,
                name,
                ValBinding {
                    ty: tid,
                    fn_sig: None,
                },
                Span::default(),
            )
            .is_err()
        {
            self.type_env.rollback(type_snap);
            return Err(ErrRecorded);
        }
        self.pool.retain_val(val.0);
        match self.globals.set(&mut self.pool, id, val.0, Span::default()) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.pool.release_val(val.0);
                Err(e)
            }
        }
    }

    pub(super) fn eval_building_ref(&mut self, source: &str) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_setup_op(false);
        self.clear_last_result();
        self.io.reset_output(&mut self.pool);
        let mark = self.pool.work.mark(&self.pool.core);
        let res = (|| {
            let exprs =
                parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false)?;
            self.ensure_builtin_modules_for_exprs(exprs.as_slice())?;
            let type_snap = self.type_env.snapshot();
            let inner = (|| {
                check_program_work(
                    exprs.as_slice(),
                    &mut self.type_env,
                    &mut self.pool.perm,
                    &mut self.pool.work,
                    &mut self.pool.core,
                    CheckOptions {
                        frozen: false,
                        strict_defn_annotations: true,
                        module_name: None,
                        test_mode: false,
                        commit: true,
                        extra_bindings: &[],
                        extra_binding_exprs: &[],
                    },
                )?;
                let chunk = compile_program(
                    exprs.as_slice(),
                    None,
                    &mut self.syms,
                    &mut self.pool,
                    &self.globals,
                    false,
                )?;
                self.reserve_global_sigs_for_exprs(exprs.as_slice())?;
                let (val, steps_left) = {
                    let mut runner = self.runner(None, false);
                    let v = runner.run_top_chunk(&chunk)?;
                    (v, runner.steps_left)
                };
                self.last_steps_left = steps_left;
                self.populate_global_sigs_for_exprs(exprs.as_slice());
                Ok::<_, ErrRecorded>(val)
            })();
            if inner.is_err() {
                self.type_env.rollback(type_snap);
            }
            inner
        })();
        self.pool.work.rewind(&mut self.pool.core, mark);
        match res {
            Ok(v) => {
                self.set_last_result(v);
                if let Some(mut rec) = self.recorder.take() {
                    self.notify_setup_op(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        crate::record::SetupOpKindRef::Eval { source },
                        Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                            self.last_result,
                            &self.pool,
                        ))),
                        true,
                    );
                    self.recorder = Some(rec);
                }
                Ok(ValueRef::new(self.last_result, &self.pool))
            }
            Err(_) => {
                if let Some(mut rec) = self.recorder.take() {
                    self.notify_setup_op(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        crate::record::SetupOpKindRef::Eval { source },
                        Err(self.pool.core.error.as_ref()),
                        true,
                    );
                    self.recorder = Some(rec);
                }
                Err(self.pool.core.error.as_ref())
            }
        }
    }

    pub(super) fn format_last_result_with_budget(
        &mut self,
        unwrap_err: bool,
        top_level: bool,
        sink: &mut dyn OutputSink,
    ) -> Result<bool, ErrorRef<'_>> {
        let target = if unwrap_err {
            match self.last_result {
                RVal::Obj(id) => match *self.pool.get(id) {
                    Obj::Err(inner) => inner,
                    _ => return Ok(false),
                },
                _ => return Ok(false),
            }
        } else {
            self.last_result
        };
        let saved_sink = self.io.sink.take();
        let saved_capture = self.io.capture_depth;
        // SAFETY: `temp_sink` はこの関数内で `self.io.sink` を元の値へ復元するまでのみ有効。
        let temp_sink =
            unsafe { std::mem::transmute::<&mut dyn OutputSink, &mut dyn OutputSink>(sink) };
        self.io.sink = Some(OutputTarget::Rust(temp_sink));
        self.io.capture_depth = 0;

        let mark = self.pool.work.mark(&self.pool.core);
        let budget = self.last_steps_left;
        let (res, steps_left) = {
            let mut runner = self.runner(None, false);
            runner.steps_left = budget;
            let r = runner.stream_format_rval_mode(target, Span::default(), top_level);
            (r, runner.steps_left)
        };
        self.last_steps_left = steps_left;
        self.pool.work.rewind(&mut self.pool.core, mark);
        self.io.sink = saved_sink;
        self.io.capture_depth = saved_capture;

        match res {
            Ok(()) => Ok(true),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    pub(super) fn eval_frozen_ref(
        &mut self,
        source: &str,
        bindings: &[(&str, &str, Val)],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_frozen_op(false);
        self.clear_last_result();
        self.io.reset_output(&mut self.pool);
        let outer_mark = self.pool.work.mark(&self.pool.core);
        let res = self.eval_frozen_vals_inner(source, bindings);
        self.syms.clear_temp();
        self.pool.work.rewind(&mut self.pool.core, outer_mark);
        match res {
            Ok(v) => {
                self.set_last_result(v);
                if let Some(mut rec) = self.recorder.take() {
                    let kind = if bindings.is_empty() {
                        crate::record::EvalOpKindRef::Eval { source }
                    } else {
                        crate::record::EvalOpKindRef::EvalWith {
                            source,
                            bindings: crate::record::RecordBindingsRef::from_vals(
                                bindings, &self.pool,
                            ),
                        }
                    };
                    self.notify_eval_record(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        kind,
                        Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                            self.last_result,
                            &self.pool,
                        ))),
                    );
                    self.recorder = Some(rec);
                }
                Ok(ValueRef::new(self.last_result, &self.pool))
            }
            Err(_) => {
                if let Some(mut rec) = self.recorder.take() {
                    let kind = if bindings.is_empty() {
                        crate::record::EvalOpKindRef::Eval { source }
                    } else {
                        crate::record::EvalOpKindRef::EvalWith {
                            source,
                            bindings: crate::record::RecordBindingsRef::from_vals(
                                bindings, &self.pool,
                            ),
                        }
                    };
                    self.notify_eval_record(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        kind,
                        Err(self.pool.core.error.as_ref()),
                    );
                    self.recorder = Some(rec);
                }
                Err(self.pool.core.error.as_ref())
            }
        }
    }

    fn eval_frozen_vals_inner(
        &mut self,
        source: &str,
        bindings: &[(&str, &str, Val)],
    ) -> Result<RVal, ErrRecorded> {
        if bindings.is_empty() {
            let chunk = {
                let exprs =
                    parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false)?;
                check_program_work(
                    exprs.as_slice(),
                    &mut self.type_env,
                    &mut self.pool.perm,
                    &mut self.pool.work,
                    &mut self.pool.core,
                    CheckOptions {
                        frozen: true,
                        strict_defn_annotations: true,
                        module_name: None,
                        test_mode: false,
                        commit: false,
                        extra_bindings: &[],
                        extra_binding_exprs: &[],
                    },
                )?;
                compile_program(
                    exprs.as_slice(),
                    None,
                    &mut self.syms,
                    &mut self.pool,
                    &self.globals,
                    true,
                )?
            };
            let mut runner = self.runner(None, true);
            return runner.run_top_chunk(&chunk);
        }
        for &(bname, _, _) in bindings {
            if crate::lexer::is_keyword(bname) {
                return Err(self.pool.core.err_fmt(
                    "src.keywords",
                    ErrorKind::Runtime,
                    Span::default(),
                    format_args!("cannot bind reserved keyword '{bname}'"),
                ));
            }
        }
        let mut extra_exprs = RawVec::<(&str, crate::ast::TypeExpr)>::new();
        for &(bname, bty, bval) in bindings {
            let te = parse_type_expr_work(bty, &mut self.pool.work, &mut self.pool.core)?;
            validate_boundary_type_expr(
                &te,
                &self.type_env,
                &mut self.pool.work,
                &mut self.pool.core,
            )?;
            check_rval_against_type_expr(
                bval.0,
                &te,
                &self.type_env,
                &mut self.pool,
                Span::default(),
            )?;
            if extra_exprs
                .push_work(&mut self.pool.work, &mut self.pool.core, (bname, te))
                .is_none()
            {
                return Err(self.pool.core.err_oom(Span::default()));
            }
        }
        let (chunk, used) = {
            let exprs =
                parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false)?;
            check_program_work(
                exprs.as_slice(),
                &mut self.type_env,
                &mut self.pool.perm,
                &mut self.pool.work,
                &mut self.pool.core,
                CheckOptions {
                    frozen: true,
                    strict_defn_annotations: true,
                    module_name: None,
                    test_mode: false,
                    commit: false,
                    extra_bindings: &[],
                    extra_binding_exprs: extra_exprs.as_slice(),
                },
            )?;
            compile_program_with_bindings(
                exprs.as_slice(),
                None,
                &mut self.syms,
                &mut self.pool,
                &self.globals,
                true,
                InitialBindingNames::Vals(bindings),
            )?
        };
        match used {
            UsedBindings::Small { indices, len } => {
                let mut vals = [RVal::Void; 8];
                let count = len as usize;
                for i in 0..count {
                    vals[i] = bindings[indices[i] as usize].2.0;
                }
                let mut runner = self.runner(None, true);
                runner.run_top_chunk_with_locals(&chunk, &vals[..count])
            }
            UsedBindings::Many(used_indices) => {
                let mut vals = RawVec::<RVal>::new();
                if !used_indices.is_empty() {
                    if vals
                        .reserve_work(&mut self.pool.work, &mut self.pool.core, used_indices.len())
                        .is_none()
                    {
                        return Err(self.pool.core.err_oom(Span::default()));
                    }
                    for &idx in used_indices.as_slice() {
                        let _ = vals.push_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            bindings[idx as usize].2.0,
                        );
                    }
                }
                let mut runner = self.runner(None, true);
                runner.run_top_chunk_with_locals(&chunk, vals.as_slice())
            }
        }
    }

    pub(super) fn eval_frozen_typed_ref(
        &mut self,
        source: &str,
        bindings: &[(&str, crate::TypeHandle, Val)],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_frozen_op(false);
        let res = self.eval_frozen_typed_raw(source, bindings);
        match res {
            Ok(v) => {
                self.set_last_result(v);
                if let Some(mut rec) = self.recorder.take() {
                    let kind = if bindings.is_empty() {
                        crate::record::EvalOpKindRef::Eval { source }
                    } else {
                        crate::record::EvalOpKindRef::EvalWith {
                            source,
                            bindings: crate::record::RecordBindingsRef::from_typed_vals(
                                bindings,
                                &self.type_env,
                                &self.pool,
                            ),
                        }
                    };
                    self.notify_eval_record(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        kind,
                        Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                            self.last_result,
                            &self.pool,
                        ))),
                    );
                    self.recorder = Some(rec);
                }
                Ok(ValueRef::new(self.last_result, &self.pool))
            }
            Err(_) => {
                if let Some(mut rec) = self.recorder.take() {
                    let kind = if bindings.is_empty() {
                        crate::record::EvalOpKindRef::Eval { source }
                    } else {
                        crate::record::EvalOpKindRef::EvalWith {
                            source,
                            bindings: crate::record::RecordBindingsRef::from_typed_vals(
                                bindings,
                                &self.type_env,
                                &self.pool,
                            ),
                        }
                    };
                    self.notify_eval_record(
                        &mut rec,
                        start_live_bytes,
                        replay,
                        kind,
                        Err(self.pool.core.error.as_ref()),
                    );
                    self.recorder = Some(rec);
                }
                Err(self.pool.core.error.as_ref())
            }
        }
    }

    pub(super) fn eval_frozen_typed_raw(
        &mut self,
        source: &str,
        bindings: &[(&str, crate::TypeHandle, Val)],
    ) -> Result<RVal, ErrRecorded> {
        self.clear_last_result();
        self.io.reset_output(&mut self.pool);
        let outer_mark = self.pool.work.mark(&self.pool.core);
        let res = self.eval_frozen_typed_vals_inner(source, bindings);
        self.syms.clear_temp();
        self.pool.work.rewind(&mut self.pool.core, outer_mark);
        res
    }

    fn eval_frozen_typed_vals_inner(
        &mut self,
        source: &str,
        bindings: &[(&str, crate::TypeHandle, Val)],
    ) -> Result<RVal, ErrRecorded> {
        if bindings.is_empty() {
            return self.eval_frozen_vals_inner(source, &[]);
        }
        for &(bname, _, _) in bindings {
            if crate::lexer::is_keyword(bname) {
                return Err(self.pool.core.err_fmt(
                    "src.keywords",
                    ErrorKind::Runtime,
                    Span::default(),
                    format_args!("cannot bind reserved keyword '{bname}'"),
                ));
            }
        }
        let mut extra_types = RawVec::<(&str, crate::typecheck::TypeId)>::new();
        for &(bname, bty, bval) in bindings {
            if !self.type_env.is_valid_handle(bty) {
                return Err(self.pool.core.err_str(
                    "type.boundary",
                    ErrorKind::Runtime,
                    Span::default(),
                    "invalid type handle",
                ));
            }
            check_rval_against_type(
                bval.0,
                bty.id,
                &self.type_env,
                &mut self.pool,
                Span::default(),
            )?;
            if extra_types
                .push_work(&mut self.pool.work, &mut self.pool.core, (bname, bty.id))
                .is_none()
            {
                return Err(self.pool.core.err_oom(Span::default()));
            }
        }
        let (chunk, used) = {
            let exprs =
                parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false)?;
            check_program_work(
                exprs.as_slice(),
                &mut self.type_env,
                &mut self.pool.perm,
                &mut self.pool.work,
                &mut self.pool.core,
                CheckOptions {
                    frozen: true,
                    strict_defn_annotations: true,
                    module_name: None,
                    test_mode: false,
                    commit: false,
                    extra_bindings: extra_types.as_slice(),
                    extra_binding_exprs: &[],
                },
            )?;
            compile_program_with_bindings(
                exprs.as_slice(),
                None,
                &mut self.syms,
                &mut self.pool,
                &self.globals,
                true,
                InitialBindingNames::TypedVals(bindings),
            )?
        };
        match used {
            UsedBindings::Small { indices, len } => {
                let mut vals = [RVal::Void; 8];
                let count = len as usize;
                for i in 0..count {
                    vals[i] = bindings[indices[i] as usize].2.0;
                }
                let mut runner = self.runner(None, true);
                runner.run_top_chunk_with_locals(&chunk, &vals[..count])
            }
            UsedBindings::Many(used_indices) => {
                let mut vals = RawVec::<RVal>::new();
                if !used_indices.is_empty() {
                    if vals
                        .reserve_work(&mut self.pool.work, &mut self.pool.core, used_indices.len())
                        .is_none()
                    {
                        return Err(self.pool.core.err_oom(Span::default()));
                    }
                    for &idx in used_indices.as_slice() {
                        let _ = vals.push_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            bindings[idx as usize].2.0,
                        );
                    }
                }
                let mut runner = self.runner(None, true);
                runner.run_top_chunk_with_locals(&chunk, vals.as_slice())
            }
        }
    }

    pub(super) fn call_vals_ref(
        &mut self,
        fn_name: &str,
        args: &[Val],
        frozen: bool,
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        let rec_start = if frozen {
            Some(self.begin_frozen_op(false))
        } else {
            None
        };
        let res = self.call_vals_raw(fn_name, args, frozen);
        if let Ok(v) = res {
            self.set_last_result(v);
        }
        if let Some((start_live_bytes, replay)) = rec_start
            && let Some(mut rec) = self.recorder.take()
        {
            let rec_res = match res {
                Ok(_) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    self.last_result,
                    &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            self.notify_eval_record(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::EvalOpKindRef::Call {
                    func: fn_name,
                    args: crate::record::RecordArgsRef::from_vals(args, &self.pool),
                },
                rec_res,
            );
            self.recorder = Some(rec);
        }
        match res {
            Ok(_) => Ok(ValueRef::new(self.last_result, &self.pool)),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    fn call_vals_raw(
        &mut self,
        fn_name: &str,
        args: &[Val],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
        self.clear_last_result();
        self.io.reset_output(&mut self.pool);
        let Some((sym_id, callee)) = self
            .syms
            .get(fn_name)
            .and_then(|id| global_slot(&self.globals, id).map(|v| (id, v)))
        else {
            let out =
                self.pool
                    .core
                    .error
                    .begin_msg("expr.name", ErrorKind::Runtime, Span::default());
            let _ = write!(out, "unknown function '{fn_name}'");
            write_suggest(out, fn_name, global_bound_names(&self.syms, &self.globals));
            return Err(ErrRecorded);
        };
        let fn_sig = self.global_fn_sig(sym_id).or_else(|| {
            if matches!(callee, RVal::Builtin(_)) {
                return None;
            }
            self.type_env
                .lookup_root_val(fn_name)
                .and_then(|vb| vb.fn_sig)
        });
        self.call_rval_vals_raw(callee, fn_sig, args, frozen)
    }

    pub(super) fn call_in_vals_ref(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Val],
        frozen: bool,
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        let rec_start = if frozen {
            Some(self.begin_frozen_op(false))
        } else {
            None
        };
        let res = self.call_in_vals_raw(mod_name, fn_name, args, frozen);
        if let Ok(v) = res {
            self.set_last_result(v);
        }
        if let Some((start_live_bytes, replay)) = rec_start
            && let Some(mut rec) = self.recorder.take()
        {
            let rec_res = match res {
                Ok(_) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    self.last_result,
                    &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            self.notify_eval_record(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::EvalOpKindRef::CallIn {
                    module: mod_name,
                    func: fn_name,
                    args: crate::record::RecordArgsRef::from_vals(args, &self.pool),
                },
                rec_res,
            );
            self.recorder = Some(rec);
        }
        match res {
            Ok(_) => Ok(ValueRef::new(self.last_result, &self.pool)),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    fn call_in_vals_raw(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Val],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
        self.clear_last_result();
        self.io.reset_output(&mut self.pool);
        let Some(RVal::Obj(mod_id)) = self.modules.get_val(mod_name) else {
            if mod_name == "rin:core" {
                let Some(bid) = lookup_rin_core_export(fn_name) else {
                    let out = self.pool.core.error.begin_msg(
                        "expr.module",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
                    write_available(out, "exports", BuiltinId::CORE_ALL.iter().map(|b| b.name()));
                    return Err(ErrRecorded);
                };
                return self.call_rval_vals_raw(RVal::Builtin(bid), None, args, frozen);
            }
            if mod_name == "rin:math" {
                let Some(exp) = lookup_rin_math_export(fn_name) else {
                    let out = self.pool.core.error.begin_msg(
                        "expr.module",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
                    write_available(out, "exports", RIN_MATH_EXPORT_NAMES.into_iter());
                    return Err(ErrRecorded);
                };
                return match exp {
                    RinMathExport::Fn(bid) => self.call_rval_vals_raw(
                        RVal::Builtin(bid),
                        Some(math_unary_fn_sig()),
                        args,
                        frozen,
                    ),
                    RinMathExport::ConstF64(v) => {
                        self.call_rval_vals_raw(RVal::Float(v), None, args, frozen)
                    }
                };
            }
            if mod_name == "rin:text" {
                let Some(bid) = lookup_rin_text_export(fn_name) else {
                    let out = self.pool.core.error.begin_msg(
                        "expr.module",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
                    write_available(out, "exports", RIN_TEXT_EXPORT_NAMES.into_iter());
                    return Err(ErrRecorded);
                };
                return self.call_rval_vals_raw(RVal::Builtin(bid), None, args, frozen);
            }
            if is_test_builtin_module(mod_name) {
                if !self.test_env {
                    let out = self.pool.core.error.begin_msg(
                        "test.assert",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(
                        out,
                        "`{mod_name}.{fn_name}` is only available in the test environment"
                    );
                    return Err(ErrRecorded);
                }
                let Some(bid) = lookup_rin_test_export(fn_name) else {
                    let out = self.pool.core.error.begin_msg(
                        "expr.module",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
                    write_available(out, "exports", RIN_TEST_EXPORT_NAMES.into_iter());
                    return Err(ErrRecorded);
                };
                return self.call_rval_vals_raw(RVal::Builtin(bid), None, args, frozen);
            }
            if let Some(perm) = builtin_module_permission(mod_name) {
                if !self.permissions.is_enabled(perm) {
                    let out = self.pool.core.error.begin_msg(
                        "env.permission-denied",
                        ErrorKind::Runtime,
                        Span::default(),
                    );
                    let _ = write!(
                        out,
                        "`{mod_name}.{fn_name}` belongs to `{mod_name}`, which is not enabled in this environment"
                    );
                    return Err(ErrRecorded);
                }
                match perm {
                    Permission::Io => {
                        if let Some(bid) = lookup_rin_io_export(fn_name) {
                            return self.call_rval_vals_raw(RVal::Builtin(bid), None, args, frozen);
                        }
                        let out = self.pool.core.error.begin_msg(
                            "expr.module",
                            ErrorKind::Runtime,
                            Span::default(),
                        );
                        let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
                        write_available(out, "exports", RIN_IO_EXPORT_NAMES.into_iter());
                        return Err(ErrRecorded);
                    }
                }
            }
            let out =
                self.pool
                    .core
                    .error
                    .begin_msg("expr.module", ErrorKind::Runtime, Span::default());
            let _ = write!(out, "unknown module '{mod_name}'");
            write_suggest(
                out,
                mod_name,
                self.modules
                    .loaded_names_with_permissions(self.permissions, self.test_env),
            );
            return Err(ErrRecorded);
        };
        let Obj::Module { exports, .. } = *self.pool.get(mod_id) else {
            unreachable!();
        };
        let Some(callee) = Pool::find_module_export(exports, fn_name) else {
            let out =
                self.pool
                    .core
                    .error
                    .begin_msg("expr.module", ErrorKind::Runtime, Span::default());
            let _ = write!(out, "module '{mod_name}' has no export '{fn_name}'");
            write_available(
                out,
                "exports",
                exports.as_slice().iter().map(|e| e.name.as_str()),
            );
            return Err(ErrRecorded);
        };
        let fn_sig = self.type_env.lookup_module(mod_name).and_then(|(_, menv)| {
            menv.exports_vals
                .get_by(fnv1a_bytes(fn_name.as_bytes()), |k| k.as_str() == fn_name)
                .and_then(|vb| vb.fn_sig)
        });
        self.call_rval_vals_raw(callee, fn_sig, args, frozen)
    }

    fn call_rval_vals_raw(
        &mut self,
        callee: RVal,
        fn_sig: Option<FnSig>,
        args: &[Val],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
        if let Some(sig) = fn_sig {
            let params = sig.params.as_slice();
            if params.len() != args.len() {
                return Err(self.pool.core.err_str(
                    "type.boundary",
                    ErrorKind::Runtime,
                    Span::default(),
                    "wrong number of arguments",
                ));
            }
            for (arg, &(_, pty)) in args.iter().zip(params) {
                check_rval_against_type(
                    arg.0,
                    pty,
                    &self.type_env,
                    &mut self.pool,
                    Span::default(),
                )?;
            }
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut r_args = RawVec::new();
        for &arg in args {
            if r_args
                .push_work(&mut self.pool.work, &mut self.pool.core, arg.0)
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(Span::default()));
            }
        }
        for &v in r_args.as_slice() {
            self.pool.retain_val(v);
        }
        self.pool.retain_val(callee);
        let res = {
            let mut runner = self.runner(None, frozen);
            let res = runner.apply(callee, r_args.as_slice(), Span::default(), CallOrigin::Host);
            runner.pool.release_val(callee);
            for &v in r_args.as_slice() {
                runner.pool.release_val(v);
            }
            res
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        res
    }
}

macro_rules! impl_val_constructors {
    ($ty:ident) => {
        impl $ty<'_> {
            pub fn val_void(&self) -> Val {
                Val(RVal::Void)
            }
            pub fn val_int(&self, n: i64) -> Val {
                Val(RVal::Int(n))
            }
            pub fn val_float(&self, x: f64) -> Val {
                Val(RVal::Float(x))
            }
            pub fn val_bool(&self, b: bool) -> Val {
                Val(RVal::Bool(b))
            }
            pub fn val_char(&self, c: char) -> Val {
                Val(RVal::Char(c))
            }
            pub fn val_none(&self) -> Val {
                Val(RVal::None)
            }
            pub fn val_text(&mut self, s: &str) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_text(s)
            }
            pub fn val_ident(&mut self, s: &str) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_ident(s)
            }
            pub fn val_list(&mut self, items: &[Val]) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_list(items)
            }
            pub fn val_array(&mut self, items: &[Val]) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_array(items)
            }
            pub fn val_tuple(&mut self, items: &[Val]) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_tuple(items)
            }
            pub fn val_struct(
                &mut self,
                name: &str,
                fields: &[(&str, Val)],
            ) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_struct(name, fields)
            }
            pub fn val_variant(
                &mut self,
                type_name: &str,
                variant: &str,
                data: Option<Val>,
            ) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_variant(type_name, variant, data)
            }
            pub fn val_some(&mut self, v: Val) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_some(v)
            }
            pub fn val_ok(&mut self, v: Val) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_ok(v)
            }
            pub fn val_err(&mut self, v: Val) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_err(v)
            }
            pub fn release_val(&mut self, v: Val) {
                self.inner.release_val(v);
            }
            pub(crate) fn retain_val(&mut self, v: Val) {
                self.inner.retain_val(v);
            }
            pub(crate) fn last_result_val(&self) -> Val {
                self.inner.last_result_val()
            }
            pub(crate) fn val_cons(&mut self, head: Val, tail: Val) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_cons(head, tail)
            }
            pub(crate) fn val_i64_array(&mut self, items: &[i64]) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_i64_array(items)
            }
            pub(crate) fn val_f64_array(&mut self, items: &[f64]) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_f64_array(items)
            }
            pub(crate) fn val_struct_set(
                &mut self,
                s: Val,
                field: &str,
                val: Val,
            ) -> Result<Val, ErrorRef<'_>> {
                self.inner.val_struct_set(s, field, val)
            }
            pub fn value_ref(&self, v: Val) -> ValueRef<'_> {
                self.inner.value_ref(v)
            }
        }
    };
}

impl_val_constructors!(Builder);
impl_val_constructors!(Machine);

mod sealed {
    pub trait Sealed {}
    impl Sealed for &str {}
    impl Sealed for crate::TypeHandle {}
}

/// ホスト境界 API（[`Builder::bind`]・[`Builder::bind_val`]・[`Machine::eval_with`]・
/// [`Machine::eval_with_vals`]）の型引数として渡せる型。
///
/// 型式文字列（`&str`）または [`Builder::resolve_type`] で事前解決した [`crate::TypeHandle`] を受け付ける。
pub trait TypeArg: sealed::Sealed + Copy {
    #[doc(hidden)]
    fn bind_val_inner<'b>(
        self,
        builder: &'b mut Builder<'_>,
        name: &str,
        val: Val,
    ) -> Result<(), ErrorRef<'b>>;

    #[doc(hidden)]
    fn eval_with_vals_inner<'m>(
        machine: &'m mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, Val)],
    ) -> Result<ValueRef<'m>, ErrorRef<'m>>;

    #[cfg(feature = "std-value")]
    #[doc(hidden)]
    fn bind_value_inner(
        self,
        builder: &mut Builder<'_>,
        name: &str,
        value: &crate::Value,
    ) -> Result<(), crate::Error>;

    #[cfg(feature = "std-value")]
    #[doc(hidden)]
    fn eval_with_values_inner(
        machine: &mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, crate::Value)],
    ) -> Result<crate::Value, crate::Error>;
}

impl TypeArg for &str {
    #[inline]
    fn bind_val_inner<'b>(
        self,
        builder: &'b mut Builder<'_>,
        name: &str,
        val: Val,
    ) -> Result<(), ErrorRef<'b>> {
        builder.inner.bind_val(name, self, val)
    }

    #[inline]
    fn eval_with_vals_inner<'m>(
        machine: &'m mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, Val)],
    ) -> Result<ValueRef<'m>, ErrorRef<'m>> {
        machine.inner.eval_frozen_ref(source, bindings)
    }

    #[cfg(feature = "std-value")]
    #[inline]
    fn bind_value_inner(
        self,
        builder: &mut Builder<'_>,
        name: &str,
        value: &crate::Value,
    ) -> Result<(), crate::Error> {
        builder.inner.bind(name, self, value)
    }

    #[cfg(feature = "std-value")]
    #[inline]
    fn eval_with_values_inner(
        machine: &mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, crate::Value)],
    ) -> Result<crate::Value, crate::Error> {
        machine.inner.eval_frozen(source, bindings)
    }
}

impl TypeArg for crate::TypeHandle {
    #[inline]
    fn bind_val_inner<'b>(
        self,
        builder: &'b mut Builder<'_>,
        name: &str,
        val: Val,
    ) -> Result<(), ErrorRef<'b>> {
        builder.inner.bind_typed_val(name, self, val)
    }

    #[inline]
    fn eval_with_vals_inner<'m>(
        machine: &'m mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, Val)],
    ) -> Result<ValueRef<'m>, ErrorRef<'m>> {
        machine.inner.eval_frozen_typed_ref(source, bindings)
    }

    #[cfg(feature = "std-value")]
    #[inline]
    fn bind_value_inner(
        self,
        builder: &mut Builder<'_>,
        name: &str,
        value: &crate::Value,
    ) -> Result<(), crate::Error> {
        let (start_live_bytes, replay) = builder.inner.begin_setup_op(false);
        let res = match builder.inner.pool.import(value, Span::default()) {
            Ok(v) => {
                let r = builder.inner.bind_typed_val_inner(name, self, Val(v));
                builder.inner.pool.release_val(v);
                r
            }
            Err(e) => Err(e),
        };
        if let Some(mut rec) = builder.inner.recorder.take() {
            let rec_res = match res {
                Ok(()) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    RVal::Void,
                    &builder.inner.pool,
                ))),
                Err(_) => Err(builder.inner.pool.core.error.as_ref()),
            };
            builder.inner.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Bind {
                    name,
                    type_expr: builder.inner.record_type_for_handle(self),
                    value: crate::record::RecordValueRef::Owned(value),
                },
                rec_res,
                false,
            );
            builder.inner.recorder = Some(rec);
        }
        res.map_err(|_| builder.inner.pool.core.error.to_owned_error())
    }

    #[cfg(feature = "std-value")]
    #[inline]
    fn eval_with_values_inner(
        machine: &mut Machine<'_>,
        source: &str,
        bindings: &[(&str, Self, crate::Value)],
    ) -> Result<crate::Value, crate::Error> {
        let (start_live_bytes, replay) = machine.inner.begin_frozen_op(false);
        let mut imported: Vec<(&str, crate::TypeHandle, Val)> = Vec::with_capacity(bindings.len());
        let mut import_err = false;
        for (name, ty, val) in bindings {
            match machine.inner.pool.import(val, Span::default()) {
                Ok(rv) => imported.push((*name, *ty, Val(rv))),
                Err(_) => {
                    for (_, _, v) in imported.drain(..) {
                        machine.inner.pool.release_val(v.0);
                    }
                    for (bname, _, _) in bindings {
                        if crate::lexer::is_keyword(bname) {
                            let _ = machine.inner.pool.core.err_fmt(
                                "src.keywords",
                                ErrorKind::Runtime,
                                Span::default(),
                                format_args!("cannot bind reserved keyword '{bname}'"),
                            );
                            break;
                        }
                    }
                    import_err = true;
                    break;
                }
            }
        }
        let res = if import_err {
            Err(ErrRecorded)
        } else {
            let r = machine.inner.eval_frozen_typed_raw(source, &imported);
            for (_, _, v) in imported {
                machine.inner.pool.release_val(v.0);
            }
            r
        };
        if let Some(mut rec) = machine.inner.recorder.take() {
            let rec_res = match res {
                Ok(v) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    v,
                    &machine.inner.pool,
                ))),
                Err(_) => Err(machine.inner.pool.core.error.as_ref()),
            };
            let kind = if bindings.is_empty() {
                crate::record::EvalOpKindRef::Eval { source }
            } else {
                crate::record::EvalOpKindRef::EvalWith {
                    source,
                    bindings: crate::record::RecordBindingsRef::from_typed_owned(
                        bindings,
                        &machine.inner.type_env,
                    ),
                }
            };
            machine
                .inner
                .notify_eval_record(&mut rec, start_live_bytes, replay, kind, rec_res);
            machine.inner.recorder = Some(rec);
        }
        let last = match res {
            Ok(v) => v,
            Err(_) => return Err(machine.inner.pool.core.error.to_owned_error()),
        };
        let exported = machine.inner.pool.export(last);
        machine.inner.pool.release_val(last);
        Ok(exported)
    }
}

impl Builder<'_> {
    /// 型式文字列を事前解決し、反復評価・束縛に再利用できる [`crate::TypeHandle`] を返す（システムヒープ不使用）。
    pub fn resolve_type(&mut self, type_expr: &str) -> Result<crate::TypeHandle, ErrorRef<'_>> {
        self.inner.resolve_type(type_expr)
    }

    /// マシン上で構築した [`Val`] を型 `ty`（型式文字列または事前解決済み [`crate::TypeHandle`]）付きで大域変数として束縛する（システムヒープ不使用）。
    pub fn bind_val<T: TypeArg>(
        &mut self,
        name: &str,
        ty: T,
        val: Val,
    ) -> Result<(), ErrorRef<'_>> {
        ty.bind_val_inner(self, name, val)
    }

    /// 大域関数 `defn` のシグネチャを取得する（システムヒープ不使用）。
    pub fn fn_sig(&self, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        self.inner.fn_sig(fn_name)
    }

    /// 読み込み済みモジュールの公開関数 `defn` のシグネチャを取得する（システムヒープ不使用）。
    pub fn fn_sig_in(&self, mod_name: &str, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        self.inner.fn_sig_in(mod_name, fn_name)
    }

    /// 大域束縛の型を取得する（システムヒープ不使用）。
    pub fn type_of(&self, name: &str) -> Option<crate::TypeRef<'_>> {
        self.inner.type_of(name)
    }

    /// 読み込み済みモジュールの公開束縛の型を取得する（システムヒープ不使用）。
    pub fn type_of_in(&self, mod_name: &str, name: &str) -> Option<crate::TypeRef<'_>> {
        self.inner.type_of_in(mod_name, name)
    }

    /// モジュールを読み込み、失敗時は借用エラー [`ErrorRef`] を返す。
    pub fn load_module_ref(&mut self, name: &str, source: &str) -> Result<(), ErrorRef<'_>> {
        self.inner.load_module_ref(name, source)
    }

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（システムヒープ不使用）。
    pub fn load_modules_ref(&mut self, modules: &[(&str, &str)]) -> Result<(), ErrorRef<'_>> {
        self.inner.load_modules_ref(modules)
    }

    /// 読み込み段階で評価し、結果の借用ビュー [`ValueRef`] を返す（システムヒープ不使用）。
    pub fn eval_ref(&mut self, source: &str) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.eval_building_ref(source)
    }

    pub(crate) fn call_ref(
        &mut self,
        fn_name: &str,
        args: &[Val],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.call_vals_ref(fn_name, args, false)
    }

    pub(crate) fn call_in_ref(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Val],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.call_in_vals_ref(mod_name, fn_name, args, false)
    }
}

impl Machine<'_> {
    /// 凍結した環境で評価し、結果の借用ビュー [`ValueRef`] を返す（システムヒープ不使用）。
    pub fn eval_ref(&mut self, source: &str) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.eval_frozen_ref(source, &[])
    }

    /// 凍結した環境で型（型式文字列または事前解決済み [`crate::TypeHandle`]）付き一時束縛 [`Val`] を与えて評価し、借用ビュー [`ValueRef`] を返す（システムヒープ不使用）。
    pub fn eval_with_vals<T: TypeArg>(
        &mut self,
        source: &str,
        bindings: &[(&str, T, Val)],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        T::eval_with_vals_inner(self, source, bindings)
    }

    /// 大域関数 `defn` のシグネチャを取得する（システムヒープ不使用）。
    pub fn fn_sig(&self, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        self.inner.fn_sig(fn_name)
    }

    /// 読み込み済みモジュールの公開関数 `defn` のシグネチャを取得する（システムヒープ不使用）。
    pub fn fn_sig_in(&self, mod_name: &str, fn_name: &str) -> Option<crate::FnSigRef<'_>> {
        self.inner.fn_sig_in(mod_name, fn_name)
    }

    /// 大域束縛の型を取得する（システムヒープ不使用）。
    pub fn type_of(&self, name: &str) -> Option<crate::TypeRef<'_>> {
        self.inner.type_of(name)
    }

    /// 読み込み済みモジュールの公開束縛の型を取得する（システムヒープ不使用）。
    pub fn type_of_in(&self, mod_name: &str, name: &str) -> Option<crate::TypeRef<'_>> {
        self.inner.type_of_in(mod_name, name)
    }

    /// 定義済みの大域関数を [`Val`] 引数で呼び出し、借用ビュー [`ValueRef`] を返す（システムヒープ不使用）。
    pub fn call_ref(&mut self, fn_name: &str, args: &[Val]) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.call_vals_ref(fn_name, args, true)
    }

    /// 読み込み済みモジュールの公開関数を [`Val`] 引数で呼び出し、借用ビュー [`ValueRef`] を返す（システムヒープ不使用）。
    pub fn call_in_ref(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Val],
    ) -> Result<ValueRef<'_>, ErrorRef<'_>> {
        self.inner.call_in_vals_ref(mod_name, fn_name, args, true)
    }
}

macro_rules! impl_io_api {
    ($ty:ident) => {
        impl<'a> $ty<'a> {
            /// `rin:io` の標準入力（`io.stdin`）を設定する（システムヒープ不使用）。
            ///
            /// 確保に失敗した場合は元の設定を維持して `ErrorRef` を返す。
            pub fn set_stdin_ref(&mut self, input: &str) -> Result<(), ErrorRef<'_>> {
                match self
                    .inner
                    .io
                    .set_stdin(&mut self.inner.pool, input, Span::default())
                {
                    Ok(()) => Ok(()),
                    Err(_) => Err(self.inner.pool.core.error.as_ref()),
                }
            }

            /// `rin:io` のコマンドライン引数（`io.args`）を設定する（システムヒープ不使用）。
            ///
            /// 確保に失敗した場合は元の設定を維持して `ErrorRef` を返す。
            pub fn set_args_ref(&mut self, args: &[&str]) -> Result<(), ErrorRef<'_>> {
                match self
                    .inner
                    .io
                    .set_args(&mut self.inner.pool, args, Span::default())
                {
                    Ok(()) => Ok(()),
                    Err(_) => Err(self.inner.pool.core.error.as_ref()),
                }
            }

            /// `rin:io` の標準入力（`io.stdin`）を設定する。
            ///
            /// 確保に失敗した場合は元の設定を維持して `Error` を返す。
            #[cfg(feature = "std-value")]
            pub fn set_stdin(&mut self, input: &str) -> Result<(), Error> {
                self.inner
                    .io
                    .set_stdin(&mut self.inner.pool, input, Span::default())
                    .map_err(|_| self.inner.pool.core.error.to_owned_error())
            }

            /// `rin:io` のコマンドライン引数（`io.args`）を設定する。
            ///
            /// 確保に失敗した場合は元の設定を維持して `Error` を返す。
            #[cfg(feature = "std-value")]
            pub fn set_args(&mut self, args: &[&str]) -> Result<(), Error> {
                self.inner
                    .io
                    .set_args(&mut self.inner.pool, args, Span::default())
                    .map_err(|_| self.inner.pool.core.error.to_owned_error())
            }

            /// 直前の最外側評価・呼び出し・読み込み操作の出力を借用ビューとして返す（システムヒープ不使用）。
            ///
            /// `Permission::Io` が無効な場合、または出力先シンクを設定している場合は常に空文字列を返す。
            /// 評価結果やエラーを消さない。
            pub fn output(&self) -> &str {
                self.inner
                    .io
                    .output_str(self.inner.permissions.is_enabled(Permission::Io))
            }

            /// 直前の最外側評価・呼び出し・読み込み操作の出力を所有 `String` として取り出し、バッファを空にする。
            ///
            /// `Permission::Io` が無効な場合、または出力先シンクを設定している場合は常に空文字列を返す。
            /// 評価結果やエラーを消さない。
            #[cfg(feature = "std-value")]
            pub fn take_output(&mut self) -> String {
                let s = self.output().to_owned();
                self.inner.io.reset_output(&mut self.inner.pool);
                s
            }

            /// 出力先シンクを設定する（`None` でバッファ方式に戻す）。
            ///
            /// シンク設定時はバッファを空にする。
            pub fn set_output_sink(&mut self, sink: Option<&'a mut dyn OutputSink>) {
                self.inner.io.reset_output(&mut self.inner.pool);
                self.inner.io.sink = sink.map(OutputTarget::Rust);
            }

            /// 指定した完全パスのモジュールがすでに登録済みかを返す。
            pub fn has_loaded_module(&self, name: &str) -> bool {
                self.inner.modules.get_val(name).is_some()
            }

            /// 直前の `eval_ref` の結果を、直前評価の残余 `steps` と通常の作業領域上限内で
            /// `[value.display]` 形式として `sink` へストリーミング出力する。
            ///
            /// 表示に失敗した場合も環境の束縛やモジュール状態は変更しない。
            pub fn format_last_result(
                &mut self,
                sink: &mut dyn OutputSink,
            ) -> Result<(), ErrorRef<'_>> {
                self.inner
                    .format_last_result_with_budget(false, false, sink)
                    .map(|_| ())
            }

            /// 直前の `eval_ref` の結果が `err(v)` であれば、`v` を直前評価の残余 `steps` と
            /// 通常の作業領域上限内で `[io.format]` 形式として `sink` へストリーミング出力し `Ok(true)` を返す。
            /// `err(...)` でなければ何も出力せず `Ok(false)` を返す。
            pub fn format_last_err(
                &mut self,
                sink: &mut dyn OutputSink,
            ) -> Result<bool, ErrorRef<'_>> {
                self.inner.format_last_result_with_budget(true, true, sink)
            }

            /// C FFI 用に逆順イテレータから `args` をゼロヒープで設定する。
            pub(crate) fn set_args_rev_iter_ref<'s>(
                &mut self,
                rev_args: impl Iterator<Item = &'s str>,
            ) -> Result<(), ErrorRef<'_>> {
                match self.inner.io.set_args_rev_iter(
                    &mut self.inner.pool,
                    rev_args,
                    Span::default(),
                ) {
                    Ok(()) => Ok(()),
                    Err(_) => Err(self.inner.pool.core.error.as_ref()),
                }
            }

            /// C FFI 用の出力先シンクを設定する（`None` でバッファ方式に戻す）。
            pub(crate) fn set_c_output_sink(
                &mut self,
                write: Option<unsafe extern "C" fn(*mut std::ffi::c_void, *const u8, usize)>,
                user_data: *mut std::ffi::c_void,
            ) {
                self.inner.io.reset_output(&mut self.inner.pool);
                self.inner.io.sink = write.map(|write| OutputTarget::C { write, user_data });
            }
        }
    };
}

impl_io_api!(Builder);
impl_io_api!(Machine);
