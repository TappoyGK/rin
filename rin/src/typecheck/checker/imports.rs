//! `import` 宣言の型検査・束縛・衝突検査。

use super::*;

impl<'a> TypeChecker<'a, '_> {
    pub(super) fn process_import(
        &mut self,
        imp: &ImportExpr,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let path = imp.path.as_str();
        if crate::permissions::is_test_builtin_module(path) && !self.env.is_test_env() {
            return Err(self.core.err_fmt(
                "test.assert",
                ErrorKind::Type,
                imp.path_span,
                format_args!("module `{path}` is only available in the test environment"),
            ));
        }
        if let Some(perm) = crate::permissions::builtin_module_permission(path)
            && !self.env.permissions().is_enabled(perm)
        {
            return Err(self.core.err_fmt(
                "env.permission-denied",
                ErrorKind::Type,
                imp.path_span,
                format_args!("module `{path}` is not enabled in this environment"),
            ));
        }
        let Some((slot_idx, _)) = self.env.lookup_module(path) else {
            use std::fmt::Write as _;
            let out = self
                .core
                .error
                .begin_msg("expr.module", ErrorKind::Runtime, imp.path_span);
            if crate::lexer::is_builtin_module_path(path) {
                let _ = write!(out, "unknown builtin module '{path}'");
            } else {
                let _ = write!(out, "unknown module '{path}'");
            }
            crate::diagnostic::write_suggest(out, path, self.env.iter_module_names_with_builtins());
            return Err(ErrRecorded);
        };

        match imp.kind {
            ImportKind::Tail { alias } => {
                self.bind_imported_module(alias, slot_idx, span)?;
            }
            ImportKind::Alias { alias, alias_span } => {
                self.bind_imported_module(alias, slot_idx, alias_span)?;
            }
            ImportKind::Names(names) => {
                for &item in names.as_slice() {
                    let sname = item.name.as_str();
                    let sh = fnv1a_bytes(sname.as_bytes());
                    let (val_opt, type_opt) = {
                        let menv = self.env.get_module(slot_idx).expect("module slot");
                        let v = menv.exports_vals.get_by(sh, |k| k.as_str() == sname);
                        let t = menv.exports_types.get_by(sh, |k| k.as_str() == sname);
                        (v, t)
                    };
                    if let Some(vb) = val_opt {
                        self.bind_imported_val(item.name, vb, slot_idx, item.span, false)?;
                    } else if let Some(sid) = type_opt {
                        self.bind_imported_type(item.name, sid, slot_idx, item.span)?;
                    } else {
                        use std::fmt::Write as _;
                        let out =
                            self.core
                                .error
                                .begin_msg("expr.module", ErrorKind::Type, item.span);
                        let _ = write!(out, "module '{path}' does not export '{sname}'");
                        let menv = self.env.get_module(slot_idx).expect("module slot");
                        crate::diagnostic::write_available(
                            out,
                            "exports",
                            menv.export_val_names
                                .as_slice()
                                .iter()
                                .chain(menv.export_type_names.as_slice().iter())
                                .map(|s| s.as_str()),
                        );
                        return Err(ErrRecorded);
                    }
                }
            }
            ImportKind::Glob => {
                let (val_count, type_count) = {
                    let menv = self.env.get_module(slot_idx).expect("module slot");
                    (menv.export_val_names.len(), menv.export_type_names.len())
                };
                for i in 0..val_count {
                    let (ename, vb) = {
                        let menv = self.env.get_module(slot_idx).expect("module slot");
                        let ename = menv.export_val_names.as_slice()[i];
                        let eh = fnv1a_bytes(ename.as_bytes());
                        let vb = menv
                            .exports_vals
                            .get_by(eh, |k| k.as_str() == ename.as_str())
                            .expect("export val");
                        (ename, vb)
                    };
                    self.bind_imported_val(ename, vb, slot_idx, span, true)?;
                }
                for i in 0..type_count {
                    let (tname, sid) = {
                        let menv = self.env.get_module(slot_idx).expect("module slot");
                        let tname = menv.export_type_names.as_slice()[i];
                        let th = fnv1a_bytes(tname.as_bytes());
                        let sid = menv
                            .exports_types
                            .get_by(th, |k| k.as_str() == tname.as_str())
                            .expect("export type");
                        (tname, sid)
                    };
                    self.bind_imported_type(tname, sid, slot_idx, span)?;
                }
            }
        }
        Ok(())
    }

    fn bind_imported_module(
        &mut self,
        alias: RawStr,
        slot_idx: u32,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let name = alias.as_str();
        let h = fnv1a_bytes(name.as_bytes());
        if let Some((prev_slot, prev_span)) =
            self.imported_modules.get_by(h, |k| k.as_str() == name)
        {
            if prev_slot == slot_idx {
                return Ok(());
            }
            let prev_path = self
                .env
                .get_module(prev_slot)
                .map_or("?", |m| m.name.as_str());
            let new_path = self
                .env
                .get_module(slot_idx)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!(
                    "import alias '{name}' for '{new_path}' conflicts with '{prev_path}' imported at {}:{}",
                    prev_span.line, prev_span.col
                ),
            ));
        }
        if let Some((_, prev_slot, prev_span)) =
            self.imported_vals.get_by(h, |k| k.as_str() == name)
        {
            let prev_path = self
                .env
                .get_module(prev_slot)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!(
                    "import alias '{name}' conflicts with symbol imported from '{prev_path}' at {}:{}",
                    prev_span.line, prev_span.col
                ),
            ));
        }
        if self.opts.module_name.is_none() {
            if let Some((prev_slot, prev_span)) = self.env.lookup_root_import_entry(name) {
                if prev_slot == slot_idx {
                    return Ok(());
                }
                let prev_path = self
                    .env
                    .get_module(prev_slot)
                    .map_or("?", |m| m.name.as_str());
                let new_path = self
                    .env
                    .get_module(slot_idx)
                    .map_or("?", |m| m.name.as_str());
                return Err(self.core.err_fmt(
                    "expr.module",
                    ErrorKind::Runtime,
                    span,
                    format_args!(
                        "import alias '{name}' for '{new_path}' conflicts with '{prev_path}' imported at {}:{}",
                        prev_span.line, prev_span.col
                    ),
                ));
            }
            if let Some((_, orig)) = self.env.lookup_root_val_entry(name) {
                return match orig {
                    BindingOrigin::Imported {
                        mod_slot: prev_slot,
                        span: prev_span,
                    } => {
                        let prev_path = self
                            .env
                            .get_module(prev_slot)
                            .map_or("?", |m| m.name.as_str());
                        Err(self.core.err_fmt(
                            "expr.module",
                            ErrorKind::Runtime,
                            span,
                            format_args!(
                                "import alias '{name}' conflicts with symbol imported from '{prev_path}' at {}:{}",
                                prev_span.line, prev_span.col
                            ),
                        ))
                    }
                    BindingOrigin::Local(prev_span) => {
                        let new_path = self
                            .env
                            .get_module(slot_idx)
                            .map_or("?", |m| m.name.as_str());
                        Err(self.core.err_fmt(
                            "expr.module",
                            ErrorKind::Runtime,
                            span,
                            format_args!(
                                "import alias '{name}' for '{new_path}' conflicts with existing definition at {}:{}",
                                prev_span.line, prev_span.col
                            ),
                        ))
                    }
                };
            }
        }
        if self
            .imported_modules
            .insert_work(self.work, self.core, h, alias, (slot_idx, span), |a, b| {
                a.as_str() == b.as_str()
            })
            .is_none()
            || self
                .local_imports
                .push_work(self.work, self.core, (alias, slot_idx, span))
                .is_none()
        {
            return Err(oom(self.core, span));
        }
        Ok(())
    }

    fn bind_imported_val(
        &mut self,
        sym: RawStr,
        vb: ValBinding,
        slot_idx: u32,
        span: Span,
        is_glob: bool,
    ) -> Result<(), ErrRecorded> {
        let name = sym.as_str();
        let h = fnv1a_bytes(name.as_bytes());
        let is_rin_core = self
            .env
            .get_module(slot_idx)
            .is_some_and(|m| m.name.as_str() == "rin:core");
        if is_glob && !is_rin_core && crate::bytecode::static_sym_id(name).is_some() {
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!("cannot import '{name}': conflicts with builtin"),
            ));
        }
        if let Some((prev_slot, prev_span)) =
            self.imported_modules.get_by(h, |k| k.as_str() == name)
        {
            let prev_path = self
                .env
                .get_module(prev_slot)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!(
                    "imported symbol '{name}' conflicts with module alias '{name}' for '{prev_path}' imported at {}:{}",
                    prev_span.line, prev_span.col
                ),
            ));
        }
        if let Some((_, prev_slot, prev_span)) =
            self.imported_vals.get_by(h, |k| k.as_str() == name)
        {
            if prev_slot == slot_idx {
                return Ok(());
            }
            let prev_path = self
                .env
                .get_module(prev_slot)
                .map_or("?", |m| m.name.as_str());
            let new_path = self
                .env
                .get_module(slot_idx)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!(
                    "imported symbol '{name}' from '{new_path}' conflicts with '{name}' imported from '{prev_path}' at {}:{}",
                    prev_span.line, prev_span.col
                ),
            ));
        }
        if self.opts.module_name.is_none() {
            if let Some((prev_slot, prev_span)) = self.env.lookup_root_import_entry(name) {
                let prev_path = self
                    .env
                    .get_module(prev_slot)
                    .map_or("?", |m| m.name.as_str());
                return Err(self.core.err_fmt(
                    "expr.module",
                    ErrorKind::Runtime,
                    span,
                    format_args!(
                        "imported symbol '{name}' conflicts with module alias '{name}' for '{prev_path}' imported at {}:{}",
                        prev_span.line, prev_span.col
                    ),
                ));
            }
            if let Some((_, orig)) = self.env.lookup_root_val_entry(name) {
                return match orig {
                    BindingOrigin::Imported {
                        mod_slot: prev_slot,
                        span: prev_span,
                    } => {
                        if prev_slot == slot_idx {
                            return Ok(());
                        }
                        let prev_path = self
                            .env
                            .get_module(prev_slot)
                            .map_or("?", |m| m.name.as_str());
                        let new_path = self
                            .env
                            .get_module(slot_idx)
                            .map_or("?", |m| m.name.as_str());
                        Err(self.core.err_fmt(
                            "expr.module",
                            ErrorKind::Runtime,
                            span,
                            format_args!(
                                "imported symbol '{name}' from '{new_path}' conflicts with '{name}' imported from '{prev_path}' at {}:{}",
                                prev_span.line, prev_span.col
                            ),
                        ))
                    }
                    BindingOrigin::Local(prev_span) => {
                        let new_path = self
                            .env
                            .get_module(slot_idx)
                            .map_or("?", |m| m.name.as_str());
                        Err(self.core.err_fmt(
                            "expr.module",
                            ErrorKind::Runtime,
                            span,
                            format_args!(
                                "imported symbol '{name}' from '{new_path}' conflicts with existing definition at {}:{}",
                                prev_span.line, prev_span.col
                            ),
                        ))
                    }
                };
            }
        }
        if self
            .imported_vals
            .insert_work(
                self.work,
                self.core,
                h,
                sym,
                (vb, slot_idx, span),
                |a, b| a.as_str() == b.as_str(),
            )
            .is_none()
            || self
                .imported_val_list
                .push_work(self.work, self.core, (sym, vb, slot_idx, span))
                .is_none()
        {
            return Err(oom(self.core, span));
        }
        Ok(())
    }

    fn bind_imported_type(
        &mut self,
        sym: RawStr,
        sid: SchemaId,
        slot_idx: u32,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let name = sym.as_str();
        let h = fnv1a_bytes(name.as_bytes());
        if is_builtin_type_name(name) {
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!("cannot import type '{name}': conflicts with builtin type"),
            ));
        }
        if let Some((prev_sid, prev_slot, prev_span)) =
            self.imported_types.get_by(h, |k| k.as_str() == name)
        {
            if prev_slot == slot_idx && prev_sid == sid {
                return Ok(());
            }
            let prev_path = self
                .env
                .get_module(prev_slot)
                .map_or("?", |m| m.name.as_str());
            let new_path = self
                .env
                .get_module(slot_idx)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!(
                    "imported type '{name}' from '{new_path}' conflicts with '{name}' imported from '{prev_path}' at {}:{}",
                    prev_span.line, prev_span.col
                ),
            ));
        }
        if self.opts.module_name.is_none()
            && let Some((prev_sid, orig)) = self.env.lookup_root_type_entry(name)
        {
            return match orig {
                BindingOrigin::Imported {
                    mod_slot: prev_slot,
                    span: prev_span,
                } => {
                    if prev_slot == slot_idx && prev_sid == sid {
                        return Ok(());
                    }
                    let prev_path = self
                        .env
                        .get_module(prev_slot)
                        .map_or("?", |m| m.name.as_str());
                    let new_path = self
                        .env
                        .get_module(slot_idx)
                        .map_or("?", |m| m.name.as_str());
                    Err(self.core.err_fmt(
                        "expr.module",
                        ErrorKind::Runtime,
                        span,
                        format_args!(
                            "imported type '{name}' from '{new_path}' conflicts with '{name}' imported from '{prev_path}' at {}:{}",
                            prev_span.line, prev_span.col
                        ),
                    ))
                }
                BindingOrigin::Local(prev_span) => {
                    let new_path = self
                        .env
                        .get_module(slot_idx)
                        .map_or("?", |m| m.name.as_str());
                    Err(self.core.err_fmt(
                        "expr.module",
                        ErrorKind::Runtime,
                        span,
                        format_args!(
                            "imported type '{name}' from '{new_path}' conflicts with existing type definition at {}:{}",
                            prev_span.line, prev_span.col
                        ),
                    ))
                }
            };
        }
        if self
            .imported_types
            .insert_work(
                self.work,
                self.core,
                h,
                sym,
                (sid, slot_idx, span),
                |a, b| a.as_str() == b.as_str(),
            )
            .is_none()
            || self
                .imported_type_list
                .push_work(self.work, self.core, (sym, sid, slot_idx, span))
                .is_none()
        {
            return Err(oom(self.core, span));
        }
        Ok(())
    }
}
