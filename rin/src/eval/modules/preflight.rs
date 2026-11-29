//! `load_modules` における本体実行前の衝突・列挙名不足検査。

use super::super::*;
use super::batch::PreModInfo;
use crate::ast::ImportKind;

impl EnvState<'_> {
    pub(super) fn preflight_check_collisions(
        &mut self,
        modules: &[(&str, &str)],
        order: &[usize],
        infos: &[PreModInfo],
        name_to_idx: &RawMap<RawStr, usize>,
    ) -> Result<(), ErrRecorded> {
        for &idx in order {
            let mname = modules[idx].0;
            let info = infos[idx];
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
                                    let dinfo = infos[didx];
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
                                infos[didx].exp_vals.as_slice()
                            } else {
                                self.type_env
                                    .lookup_module(dep_str)
                                    .expect("loaded")
                                    .1
                                    .export_val_names
                                    .as_slice()
                            };
                            let ty_slice: &[RawStr] = if let Some(didx) = batch_dep {
                                infos[didx].exp_types.as_slice()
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
                                    infos[didx].exp_vals.as_slice()[vi]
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
                                    infos[didx].exp_types.as_slice()[ti]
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
        Ok(())
    }
}
