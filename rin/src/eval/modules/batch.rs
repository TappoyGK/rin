//! 複数モジュールの依存順一括読み込み（`load_modules`）と全取り消し。

use super::super::*;
use crate::ast::{ExprKind, ImportExpr};

#[derive(Clone, Copy)]
pub(super) struct PreModInfo {
    pub(super) imports: RawVec<(ImportExpr, Span)>,
    pub(super) def_vals: RawVec<(RawStr, Span, bool)>,
    pub(super) def_types: RawVec<(RawStr, Span)>,
    pub(super) exp_vals: RawVec<RawStr>,
    pub(super) exp_types: RawVec<RawStr>,
    pub(super) exp_vals_set: RawMap<RawStr, ()>,
    pub(super) exp_types_set: RawMap<RawStr, ()>,
}

impl EnvState<'_> {
    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（所有エラー返却）。
    #[cfg(feature = "std-value")]
    pub(in crate::eval) fn load_modules(&mut self, modules: &[(&str, &str)]) -> Result<(), Error> {
        let (start_live_bytes, replay) = self.begin_setup_op(true);
        let res = self.load_modules_inner(modules);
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
                crate::record::SetupOpKindRef::LoadModules { modules },
                rec_res,
                true,
            );
            self.recorder = Some(rec);
        }
        res.map_err(|_| self.pool.core.error.to_owned_error())
    }

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（借用エラー返却・記録付き）。
    pub(in crate::eval) fn load_modules_ref(
        &mut self,
        modules: &[(&str, &str)],
    ) -> Result<(), ErrorRef<'_>> {
        let (start_live_bytes, replay) = self.begin_setup_op(false);
        let res = self.load_modules_inner(modules);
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
                crate::record::SetupOpKindRef::LoadModules { modules },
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

    /// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする（システムヒープ不使用）。
    pub(in crate::eval) fn load_modules_inner(
        &mut self,
        modules: &[(&str, &str)],
    ) -> Result<(), ErrRecorded> {
        self.io.reset_output(&mut self.pool);
        if modules.is_empty() {
            return Ok(());
        }
        let outer_mark = self.pool.work.mark(&self.pool.core);
        let res = self.load_modules_work(modules);
        self.pool.work.rewind(&mut self.pool.core, outer_mark);
        res
    }

    fn load_modules_work(&mut self, modules: &[(&str, &str)]) -> Result<(), ErrRecorded> {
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

        // 2. 依存先の存在と未知の rin: 組み込みモジュール・権限検査（辞書順で決定的に検査）
        for &idx in sorted_indices.as_slice() {
            let mname = modules[idx].0;
            for &(imp, _) in infos.as_slice()[idx].imports.as_slice() {
                let dep = imp.path.as_str();
                if crate::lexer::is_builtin_module_path(dep) {
                    if is_pure_builtin_module(dep) {
                        continue;
                    }
                    if is_test_builtin_module(dep) {
                        if !self.test_env {
                            let e = self.pool.core.err_fmt(
                                "test.assert",
                                ErrorKind::Type,
                                imp.path_span,
                                format_args!(
                                    "module `{dep}` is only available in the test environment"
                                ),
                            );
                            self.pool.core.error.resolve_module(Some(mname));
                            return Err(e);
                        }
                        continue;
                    }
                    if let Some(perm) = builtin_module_permission(dep) {
                        if !self.permissions.is_enabled(perm) {
                            let e = self.pool.core.err_fmt(
                                "env.permission-denied",
                                ErrorKind::Type,
                                imp.path_span,
                                format_args!("module `{dep}` is not enabled in this environment"),
                            );
                            self.pool.core.error.resolve_module(Some(mname));
                            return Err(e);
                        }
                        continue;
                    }
                    if self.modules.get_val(dep).is_none() {
                        let out = self.pool.core.error.begin_msg(
                            "expr.module",
                            ErrorKind::Runtime,
                            imp.path_span,
                        );
                        let _ = std::fmt::Write::write_fmt(
                            out,
                            format_args!("unknown builtin module '{dep}'"),
                        );
                        write_suggest(
                            out,
                            dep,
                            modules
                                .iter()
                                .map(|(k, _)| *k)
                                .filter(|&k| k != mname)
                                .chain(self.modules.loaded_names_with_permissions(
                                    self.permissions,
                                    self.test_env,
                                )),
                        );
                        self.pool.core.error.resolve_module(Some(mname));
                        return Err(ErrRecorded);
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
                            .filter(|&k| k != mname)
                            .chain(
                                self.modules
                                    .loaded_names_with_permissions(self.permissions, self.test_env),
                            ),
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
            for &(imp, _) in infos.as_slice()[idx].imports.as_slice() {
                let dep = imp.path.as_str();
                if crate::lexer::is_builtin_module_path(dep) {
                    self.ensure_builtin_module(dep)?;
                }
            }
        }
        self.preflight_check_collisions(modules, order.as_slice(), infos.as_slice(), &name_to_idx)?;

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
}
