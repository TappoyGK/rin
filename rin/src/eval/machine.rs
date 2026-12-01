//! `Builder`・`Machine` の生成・凍結・評価・ホスト呼び出しと後始末。
#[cfg(feature = "std-value")]
use std::fmt::Write;

use super::*;

impl<'a> Builder<'a> {
    /// 実行上限・メモリ領域設定・権限許可集合を指定して読み込み段階の新しい環境を生成する。
    pub fn new(config: Config, alloc: &'a mut dyn Allocator) -> Self {
        Self {
            inner: EnvState::new(config, alloc),
        }
    }

    /// この環境で許可されている権限付き組み込みモジュールの集合を返す。
    pub fn permissions(&self) -> Permissions {
        self.inner.permissions
    }

    /// 組み込み数学関数で積和融合（FMA）を使うかを設定する。既定は [`MathFma::Strict`]。
    pub fn set_math_fma(&mut self, mode: MathFma) {
        self.inner.math_fma = mode;
    }

    /// 現在の組み込み数学関数の FMA 設定を返す。
    pub fn math_fma(&self) -> MathFma {
        self.inner.math_fma
    }

    /// ホストの値を型 `ty`（型式文字列または事前解決済み [`crate::TypeHandle`]）付きで大域変数として束縛する（既存名・組み込み名・読み込み済みモジュール名との衝突はエラー）。
    #[cfg(feature = "std-value")]
    pub fn bind<T: super::TypeArg>(
        &mut self,
        name: &str,
        ty: T,
        value: &Value,
    ) -> Result<(), Error> {
        ty.bind_value_inner(self, name, value)
    }

    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する。
    #[cfg(feature = "std-value")]
    pub fn load_module(&mut self, name: &str, source: &str) -> Result<(), Error> {
        self.inner.load_module(name, source)
    }

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする。
    #[cfg(feature = "std-value")]
    pub fn load_modules(&mut self, modules: &[(&str, &str)]) -> Result<(), Error> {
        self.inner.load_modules(modules)
    }

    /// 読み込み段階の環境でソースを評価する（`def`・`defn`・`import` 等を許可する）。
    #[cfg(feature = "std-value")]
    pub fn eval(&mut self, source: &str) -> Result<Value, Error> {
        self.inner.eval_building(source)
    }

    /// 現在内部プール上で生存しているオブジェクトの概算バイト数を返す。
    pub fn live_bytes(&self) -> usize {
        self.inner.pool.live_bytes()
    }

