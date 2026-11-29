//! 宣言（`defschema`・`defn`）の事前登録・解決および型式解決。

use super::*;

impl<'a> TypeChecker<'a, '_> {
    pub(super) fn preregister_defschema(
        &mut self,
        ds: &DefSchemaExpr,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let name = ds.name.as_str();
        if is_builtin_type_name(name) {
            return Err(self.type_err("type.defschema", span, "cannot redefine builtin type name"));
        }
        let h = fnv1a_bytes(name.as_bytes());
        if self
            .local_type_map
            .get_by(h, |k| k.as_str() == name)
            .is_some()
        {
            return Err(self.type_err(
                "type.defschema",
                span,
                "duplicate defschema name in same unit",
            ));
        }
        if let Some((_, mod_slot, imp_span)) = self.imported_types.get_by(h, |k| k.as_str() == name)
        {
            let mpath = self
                .env
                .get_module(mod_slot)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                "type.defschema",
                ErrorKind::Type,
                span,
                format_args!(
                    "type '{name}' conflicts with imported type from '{mpath}' at {}:{}",
                    imp_span.line, imp_span.col
                ),
            ));
        }
        if self.opts.module_name.is_none()
            && let Some((_, orig)) = self.env.lookup_root_type_entry(name)
        {
            return match orig {
                BindingOrigin::Imported {
                    mod_slot,
                    span: imp_span,
                } => {
                    let mpath = self
                        .env
                        .get_module(mod_slot)
                        .map_or("?", |m| m.name.as_str());
                    Err(self.core.err_fmt(
                        "type.defschema",
                        ErrorKind::Type,
                        span,
                        format_args!(
                            "type '{name}' conflicts with imported type from '{mpath}' at {}:{}",
                            imp_span.line, imp_span.col
                        ),
                    ))
                }
                BindingOrigin::Local(_) => Err(self.type_err(
                    "type.defschema",
                    span,
                    "cannot redefine existing schema type",
                )),
            };
        }
        let idx = self.wpool.local_schemas.len() as u32;
        if self
            .wpool
            .local_schemas
            .push_work(
                self.work,
                self.core,
                LocalSchemaDef {
                    name: ds.name,
                    span,
                    kind: None,
                    perm_id: None,
                },
            )
            .is_none()
        {
            return Err(oom(self.core, span));
        }
        if self
            .local_type_map
            .insert_work(self.work, self.core, h, ds.name, idx, |a, b| {
                a.as_str() == b.as_str()
            })
            .is_none()
        {
            return Err(oom(self.core, span));
        }
        Ok(())
    }

    pub(super) fn resolve_all_defschemas(
        &mut self,
        list: &[(&DefSchemaExpr, Span)],
    ) -> Result<(), ErrRecorded> {
        // 1. Struct / Variant の本体を先に解決する
        for (i, &(ds, span)) in list.iter().enumerate() {
            match &ds.body {
                SchemaBody::Struct {
                    open,
                    type_name,
                    fields,
                } => {
                    let mut wfields = RawVec::<(RawStr, WorkTypeId)>::new();
                    for &(fname, ref fty_expr) in fields.as_slice() {
                        // 重複フィールド検査
                        for &(prev, _) in wfields.as_slice() {
                            if prev.as_str() == fname.as_str() {
                                return Err(self.type_err(
                                    "type.defschema",
                                    fty_expr.span,
                                    "duplicate field name in struct schema",
                                ));
                            }
                        }
                        let fty = self.resolve_type_expr(fty_expr)?;
                        if wfields
                            .push_work(self.work, self.core, (fname, fty))
                            .is_none()
                        {
                            return Err(oom(self.core, span));
                        }
                    }
                    wfields
                        .as_mut_slice()
                        .sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    self.wpool.local_schemas.as_mut_slice()[i].kind =
                        Some(LocalSchemaKind::Struct {
                            open: *open,
                            type_name: *type_name,
                            fields: wfields,
                        });
                }
                SchemaBody::Variant { type_name, cases } => {
                    let mut wcases = RawVec::new();
                    for c in cases.as_slice() {
                        for prev in wcases.as_slice() {
                            let prev: &LocalVariantCase = prev;
                            if prev.name.as_str() == c.name.as_str() {
                                return Err(self.type_err(
                                    "type.defschema",
                                    c.span,
                                    "duplicate variant case name",
                                ));
                            }
                        }
                        let payload = match c.payload {
                            Some(pb) => Some(self.resolve_type_expr(pb.as_ref())?),
                            None => None,
                        };
                        if wcases
                            .push_work(
                                self.work,
                                self.core,
                                LocalVariantCase {
                                    name: c.name,
                                    payload,
                                },
                            )
                            .is_none()
                        {
                            return Err(oom(self.core, c.span));
                        }
                    }
                    self.wpool.local_schemas.as_mut_slice()[i].kind =
                        Some(LocalSchemaKind::Variant {
                            type_name: *type_name,
                            cases: wcases,
                        });
                }
                SchemaBody::CloneOf { .. } => {}
            }
        }

        // 2. CloneOf を反復的に解決（元の定義へ到達できない循環参照を検出して拒否）
        let n = list.len();
        for _round in 0..=n {
            let mut unresolved = 0usize;
            let mut progressed = false;
            for (i, &(ds, span)) in list.iter().enumerate() {
                if self.wpool.local_schemas.as_slice()[i].kind.is_some() {
                    continue;
                }
                let SchemaBody::CloneOf { module, name } = ds.body else {
                    continue;
                };
                match self.lookup_schema_ref(module, name, span)? {
                    WorkSchemaId::Perm(pid) => {
                        let cloned = self.clone_perm_schema_to_local(pid, ds.name, span)?;
                        self.wpool.local_schemas.as_mut_slice()[i].kind = Some(cloned);
                        progressed = true;
                    }
                    WorkSchemaId::Local(target_idx) => {
                        if let Some(target_kind) =
                            self.wpool.local_schemas.as_slice()[target_idx as usize].kind
                        {
                            let cloned = match target_kind {
                                LocalSchemaKind::Struct { open, fields, .. } => {
                                    LocalSchemaKind::Struct {
                                        open,
                                        type_name: ds.name,
                                        fields,
                                    }
                                }
                                LocalSchemaKind::Variant { cases, .. } => {
                                    LocalSchemaKind::Variant {
                                        type_name: ds.name,
                                        cases,
                                    }
                                }
                            };
                            self.wpool.local_schemas.as_mut_slice()[i].kind = Some(cloned);
                            progressed = true;
                        } else {
                            unresolved += 1;
                        }
                    }
                }
            }
            if unresolved == 0 {
                return Ok(());
            }
            if !progressed {
                // 循環参照
                for (i, &(_, span)) in list.iter().enumerate() {
                    if self.wpool.local_schemas.as_slice()[i].kind.is_none() {
                        return Err(self.type_err(
                            "type.defschema",
                            span,
                            "cyclic defschema clone reference",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn clone_perm_schema_to_local(
        &mut self,
        pid: crate::typecheck::types::SchemaId,
        new_name: RawStr,
        span: Span,
    ) -> Result<LocalSchemaKind, ErrRecorded> {
        let def = *self.env.get_schema(pid);
        match def.kind {
            SchemaKind::Struct { open, fields, .. } => {
                let mut wfields = RawVec::new();
                for &(fname, fty) in fields.as_slice() {
                    let wt = self.wpool.alloc_node(
                        self.work,
                        self.core,
                        WorkTypeNode::Perm(fty),
                        span,
                    )?;
                    if wfields
                        .push_work(self.work, self.core, (fname, wt))
                        .is_none()
                    {
                        return Err(oom(self.core, span));
                    }
                }
                Ok(LocalSchemaKind::Struct {
                    open,
                    type_name: new_name,
                    fields: wfields,
                })
            }
            SchemaKind::Variant { cases, .. } => {
                let mut wcases = RawVec::new();
                for &c in cases.as_slice() {
                    let payload = match c.payload {
                        Some(pt) => Some(self.wpool.alloc_node(
                            self.work,
                            self.core,
                            WorkTypeNode::Perm(pt),
                            span,
                        )?),
                        None => None,
                    };
                    if wcases
                        .push_work(
                            self.work,
                            self.core,
                            LocalVariantCase {
                                name: c.name,
                                payload,
                            },
                        )
                        .is_none()
                    {
                        return Err(oom(self.core, span));
                    }
                }
                Ok(LocalSchemaKind::Variant {
                    type_name: new_name,
                    cases: wcases,
                })
            }
        }
    }

    pub(super) fn preregister_defn(
        &mut self,
        d: &crate::ast::DefnExpr,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        self.check_no_val_redef(d.name.as_str(), span, "expr.defn")?;
        let mut params = RawVec::<(RawStr, WorkTypeId)>::new();
        let mut param_tys = RawVec::new();
        for p in d.params.as_slice() {
            for &(prev, _) in params.as_slice() {
                if prev.as_str() == p.name.as_str() {
                    return Err(self.type_err("expr.defn", span, "duplicate parameter name"));
                }
            }
            let pty = match p.ty {
                Some(tb) => self.resolve_type_expr(tb.as_ref())?,
                None if !self.opts.strict_defn_annotations => {
                    self.wpool.fresh_var(self.work, self.core, span)?
                }
                None => {
                    return Err(self.type_err(
                        "expr.defn",
                        span,
                        "defn parameter requires type annotation",
                    ));
                }
            };
            if params
                .push_work(self.work, self.core, (p.name, pty))
                .is_none()
                || param_tys.push_work(self.work, self.core, pty).is_none()
            {
                return Err(oom(self.core, span));
            }
        }
        let ret = match d.ret_ty {
            Some(rb) => self.resolve_type_expr(rb.as_ref())?,
            None if !self.opts.strict_defn_annotations => {
                self.wpool.fresh_var(self.work, self.core, span)?
            }
            None => {
                return Err(self.type_err(
                    "expr.defn",
                    span,
                    "defn requires return type annotation '-> Type'",
                ));
            }
        };
        let fn_ty = self.wpool.alloc_node(
            self.work,
            self.core,
            WorkTypeNode::Fn {
                params: param_tys,
                ret,
            },
            span,
        )?;
        let h = fnv1a_bytes(d.name.as_bytes());
        if self
            .local_val_map
            .insert_work(self.work, self.core, h, d.name, fn_ty, |a, b| {
                a.as_str() == b.as_str()
            })
            .is_none()
        {
            return Err(oom(self.core, span));
        }
        if self
            .local_defns
            .push_work(
                self.work,
                self.core,
                LocalDefnInfo {
                    name: d.name,
                    span,
                    params,
                    ret,
                    fn_ty,
                },
            )
            .is_none()
        {
            return Err(oom(self.core, span));
        }
        Ok(())
    }

    pub(super) fn check_defn_body(
        &mut self,
        d: &crate::ast::DefnExpr,
        info: LocalDefnInfo,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let saved = self.scopes.len();
        for &(pname, pty) in info.params.as_slice() {
            if self
                .scopes
                .push_work(
                    self.work,
                    self.core,
                    ScopeBinding {
                        name: pname,
                        ty: pty,
                    },
                )
                .is_none()
            {
                return Err(oom(self.core, span));
            }
        }
        let body = d.body.as_slice();
        let res = (|| -> Result<(), ErrRecorded> {
            for e in &body[..body.len().saturating_sub(1)] {
                let _ = self.check_expr(e, None)?;
            }
            if let Some(last) = body.last() {
                let actual = self.check_expr(last, Some(info.ret))?;
                let _ = self.wpool.coerce_to_expected(
                    actual,
                    info.ret,
                    self.env,
                    self.work,
                    self.core,
                    last.span,
                    "expr.defn",
                )?;
            }
            Ok(())
        })();
        self.scopes.truncate(saved);
        res
    }

    pub(super) fn process_import(
        &mut self,
        imp: &ImportExpr,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let path = imp.path.as_str();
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
                crate::diagnostic::write_suggest(out, path, self.env.iter_module_names());
            }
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
                        self.bind_imported_val(item.name, vb, slot_idx, item.span)?;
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
                    self.bind_imported_val(ename, vb, slot_idx, span)?;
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
        if crate::bytecode::static_sym_id(name).is_some() {
            return Err(self.core.err_fmt(
                "expr.module",
                ErrorKind::Runtime,
                span,
                format_args!("cannot import module as '{name}': conflicts with builtin"),
            ));
        }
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
    ) -> Result<(), ErrRecorded> {
        let name = sym.as_str();
        let h = fnv1a_bytes(name.as_bytes());
        if crate::bytecode::static_sym_id(name).is_some() {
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

    pub(super) fn check_no_val_redef(
        &mut self,
        name: &str,
        span: Span,
        rule: &'static str,
    ) -> Result<(), ErrRecorded> {
        let rule_id = if rule == "expr.defn" {
            "expr.defn"
        } else {
            "expr.def"
        };
        let h = fnv1a_bytes(name.as_bytes());
        if self
            .local_val_map
            .get_by(h, |k| k.as_str() == name)
            .is_some()
        {
            return Err(self.core.err_str(
                rule_id,
                ErrorKind::Runtime,
                span,
                "cannot redefine name in same unit",
            ));
        }
        if let Some((mod_slot, imp_span)) = self.imported_modules.get_by(h, |k| k.as_str() == name)
        {
            let mpath = self
                .env
                .get_module(mod_slot)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                rule_id,
                ErrorKind::Runtime,
                span,
                format_args!(
                    "'{name}' conflicts with module alias for '{mpath}' imported at {}:{}",
                    imp_span.line, imp_span.col
                ),
            ));
        }
        if let Some((_, mod_slot, imp_span)) = self.imported_vals.get_by(h, |k| k.as_str() == name)
        {
            let mpath = self
                .env
                .get_module(mod_slot)
                .map_or("?", |m| m.name.as_str());
            return Err(self.core.err_fmt(
                rule_id,
                ErrorKind::Runtime,
                span,
                format_args!(
                    "'{name}' conflicts with symbol imported from '{mpath}' at {}:{}",
                    imp_span.line, imp_span.col
                ),
            ));
        }
        if self.opts.module_name.is_none() {
            if let Some((mod_slot, imp_span)) = self.env.lookup_root_import_entry(name) {
                let mpath = self
                    .env
                    .get_module(mod_slot)
                    .map_or("?", |m| m.name.as_str());
                return Err(self.core.err_fmt(
                    rule_id,
                    ErrorKind::Runtime,
                    span,
                    format_args!(
                        "'{name}' conflicts with module alias for '{mpath}' imported at {}:{}",
                        imp_span.line, imp_span.col
                    ),
                ));
            }
            if let Some((_, orig)) = self.env.lookup_root_val_entry(name) {
                return match orig {
                    BindingOrigin::Imported {
                        mod_slot,
                        span: imp_span,
                    } => {
                        let mpath = self
                            .env
                            .get_module(mod_slot)
                            .map_or("?", |m| m.name.as_str());
                        Err(self.core.err_fmt(
                            rule_id,
                            ErrorKind::Runtime,
                            span,
                            format_args!(
                                "'{name}' conflicts with symbol imported from '{mpath}' at {}:{}",
                                imp_span.line, imp_span.col
                            ),
                        ))
                    }
                    BindingOrigin::Local(_) => Err(self.core.err_str(
                        rule_id,
                        ErrorKind::Runtime,
                        span,
                        "cannot redefine existing global name",
                    )),
                };
            }
        }
        if crate::bytecode::static_sym_id(name).is_some() {
            return Err(self.core.err_fmt(
                rule_id,
                ErrorKind::Runtime,
                span,
                format_args!("cannot redefine builtin '{name}'"),
            ));
        }
        Ok(())
    }

    pub(super) fn lookup_schema_ref(
        &mut self,
        module: Option<RawStr>,
        name: RawStr,
        span: Span,
    ) -> Result<WorkSchemaId, ErrRecorded> {
        if let Some(mname) = module {
            let mh = fnv1a_bytes(mname.as_bytes());
            let mod_slot = self
                .imported_modules
                .get_by(mh, |k| k.as_str() == mname.as_str())
                .map(|(slot, _)| slot)
                .or_else(|| {
                    if self.opts.module_name.is_none() {
                        self.env.lookup_root_import(mname.as_str())
                    } else {
                        None
                    }
                });
            let Some(slot_idx) = mod_slot else {
                return Err(self.type_err("expr.module", span, "module is not imported"));
            };
            let Some(menv) = self.env.get_module(slot_idx) else {
                return Err(self.type_err("expr.module", span, "unknown module"));
            };
            let th = fnv1a_bytes(name.as_bytes());
            let Some(sid) = menv
                .exports_types
                .get_by(th, |k| k.as_str() == name.as_str())
            else {
                return Err(self.type_err("expr.module", span, "module does not export this type"));
            };
            self.add_perm_schema_budget(sid);
            return Ok(WorkSchemaId::Perm(sid));
        }
        let h = fnv1a_bytes(name.as_bytes());
        if let Some(lidx) = self
            .local_type_map
            .get_by(h, |k| k.as_str() == name.as_str())
        {
            return Ok(WorkSchemaId::Local(lidx));
        }
        if let Some((sid, _, _)) = self
            .imported_types
            .get_by(h, |k| k.as_str() == name.as_str())
        {
            self.add_perm_schema_budget(sid);
            return Ok(WorkSchemaId::Perm(sid));
        }
        if self.opts.module_name.is_none()
            && let Some(sid) = self.env.lookup_root_type(name.as_str())
        {
            self.add_perm_schema_budget(sid);
            return Ok(WorkSchemaId::Perm(sid));
        }
        Err(self.type_err("type.defschema", span, "unknown type name"))
    }

    pub(super) fn add_perm_schema_budget(&mut self, sid: crate::typecheck::types::SchemaId) {
        let items = match self.env.get_schema(sid).kind {
            SchemaKind::Struct { fields, .. } => fields.len(),
            SchemaKind::Variant { cases, .. } => cases.len(),
        };
        self.wpool.budget_remaining = self
            .wpool
            .budget_remaining
            .saturating_add(items.saturating_mul(TYPECHECK_WORK_MULTIPLIER));
    }

    pub(in crate::typecheck) fn resolve_type_expr(
        &mut self,
        te: &TypeExpr,
    ) -> Result<WorkTypeId, ErrRecorded> {
        self.wpool.tick(self.core, te.span)?;
        match &te.kind {
            TypeExprKind::Void => Ok(WTY_VOID),
            TypeExprKind::I64 => Ok(WTY_I64),
            TypeExprKind::F64 => Ok(WTY_F64),
            TypeExprKind::Bool => Ok(WTY_BOOL),
            TypeExprKind::Char => Ok(WTY_CHAR),
            TypeExprKind::Text => Ok(WTY_TEXT),
            TypeExprKind::Ident => Ok(WTY_IDENT),
            TypeExprKind::Datum => Ok(WTY_DATUM),
            TypeExprKind::List(inner) => {
                let t = self.resolve_type_expr(inner.as_ref())?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::List(t), te.span)
            }
            TypeExprKind::Array(inner) => {
                let t = self.resolve_type_expr(inner.as_ref())?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Array(t), te.span)
            }
            TypeExprKind::Option(inner) => {
                let t = self.resolve_type_expr(inner.as_ref())?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Option(t), te.span)
            }
            TypeExprKind::Result { ok, err } => {
                let to = self.resolve_type_expr(ok.as_ref())?;
                let te_id = self.resolve_type_expr(err.as_ref())?;
                self.wpool.alloc_node(
                    self.work,
                    self.core,
                    WorkTypeNode::Result { ok: to, err: te_id },
                    te.span,
                )
            }
            TypeExprKind::Tuple(items) => {
                let mut out = RawVec::new();
                for it in items.as_slice() {
                    let t = self.resolve_type_expr(it)?;
                    if out.push_work(self.work, self.core, t).is_none() {
                        return Err(oom(self.core, te.span));
                    }
                }
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Tuple(out), te.span)
            }
            TypeExprKind::Fn { params, ret } => {
                let mut out = RawVec::new();
                for p in params.as_slice() {
                    let t = self.resolve_type_expr(p)?;
                    if out.push_work(self.work, self.core, t).is_none() {
                        return Err(oom(self.core, te.span));
                    }
                }
                let tr = self.resolve_type_expr(ret.as_ref())?;
                self.wpool.alloc_node(
                    self.work,
                    self.core,
                    WorkTypeNode::Fn {
                        params: out,
                        ret: tr,
                    },
                    te.span,
                )
            }
            TypeExprKind::Named { module, name } => {
                let sid = self.lookup_schema_ref(*module, *name, te.span)?;
                self.wpool
                    .alloc_node(self.work, self.core, WorkTypeNode::Schema(sid), te.span)
            }
        }
    }
}
