//! ホスト提供モジュールの読み込みとモジュール内の呼び出し。
#[cfg(feature = "std-value")]
use std::fmt::Write;

mod batch;
mod nested;
mod preflight;

use super::*;

impl EnvState<'_> {
    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する（所有エラー返却）。
    #[cfg(feature = "std-value")]
    pub(super) fn load_module(&mut self, name: &str, source: &str) -> Result<(), Error> {
        let (start_live_bytes, replay) = self.begin_setup_op(true);
        let res = self.load_module_inner(name, source);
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
                crate::record::SetupOpKindRef::LoadModule { name, source },
                rec_res,
                true,
            );
            self.recorder = Some(rec);
        }
        res.map_err(|_| self.pool.core.error.to_owned_error())
    }

    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する（借用エラー返却・記録付き）。
    pub(super) fn load_module_ref(&mut self, name: &str, source: &str) -> Result<(), ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_setup_op(false);
        let res = self.load_module_inner(name, source);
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
                crate::record::SetupOpKindRef::LoadModule { name, source },
                rec_res,
                true,
            );
            self.recorder = Some(rec);
        }
        match res {
            Ok(()) => Ok(()),
            Err(_) => Err(self.pool.core.error.as_ref()),
        }
    }

    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する（システムヒープ不使用）。
    pub(super) fn load_module_inner(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(), ErrRecorded> {
        self.io.reset_output(&mut self.pool);
        self.load_module_inner_with_id(name, source).map(|_| ())
    }

    pub(super) fn load_module_inner_with_id(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<u32, ErrRecorded> {
        if !crate::lexer::is_valid_module_path(name) {
            return Err(self.pool.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                Span::default(),
                format_args!("invalid module path '{name}'"),
            ));
        }
        if crate::lexer::is_builtin_module_path(name) {
            return Err(self.pool.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                Span::default(),
                format_args!("cannot load module with reserved 'rin:' prefix '{name}'"),
            ));
        }
        if self.modules.get_val(name).is_some() {
            return Err(self.pool.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                Span::default(),
                format_args!("module '{name}' is already loaded"),
            ));
        }
        let mod_id = match self.modules.ensure_module(&mut self.pool, name) {
            Ok(id) => id,
            Err(e) => {
                self.pool.core.error.resolve_module(Some(name));
                return Err(e);
            }
        };
        let mark = self.pool.work.mark(&self.pool.core);
        let exprs =
            match parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false) {
                Ok(e) => e,
                Err(e) => {
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    self.pool.core.error.resolve_module(Some(name));
                    return Err(e);
                }
            };
        if let Err(e) = self.ensure_builtin_modules_for_exprs(exprs.as_slice()) {
            self.pool.work.rewind(&mut self.pool.core, mark);
            self.pool.core.error.resolve_module(Some(name));
            return Err(e);
        }
        let type_snap = self.type_env.snapshot();
        let chunk = match (|| {
            check_program_work(
                exprs.as_slice(),
                &mut self.type_env,
                &mut self.pool.perm,
                &mut self.pool.work,
                &mut self.pool.core,
                CheckOptions {
                    frozen: false,
                    strict_defn_annotations: true,
                    module_name: Some(name),
                    test_mode: false,
                    commit: true,
                    extra_bindings: &[],
                    extra_binding_exprs: &[],
                },
            )?;
            compile_program(
                exprs.as_slice(),
                Some(mod_id),
                &mut self.syms,
                &mut self.pool,
                &self.globals,
                false,
            )
        })() {
            Ok(chunk) => chunk,
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.pool.work.rewind(&mut self.pool.core, mark);
                self.pool.core.error.resolve_module(Some(name));
                return Err(e);
            }
        };
        self.modules.clear_env(mod_id, &mut self.pool);
        let run_res = {
            let mut runner = self.runner(Some(mod_id), false);
            match runner.run_top_chunk(&chunk) {
                Ok(v) => {
                    runner.pool.release_val(v);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        };
        if let Err(e) = run_res {
            self.type_env.rollback(type_snap);
            self.pool.work.rewind(&mut self.pool.core, mark);
            self.modules.clear_env(mod_id, &mut self.pool);
            self.pool.core.error.resolve_module(Some(name));
            return Err(e);
        }
        // `TypeEnv` が確定済みのソート済み公開値一覧（自モジュール定義のみ・再公開なし）から
        // ランタイムの `Obj::Module` 公開表を構築する。
        let export_count = self
            .type_env
            .lookup_module(name)
            .map_or(0, |(_, menv)| menv.export_val_names.len());
        let mut export_pairs: RawVec<(&str, RVal)> = RawVec::new();
        if export_count > 0
            && export_pairs
                .reserve_work(&mut self.pool.work, &mut self.pool.core, export_count)
                .is_none()
        {
            self.type_env.rollback(type_snap);
            self.pool.work.rewind(&mut self.pool.core, mark);
            self.modules.clear_env(mod_id, &mut self.pool);
            let e = self.pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            );
            self.pool.core.error.resolve_module(Some(name));
            return Err(e);
        }
        for i in 0..export_count {
            let sym_name = self
                .type_env
                .lookup_module(name)
                .expect("module committed")
                .1
                .export_val_names
                .as_slice()[i]
                .as_str();
            if let Some(val) = self
                .syms
                .get(sym_name)
                .and_then(|id| self.modules.env(mod_id).get(id))
            {
                let _ = export_pairs.push_work(
                    &mut self.pool.work,
                    &mut self.pool.core,
                    (sym_name, val),
                );
            }
        }
        for &(_, v) in export_pairs.as_slice() {
            self.pool.retain_val(v);
        }
        let mod_obj_res =
            self.pool
                .alloc_module_owned(name, export_pairs.as_slice(), Span::default());
        self.pool.work.rewind(&mut self.pool.core, mark);
        let mod_obj_id = match mod_obj_res {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.modules.clear_env(mod_id, &mut self.pool);
                self.pool.core.error.resolve_module(Some(name));
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(mod_id)
    }

    /// 読み込み済みモジュールの公開関数をソース再解析なしで直接呼び出す。
    #[cfg(feature = "std-value")]
    pub(super) fn call_in(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Value],
        frozen: bool,
    ) -> Result<Value, Error> {
        let rec_start = if frozen {
            Some(self.begin_frozen_op(true))
        } else {
            None
        };
        let res = self.call_in_raw(mod_name, fn_name, args, frozen);
        if let Some((start_live_bytes, replay)) = rec_start
            && let Some(mut rec) = self.recorder.take()
        {
            let rec_res = match res {
                Ok(v) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    v, &self.pool,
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
                    args: crate::record::RecordArgsRef::from_owned(args),
                },
                rec_res,
            );
            self.recorder = Some(rec);
        }
        let val = match res {
            Ok(v) => v,
            Err(_) => return Err(self.pool.core.error.to_owned_error()),
        };
        let exported = self.pool.export(val);
        self.pool.release_val(val);
        Ok(exported)
    }

    #[cfg(feature = "std-value")]
    fn call_in_raw(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Value],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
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
                return self.call_rval_raw(RVal::Builtin(bid), None, args, frozen);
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
                    RinMathExport::Fn(bid) => self.call_rval_raw(
                        RVal::Builtin(bid),
                        Some(math_unary_fn_sig()),
                        args,
                        frozen,
                    ),
                    RinMathExport::ConstF64(v) => {
                        self.call_rval_raw(RVal::Float(v), None, args, frozen)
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
                return self.call_rval_raw(RVal::Builtin(bid), None, args, frozen);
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
                return self.call_rval_raw(RVal::Builtin(bid), None, args, frozen);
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
                            return self.call_rval_raw(RVal::Builtin(bid), None, args, frozen);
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
            write_available(out, "exports", exports.iter().map(|e| e.name.as_str()));
            return Err(ErrRecorded);
        };
        let fn_sig = self.type_env.lookup_module(mod_name).and_then(|(_, menv)| {
            menv.exports_vals
                .get_by(fnv1a_bytes(fn_name.as_bytes()), |k| k.as_str() == fn_name)
                .and_then(|vb| vb.fn_sig)
        });
        self.call_rval_raw(callee, fn_sig, args, frozen)
    }
}
