//! `Recording` から専用 S 式データ形式へのシリアライザ。

use std::fmt::Write as _;

use crate::math::MathFma;
use crate::permissions::{Config, Permission};

use super::{RinStrDisplay, error_kind_as_str};
use crate::record::hook::ResourceReplay;
use crate::record::types::{
    EvalOp, EvalRecord, RecordMeta, RecordedField, RecordedModule, RecordedOutcome, Recording,
    SetupEntry, SetupOp,
};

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
