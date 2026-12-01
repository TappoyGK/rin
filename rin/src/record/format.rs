//! 専用 S 式データ形式の有界直列化とデータ専用パーサ（Rin 評価は一切行わない）。

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use crate::error::{ErrorKind, Limits};
use crate::math::MathFma;
use crate::mem::{MemoryConfig, RegionConfig};
use crate::permissions::{Config, Permission, Permissions};
use crate::value::Value;
use crate::value_ref::{ValueRef, ValueTag};

use super::hook::{OutputMode, RecordValueRef, ResourceReplay, UnverifiedReason};
use super::recorders::{
    EnvHeader, EvalOp, EvalRecord, RecordMeta, RecordParseError, RecordedError, RecordedField,
    RecordedFrame, RecordedModule, RecordedOutcome, Recording, SetupEntry, SetupOp,
};

struct BoundedWriter {
    buf: String,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: String::new(),
            max_bytes,
            exceeded: false,
        }
    }

    fn push_str(&mut self, s: &str) -> Result<(), &'static str> {
        if self.buf.len().saturating_add(s.len()) > self.max_bytes {
            self.exceeded = true;
            return Err("max_record_bytes");
        }
        self.buf.push_str(s);
        Ok(())
    }
}

impl fmt::Write for BoundedWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.buf.len().saturating_add(s.len()) > self.max_bytes {
            self.exceeded = true;
            return Err(fmt::Error);
        }
        self.buf.push_str(s);
        Ok(())
    }
}

struct RinStrDisplay<'a>(&'a str);
impl fmt::Display for RinStrDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_str(f, self.0)
    }
}

struct RinFloatDisplay(f64);
impl fmt::Display for RinFloatDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_float(f, self.0)
    }
}

struct RinCharDisplay(char);
impl fmt::Display for RinCharDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_char(f, self.0)
    }
}

/// `RecordValueRef` を `max_nodes` と `max_bytes` の上限内で `[value.display]` 形式の文字列へ直列化する。
///
/// 共有 DAG 構造でも上限ノード数・上限バイト数を超えた時点で即座に中断し、
/// `RecordedField::Omitted(reason)` を返す（完全複製を行わない）。
pub(crate) fn serialize_record_value(
    val: RecordValueRef<'_>,
    max_nodes: usize,
    max_bytes: usize,
) -> RecordedField<String> {
    match serialize_record_value_inner(val, max_nodes, max_bytes) {
        Ok(s) => RecordedField::Present(s),
        Err(reason) => RecordedField::Omitted(reason.to_owned()),
    }
}

