//! ホスト提供モジュールの読み込みとモジュール内の呼び出し。
#[cfg(feature = "std-value")]
use std::fmt::Write;

use super::*;

impl EnvState<'_> {
    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する（所有エラー返却）。
    #[cfg(feature = "std-value")]
    pub(super) fn load_module(&mut self, name: &str, source: &str) -> Result<(), Error> {
        self.load_module_inner(name, source)
            .map_err(|_| self.pool.core.error.to_owned_error())
    }

    /// ホスト提供のソースから名前付きモジュールを読み込んで評価する（システムヒープ不使用）。
    pub(super) fn load_module_inner(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(), ErrRecorded> {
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
        let type_snap = self.type_env.snapshot();
        let chunk = match (|| {
            let exprs =
                parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false)?;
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

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（所有エラー返却）。
    #[cfg(feature = "std-value")]
    pub(super) fn load_modules(&mut self, modules: &[(&str, &str)]) -> Result<(), Error> {
        self.load_modules_inner(modules)
            .map_err(|_| self.pool.core.error.to_owned_error())
    }

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（システムヒープ不使用）。
    pub(super) fn load_modules_inner(
        &mut self,
        modules: &[(&str, &str)],
    ) -> Result<(), ErrRecorded> {
        if modules.is_empty() {
            return Ok(());
        }
        let outer_mark = self.pool.work.mark(&self.pool.core);
        let res = self.load_modules_work(modules);
        self.pool.work.rewind(&mut self.pool.core, outer_mark);
        res
    }

    fn load_modules_work(&mut self, modules: &[(&str, &str)]) -> Result<(), ErrRecorded> {
        use crate::ast::{ExprKind, ImportExpr, ImportKind};

        #[derive(Clone, Copy)]
        struct PreModInfo {
            imports: RawVec<(ImportExpr, Span)>,
            def_vals: RawVec<(RawStr, Span, bool)>,
            def_types: RawVec<(RawStr, Span)>,
            exp_vals: RawVec<RawStr>,
            exp_types: RawVec<RawStr>,
            exp_vals_set: RawMap<RawStr, ()>,
            exp_types_set: RawMap<RawStr, ()>,
        }

        let n = modules.len();
        let mut name_to_idx: RawMap<RawStr, usize> = RawMap::new();
        let mut infos: RawVec<PreModInfo> = RawVec::new();
        let mut sorted_indices: RawVec<usize> = RawVec::new();
        if infos
            .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
            .is_none()
            || sorted_indices
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
        {
            return Err(self.pool.core.err_oom(Span::default()));
        }

        // 1. 全入力のパス検証・重複検査・登録済み衝突・全ソース構文解析・先頭 import 検査・宣言先読み
        for (i, &(name, source)) in modules.iter().enumerate() {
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
            let h = fnv1a_bytes(name.as_bytes());
            if name_to_idx.get_by(h, |k| k.as_str() == name).is_some() {
                return Err(self.pool.core.err_fmt(
                    "expr.module",
                    ErrorKind::Runtime,
                    Span::default(),
                    format_args!("duplicate module '{name}'"),
                ));
            }
            let Some(raw_name) = RawStr::from_work(&mut self.pool.work, &mut self.pool.core, name)
            else {
                return Err(self.pool.core.err_oom(Span::default()));
            };
            if name_to_idx
                .insert_work(
                    &mut self.pool.work,
                    &mut self.pool.core,
                    h,
                    raw_name,
                    i,
                    |a, b| a.as_str() == b.as_str(),
                )
                .is_none()
            {
                return Err(self.pool.core.err_oom(Span::default()));
            }
            let _ = sorted_indices.push_work(&mut self.pool.work, &mut self.pool.core, i);

            let exprs =
                match parse_program_work(source, &mut self.pool.work, &mut self.pool.core, false) {
                    Ok(e) => e,
                    Err(e) => {
                        self.pool.core.error.resolve_module(Some(name));
                        return Err(e);
                    }
                };
            let mut imports: RawVec<(ImportExpr, Span)> = RawVec::new();
            let mut def_vals: RawVec<(RawStr, Span, bool)> = RawVec::new();
            let mut def_types: RawVec<(RawStr, Span)> = RawVec::new();
            let mut def_vals_set: RawMap<RawStr, ()> = RawMap::new();
            let mut def_types_set: RawMap<RawStr, ()> = RawMap::new();
            let mut explicit_exports: RawVec<(RawStr, Span)> = RawVec::new();
            let mut explicit_exports_set: RawMap<RawStr, ()> = RawMap::new();
            let mut has_export = false;
            let mut seen_non_import = false;

            for expr in exprs.as_slice() {
                self.preflight_check_nested_decls(expr, name)?;
                match expr.kind {
                    ExprKind::Import(imp) => {
                        if seen_non_import {
                            let e = self.pool.core.err_str(
                                "expr.module",
                                ErrorKind::Parse,
                                expr.span,
                                "import declarations must appear at the top of the file",
                            );
                            self.pool.core.error.resolve_module(Some(name));
                            return Err(e);
                        }
                        if imports
                            .push_work(
                                &mut self.pool.work,
                                &mut self.pool.core,
                                (*imp.as_ref(), expr.span),
                            )
                            .is_none()
                        {
                            self.pool.core.error.resolve_module(Some(name));
                            return Err(self.pool.core.err_oom(expr.span));
                        }
                    }
                    ExprKind::Def(d) => {
                        seen_non_import = true;
                        let dn = d.as_ref().name;
                        let dh = fnv1a_bytes(dn.as_str().as_bytes());
                        if def_vals
                            .push_work(
                                &mut self.pool.work,
                                &mut self.pool.core,
                                (dn, expr.span, false),
                            )
                            .is_none()
                            || def_vals_set
                                .insert_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    dh,
                                    dn,
                                    (),
                                    |a, b| a.as_str() == b.as_str(),
                                )
                                .is_none()
                        {
                            self.pool.core.error.resolve_module(Some(name));
                            return Err(self.pool.core.err_oom(expr.span));
                        }
                    }
                    ExprKind::Defn(d) => {
                        seen_non_import = true;
                        let dn = d.as_ref().name;
                        let dh = fnv1a_bytes(dn.as_str().as_bytes());
                        if def_vals
                            .push_work(
                                &mut self.pool.work,
                                &mut self.pool.core,
                                (dn, expr.span, true),
                            )
                            .is_none()
                            || def_vals_set
                                .insert_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    dh,
                                    dn,
                                    (),
                                    |a, b| a.as_str() == b.as_str(),
                                )
                                .is_none()
                        {
                            self.pool.core.error.resolve_module(Some(name));
                            return Err(self.pool.core.err_oom(expr.span));
                        }
                    }
                    ExprKind::DefSchema(ds) => {
                        seen_non_import = true;
                        let tn = ds.as_ref().name;
                        let th = fnv1a_bytes(tn.as_str().as_bytes());
                        if def_types
                            .push_work(&mut self.pool.work, &mut self.pool.core, (tn, expr.span))
                            .is_none()
                            || def_types_set
                                .insert_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    th,
                                    tn,
                                    (),
                                    |a, b| a.as_str() == b.as_str(),
                                )
                                .is_none()
                        {
                            self.pool.core.error.resolve_module(Some(name));
                            return Err(self.pool.core.err_oom(expr.span));
                        }
                    }
                    ExprKind::Export { names } => {
                        seen_non_import = true;
                        has_export = true;
                        for &en in names.as_slice() {
                            let eh = fnv1a_bytes(en.as_str().as_bytes());
                            if explicit_exports
                                .push_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    (en, expr.span),
                                )
                                .is_none()
                                || explicit_exports_set
                                    .insert_work(
                                        &mut self.pool.work,
                                        &mut self.pool.core,
                                        eh,
                                        en,
                                        (),
                                        |a, b| a.as_str() == b.as_str(),
                                    )
                                    .is_none()
                            {
                                self.pool.core.error.resolve_module(Some(name));
                                return Err(self.pool.core.err_oom(expr.span));
                            }
                        }
                    }
                    _ => {
                        seen_non_import = true;
                    }
                }
            }

            // 明示 export 名が自モジュール内の宣言に存在するか先読み検査（O(1) 探索）
            for &(en, espan) in explicit_exports.as_slice() {
                let eh = fnv1a_bytes(en.as_str().as_bytes());
                let in_val = def_vals_set
                    .get_by(eh, |k| k.as_str() == en.as_str())
                    .is_some();
                let in_ty = def_types_set
                    .get_by(eh, |k| k.as_str() == en.as_str())
                    .is_some();
                if !in_val && !in_ty {
                    let e = self.pool.core.err_str(
                        "expr.module",
                        ErrorKind::Type,
                        espan,
                        "exported name is not defined",
                    );
                    self.pool.core.error.resolve_module(Some(name));
                    return Err(e);
                }
            }

            let mut exp_vals: RawVec<RawStr> = RawVec::new();
            let mut exp_types: RawVec<RawStr> = RawVec::new();
            let mut exp_vals_set: RawMap<RawStr, ()> = RawMap::new();
            let mut exp_types_set: RawMap<RawStr, ()> = RawMap::new();
            for &(vn, _, _) in def_vals.as_slice() {
                let vh = fnv1a_bytes(vn.as_str().as_bytes());
                let exported = !has_export
                    || explicit_exports_set
                        .get_by(vh, |k| k.as_str() == vn.as_str())
                        .is_some();
                if exported
                    && exp_vals_set
                        .get_by(vh, |k| k.as_str() == vn.as_str())
                        .is_none()
                    && (exp_vals_set
                        .insert_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            vh,
                            vn,
                            (),
                            |a, b| a.as_str() == b.as_str(),
                        )
                        .is_none()
                        || exp_vals
                            .push_work(&mut self.pool.work, &mut self.pool.core, vn)
                            .is_none())
                {
                    self.pool.core.error.resolve_module(Some(name));
                    return Err(self.pool.core.err_oom(Span::default()));
                }
            }
            for &(tn, _) in def_types.as_slice() {
                let th = fnv1a_bytes(tn.as_str().as_bytes());
                let exported = !has_export
                    || explicit_exports_set
                        .get_by(th, |k| k.as_str() == tn.as_str())
                        .is_some();
                if exported
                    && exp_types_set
                        .get_by(th, |k| k.as_str() == tn.as_str())
                        .is_none()
                    && (exp_types_set
                        .insert_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            th,
                            tn,
                            (),
                            |a, b| a.as_str() == b.as_str(),
                        )
                        .is_none()
                        || exp_types
                            .push_work(&mut self.pool.work, &mut self.pool.core, tn)
                            .is_none())
                {
                    self.pool.core.error.resolve_module(Some(name));
                    return Err(self.pool.core.err_oom(Span::default()));
                }
            }

            let _ = infos.push_work(
                &mut self.pool.work,
                &mut self.pool.core,
                PreModInfo {
                    imports,
                    def_vals,
                    def_types,
                    exp_vals,
                    exp_types,
                    exp_vals_set,
                    exp_types_set,
                },
            );
        }

        // 完全パスの ASCII 辞書順でインデックスをソート
        sorted_indices
            .as_mut_slice()
            .sort_unstable_by(|&a, &b| modules[a].0.as_bytes().cmp(modules[b].0.as_bytes()));

        // 2. 依存先の存在と未知の rin: 組み込みモジュール検査（辞書順で決定的に検査）
        for &idx in sorted_indices.as_slice() {
            let mname = modules[idx].0;
            for &(imp, _) in infos.as_slice()[idx].imports.as_slice() {
                let dep = imp.path.as_str();
                if crate::lexer::is_builtin_module_path(dep) {
                    if self.modules.get_val(dep).is_none() {
                        let e = self.pool.core.err_fmt(
                            "expr.module",
                            ErrorKind::Runtime,
                            imp.path_span,
                            format_args!("unknown builtin module '{dep}'"),
                        );
                        self.pool.core.error.resolve_module(Some(mname));
                        return Err(e);
                    }
                    continue;
                }
                let dh = fnv1a_bytes(dep.as_bytes());
                let in_batch = name_to_idx.get_by(dh, |k| k.as_str() == dep).is_some();
                let in_loaded = self.modules.get_val(dep).is_some();
                if !in_batch && !in_loaded {
                    let out = self.pool.core.error.begin_msg(
                        "expr.module",
                        ErrorKind::Runtime,
                        imp.path_span,
                    );
                    let _ = std::fmt::Write::write_fmt(out, format_args!("unknown module '{dep}'"));
                    write_suggest(
                        out,
                        dep,
                        modules
                            .iter()
                            .map(|(k, _)| *k)
                            .chain(self.modules.loaded_names()),
                    );
                    self.pool.core.error.resolve_module(Some(mname));
                    return Err(ErrRecorded);
                }
            }
        }

        // 3. 決定的なトポロジカルソート（Kahn + 辞書順最小ヒープ、O((N + E) log N)）+ 循環検出
        let mut rank_of: RawVec<usize> = RawVec::new();
        let mut indegree: RawVec<usize> = RawVec::new();
        let mut dependents: RawVec<RawVec<usize>> = RawVec::new();
        let mut done: RawVec<bool> = RawVec::new();
        let mut order: RawVec<usize> = RawVec::new();
        let mut heap: RawVec<usize> = RawVec::new();
        if rank_of
            .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
            .is_none()
            || indegree
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
            || dependents
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
            || done
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
            || order
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
            || heap
                .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
                .is_none()
        {
            return Err(self.pool.core.err_oom(Span::default()));
        }
        for _ in 0..n {
            let _ = rank_of.push_work(&mut self.pool.work, &mut self.pool.core, 0);
            let _ = indegree.push_work(&mut self.pool.work, &mut self.pool.core, 0);
            let _ = dependents.push_work(&mut self.pool.work, &mut self.pool.core, RawVec::new());
            let _ = done.push_work(&mut self.pool.work, &mut self.pool.core, false);
        }
        for (rank, &idx) in sorted_indices.as_slice().iter().enumerate() {
            rank_of.as_mut_slice()[idx] = rank;
        }
        for (idx, info) in infos.as_slice().iter().enumerate() {
            for &(imp, _) in info.imports.as_slice() {
                let dep = imp.path.as_str();
                let dh = fnv1a_bytes(dep.as_bytes());
                if let Some(dep_idx) = name_to_idx.get_by(dh, |k| k.as_str() == dep) {
                    indegree.as_mut_slice()[idx] += 1;
                    if dependents.as_mut_slice()[dep_idx]
                        .push_work(&mut self.pool.work, &mut self.pool.core, idx)
                        .is_none()
                    {
                        return Err(self.pool.core.err_oom(Span::default()));
                    }
                }
            }
        }
        let heap_push = |heap: &mut RawVec<usize>,
                         work: &mut WorkArena,
                         core: &mut AllocCore<'_>,
                         val: usize| {
            let _ = heap.push_work(work, core, val);
            let slice = heap.as_mut_slice();
            let mut i = slice.len() - 1;
            while i > 0 {
                let p = (i - 1) / 2;
                if slice[i] < slice[p] {
                    slice.swap(i, p);
                    i = p;
                } else {
                    break;
                }
            }
        };
        let heap_pop = |heap: &mut RawVec<usize>| -> Option<usize> {
            let len = heap.len();
            if len == 0 {
                return None;
            }
            let slice = heap.as_mut_slice();
            let top = slice[0];
            slice.swap(0, len - 1);
            heap.pop();
            let slice = heap.as_mut_slice();
            let new_len = slice.len();
            let mut i = 0;
            loop {
                let l = 2 * i + 1;
                let r = l + 1;
                let mut smallest = i;
                if l < new_len && slice[l] < slice[smallest] {
                    smallest = l;
                }
                if r < new_len && slice[r] < slice[smallest] {
                    smallest = r;
                }
                if smallest == i {
                    break;
                }
                slice.swap(i, smallest);
                i = smallest;
            }
            Some(top)
        };
        for (rank, &idx) in sorted_indices.as_slice().iter().enumerate() {
            if indegree.as_slice()[idx] == 0 {
                heap_push(&mut heap, &mut self.pool.work, &mut self.pool.core, rank);
            }
        }
        while let Some(rank) = heap_pop(&mut heap) {
            let idx = sorted_indices.as_slice()[rank];
            done.as_mut_slice()[idx] = true;
            let _ = order.push_work(&mut self.pool.work, &mut self.pool.core, idx);
            let dep_users = dependents.as_slice()[idx];
            for &user_idx in dep_users.as_slice() {
                indegree.as_mut_slice()[user_idx] -= 1;
                if indegree.as_slice()[user_idx] == 0 {
                    let user_rank = rank_of.as_slice()[user_idx];
                    heap_push(
                        &mut heap,
                        &mut self.pool.work,
                        &mut self.pool.core,
                        user_rank,
                    );
                }
            }
        }
        if order.len() < n {
            // 循環を辞書順最小の未完了ノードから辿って経路を報告する
            let mut cur = *sorted_indices
                .as_slice()
                .iter()
                .find(|&&idx| !done.as_slice()[idx])
                .unwrap();
            let mut trail: RawVec<(usize, Span)> = RawVec::new();
            let cycle_start_pos = loop {
                let mut next_edge = None;
                for &(imp, _) in infos.as_slice()[cur].imports.as_slice() {
                    let dep = imp.path.as_str();
                    let dh = fnv1a_bytes(dep.as_bytes());
                    if let Some(dep_idx) = name_to_idx.get_by(dh, |k| k.as_str() == dep)
                        && !done.as_slice()[dep_idx]
                    {
                        next_edge = Some((dep_idx, imp.path_span));
                        break;
                    }
                }
                let (next_idx, edge_span) = next_edge.unwrap();
                if let Some(pos) = trail.as_slice().iter().position(|&(node, _)| node == cur) {
                    break pos;
                }
                if trail
                    .push_work(&mut self.pool.work, &mut self.pool.core, (cur, edge_span))
                    .is_none()
                {
                    return Err(self.pool.core.err_oom(edge_span));
                }
                cur = next_idx;
            };
            let (cyc_mod, cyc_span) = trail.as_slice()[cycle_start_pos];
            let out = self
                .pool
                .core
                .error
                .begin_msg("expr.module", ErrorKind::Runtime, cyc_span);
            let _ = std::fmt::Write::write_str(out, "cyclic module imports: ");
            for &(node, _) in &trail.as_slice()[cycle_start_pos..] {
                let _ = std::fmt::Write::write_fmt(out, format_args!("{} -> ", modules[node].0));
            }
            let _ = std::fmt::Write::write_str(out, modules[cyc_mod].0);
            self.pool
                .core
                .error
                .resolve_module(Some(modules[cyc_mod].0));
            return Err(ErrRecorded);
        }

        // 4. 本体実行前の衝突・列挙名不足検査（トポロジカル順）
        for &idx in order.as_slice() {
            let mname = modules[idx].0;
            let info = infos.as_slice()[idx];
            let check_mark = self.pool.work.mark(&self.pool.core);
            let mut aliases: RawMap<RawStr, (RawStr, Span)> = RawMap::new();
            let mut imp_vals: RawMap<RawStr, (RawStr, Span)> = RawMap::new();
            let mut imp_types: RawMap<RawStr, (RawStr, Span)> = RawMap::new();

            let check_res: Result<(), ErrRecorded> = (|| {
                for &(imp, ispan) in info.imports.as_slice() {
                    let dep_path = imp.path;
                    let dep_str = dep_path.as_str();
                    let dh = fnv1a_bytes(dep_str.as_bytes());
                    let batch_dep = name_to_idx.get_by(dh, |k| k.as_str() == dep_str);
                    match imp.kind {
                        ImportKind::Tail { alias } => {
                            let aname = alias.as_str();
                            let ah = fnv1a_bytes(aname.as_bytes());
                            if crate::bytecode::static_sym_id(aname).is_some() {
                                return Err(self.pool.core.err_fmt(
                                    "expr.module",
                                    ErrorKind::Runtime,
                                    ispan,
                                    format_args!(
                                        "cannot import module as '{aname}': conflicts with builtin"
                                    ),
                                ));
                            }
                            if let Some((prev_path, prev_sp)) =
                                aliases.get_by(ah, |k| k.as_str() == aname)
                            {
                                if prev_path.as_str() != dep_str {
                                    return Err(self.pool.core.err_fmt(
                                        "expr.module",
                                        ErrorKind::Runtime,
                                        ispan,
                                        format_args!(
                                            "import alias '{aname}' for '{dep_str}' conflicts with '{}' imported at {}:{}",
                                            prev_path.as_str(),
                                            prev_sp.line,
                                            prev_sp.col
                                        ),
                                    ));
                                }
                            } else if let Some((prev_path, prev_sp)) =
                                imp_vals.get_by(ah, |k| k.as_str() == aname)
                            {
                                return Err(self.pool.core.err_fmt(
                                    "expr.module",
                                    ErrorKind::Runtime,
                                    ispan,
                                    format_args!(
                                        "import alias '{aname}' conflicts with symbol imported from '{}' at {}:{}",
                                        prev_path.as_str(),
                                        prev_sp.line,
                                        prev_sp.col
                                    ),
                                ));
                            } else if aliases
                                .insert_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    ah,
                                    alias,
                                    (dep_path, ispan),
                                    |a, b| a.as_str() == b.as_str(),
                                )
                                .is_none()
                            {
                                return Err(self.pool.core.err_oom(ispan));
                            }
                        }
                        ImportKind::Alias { alias, alias_span } => {
                            let aname = alias.as_str();
                            let ah = fnv1a_bytes(aname.as_bytes());
                            if crate::bytecode::static_sym_id(aname).is_some() {
                                return Err(self.pool.core.err_fmt(
                                    "expr.module",
                                    ErrorKind::Runtime,
                                    alias_span,
                                    format_args!(
                                        "cannot import module as '{aname}': conflicts with builtin"
                                    ),
                                ));
                            }
                            if let Some((prev_path, prev_sp)) =
                                aliases.get_by(ah, |k| k.as_str() == aname)
                            {
                                if prev_path.as_str() != dep_str {
                                    return Err(self.pool.core.err_fmt(
                                        "expr.module",
                                        ErrorKind::Runtime,
                                        alias_span,
                                        format_args!(
                                            "import alias '{aname}' for '{dep_str}' conflicts with '{}' imported at {}:{}",
                                            prev_path.as_str(),
                                            prev_sp.line,
                                            prev_sp.col
                                        ),
                                    ));
                                }
                            } else if let Some((prev_path, prev_sp)) =
                                imp_vals.get_by(ah, |k| k.as_str() == aname)
                            {
                                return Err(self.pool.core.err_fmt(
                                    "expr.module",
                                    ErrorKind::Runtime,
                                    alias_span,
                                    format_args!(
                                        "import alias '{aname}' conflicts with symbol imported from '{}' at {}:{}",
                                        prev_path.as_str(),
                                        prev_sp.line,
                                        prev_sp.col
                                    ),
                                ));
                            } else if aliases
                                .insert_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    ah,
                                    alias,
                                    (dep_path, alias_span),
                                    |a, b| a.as_str() == b.as_str(),
                                )
                                .is_none()
                            {
                                return Err(self.pool.core.err_oom(alias_span));
                            }
                        }
                        ImportKind::Names(names) => {
                            for &item in names.as_slice() {
                                let sname = item.name.as_str();
                                let sh = fnv1a_bytes(sname.as_bytes());
                                let (has_val, has_ty) = if let Some(didx) = batch_dep {
                                    let dinfo = infos.as_slice()[didx];
                                    (
                                        dinfo
                                            .exp_vals_set
                                            .get_by(sh, |k| k.as_str() == sname)
                                            .is_some(),
                                        dinfo
                                            .exp_types_set
                                            .get_by(sh, |k| k.as_str() == sname)
                                            .is_some(),
                                    )
                                } else {
                                    let (_, menv) =
                                        self.type_env.lookup_module(dep_str).expect("loaded");
                                    (
                                        menv.exports_vals
                                            .get_by(sh, |k| k.as_str() == sname)
                                            .is_some(),
                                        menv.exports_types
                                            .get_by(sh, |k| k.as_str() == sname)
                                            .is_some(),
                                    )
                                };
                                if !has_val && !has_ty {
                                    return Err(self.pool.core.err_fmt(
                                        "expr.module",
                                        ErrorKind::Type,
                                        item.span,
                                        format_args!(
                                            "module '{dep_str}' does not export '{sname}'"
                                        ),
                                    ));
                                }
                                if has_val {
                                    if crate::bytecode::static_sym_id(sname).is_some() {
                                        return Err(self.pool.core.err_fmt(
                                            "expr.module",
                                            ErrorKind::Runtime,
                                            item.span,
                                            format_args!(
                                                "cannot import '{sname}': conflicts with builtin"
                                            ),
                                        ));
                                    }
                                    if let Some((prev_path, prev_sp)) =
                                        aliases.get_by(sh, |k| k.as_str() == sname)
                                    {
                                        return Err(self.pool.core.err_fmt(
                                            "expr.module",
                                            ErrorKind::Runtime,
                                            item.span,
                                            format_args!(
                                                "imported symbol '{sname}' conflicts with module alias '{sname}' for '{}' imported at {}:{}",
                                                prev_path.as_str(),
                                                prev_sp.line,
                                                prev_sp.col
                                            ),
                                        ));
                                    }
                                    if let Some((prev_path, prev_sp)) =
                                        imp_vals.get_by(sh, |k| k.as_str() == sname)
                                    {
                                        if prev_path.as_str() != dep_str {
                                            return Err(self.pool.core.err_fmt(
                                                "expr.module",
                                                ErrorKind::Runtime,
                                                item.span,
                                                format_args!(
                                                    "imported symbol '{sname}' from '{dep_str}' conflicts with '{sname}' imported from '{}' at {}:{}",
                                                    prev_path.as_str(),
                                                    prev_sp.line,
                                                    prev_sp.col
                                                ),
                                            ));
                                        }
                                    } else if imp_vals
                                        .insert_work(
                                            &mut self.pool.work,
                                            &mut self.pool.core,
                                            sh,
                                            item.name,
                                            (dep_path, item.span),
                                            |a, b| a.as_str() == b.as_str(),
                                        )
                                        .is_none()
                                    {
                                        return Err(self.pool.core.err_oom(item.span));
                                    }
                                }
                                if has_ty {
                                    if let Some((prev_path, prev_sp)) =
                                        imp_types.get_by(sh, |k| k.as_str() == sname)
                                    {
                                        if prev_path.as_str() != dep_str {
                                            return Err(self.pool.core.err_fmt(
                                                "expr.module",
                                                ErrorKind::Runtime,
                                                item.span,
                                                format_args!(
                                                    "imported type '{sname}' from '{dep_str}' conflicts with '{sname}' imported from '{}' at {}:{}",
                                                    prev_path.as_str(),
                                                    prev_sp.line,
                                                    prev_sp.col
                                                ),
                                            ));
                                        }
                                    } else if imp_types
                                        .insert_work(
                                            &mut self.pool.work,
                                            &mut self.pool.core,
                                            sh,
                                            item.name,
                                            (dep_path, item.span),
                                            |a, b| a.as_str() == b.as_str(),
                                        )
                                        .is_none()
                                    {
                                        return Err(self.pool.core.err_oom(item.span));
                                    }
                                }
                            }
                        }
                        ImportKind::Glob => {
                            let val_slice: &[RawStr] = if let Some(didx) = batch_dep {
                                infos.as_slice()[didx].exp_vals.as_slice()
                            } else {
                                self.type_env
                                    .lookup_module(dep_str)
                                    .expect("loaded")
                                    .1
                                    .export_val_names
                                    .as_slice()
                            };
                            let ty_slice: &[RawStr] = if let Some(didx) = batch_dep {
                                infos.as_slice()[didx].exp_types.as_slice()
                            } else {
                                self.type_env
                                    .lookup_module(dep_str)
                                    .expect("loaded")
                                    .1
                                    .export_type_names
                                    .as_slice()
                            };
                            // 借用回避のためスライス長で走査する
                            let vlen = val_slice.len();
                            let tlen = ty_slice.len();
                            for vi in 0..vlen {
                                let vraw = if let Some(didx) = batch_dep {
                                    infos.as_slice()[didx].exp_vals.as_slice()[vi]
                                } else {
                                    self.type_env
                                        .lookup_module(dep_str)
                                        .expect("loaded")
                                        .1
                                        .export_val_names
                                        .as_slice()[vi]
                                };
                                let sname = vraw.as_str();
                                let sh = fnv1a_bytes(sname.as_bytes());
                                if crate::bytecode::static_sym_id(sname).is_some() {
                                    return Err(self.pool.core.err_fmt(
                                        "expr.module",
                                        ErrorKind::Runtime,
                                        ispan,
                                        format_args!(
                                            "cannot import '{sname}': conflicts with builtin"
                                        ),
                                    ));
                                }
                                if let Some((prev_path, prev_sp)) =
                                    aliases.get_by(sh, |k| k.as_str() == sname)
                                {
                                    return Err(self.pool.core.err_fmt(
                                        "expr.module",
                                        ErrorKind::Runtime,
                                        ispan,
                                        format_args!(
                                            "imported symbol '{sname}' conflicts with module alias '{sname}' for '{}' imported at {}:{}",
                                            prev_path.as_str(),
                                            prev_sp.line,
                                            prev_sp.col
                                        ),
                                    ));
                                }
                                if let Some((prev_path, prev_sp)) =
                                    imp_vals.get_by(sh, |k| k.as_str() == sname)
                                {
                                    if prev_path.as_str() != dep_str {
                                        return Err(self.pool.core.err_fmt(
                                            "expr.module",
                                            ErrorKind::Runtime,
                                            ispan,
                                            format_args!(
                                                "imported symbol '{sname}' from '{dep_str}' conflicts with '{sname}' imported from '{}' at {}:{}",
                                                prev_path.as_str(),
                                                prev_sp.line,
                                                prev_sp.col
                                            ),
                                        ));
                                    }
                                } else if imp_vals
                                    .insert_work(
                                        &mut self.pool.work,
                                        &mut self.pool.core,
                                        sh,
                                        vraw,
                                        (dep_path, ispan),
                                        |a, b| a.as_str() == b.as_str(),
                                    )
                                    .is_none()
                                {
                                    return Err(self.pool.core.err_oom(ispan));
                                }
                            }
                            for ti in 0..tlen {
                                let traw = if let Some(didx) = batch_dep {
                                    infos.as_slice()[didx].exp_types.as_slice()[ti]
                                } else {
                                    self.type_env
                                        .lookup_module(dep_str)
                                        .expect("loaded")
                                        .1
                                        .export_type_names
                                        .as_slice()[ti]
                                };
                                let sname = traw.as_str();
                                let sh = fnv1a_bytes(sname.as_bytes());
                                if let Some((prev_path, prev_sp)) =
                                    imp_types.get_by(sh, |k| k.as_str() == sname)
                                {
                                    if prev_path.as_str() != dep_str {
                                        return Err(self.pool.core.err_fmt(
                                            "expr.module",
                                            ErrorKind::Runtime,
                                            ispan,
                                            format_args!(
                                                "imported type '{sname}' from '{dep_str}' conflicts with '{sname}' imported from '{}' at {}:{}",
                                                prev_path.as_str(),
                                                prev_sp.line,
                                                prev_sp.col
                                            ),
                                        ));
                                    }
                                } else if imp_types
                                    .insert_work(
                                        &mut self.pool.work,
                                        &mut self.pool.core,
                                        sh,
                                        traw,
                                        (dep_path, ispan),
                                        |a, b| a.as_str() == b.as_str(),
                                    )
                                    .is_none()
                                {
                                    return Err(self.pool.core.err_oom(ispan));
                                }
                            }
                        }
                    }
                }
                // 自モジュールの def / defn / defschema と import の衝突を事前検査
                for &(vraw, vspan, is_defn) in info.def_vals.as_slice() {
                    let sname = vraw.as_str();
                    let sh = fnv1a_bytes(sname.as_bytes());
                    let rule = if is_defn { "expr.defn" } else { "expr.def" };
                    if let Some((prev_path, prev_sp)) = aliases.get_by(sh, |k| k.as_str() == sname)
                    {
                        return Err(self.pool.core.err_fmt(
                            rule,
                            ErrorKind::Runtime,
                            vspan,
                            format_args!(
                                "'{sname}' conflicts with module alias for '{}' imported at {}:{}",
                                prev_path.as_str(),
                                prev_sp.line,
                                prev_sp.col
                            ),
                        ));
                    }
                    if let Some((prev_path, prev_sp)) = imp_vals.get_by(sh, |k| k.as_str() == sname)
                    {
                        return Err(self.pool.core.err_fmt(
                            rule,
                            ErrorKind::Runtime,
                            vspan,
                            format_args!(
                                "'{sname}' conflicts with symbol imported from '{}' at {}:{}",
                                prev_path.as_str(),
                                prev_sp.line,
                                prev_sp.col
                            ),
                        ));
                    }
                }
                for &(traw, tspan) in info.def_types.as_slice() {
                    let sname = traw.as_str();
                    let sh = fnv1a_bytes(sname.as_bytes());
                    if let Some((prev_path, prev_sp)) =
                        imp_types.get_by(sh, |k| k.as_str() == sname)
                    {
                        return Err(self.pool.core.err_fmt(
                            "type.defschema",
                            ErrorKind::Type,
                            tspan,
                            format_args!(
                                "type '{sname}' conflicts with imported type from '{}' at {}:{}",
                                prev_path.as_str(),
                                prev_sp.line,
                                prev_sp.col
                            ),
                        ));
                    }
                }
                Ok(())
            })();
            self.pool.work.rewind(&mut self.pool.core, check_mark);
            if let Err(e) = check_res {
                self.pool.core.error.resolve_module(Some(mname));
                return Err(e);
            }
        }

        // 5. 依存順に実行し、途中失敗時は今回追加した全モジュール・型・環境を取り消す
        let outer_type_snap = self.type_env.snapshot();
        let mut loaded_ids: RawVec<u32> = RawVec::new();
        if loaded_ids
            .reserve_work(&mut self.pool.work, &mut self.pool.core, n)
            .is_none()
        {
            return Err(self.pool.core.err_oom(Span::default()));
        }
        for &idx in order.as_slice() {
            let (mname, msrc) = modules[idx];
            match self.load_module_inner_with_id(mname, msrc) {
                Ok(mid) => {
                    let _ = loaded_ids.push_work(&mut self.pool.work, &mut self.pool.core, mid);
                }
                Err(e) => {
                    self.type_env.rollback(outer_type_snap);
                    for &mid in loaded_ids.as_slice() {
                        self.modules.unset_val(mid, &mut self.pool);
                        self.modules.clear_env(mid, &mut self.pool);
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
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
        let Some(RVal::Obj(mod_id)) = self.modules.get_val(mod_name) else {
            let out =
                self.pool
                    .core
                    .error
                    .begin_msg("expr.module", ErrorKind::Runtime, Span::default());
            let _ = write!(out, "unknown module '{mod_name}'");
            write_suggest(out, mod_name, self.modules.loaded_names());
            return Err(self.pool.core.error.to_owned_error());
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
            return Err(self.pool.core.error.to_owned_error());
        };
        let fn_sig = self.type_env.lookup_module(mod_name).and_then(|(_, menv)| {
            menv.exports_vals
                .get_by(fnv1a_bytes(fn_name.as_bytes()), |k| k.as_str() == fn_name)
                .and_then(|vb| vb.fn_sig)
        });
        self.call_rval(callee, fn_sig, args, frozen)
    }

    /// トップレベル項目の内部（式の中）に `def` / `defn` / `defschema` / `import` / `export` が
    /// 入れ子になっていないかを非再帰・ゼロシステムヒープで先読み検査する。
    fn preflight_check_nested_decls(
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