    /// 大域環境と読み込み済みモジュールを凍結し、実行段階の [`Machine`] へ移行する（失敗しない・システムヒープ不使用）。
    pub fn into_machine(mut self) -> Machine<'a> {
        let (start_live_bytes, replay) = self.inner.begin_setup_op(true);
        self.inner.pool.freeze_perm();
        if let Some(mut rec) = self.inner.recorder.take() {
            let rec_res = Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                RVal::Void,
                &self.inner.pool,
            )));
            self.inner.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Freeze,
                rec_res,
                false,
            );
            self.inner.recorder = Some(rec);
        }
        Machine { inner: self.inner }
    }

    /// 大域環境と読み込み済みモジュールを凍結し、実行段階の [`Machine`] へ移行する。
    #[cfg(feature = "std-value")]
    pub fn freeze(mut self) -> Result<Machine<'a>, Error> {
        let (start_live_bytes, replay) = self.inner.begin_setup_op(true);
        self.check_freeze()?;
        self.inner.pool.freeze_perm();
        if let Some(mut rec) = self.inner.recorder.take() {
            let rec_res = Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                RVal::Void,
                &self.inner.pool,
            )));
            self.inner.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Freeze,
                rec_res,
                false,
            );
            self.inner.recorder = Some(rec);
        }
        Ok(Machine { inner: self.inner })
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn check_freeze(&self) -> Result<(), Error> {
        Ok(())
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn new_for_test(config: Config, alloc: &'a mut dyn Allocator) -> Self {
        let mut inner = EnvState::new(config, alloc);
        inner.test_env = true;
        inner.type_env.set_test_env(true);
        inner.test_failures = Some(crate::test::TestFailureLog::default());
        Self { inner }
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn take_test_failures(&mut self) -> (Vec<crate::test::CheckFailure>, usize) {
        match self.inner.test_failures.as_mut() {
            Some(log) => (
                std::mem::take(&mut log.failures),
                std::mem::take(&mut log.omitted_failures),
            ),
            None => (Vec::new(), 0),
        }
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn run_test(
        &mut self,
        setup: &[crate::ast::Expr],
        body: &[crate::ast::Expr],
    ) -> Result<(), Error> {
        self.inner.run_test(setup, body)
    }

    #[cfg(all(test, feature = "std-value"))]
    pub(crate) fn call_in(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        self.inner.call_in(mod_name, fn_name, args, false)
    }
}

impl<'a> Machine<'a> {
    /// この環境で許可されている権限付き組み込みモジュールの集合を返す。
    pub fn permissions(&self) -> Permissions {
        self.inner.permissions
    }

    /// 組み込み数学関数で積和融合（FMA）を使うかを設定する。既定は [`MathFma::Strict`]。
    pub fn set_math_fma(&mut self, mode: MathFma) {
        self.inner.math_fma = mode;
    }

    /// 現在の組み込み数学関数の FMA 設定を返す。
    pub fn math_fma(&self) -> MathFma {
        self.inner.math_fma
    }

    /// 凍結した環境でソースを評価する。
    ///
    /// `def`・`defn`・`import`・`export` を含むソースは評価前に `[env.frozen]` の構文エラーとする。
    /// 読み込み済みのすべてのモジュールは `import` なしで `mod_name.symbol` として参照できる。
    #[cfg(feature = "std-value")]
    pub fn eval(&mut self, source: &str) -> Result<Value, Error> {
        self.inner.eval_frozen(source, &[])
    }

    /// 凍結した環境で、この 1 回の評価にだけ有効な型（型式文字列または事前解決済み [`crate::TypeHandle`]）付き初期束縛 `bindings` を与えてソースを評価する。
    ///
    /// 評価の成否にかかわらず、大域環境・読み込み済みモジュールは変更せず、一時束縛は終了時に解放する。
    #[cfg(feature = "std-value")]
    pub fn eval_with<T: super::TypeArg>(
        &mut self,
        source: &str,
        bindings: &[(&str, T, Value)],
    ) -> Result<Value, Error> {
        T::eval_with_values_inner(self, source, bindings)
    }

    /// 定義済みの大域関数をソース再解析なしで直接呼び出す。
    #[cfg(feature = "std-value")]
    pub fn call(&mut self, fn_name: &str, args: &[Value]) -> Result<Value, Error> {
        self.inner.call(fn_name, args, true)
    }

    /// 読み込み済みモジュールの公開関数をソース再解析なしで直接呼び出す。
    #[cfg(feature = "std-value")]
    pub fn call_in(
        &mut self,
        mod_name: &str,
        fn_name: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        self.inner.call_in(mod_name, fn_name, args, true)
    }

    /// 現在内部プール上で生存しているオブジェクトの概算バイト数を返す。
    pub fn live_bytes(&self) -> usize {
        self.inner.pool.live_bytes()
    }
}

impl<'a> EnvState<'a> {
    pub(super) fn new(config: Config, alloc: &'a mut dyn Allocator) -> Self {
        Self {
            config,
            limits: config.limits,
            permissions: config.permissions,
            test_env: false,
            math_fma: MathFma::default(),
            pool: Pool::with_config(alloc, config.limits.memory_bytes, config.memory),
            syms: SymTable::new(),
            globals: EnvSlots::new(),
            global_sigs: RawVec::new(),
            shadowed_global_sigs: RawVec::new(),
            modules: ModuleTable::new(),
            type_env: TypeEnv::with_permissions(config.permissions),
            last_result: RVal::Void,
            last_steps_left: config.limits.steps,
            io: IoState::new(),
            recorder: None,
            has_started: false,
            live_host_handles: 0,
            setup_resource_verified: true,
            last_op_prev_output_buffered: false,
            #[cfg(feature = "std-value")]
            test_failures: None,
        }
    }

    /// 指定パスの組み込みモジュール（純粋組み込み・許可済み権限付き組み込み・テスト組み込み）を未登録なら登録する。
    pub(super) fn ensure_builtin_module(&mut self, path: &str) -> Result<(), ErrRecorded> {
        if self.modules.get_val(path).is_some() {
            return Ok(());
        }
        if path == "rin:core" {
            return self.register_rin_core();
        }
        if path == "rin:math" {
            return self.register_rin_math();
        }
        if path == "rin:text" {
            return self.register_rin_text();
        }
        if path == "rin:test" && self.test_env {
            return self.register_rin_test();
        }
        if let Some(perm) = builtin_module_permission(path)
            && self.permissions.is_enabled(perm)
        {
            return match perm {
                Permission::Io => self.register_rin_io(),
            };
        }
        Ok(())
    }

    /// ソース先頭の `import` 列が参照する組み込みモジュールをオンデマンド登録する。
    pub(super) fn ensure_builtin_modules_for_exprs(
        &mut self,
        exprs: &[crate::ast::Expr],
    ) -> Result<(), ErrRecorded> {
        for expr in exprs {
            let crate::ast::ExprKind::Import(imp) = expr.kind else {
                break;
            };
            let path = imp.as_ref().path.as_str();
            if crate::lexer::is_builtin_module_path(path) {
                self.ensure_builtin_module(path)?;
            }
        }
        Ok(())
    }

    fn register_rin_text(&mut self) -> Result<(), ErrRecorded> {
        let name = "rin:text";
        let mod_id = self.modules.ensure_module(&mut self.pool, name)?;
        let snap = self.type_env.snapshot();
        let mut exports_vals: RawMap<RawStr, ValBinding> = RawMap::new();
        let mut export_val_names: RawVec<RawStr> = RawVec::new();
        let mut runtime_exports: [(&str, RVal); 13] = [("", RVal::Void); 13];
        for (idx, &ename) in RIN_TEXT_EXPORT_NAMES.iter().enumerate() {
            if self.syms.intern(&mut self.pool, ename).is_none() {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            let bid = lookup_rin_text_export(ename).expect("rin:text export");
            let raw = RawStr::from_static(ename);
            let h = fnv1a_bytes(ename.as_bytes());
            let vb = ValBinding {
                ty: ty_for_builtin(bid),
                fn_sig: None,
            };
            if exports_vals
                .insert_perm(
                    &mut self.pool.perm,
                    &mut self.pool.core,
                    h,
                    raw,
                    vb,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
                || export_val_names
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, raw)
                    .is_none()
            {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            runtime_exports[idx] = (ename, RVal::Builtin(bid));
        }
        let mod_name_raw = RawStr::from_static(name);
        if let Err(e) = self.type_env.define_module(
            &mut self.pool.perm,
            &mut self.pool.core,
            ModuleTypeEnv {
                name: mod_name_raw,
                exports_vals,
                exports_types: RawMap::new(),
                export_val_names,
                export_type_names: RawVec::new(),
            },
            Span::default(),
        ) {
            self.type_env.rollback(snap);
            return Err(e);
        }
        let mod_obj_id = match self
            .pool
            .alloc_module_owned(name, &runtime_exports, Span::default())
        {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(())
    }

    fn register_rin_test(&mut self) -> Result<(), ErrRecorded> {
        let name = "rin:test";
        let mod_id = self.modules.ensure_module(&mut self.pool, name)?;
        let snap = self.type_env.snapshot();
        let mut exports_vals: RawMap<RawStr, ValBinding> = RawMap::new();
        let mut export_val_names: RawVec<RawStr> = RawVec::new();
        let mut runtime_exports: [(&str, RVal); 5] = [("", RVal::Void); 5];
        for (idx, &ename) in RIN_TEST_EXPORT_NAMES.iter().enumerate() {
            if self.syms.intern(&mut self.pool, ename).is_none() {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            let bid = lookup_rin_test_export(ename).expect("rin:test export");
            let raw = RawStr::from_static(ename);
            let h = fnv1a_bytes(ename.as_bytes());
            let vb = ValBinding {
                ty: ty_for_builtin(bid),
                fn_sig: None,
            };
            if exports_vals
                .insert_perm(
                    &mut self.pool.perm,
                    &mut self.pool.core,
                    h,
                    raw,
                    vb,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
                || export_val_names
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, raw)
                    .is_none()
            {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            runtime_exports[idx] = (ename, RVal::Builtin(bid));
        }
        let menv = ModuleTypeEnv {
            name: RawStr::from_static(name),
            exports_vals,
            exports_types: RawMap::new(),
            export_val_names,
            export_type_names: RawVec::new(),
        };
        if let Err(e) = self.type_env.define_module(
            &mut self.pool.perm,
            &mut self.pool.core,
            menv,
            Span::default(),
        ) {
            self.type_env.rollback(snap);
            return Err(e);
        }
        let mod_obj_id = match self
            .pool
            .alloc_module_owned(name, &runtime_exports, Span::default())
        {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(())
    }

    fn register_rin_core(&mut self) -> Result<(), ErrRecorded> {
        let name = "rin:core";
        let mod_id = self.modules.ensure_module(&mut self.pool, name)?;
        let snap = self.type_env.snapshot();
        let mut exports_vals: RawMap<RawStr, ValBinding> = RawMap::new();
        let mut export_val_names: RawVec<RawStr> = RawVec::new();
        let mut runtime_exports: [(&str, RVal); STATIC_SYM_COUNT as usize] =
            [("", RVal::Void); STATIC_SYM_COUNT as usize];
        for (idx, &bid) in BuiltinId::CORE_ALL.iter().enumerate() {
            let ename = bid.name();
            let raw = RawStr::from_static(ename);
            let h = fnv1a_bytes(ename.as_bytes());
            let vb = ValBinding {
                ty: ty_for_builtin(bid),
                fn_sig: None,
            };
            if exports_vals
                .insert_perm(
                    &mut self.pool.perm,
                    &mut self.pool.core,
                    h,
                    raw,
                    vb,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
                || export_val_names
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, raw)
                    .is_none()
            {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            runtime_exports[idx] = (ename, RVal::Builtin(bid));
        }
        runtime_exports.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let menv = ModuleTypeEnv {
            name: RawStr::from_static(name),
            exports_vals,
            exports_types: RawMap::new(),
            export_val_names,
            export_type_names: RawVec::new(),
        };
        if let Err(e) = self.type_env.define_module(
            &mut self.pool.perm,
            &mut self.pool.core,
            menv,
            Span::default(),
        ) {
            self.type_env.rollback(snap);
            return Err(e);
        }
        let mod_obj_id = match self
            .pool
            .alloc_module_owned(name, &runtime_exports, Span::default())
        {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(())
    }

    fn register_rin_math(&mut self) -> Result<(), ErrRecorded> {
        let name = "rin:math";
        let mod_id = self.modules.ensure_module(&mut self.pool, name)?;
        let snap = self.type_env.snapshot();
        let fn_ty = match self.type_env.alloc_type(
            &mut self.pool.perm,
            &mut self.pool.core,
            math_unary_fn_type_node(),
            Span::default(),
        ) {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        let fn_sig = math_unary_fn_sig();
        let mut exports_vals: RawMap<RawStr, ValBinding> = RawMap::new();
        let mut export_val_names: RawVec<RawStr> = RawVec::new();
        let mut runtime_exports: [(&str, RVal); 6] = [("", RVal::Void); 6];
        for (idx, &ename) in RIN_MATH_EXPORT_NAMES.iter().enumerate() {
            if self.syms.intern(&mut self.pool, ename).is_none() {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            let raw = RawStr::from_static(ename);
            let h = fnv1a_bytes(ename.as_bytes());
            let (vb, rval) = match lookup_rin_math_export(ename).expect("rin:math export") {
                RinMathExport::Fn(bid) => (
                    ValBinding {
                        ty: fn_ty,
                        fn_sig: Some(fn_sig),
                    },
                    RVal::Builtin(bid),
                ),
                RinMathExport::ConstF64(v) => (
                    ValBinding {
                        ty: TY_F64,
                        fn_sig: None,
                    },
                    RVal::Float(v),
                ),
            };
            if exports_vals
                .insert_perm(
                    &mut self.pool.perm,
                    &mut self.pool.core,
                    h,
                    raw,
                    vb,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
                || export_val_names
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, raw)
                    .is_none()
            {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            runtime_exports[idx] = (ename, rval);
        }
        let menv = ModuleTypeEnv {
            name: RawStr::from_static(name),
            exports_vals,
            exports_types: RawMap::new(),
            export_val_names,
            export_type_names: RawVec::new(),
        };
        if let Err(e) = self.type_env.define_module(
            &mut self.pool.perm,
            &mut self.pool.core,
            menv,
            Span::default(),
        ) {
            self.type_env.rollback(snap);
            return Err(e);
        }
        let mod_obj_id = match self
            .pool
            .alloc_module_owned(name, &runtime_exports, Span::default())
        {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(())
    }

    fn register_rin_io(&mut self) -> Result<(), ErrRecorded> {
        let name = "rin:io";
        let mod_id = self.modules.ensure_module(&mut self.pool, name)?;
        let snap = self.type_env.snapshot();
        let mut exports_vals: RawMap<RawStr, ValBinding> = RawMap::new();
        let mut export_val_names: RawVec<RawStr> = RawVec::new();
        let mut runtime_exports: [(&str, RVal); 8] = [("", RVal::Void); 8];
        for (idx, &ename) in RIN_IO_EXPORT_NAMES.iter().enumerate() {
            if self.syms.intern(&mut self.pool, ename).is_none() {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            let bid = lookup_rin_io_export(ename).expect("rin:io export");
            let raw = RawStr::from_static(ename);
            let h = fnv1a_bytes(ename.as_bytes());
            let vb = ValBinding {
                ty: ty_for_builtin(bid),
                fn_sig: None,
            };
            if exports_vals
                .insert_perm(
                    &mut self.pool.perm,
                    &mut self.pool.core,
                    h,
                    raw,
                    vb,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
                || export_val_names
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, raw)
                    .is_none()
            {
                self.type_env.rollback(snap);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            runtime_exports[idx] = (ename, RVal::Builtin(bid));
        }
        let menv = ModuleTypeEnv {
            name: RawStr::from_static(name),
            exports_vals,
            exports_types: RawMap::new(),
            export_val_names,
            export_type_names: RawVec::new(),
        };
        if let Err(e) = self.type_env.define_module(
            &mut self.pool.perm,
            &mut self.pool.core,
            menv,
            Span::default(),
        ) {
            self.type_env.rollback(snap);
            return Err(e);
        }
        let mod_obj_id = match self
            .pool
            .alloc_module_owned(name, &runtime_exports, Span::default())
        {
            Ok(id) => id,
            Err(e) => {
                self.type_env.rollback(snap);
                return Err(e);
            }
        };
        if let Some(prev) = self.modules.set_val(mod_id, RVal::Obj(mod_obj_id)) {
            self.pool.release_val(prev);
        }
        Ok(())
    }

    #[inline(always)]
    pub(super) fn global_fn_sig(&self, sym_id: u32) -> Option<FnSig> {
        if sym_id >= STATIC_SYM_COUNT {
            let idx = (sym_id - STATIC_SYM_COUNT) as usize;
            if idx < self.global_sigs.len() {
                self.global_sigs.get_copy(idx)
            } else {
                None
            }
        } else {
            let idx = sym_id as usize;
            if idx < self.shadowed_global_sigs.len() {
                self.shadowed_global_sigs.get_copy(idx)
            } else {
                None
            }
        }
    }

    pub(super) fn reserve_global_sigs_for_exprs(
        &mut self,
        exprs: &[crate::ast::Expr],
    ) -> Result<(), ErrRecorded> {
        let mut max_dyn = None::<usize>;
        let mut max_shadow = None::<usize>;
        for e in exprs {
            if let crate::ast::ExprKind::Defn(d) = &e.kind
                && let Some(sym_id) = self.syms.get(d.name.as_str())
            {
                if sym_id >= STATIC_SYM_COUNT {
                    let idx = (sym_id - STATIC_SYM_COUNT) as usize;
                    max_dyn = Some(max_dyn.map_or(idx, |m| m.max(idx)));
                } else {
                    let idx = sym_id as usize;
                    max_shadow = Some(max_shadow.map_or(idx, |m| m.max(idx)));
                }
            }
        }
        if let Some(target) = max_dyn {
            while self.global_sigs.len() <= target {
                if self
                    .global_sigs
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, None)
                    .is_none()
                {
                    return Err(self.pool.core.err_oom(Span::default()));
                }
            }
        }
        if let Some(target) = max_shadow {
            while self.shadowed_global_sigs.len() <= target {
                if self
                    .shadowed_global_sigs
                    .push_perm(&mut self.pool.perm, &mut self.pool.core, None)
                    .is_none()
                {
                    return Err(self.pool.core.err_oom(Span::default()));
                }
            }
        }
        Ok(())
    }

    pub(super) fn populate_global_sigs_for_exprs(&mut self, exprs: &[crate::ast::Expr]) {
        for e in exprs {
            if let crate::ast::ExprKind::Defn(d) = &e.kind
                && let Some(sym_id) = self.syms.get(d.name.as_str())
            {
                let sig = self
                    .type_env
                    .lookup_root_val(d.name.as_str())
                    .and_then(|vb| vb.fn_sig);
                if sym_id >= STATIC_SYM_COUNT {
                    let idx = (sym_id - STATIC_SYM_COUNT) as usize;
                    if let Some(slot) = self.global_sigs.as_mut_slice().get_mut(idx) {
                        *slot = sig;
                    }
                } else {
                    let idx = sym_id as usize;
                    if let Some(slot) = self.shadowed_global_sigs.as_mut_slice().get_mut(idx) {
                        *slot = sig;
                    }
                }
            }
        }
    }

    #[cfg(feature = "std-value")]
    pub(super) fn bind(&mut self, name: &str, type_expr: &str, value: &Value) -> Result<(), Error> {
        let (start_live_bytes, replay) = self.begin_setup_op(true);
        let res = self.bind_inner(name, type_expr, value);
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
                    value: crate::record::RecordValueRef::Owned(value),
                },
                rec_res,
                false,
            );
            self.recorder = Some(rec);
        }
        res.map_err(|_| self.pool.core.error.to_owned_error())
    }

    #[cfg(feature = "std-value")]
    fn bind_inner(
        &mut self,
        name: &str,
        type_expr: &str,
        value: &Value,
    ) -> Result<(), ErrRecorded> {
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
        let rval = self.pool.import(value, Span::default())?;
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
            check_rval_against_type(rval, tid, &self.type_env, &mut self.pool, Span::default())?;
            Ok::<_, ErrRecorded>(tid)
        })() {
            Ok::<_, ErrRecorded>(tid) => tid,
            Err(e) => {
                self.type_env.rollback(type_snap);
                self.pool.work.rewind(&mut self.pool.core, mark);
                self.pool.release_val(rval);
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
            self.pool.release_val(rval);
            return Err(ErrRecorded);
        }
        if self
            .globals
            .set(&mut self.pool, id, rval, Span::default())
            .is_err()
        {
            self.type_env.rollback(type_snap);
            self.pool.release_val(rval);
            return Err(ErrRecorded);
        }
        Ok(())
    }

    #[cfg(feature = "std-value")]
    pub(super) fn eval_building(&mut self, source: &str) -> Result<Value, Error> {
        let (start_live_bytes, replay) = self.begin_setup_op(true);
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
                let val = {
                    let mut runner = self.runner(None, false);
                    runner.run_top_chunk(&chunk)?
                };
                self.populate_global_sigs_for_exprs(exprs.as_slice());
                Ok::<_, ErrRecorded>(val)
            })();
            if inner.is_err() {
                self.type_env.rollback(type_snap);
            }
            inner
        })();
        self.pool.work.rewind(&mut self.pool.core, mark);
        if let Some(mut rec) = self.recorder.take() {
            let rec_res = match res {
                Ok(v) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    v, &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            self.notify_setup_op(
                &mut rec,
                start_live_bytes,
                replay,
                crate::record::SetupOpKindRef::Eval { source },
                rec_res,
                true,
            );
            self.recorder = Some(rec);
        }
        let last = match res {
            Ok(v) => v,
            Err(_) => return Err(self.pool.core.error.to_owned_error()),
        };
        let exported = self.pool.export(last);
        self.pool.release_val(last);
        Ok(exported)
    }

    #[cfg(feature = "std-value")]
    pub(super) fn eval_frozen(
        &mut self,
        source: &str,
        bindings: &[(&str, &str, Value)],
    ) -> Result<Value, Error> {
        let (start_live_bytes, replay) = self.begin_frozen_op(true);
        self.io.reset_output(&mut self.pool);
        let outer_mark = self.pool.work.mark(&self.pool.core);
        let res = self.eval_frozen_inner(source, bindings);
        self.syms.clear_temp();
        self.pool.work.rewind(&mut self.pool.core, outer_mark);
        if let Some(mut rec) = self.recorder.take() {
            let rec_res = match res {
                Ok(v) => Ok(crate::record::RecordValueRef::Pool(ValueRef::new(
                    v, &self.pool,
                ))),
                Err(_) => Err(self.pool.core.error.as_ref()),
            };
            let kind = if bindings.is_empty() {
                crate::record::EvalOpKindRef::Eval { source }
            } else {
                crate::record::EvalOpKindRef::EvalWith {
                    source,
                    bindings: crate::record::RecordBindingsRef::from_owned(bindings),
                }
            };
            self.notify_eval_record(&mut rec, start_live_bytes, replay, kind, rec_res);
            self.recorder = Some(rec);
        }
        let last = match res {
            Ok(v) => v,
            Err(_) => return Err(self.pool.core.error.to_owned_error()),
        };
        let exported = self.pool.export(last);
        self.pool.release_val(last);
        Ok(exported)
    }

    #[cfg(feature = "std-value")]
    fn eval_frozen_inner(
        &mut self,
        source: &str,
        bindings: &[(&str, &str, Value)],
    ) -> Result<RVal, ErrRecorded> {
        if bindings.is_empty() {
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
            let chunk = compile_program(
                exprs.as_slice(),
                None,
                &mut self.syms,
                &mut self.pool,
                &self.globals,
                true,
            )?;
            let mut runner = self.runner(None, true);
            return runner.run_top_chunk(&chunk);
        }
        for (bname, _, _) in bindings {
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
        for (bname, bty, _) in bindings {
            let te = parse_type_expr_work(bty, &mut self.pool.work, &mut self.pool.core)?;
            validate_boundary_type_expr(
                &te,
                &self.type_env,
                &mut self.pool.work,
                &mut self.pool.core,
            )?;
            if extra_exprs
                .push_work(&mut self.pool.work, &mut self.pool.core, (*bname, te))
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
                InitialBindingNames::Values(bindings),
            )?
        };

        match used {
            UsedBindings::Small { indices, len } => {
                let count = len as usize;
                let mut used_vals = [RVal::Void; 8];
                let mut extra_objs = [RVal::Void; 8];
                let mut extra_len = 0usize;
                for (idx, (_, _, value)) in bindings.iter().enumerate() {
                    match self.pool.import(value, Span::default()) {
                        Ok(rval) => {
                            if check_rval_against_type_expr(
                                rval,
                                &extra_exprs.as_slice()[idx].1,
                                &self.type_env,
                                &mut self.pool,
                                Span::default(),
                            )
                            .is_err()
                            {
                                self.pool.release_val(rval);
                                for &v in &used_vals[..count] {
                                    self.pool.release_val(v);
                                }
                                for &v in &extra_objs[..extra_len] {
                                    self.pool.release_val(v);
                                }
                                return Err(ErrRecorded);
                            }
                            if let Some(slot) =
                                indices[..count].iter().position(|&b| b as usize == idx)
                            {
                                used_vals[slot] = rval;
                            } else if matches!(rval, RVal::Obj(_)) {
                                extra_objs[extra_len] = rval;
                                extra_len += 1;
                            }
                        }
                        Err(e) => {
                            for &v in &used_vals[..count] {
                                self.pool.release_val(v);
                            }
                            for &v in &extra_objs[..extra_len] {
                                self.pool.release_val(v);
                            }
                            return Err(e);
                        }
                    }
                }
                let res = {
                    let mut runner = self.runner(None, true);
                    runner.run_top_chunk_with_locals(&chunk, &used_vals[..count])
                };
                for &v in &used_vals[..count] {
                    self.pool.release_val(v);
                }
                for &v in &extra_objs[..extra_len] {
                    self.pool.release_val(v);
                }
                res
            }
            UsedBindings::Many(used_indices) => {
                let mut used_vals = RawVec::<RVal>::new();
                let mut extra_objs = RawVec::<RVal>::new();
                let used_slice = used_indices.as_slice();
                if !used_slice.is_empty()
                    && used_vals
                        .resize_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            used_slice.len(),
                            RVal::Void,
                        )
                        .is_none()
                {
                    return Err(self.pool.core.err_oom(Span::default()));
                }

                // `used_slice` は参照された束縛の添字列（厳密降順）。
                let mut next_slot = used_slice.len();
                for (idx, (_, _, value)) in bindings.iter().enumerate() {
                    match self.pool.import(value, Span::default()) {
                        Ok(rval) => {
                            if check_rval_against_type_expr(
                                rval,
                                &extra_exprs.as_slice()[idx].1,
                                &self.type_env,
                                &mut self.pool,
                                Span::default(),
                            )
                            .is_err()
                            {
                                self.pool.release_val(rval);
                                for &v in used_vals.as_slice() {
                                    self.pool.release_val(v);
                                }
                                for &v in extra_objs.as_slice() {
                                    self.pool.release_val(v);
                                }
                                return Err(ErrRecorded);
                            }
                            if next_slot > 0 && used_slice[next_slot - 1] as usize == idx {
                                next_slot -= 1;
                                used_vals.as_mut_slice()[next_slot] = rval;
                            } else if matches!(rval, RVal::Obj(_))
                                && extra_objs
                                    .push_work(&mut self.pool.work, &mut self.pool.core, rval)
                                    .is_none()
                            {
                                self.pool.release_val(rval);
                                for &v in used_vals.as_slice() {
                                    self.pool.release_val(v);
                                }
                                for &v in extra_objs.as_slice() {
                                    self.pool.release_val(v);
                                }
                                return Err(self.pool.core.err_oom(Span::default()));
                            }
                        }
                        Err(e) => {
                            for &v in used_vals.as_slice() {
                                self.pool.release_val(v);
                            }
                            for &v in extra_objs.as_slice() {
                                self.pool.release_val(v);
                            }
                            return Err(e);
                        }
                    }
                }

                let res = {
                    let mut runner = self.runner(None, true);
                    runner.run_top_chunk_with_locals(&chunk, used_vals.as_slice())
                };
                for &v in used_vals.as_slice() {
                    self.pool.release_val(v);
                }
                for &v in extra_objs.as_slice() {
                    self.pool.release_val(v);
                }
                res
            }
        }
    }

    #[cfg(feature = "std-value")]
    pub(super) fn run_test(
        &mut self,
        setup: &[crate::ast::Expr],
        body: &[crate::ast::Expr],
    ) -> Result<(), Error> {
        self.io.reset_output(&mut self.pool);
        let mark = self.pool.work.mark(&self.pool.core);
        let mut combined = RawVec::<crate::ast::Expr>::new();
        for &e in setup.iter().chain(body.iter()) {
            if combined
                .push_work(&mut self.pool.work, &mut self.pool.core, e)
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                let _ = self.pool.core.err_oom(Span::default());
                return Err(self.pool.core.error.to_owned_error());
            }
        }
        if self
            .ensure_builtin_modules_for_exprs(combined.as_slice())
            .is_err()
        {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return Err(self.pool.core.error.to_owned_error());
        }
        if check_program_work(
            combined.as_slice(),
            &mut self.type_env,
            &mut self.pool.perm,
            &mut self.pool.work,
            &mut self.pool.core,
            CheckOptions {
                frozen: false,
                strict_defn_annotations: true,
                module_name: None,
                test_mode: true,
                commit: false,
                extra_bindings: &[],
                extra_binding_exprs: &[],
            },
        )
        .is_err()
        {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return Err(self.pool.core.error.to_owned_error());
        }
        let chunk = match compile_program_parts(
            setup,
            body,
            None,
            &mut self.syms,
            &mut self.pool,
            &self.globals,
            false,
        ) {
            Ok(chunk) => chunk,
            Err(_) => {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.error.to_owned_error());
            }
        };
        let result = {
            let mut runner = self.runner(None, false);
            runner
                .run_top_chunk(&chunk)
                .map(|value| runner.pool.release_val(value))
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        result.map_err(|_| self.pool.core.error.to_owned_error())
    }

    #[cfg(feature = "std-value")]
    pub(super) fn call(
        &mut self,
        fn_name: &str,
        args: &[Value],
        frozen: bool,
    ) -> Result<Value, Error> {
        let rec_start = if frozen {
            Some(self.begin_frozen_op(true))
        } else {
            None
        };
        let res = self.call_raw(fn_name, args, frozen);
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
                crate::record::EvalOpKindRef::Call {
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
    fn call_raw(
        &mut self,
        fn_name: &str,
        args: &[Value],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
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
        self.call_rval_raw(callee, fn_sig, args, frozen)
    }

    #[cfg(feature = "std-value")]
    pub(super) fn call_rval_raw(
        &mut self,
        callee: RVal,
        fn_sig: Option<FnSig>,
        args: &[Value],
        frozen: bool,
    ) -> Result<RVal, ErrRecorded> {
        if let Some(sig) = fn_sig
            && sig.params.len() != args.len()
        {
            return Err(self.pool.core.err_str(
                "type.boundary",
                ErrorKind::Runtime,
                Span::default(),
                "wrong number of arguments",
            ));
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut inline_args = [RVal::Void; 4];
        let mut overflow_args = RawVec::new();
        let args_len = args.len();
        if args_len <= inline_args.len() {
            for (idx, arg) in args.iter().enumerate() {
                match self.pool.import(arg, Span::default()) {
                    Ok(rv) => inline_args[idx] = rv,
                    Err(e) => {
                        for &v in &inline_args[..idx] {
                            self.pool.release_val(v);
                        }
                        self.pool.work.rewind(&mut self.pool.core, mark);
                        return Err(e);
                    }
                }
            }
        } else {
            if overflow_args
                .reserve_work(&mut self.pool.work, &mut self.pool.core, args_len)
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(Span::default()));
            }
            for arg in args {
                match self.pool.import(arg, Span::default()) {
                    Ok(rv) => {
                        if overflow_args
                            .push_work(&mut self.pool.work, &mut self.pool.core, rv)
                            .is_none()
                        {
                            self.pool.release_val(rv);
                            for &v in overflow_args.as_slice() {
                                self.pool.release_val(v);
                            }
                            self.pool.work.rewind(&mut self.pool.core, mark);
                            return Err(self.pool.core.err_oom(Span::default()));
                        }
                    }
                    Err(e) => {
                        for &v in overflow_args.as_slice() {
                            self.pool.release_val(v);
                        }
                        self.pool.work.rewind(&mut self.pool.core, mark);
                        return Err(e);
                    }
                }
            }
        }
        let r_args: &[RVal] = if args_len <= inline_args.len() {
            &inline_args[..args_len]
        } else {
            overflow_args.as_slice()
        };
        if let Some(sig) = fn_sig {
            for (&rv, &(_, pty)) in r_args.iter().zip(sig.params.as_slice()) {
                if check_rval_against_type(rv, pty, &self.type_env, &mut self.pool, Span::default())
                    .is_err()
                {
                    for &v in r_args {
                        self.pool.release_val(v);
                    }
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(ErrRecorded);
                }
            }
        }
        self.pool.retain_val(callee);
        let res = {
            let mut runner = self.runner(None, frozen);
            let res = runner.apply(callee, r_args, Span::default(), CallOrigin::Host);
            runner.pool.release_val(callee);
            for &v in r_args {
                runner.pool.release_val(v);
            }
            res
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        res
    }

    pub(super) fn runner(&mut self, active_module: Option<u32>, frozen: bool) -> Runner<'_, 'a> {
        Runner {
            limits: self.limits,
            math_fma: self.math_fma,
            steps_left: self.limits.steps,
            depth: 0,
            frozen,
            pool: &mut self.pool,
            syms: &self.syms,
            globals: &mut self.globals,
            modules: &mut self.modules,
            active_module,
            export_list: None,
            added_globals: RawVec::new(),
            #[cfg(feature = "std-value")]
            test_failures: self.test_failures.as_mut(),
            io: &mut self.io,
            recorder: self.recorder.as_mut(),
            stack: ValueStack::new(),
        }
    }
}

impl Drop for EnvState<'_> {
    fn drop(&mut self) {
        self.io.drop_resources(&mut self.pool);
        let last = std::mem::replace(&mut self.last_result, RVal::Void);
        self.pool.release_val(last);
        self.modules.release_all(&mut self.pool);
        self.globals.clear(&mut self.pool);
    }
}