enum SerFrame<'a> {
    Pool(ValueRef<'a>),
    Owned(&'a Value),
    Text(&'static str),
    Key(&'a str),
}

fn serialize_record_value_inner(
    root: RecordValueRef<'_>,
    max_nodes: usize,
    max_bytes: usize,
) -> Result<String, &'static str> {
    let mut w = BoundedWriter::new(max_bytes);
    let mut nodes = 0usize;
    let mut stack: Vec<SerFrame<'_>> = Vec::with_capacity(16);
    match root {
        RecordValueRef::Pool(vr) => stack.push(SerFrame::Pool(vr)),
        RecordValueRef::Owned(v) => stack.push(SerFrame::Owned(v)),
    }

    while let Some(frame) = stack.pop() {
        match frame {
            SerFrame::Text(s) => w.push_str(s)?,
            SerFrame::Key(k) => {
                w.push_str(k)?;
                w.push_str(": ")?;
            }
            SerFrame::Pool(vr) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err("max_value_nodes");
                }
                match vr.tag() {
                    ValueTag::Void => w.push_str("void")?,
                    ValueTag::Int => {
                        write!(w, "{}", vr.as_int().unwrap()).map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Float => {
                        write!(w, "{}", RinFloatDisplay(vr.as_float().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Bool => {
                        w.push_str(if vr.as_bool().unwrap() {
                            "true"
                        } else {
                            "false"
                        })?;
                    }
                    ValueTag::Char => {
                        write!(w, "{}", RinCharDisplay(vr.as_char().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Text => {
                        write!(w, "{}", RinStrDisplay(vr.as_text().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Ident => {
                        w.push_str("'")?;
                        w.push_str(vr.as_ident().unwrap())?;
                    }
                    ValueTag::None => w.push_str("none")?,
                    ValueTag::Some => {
                        w.push_str("some(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_some().unwrap()));
                    }
                    ValueTag::Ok => {
                        w.push_str("ok(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_ok().unwrap()));
                    }
                    ValueTag::Err => {
                        w.push_str("err(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_err().unwrap()));
                    }
                    ValueTag::List => {
                        let len = vr.list_len().unwrap();
                        if len == 0 {
                            w.push_str("[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            let items: Vec<ValueRef<'_>> = vr.as_list().unwrap().collect();
                            w.push_str("[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in items.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Pool(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Array => {
                        let arr = vr.as_array().unwrap();
                        let len = arr.len();
                        if len == 0 {
                            w.push_str("#[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("#[")?;
                            stack.push(SerFrame::Text("]"));
                            for i in (0..len).rev() {
                                stack.push(SerFrame::Pool(arr.get(i).unwrap()));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Tuple => {
                        let tup = vr.as_tuple().unwrap();
                        let len = tup.len();
                        if len == 0 {
                            w.push_str("(tuple)")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("(tuple ")?;
                            stack.push(SerFrame::Text(")"));
                            for i in (0..len).rev() {
                                stack.push(SerFrame::Pool(tup.get(i).unwrap()));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Struct => {
                        let st = vr.as_struct().unwrap();
                        w.push_str(st.name())?;
                        let len = st.len();
                        if len == 0 {
                            w.push_str(" {}")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str(" { ")?;
                            stack.push(SerFrame::Text(" }"));
                            for i in (0..len).rev() {
                                let (k, v) = st.get(i).unwrap();
                                stack.push(SerFrame::Pool(v));
                                stack.push(SerFrame::Key(k));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Variant => {
                        let var = vr.as_variant().unwrap();
                        w.push_str(var.type_name())?;
                        w.push_str(".")?;
                        w.push_str(var.variant())?;
                        if let Some(d) = var.data() {
                            w.push_str("(")?;
                            stack.push(SerFrame::Text(")"));
                            stack.push(SerFrame::Pool(d));
                        }
                    }
                    ValueTag::Fn => return Err("non_serializable"),
                }
            }
            SerFrame::Owned(v) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err("max_value_nodes");
                }
                match v {
                    Value::Void => w.push_str("void")?,
                    Value::Int(n) => {
                        write!(w, "{n}").map_err(|_| "max_record_bytes")?;
                    }
                    Value::Float(x) => {
                        write!(w, "{}", RinFloatDisplay(*x)).map_err(|_| "max_record_bytes")?;
                    }
                    Value::Bool(b) => {
                        w.push_str(if *b { "true" } else { "false" })?;
                    }
                    Value::Char(c) => {
                        write!(w, "{}", RinCharDisplay(*c)).map_err(|_| "max_record_bytes")?;
                    }
                    Value::Text(s) => {
                        write!(w, "{}", RinStrDisplay(s.as_str()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    Value::Ident(s) => {
                        w.push_str("'")?;
                        w.push_str(s.as_str())?;
                    }
                    Value::None => w.push_str("none")?,
                    Value::Some(inner) => {
                        w.push_str("some(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::Ok(inner) => {
                        w.push_str("ok(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::Err(inner) => {
                        w.push_str("err(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::List(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            let items: Vec<&Value> = xs.iter().collect();
                            w.push_str("[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in items.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Array(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("#[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("#[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in xs.iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Tuple(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("(tuple)")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("(tuple ")?;
                            stack.push(SerFrame::Text(")"));
                            for (i, item) in xs.iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Struct { name, fields } => {
                        w.push_str(name.as_str())?;
                        let len = fields.len();
                        if len == 0 {
                            w.push_str(" {}")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str(" { ")?;
                            stack.push(SerFrame::Text(" }"));
                            let entries: Vec<(&str, &Value)> =
                                fields.iter().map(|(k, v)| (k.as_str(), v)).collect();
                            for (i, (k, val)) in entries.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(val));
                                stack.push(SerFrame::Key(k));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Variant {
                        type_name,
                        variant,
                        data,
                    } => {
                        w.push_str(type_name.as_str())?;
                        w.push_str(".")?;
                        w.push_str(variant.as_str())?;
                        if let Some(d) = data {
                            w.push_str("(")?;
                            stack.push(SerFrame::Text(")"));
                            stack.push(SerFrame::Owned(d));
                        }
                    }
                    Value::Builtin(_) => return Err("non_serializable"),
                }
            }
        }
    }

    Ok(w.buf)
}

// =========================================================================
// Recording -> 専用 S 式データ形式シリアライザ
// =========================================================================

pub(crate) fn serialize_recording(rec: &Recording) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "(rin-recording");
    let _ = writeln!(out, "  (format-version {})", rec.header.format_version);
    let _ = writeln!(
        out,
        "  (rin-version {})",
        RinStrDisplay(&rec.header.rin_version)
    );
    let _ = writeln!(out, "  (env");
    write_config(&mut out, &rec.header.config);
    if let Some(reason) = &rec.header.header_truncated {
        let _ = writeln!(out, "    (header-truncated {})", reason);
    }
    let _ = writeln!(out, "    (setup");
    for entry in &rec.header.setup {
        write_setup_entry(&mut out, entry);
    }
    let _ = writeln!(out, "    ))");
    if rec.omitted_records > 0 {
        let _ = writeln!(out, "  (omitted-records {})", rec.omitted_records);
    }
    let _ = writeln!(out, "  (records");
    for record in &rec.records {
        write_eval_record(&mut out, record);
    }
    let _ = writeln!(out, "  ))");
    out
}

fn write_config(out: &mut String, cfg: &Config) {
    let _ = writeln!(out, "    (config");
    let _ = writeln!(
        out,
        "      (limits (steps {}) (depth {}) (memory-bytes {}))",
        cfg.limits.steps, cfg.limits.depth, cfg.limits.memory_bytes
    );
    let _ = writeln!(out, "      (memory");
    let _ = writeln!(
        out,
        "        (perm (initial-block {}) (max-block {}))",
        cfg.memory.perm.initial_block, cfg.memory.perm.max_block
    );
    let _ = writeln!(
        out,
        "        (obj (initial-block {}) (max-block {}))",
        cfg.memory.obj.initial_block, cfg.memory.obj.max_block
    );
    let _ = writeln!(
        out,
        "        (work (initial-block {}) (max-block {})))",
        cfg.memory.work.initial_block, cfg.memory.work.max_block
    );
    out.push_str("      (permissions (");
    if cfg.permissions.is_enabled(Permission::Io) {
        out.push_str("io");
    }
    out.push_str(")))\n");
}

fn write_str_field(out: &mut String, f: &RecordedField<String>) {
    match f {
        RecordedField::Present(s) => {
            let _ = write!(out, "{}", RinStrDisplay(s));
        }
        RecordedField::Omitted(r) => {
            let _ = write!(out, "(omitted {r})");
        }
    }
}

fn write_val_field(out: &mut String, f: &RecordedField<String>) {
    match f {
        RecordedField::Present(s) => out.push_str(s),
        RecordedField::Omitted(r) => {
            let _ = write!(out, "(omitted {r})");
        }
    }
}

fn write_module(out: &mut String, indent: &str, m: &RecordedModule) {
    let _ = write!(
        out,
        "{indent}(module (name {}) (sha256 {})",
        RinStrDisplay(&m.name),
        RinStrDisplay(&m.sha256)
    );
    if let Some(src) = &m.source {
        out.push_str(" (source ");
        write_str_field(out, src);
        out.push(')');
    }
    out.push_str(")\n");
}

fn write_meta(out: &mut String, indent: &str, meta: &RecordMeta) {
    let fma = match meta.math_fma {
        MathFma::Strict => "strict",
        MathFma::Fused => "fused",
    };
    let _ = writeln!(out, "{indent}(math-fma {fma})");
    let _ = write!(out, "{indent}(stdin ");
    write_str_field(out, &meta.stdin);
    out.push_str(")\n");
    let _ = write!(out, "{indent}(io-args ");
    match &meta.io_args {
        RecordedField::Present(args) => {
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                let _ = write!(out, "{}", RinStrDisplay(a));
            }
            out.push(')');
        }
        RecordedField::Omitted(r) => {
            let _ = write!(out, "(omitted {r})");
        }
    }
    out.push_str(")\n");
    let _ = writeln!(out, "{indent}(output-mode {})", meta.output_mode.as_str());
    let _ = writeln!(
        out,
        "{indent}(prev-output-buffered {})",
        meta.prev_output_buffered
    );
    let _ = writeln!(out, "{indent}(start-live-bytes {})", meta.start_live_bytes);
    match meta.resource_replay {
        ResourceReplay::Verified => {
            let _ = writeln!(out, "{indent}(resource-replay verified)");
        }
        ResourceReplay::Unverified(reason) => {
            let _ = writeln!(
                out,
                "{indent}(resource-replay (unverified {}))",
                reason.as_str()
            );
        }
    }
}

fn error_kind_as_str(k: ErrorKind) -> &'static str {
    match k {
        ErrorKind::Lex => "lex",
        ErrorKind::Parse => "parse",
        ErrorKind::Type => "type",
        ErrorKind::Runtime => "runtime",
        ErrorKind::TooManySteps => "too-many-steps",
        ErrorKind::TooDeep => "too-deep",
        ErrorKind::TooMuchMemory => "too-much-memory",
    }
}

fn parse_error_kind(s: &str) -> Option<ErrorKind> {
    match s {
        "lex" => Some(ErrorKind::Lex),
        "parse" => Some(ErrorKind::Parse),
        "type" => Some(ErrorKind::Type),
        "runtime" => Some(ErrorKind::Runtime),
        "too-many-steps" => Some(ErrorKind::TooManySteps),
        "too-deep" => Some(ErrorKind::TooDeep),
        "too-much-memory" => Some(ErrorKind::TooMuchMemory),
        _ => None,
    }
}

fn write_opt_str(out: &mut String, s: Option<&str>) {
    match s {
        Some(v) => {
            let _ = write!(out, "{}", RinStrDisplay(v));
        }
        None => out.push_str("none"),
    }
}

fn write_outcome(out: &mut String, indent: &str, outcome: &RecordedOutcome) {
    match outcome {
        RecordedOutcome::Value(v) => {
            let _ = write!(out, "{indent}(result (value ");
            write_val_field(out, v);
            out.push_str("))\n");
        }
        RecordedOutcome::Error(e) => {
            let _ = writeln!(out, "{indent}(result (error");
            let _ = writeln!(out, "{indent}  (kind {})", error_kind_as_str(e.kind));
            let _ = writeln!(out, "{indent}  (line {})", e.line);
            let _ = writeln!(out, "{indent}  (col {})", e.col);
            let _ = writeln!(out, "{indent}  (rule {})", RinStrDisplay(&e.rule));
            let _ = writeln!(out, "{indent}  (message {})", RinStrDisplay(&e.message));
            match &e.module {
                Some(m) => {
                    let _ = writeln!(out, "{indent}  (module {})", RinStrDisplay(m));
                }
                None => {
                    let _ = writeln!(out, "{indent}  (module none)");
                }
            }
            let _ = writeln!(out, "{indent}  (backtrace");
            for f in &e.backtrace {
                let _ = write!(out, "{indent}    (frame (module ");
                write_opt_str(out, f.module.as_deref());
                out.push_str(") (name ");
                write_opt_str(out, f.name.as_deref());
                out.push_str(") (caller-module ");
                write_opt_str(out, f.caller_module.as_deref());
                let _ = write!(
                    out,
                    ") (line {}) (col {}) (tail-calls {}) (tail-target-module ",
                    f.at.line, f.at.col, f.tail_calls
                );
                write_opt_str(out, f.tail_target_module.as_deref());
                out.push_str(") (tail-target-name ");
                write_opt_str(out, f.tail_target_name.as_deref());
                let _ = write!(
                    out,
                    ") (repeat-count {}) (from-host {}) (via-builtin ",
                    f.repeat_count, f.from_host
                );
                write_opt_str(out, f.via_builtin.as_deref());
                out.push_str("))\n");
            }
            let _ = writeln!(out, "{indent}  )");
            let _ = writeln!(out, "{indent}  (omitted-frames {})))", e.omitted_frames);
        }
    }
}

fn write_setup_entry(out: &mut String, entry: &SetupEntry) {
    match &entry.op {
        SetupOp::Bind {
            name,
            type_expr,
            value,
        } => {
            let _ = writeln!(out, "      (op bind");
            let _ = writeln!(out, "        (name {})", RinStrDisplay(name));
            let _ = writeln!(out, "        (type {})", RinStrDisplay(type_expr));
            out.push_str("        (value ");
            write_val_field(out, value);
            out.push_str(")\n");
        }
        SetupOp::LoadModule(m) => {
            let _ = writeln!(out, "      (op load-module");
            write_module(out, "        ", m);
        }
        SetupOp::LoadModules(ms) => {
            let _ = writeln!(out, "      (op load-modules");
            let _ = writeln!(out, "        (modules");
            for m in ms {
                write_module(out, "          ", m);
            }
            let _ = writeln!(out, "        )");
        }
        SetupOp::Eval { source } => {
            let _ = writeln!(out, "      (op eval");
            out.push_str("        (source ");
            write_str_field(out, source);
            out.push_str(")\n");
        }
        SetupOp::Freeze => {
            let _ = writeln!(out, "      (op freeze");
        }
    }
    write_meta(out, "        ", &entry.meta);
    write_outcome(out, "        ", &entry.outcome);
    out.push_str("        (output ");
    write_str_field(out, &entry.output);
    out.push_str("))\n");
}

fn write_eval_record(out: &mut String, rec: &EvalRecord) {
    let _ = writeln!(out, "    (record {}", rec.index);
    match &rec.op {
        EvalOp::Eval { source } => {
            let _ = writeln!(out, "      (op eval");
            out.push_str("        (source ");
            write_str_field(out, source);
            out.push_str("))\n");
        }
        EvalOp::EvalWith { source, bindings } => {
            let _ = writeln!(out, "      (op eval-with");
            out.push_str("        (source ");
            write_str_field(out, source);
            out.push_str(")\n");
            let _ = writeln!(out, "        (bindings");
            for (name, ty, val) in bindings {
                let _ = write!(
                    out,
                    "          (binding (name {}) (type {}) (value ",
                    RinStrDisplay(name),
                    RinStrDisplay(ty)
                );
                write_val_field(out, val);
                out.push_str("))\n");
            }
            let _ = writeln!(out, "        ))");
        }
        EvalOp::Call { func, args } => {
            let _ = writeln!(out, "      (op call");
            let _ = writeln!(out, "        (func {})", RinStrDisplay(func));
            out.push_str("        (args (");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_val_field(out, a);
            }
            out.push_str(")))\n");
        }
        EvalOp::CallIn { module, func, args } => {
            let _ = writeln!(out, "      (op call-in");
            let _ = writeln!(out, "        (module {})", RinStrDisplay(module));
            let _ = writeln!(out, "        (func {})", RinStrDisplay(func));
            out.push_str("        (args (");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_val_field(out, a);
            }
            out.push_str(")))\n");
        }
    }
    write_meta(out, "      ", &rec.meta);
    write_outcome(out, "      ", &rec.outcome);
    out.push_str("      (output ");
    write_str_field(out, &rec.output);
    out.push_str("))\n");
}

// =========================================================================
// 専用 S 式データ形式パーサ（Rin の評価は一切行わない）
// =========================================================================

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn err(&self, msg: impl Into<String>) -> RecordParseError {
        RecordParseError {
            line: self.line,
            col: self.col,
            message: msg.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.bump();
            } else if b == b';' {
                while let Some(c) = self.bump() {
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), RecordParseError> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.bump();
                Ok(())
            }
            Some(b) => Err(self.err(format!(
                "expected '{}', found '{}'",
                expected as char, b as char
            ))),
            None => Err(self.err(format!("expected '{}', found EOF", expected as char))),
        }
    }

    fn read_atom(&mut self) -> Result<&'a str, RecordParseError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace()
                || matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b';')
            {
                break;
            }
            self.bump();
        }
        if self.pos == start {
            return Err(self.err("expected atom"));
        }
        Ok(&self.src[start..self.pos])
    }

    fn expect_atom(&mut self, expected: &str) -> Result<(), RecordParseError> {
        let atom = self.read_atom()?;
        if atom != expected {
            return Err(self.err(format!("expected '{expected}', found '{atom}'")));
        }
        Ok(())
    }

    fn read_usize(&mut self) -> Result<usize, RecordParseError> {
        let atom = self.read_atom()?;
        atom.parse::<usize>()
            .map_err(|_| self.err(format!("invalid unsigned integer '{atom}'")))
    }

    fn read_u32(&mut self) -> Result<u32, RecordParseError> {
        let atom = self.read_atom()?;
        atom.parse::<u32>()
            .map_err(|_| self.err(format!("invalid u32 '{atom}'")))
    }

    fn read_string(&mut self) -> Result<String, RecordParseError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.bump();
                return Ok(out);
            }
            if b == b'\\' {
                self.bump();
                let esc = self
                    .bump()
                    .ok_or_else(|| self.err("unterminated string escape"))?;
                match esc {
                    b'0' => out.push('\0'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'$' => out.push('$'),
                    b'u' => {
                        let ch = self.read_unicode_escape()?;
                        out.push(ch);
                    }
                    other => {
                        return Err(
                            self.err(format!("invalid string escape '\\{}'", other as char))
                        );
                    }
                }
            } else if b < 0x80 {
                self.bump();
                out.push(b as char);
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("invalid UTF-8"))?;
                for _ in 0..ch.len_utf8() {
                    self.bump();
                }
                out.push(ch);
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn read_unicode_escape(&mut self) -> Result<char, RecordParseError> {
        match self.bump() {
            Some(b'{') => {}
            _ => return Err(self.err("expected '{' after '\\u'")),
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'}' {
                break;
            }
            self.bump();
        }
        let hex = &self.src[start..self.pos];
        match self.bump() {
            Some(b'}') => {}
            _ => return Err(self.err("unterminated '\\u{...}' escape")),
        }
        let code = u32::from_str_radix(hex, 16)
            .map_err(|_| self.err(format!("invalid hex in unicode escape '{hex}'")))?;
        char::from_u32(code).ok_or_else(|| self.err(format!("invalid unicode scalar 0x{code:x}")))
    }

    fn read_str_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("omitted")?;
            let reason = self.read_atom()?.to_owned();
            self.expect_byte(b')')?;
            Ok(RecordedField::Omitted(reason))
        } else {
            Ok(RecordedField::Present(self.read_string()?))
        }
    }

    fn read_val_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved_pos = self.pos;
            let saved_line = self.line;
            let saved_col = self.col;
            self.bump();
            self.skip_ws();
            if self.src[self.pos..].starts_with("omitted") {
                let after = self.bytes.get(self.pos + 7).copied();
                if matches!(after, Some(b) if b.is_ascii_whitespace()) {
                    let _ = self.read_atom()?;
                    let reason = self.read_atom()?.to_owned();
                    self.expect_byte(b')')?;
                    return Ok(RecordedField::Omitted(reason));
                }
            }
            self.pos = saved_pos;
            self.line = saved_line;
            self.col = saved_col;
        }
        let start = self.pos;
        let _val = self.parse_value(0)?;
        let raw = self.src[start..self.pos].trim().to_owned();
        Ok(RecordedField::Present(raw))
    }

    /// `[value.display]` 専用データ値をパースして直接 `Value` を構築する（Rin 評価なし）。
    fn parse_value(&mut self, depth: usize) -> Result<Value, RecordParseError> {
        if depth > 512 {
            return Err(self.err("value nesting depth exceeded"));
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| self.err("expected value, found EOF"))?;
        match b {
            b'"' => Ok(Value::text(self.read_string()?)),
            b'\'' => {
                self.bump();
                let ident = self.read_atom()?;
                Ok(Value::ident(ident))
            }
            b'\\' => self.parse_char_literal(),
            b'[' => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.bump();
                        return Ok(Value::list(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            b'#' => {
                self.bump();
                if self.peek() != Some(b'[') {
                    return Err(self.err("expected '[' after '#' for array literal"));
                }
                self.bump();
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.bump();
                        return Ok(Value::array(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            b'(' => {
                self.bump();
                self.expect_atom("tuple")?;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        return Ok(Value::tuple(items));
                    }
                    items.push(self.parse_value(depth + 1)?);
                }
            }
            _ => {
                let atom = self.read_atom()?;
                // 構造体: `Name { ... }`
                self.skip_ws();
                if self.peek() == Some(b'{') {
                    self.bump();
                    let mut fields = BTreeMap::new();
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b'}') {
                            self.bump();
                            return Ok(Value::structure(atom, fields));
                        }
                        let key = self.read_struct_key()?;
                        let val = self.parse_value(depth + 1)?;
                        fields.insert(key, val);
                    }
                }
                match atom {
                    "void" => Ok(Value::Void),
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "none" => Ok(Value::None),
                    "inf" => Ok(Value::Float(f64::INFINITY)),
                    "-inf" => Ok(Value::Float(f64::NEG_INFINITY)),
                    "nan" => Ok(Value::Float(f64::NAN)),
                    "some" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::some(inner))
                    }
                    "ok" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::ok(inner))
                    }
                    "err" => {
                        self.expect_byte(b'(')?;
                        let inner = self.parse_value(depth + 1)?;
                        self.expect_byte(b')')?;
                        Ok(Value::err(inner))
                    }
                    _ => {
                        // 数値リテラル（整数または浮動小数）
                        if atom.as_bytes()[0].is_ascii_digit()
                            || (atom.as_bytes()[0] == b'-'
                                && atom.len() > 1
                                && atom.as_bytes()[1].is_ascii_digit())
                        {
                            if atom.contains('.') || atom.contains('e') || atom.contains('E') {
                                let x = atom
                                    .parse::<f64>()
                                    .map_err(|_| self.err(format!("invalid float '{atom}'")))?;
                                return Ok(Value::Float(x));
                            }
                            let n = atom
                                .parse::<i64>()
                                .map_err(|_| self.err(format!("invalid int '{atom}'")))?;
                            return Ok(Value::Int(n));
                        }
                        // バリアント: `Type.Variant` または `Type.Variant(payload)`
                        if let Some(dot) = atom.rfind('.') {
                            let type_name = &atom[..dot];
                            let variant = &atom[dot + 1..];
                            if !type_name.is_empty() && !variant.is_empty() {
                                let data = if self.peek() == Some(b'(') {
                                    self.bump();
                                    let inner = self.parse_value(depth + 1)?;
                                    self.expect_byte(b')')?;
                                    Some(inner)
                                } else {
                                    None
                                };
                                return Ok(Value::variant(type_name, variant, data));
                            }
                        }
                        Err(self.err(format!("unexpected token in data value: '{atom}'")))
                    }
                }
            }
        }
    }

    fn read_struct_key(&mut self) -> Result<String, RecordParseError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b':' || b.is_ascii_whitespace() || matches!(b, b'}' | b'{') {
                break;
            }
            self.bump();
        }
        let key = &self.src[start..self.pos];
        if key.is_empty() {
            return Err(self.err("expected struct field name"));
        }
        if self.peek() != Some(b':') {
            return Err(self.err(format!("expected ':' after struct field '{key}'")));
        }
        self.bump();
        Ok(key.to_owned())
    }

    fn parse_char_literal(&mut self) -> Result<Value, RecordParseError> {
        self.expect_byte(b'\\')?;
        let start = self.pos;
        if self.peek() == Some(b'u') && self.bytes.get(self.pos + 1) == Some(&b'{') {
            self.bump();
            let ch = self.read_unicode_escape()?;
            return Ok(Value::Char(ch));
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace()
                || matches!(b, b')' | b']' | b'}' | b'(' | b'[' | b'{' | b'"' | b';')
            {
                break;
            }
            self.bump();
        }
        let name = &self.src[start..self.pos];
        if name.is_empty() {
            // `\ `, `\)`, `\]`, etc.
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err("unterminated char literal"))?;
            for _ in 0..ch.len_utf8() {
                self.bump();
            }
            return Ok(Value::Char(ch));
        }
        if let Some(c) = crate::lexer::named_char(name.as_bytes()) {
            return Ok(Value::Char(c));
        }
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(Value::Char(c));
        }
        Err(self.err(format!("invalid char literal '\\{name}'")))
    }

    // ---- トップレベル構造パーサ ----

    fn parse_recording(&mut self) -> Result<Recording, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("rin-recording")?;

        self.expect_byte(b'(')?;
        self.expect_atom("format-version")?;
        let format_version = self.read_u32()?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("rin-version")?;
        let rin_version = self.read_string()?;
        self.expect_byte(b')')?;

        let (config, setup, header_truncated) = self.parse_env()?;

        let mut omitted_records = 0usize;
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            let tag = self.read_atom()?;
            if tag == "omitted-records" {
                omitted_records = self.read_usize()?;
                self.expect_byte(b')')?;
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
            }
        }

        self.expect_byte(b'(')?;
        self.expect_atom("records")?;
        let mut records = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            records.push(self.parse_eval_record()?);
        }

        self.expect_byte(b')')?;
        self.skip_ws();
        if self.peek().is_some() {
            return Err(self.err("unexpected trailing tokens after recording"));
        }

        Ok(Recording {
            header: EnvHeader {
                format_version,
                rin_version,
                config,
                setup,
                header_truncated,
            },
            records,
            omitted_records,
        })
    }

    fn parse_env(&mut self) -> Result<(Config, Vec<SetupEntry>, Option<String>), RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("env")?;
        let config = self.parse_config()?;
        let mut header_truncated = None;
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            let tag = self.read_atom()?;
            if tag == "header-truncated" {
                header_truncated = Some(self.read_atom()?.to_owned());
                self.expect_byte(b')')?;
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
            }
        }
        self.expect_byte(b'(')?;
        self.expect_atom("setup")?;
        let mut setup = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            setup.push(self.parse_setup_entry()?);
        }
        self.expect_byte(b')')?;
        Ok((config, setup, header_truncated))
    }

    fn parse_config(&mut self) -> Result<Config, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("config")?;

        self.expect_byte(b'(')?;
        self.expect_atom("limits")?;
        let steps = self.parse_named_usize("steps")?;
        let depth = self.parse_named_usize("depth")?;
        let memory_bytes = self.parse_named_usize("memory-bytes")?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("memory")?;
        let perm = self.parse_region("perm")?;
        let obj = self.parse_region("obj")?;
        let work = self.parse_region("work")?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("permissions")?;
        self.expect_byte(b'(')?;
        let mut permissions = Permissions::none();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            let p = self.read_atom()?;
            match p {
                "io" => permissions = permissions.enable(Permission::Io),
                other => return Err(self.err(format!("unknown permission '{other}'"))),
            }
        }
        self.expect_byte(b')')?;
        self.expect_byte(b')')?;

        Ok(Config {
            limits: Limits {
                steps,
                depth,
                memory_bytes,
            },
            memory: MemoryConfig { perm, obj, work },
            permissions,
        })
    }

    fn parse_named_usize(&mut self, name: &str) -> Result<usize, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let v = self.read_usize()?;
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_named_opt_str(&mut self, name: &str) -> Result<Option<String>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        self.skip_ws();
        let v = if self.peek() == Some(b'"') {
            Some(self.read_string()?)
        } else {
            self.expect_atom("none")?;
            None
        };
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_named_bool(&mut self, name: &str) -> Result<bool, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let v = match self.read_atom()? {
            "true" => true,
            "false" => false,
            other => return Err(self.err(format!("invalid bool '{other}'"))),
        };
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_region(&mut self, name: &str) -> Result<RegionConfig, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let initial_block = self.parse_named_usize("initial-block")?;
        let max_block = self.parse_named_usize("max-block")?;
        self.expect_byte(b')')?;
        Ok(RegionConfig {
            initial_block,
            max_block,
        })
    }

    fn parse_module(&mut self) -> Result<RecordedModule, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("module")?;
        self.expect_byte(b'(')?;
        self.expect_atom("name")?;
        let name = self.read_string()?;
        self.expect_byte(b')')?;
        self.expect_byte(b'(')?;
        self.expect_atom("sha256")?;
        let sha256 = self.read_string()?;
        self.expect_byte(b')')?;
        self.skip_ws();
        let source = if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("source")?;
            let f = self.read_str_field()?;
            self.expect_byte(b')')?;
            Some(f)
        } else {
            None
        };
        self.expect_byte(b')')?;
        Ok(RecordedModule {
            name,
            sha256,
            source,
        })
    }

    fn parse_meta(&mut self) -> Result<RecordMeta, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("math-fma")?;
        let math_fma = match self.read_atom()? {
            "strict" => MathFma::Strict,
            "fused" => MathFma::Fused,
            other => return Err(self.err(format!("invalid math-fma '{other}'"))),
        };
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("stdin")?;
        let stdin = self.read_str_field()?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("io-args")?;
        self.expect_byte(b'(')?;
        self.skip_ws();
        let io_args = if self.peek() == Some(b')') {
            self.bump();
            RecordedField::Present(Vec::new())
        } else {
            let saved = (self.pos, self.line, self.col);
            if self.src[self.pos..].starts_with("omitted")
                && matches!(self.bytes.get(self.pos + 7), Some(b) if b.is_ascii_whitespace())
            {
                let _ = self.read_atom()?;
                let reason = self.read_atom()?.to_owned();
                self.expect_byte(b')')?;
                RecordedField::Omitted(reason)
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
                let mut args = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    args.push(self.read_string()?);
                }
                RecordedField::Present(args)
            }
        };
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("output-mode")?;
        let output_mode = match self.read_atom()? {
            "buffer" => OutputMode::Buffer,
            "sink" => OutputMode::Sink,
            other => return Err(self.err(format!("invalid output-mode '{other}'"))),
        };
        self.expect_byte(b')')?;

        let prev_output_buffered = self.parse_named_bool("prev-output-buffered")?;

        let start_live_bytes = self.parse_named_usize("start-live-bytes")?;

        self.expect_byte(b'(')?;
        self.expect_atom("resource-replay")?;
        self.skip_ws();
        let resource_replay = if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("unverified")?;
            let reason = match self.read_atom()? {
                "setup_not_verified" => UnverifiedReason::SetupNotVerified,
                "live_host_handles" => UnverifiedReason::LiveHostHandles,
                "non_owned_path" => UnverifiedReason::NonOwnedPath,
                other => return Err(self.err(format!("invalid unverified reason '{other}'"))),
            };
            self.expect_byte(b')')?;
            ResourceReplay::Unverified(reason)
        } else {
            self.expect_atom("verified")?;
            ResourceReplay::Verified
        };
        self.expect_byte(b')')?;

        Ok(RecordMeta {
            math_fma,
            stdin,
            io_args,
            output_mode,
            prev_output_buffered,
            start_live_bytes,
            resource_replay,
        })
    }

    fn parse_outcome(&mut self) -> Result<RecordedOutcome, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("result")?;
        self.expect_byte(b'(')?;
        let tag = self.read_atom()?;
        let outcome = match tag {
            "value" => {
                let v = self.read_val_field()?;
                self.expect_byte(b')')?;
                RecordedOutcome::Value(v)
            }
            "error" => {
                self.expect_byte(b'(')?;
                self.expect_atom("kind")?;
                let k_str = self.read_atom()?;
                let kind = parse_error_kind(k_str)
                    .ok_or_else(|| self.err(format!("invalid error kind '{k_str}'")))?;
                self.expect_byte(b')')?;

                let line = self.parse_named_usize("line")?;
                let col = self.parse_named_usize("col")?;

                self.expect_byte(b'(')?;
                self.expect_atom("rule")?;
                let rule = self.read_string()?;
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("message")?;
                let message = self.read_string()?;
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("module")?;
                self.skip_ws();
                let module = if self.peek() == Some(b'"') {
                    Some(self.read_string()?)
                } else {
                    self.expect_atom("none")?;
                    None
                };
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("backtrace")?;
                let mut backtrace = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    self.expect_byte(b'(')?;
                    self.expect_atom("frame")?;
                    let module = self.parse_named_opt_str("module")?;
                    let name = self.parse_named_opt_str("name")?;
                    let caller_module = self.parse_named_opt_str("caller-module")?;
                    let fline = self.parse_named_usize("line")?;
                    let fcol = self.parse_named_usize("col")?;
                    let tail_calls = self.parse_named_usize("tail-calls")?;
                    let tail_target_module = self.parse_named_opt_str("tail-target-module")?;
                    let tail_target_name = self.parse_named_opt_str("tail-target-name")?;
                    let repeat_count = self.parse_named_usize("repeat-count")?;
                    let from_host = self.parse_named_bool("from-host")?;
                    let via_builtin = self.parse_named_opt_str("via-builtin")?;
                    self.expect_byte(b')')?;
                    backtrace.push(RecordedFrame {
                        module,
                        name,
                        caller_module,
                        at: crate::Span {
                            line: fline,
                            col: fcol,
                        },
                        tail_calls,
                        tail_target_module,
                        tail_target_name,
                        repeat_count,
                        from_host,
                        via_builtin,
                    });
                }

                let omitted_frames = self.parse_named_usize("omitted-frames")?;
                self.expect_byte(b')')?;
                RecordedOutcome::Error(RecordedError {
                    kind,
                    line,
                    col,
                    rule,
                    message,
                    module,
                    backtrace,
                    omitted_frames,
                })
            }
            other => return Err(self.err(format!("expected 'value' or 'error', found '{other}'"))),
        };
        self.expect_byte(b')')?;
        Ok(outcome)
    }

    fn parse_output_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("output")?;
        let f = self.read_str_field()?;
        self.expect_byte(b')')?;
        Ok(f)
    }

    fn parse_setup_entry(&mut self) -> Result<SetupEntry, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("op")?;
        let kind = self.read_atom()?;
        let op = match kind {
            "bind" => {
                self.expect_byte(b'(')?;
                self.expect_atom("name")?;
                let name = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("type")?;
                let type_expr = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("value")?;
                let value = self.read_val_field()?;
                self.expect_byte(b')')?;
                SetupOp::Bind {
                    name,
                    type_expr,
                    value,
                }
            }
            "load-module" => SetupOp::LoadModule(self.parse_module()?),
            "load-modules" => {
                self.expect_byte(b'(')?;
                self.expect_atom("modules")?;
                let mut ms = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    ms.push(self.parse_module()?);
                }
                SetupOp::LoadModules(ms)
            }
            "eval" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                SetupOp::Eval { source }
            }
            "freeze" => SetupOp::Freeze,
            other => return Err(self.err(format!("unknown setup op '{other}'"))),
        };
        let meta = self.parse_meta()?;
        let outcome = self.parse_outcome()?;
        let output = self.parse_output_field()?;
        self.expect_byte(b')')?;
        Ok(SetupEntry {
            op,
            meta,
            outcome,
            output,
        })
    }

    fn parse_eval_record(&mut self) -> Result<EvalRecord, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("record")?;
        let index = self.read_usize()?;

        self.expect_byte(b'(')?;
        self.expect_atom("op")?;
        let kind = self.read_atom()?;
        let op = match kind {
            "eval" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                EvalOp::Eval { source }
            }
            "eval-with" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("bindings")?;
                let mut bindings = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    self.expect_byte(b'(')?;
                    self.expect_atom("binding")?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("name")?;
                    let bname = self.read_string()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("type")?;
                    let bty = self.read_string()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("value")?;
                    let bval = self.read_val_field()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b')')?;
                    bindings.push((bname, bty, bval));
                }
                EvalOp::EvalWith { source, bindings }
            }
            "call" => {
                self.expect_byte(b'(')?;
                self.expect_atom("func")?;
                let func = self.read_string()?;
                self.expect_byte(b')')?;
                let args = self.parse_args_list()?;
                EvalOp::Call { func, args }
            }
            "call-in" => {
                self.expect_byte(b'(')?;
                self.expect_atom("module")?;
                let module = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("func")?;
                let func = self.read_string()?;
                self.expect_byte(b')')?;
                let args = self.parse_args_list()?;
                EvalOp::CallIn { module, func, args }
            }
            other => return Err(self.err(format!("unknown eval op '{other}'"))),
        };
        self.expect_byte(b')')?;

        let meta = self.parse_meta()?;
        let outcome = self.parse_outcome()?;
        let output = self.parse_output_field()?;
        self.expect_byte(b')')?;
        Ok(EvalRecord {
            index,
            op,
            meta,
            outcome,
            output,
        })
    }

    fn parse_args_list(&mut self) -> Result<Vec<RecordedField<String>>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("args")?;
        self.expect_byte(b'(')?;
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            args.push(self.read_val_field()?);
        }
        self.expect_byte(b')')?;
        Ok(args)
    }
}

pub(crate) fn parse_recording(source: &str) -> Result<Recording, RecordParseError> {
    let mut parser = Parser::new(source);
    parser.parse_recording()
}

/// `[value.display]` 形式の単一データ値文字列を Rin 評価なしで直接 `Value` へ復元する。
pub fn parse_data_value(source: &str) -> Result<Value, RecordParseError> {
    let mut parser = Parser::new(source);
    let v = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err(parser.err("unexpected trailing tokens in data value"));
    }
    Ok(v)
}
