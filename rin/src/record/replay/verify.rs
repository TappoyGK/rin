//! 個別評価の再生・モジュール解決・SHA-256 照合・厳密比較ヘルパー。

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::eval::{Builder, Machine};
use crate::value::Value;

use super::{ReplayFatalError, ReplayOptions, ReplayStatus, SharedReplaySink};
use crate::record::format::parse_data_value;
use crate::record::hook::{OutputMode, ResourceReplay};
use crate::record::sha256::sha256_hex;
use crate::record::types::{
    EvalOp, EvalRecord, RecordMeta, RecordedError, RecordedField, RecordedModule, RecordedOutcome,
    SetupEntry,
};

pub(super) fn replay_one_record<'a>(
    machine: &mut Machine<'a>,
    record: &EvalRecord,
    current_output_mode: &mut OutputMode,
    sink_buf: &Rc<RefCell<String>>,
    sink_iter: &mut std::slice::IterMut<'a, SharedReplaySink>,
) -> ReplayStatus {
    if let ResourceReplay::Unverified(reason) = record.meta.resource_replay {
        return ReplayStatus::Unreplayable {
            reason: format!("resource_replay unverified ({})", reason.as_str()),
        };
    }

    // 期待値・出力に省略フィールドがある場合は比較不能。
    if let RecordedOutcome::Value(RecordedField::Omitted(r)) = &record.outcome {
        return ReplayStatus::Unreplayable {
            reason: format!("expected result omitted ({r})"),
        };
    }
    if let RecordedField::Omitted(r) = &record.output {
        return ReplayStatus::Unreplayable {
            reason: format!("expected output omitted ({r})"),
        };
    }

    if let Err(reason) = apply_meta_machine(
        machine,
        &record.meta,
        current_output_mode,
        sink_buf,
        sink_iter,
    ) {
        return ReplayStatus::Unreplayable { reason };
    }

    // API 呼び出し直前の `live_bytes()` を記録時の `start_live_bytes` と比較する。
    let actual_live = machine.live_bytes();
    if actual_live != record.meta.start_live_bytes {
        return ReplayStatus::Unreplayable {
            reason: format!(
                "start_live_bytes mismatch (recorded {}, actual {})",
                record.meta.start_live_bytes, actual_live
            ),
        };
    }

    let eval_res = match &record.op {
        EvalOp::Eval { source } => {
            let Some(src) = source.as_present() else {
                return ReplayStatus::Unreplayable {
                    reason: format!(
                        "eval source omitted ({})",
                        source.omitted_reason().unwrap_or("unknown")
                    ),
                };
            };
            machine.eval(src)
        }
        EvalOp::EvalWith { source, bindings } => {
            let Some(src) = source.as_present() else {
                return ReplayStatus::Unreplayable {
                    reason: format!(
                        "eval_with source omitted ({})",
                        source.omitted_reason().unwrap_or("unknown")
                    ),
                };
            };
            let mut parsed: Vec<(&str, &str, Value)> = Vec::with_capacity(bindings.len());
            for (bname, bty, bval) in bindings {
                let Some(val_str) = bval.as_present() else {
                    return ReplayStatus::Unreplayable {
                        reason: format!(
                            "binding '{bname}' omitted ({})",
                            bval.omitted_reason().unwrap_or("unknown")
                        ),
                    };
                };
                match parse_data_value(val_str) {
                    Ok(v) => parsed.push((bname.as_str(), bty.as_str(), v)),
                    Err(e) => {
                        return ReplayStatus::Unreplayable {
                            reason: format!("invalid binding '{bname}': {e}"),
                        };
                    }
                }
            }
            machine.eval_with(src, &parsed)
        }
        EvalOp::Call { func, args } => {
            let mut parsed = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                let Some(val_str) = a.as_present() else {
                    return ReplayStatus::Unreplayable {
                        reason: format!(
                            "arg #{i} omitted ({})",
                            a.omitted_reason().unwrap_or("unknown")
                        ),
                    };
                };
                match parse_data_value(val_str) {
                    Ok(v) => parsed.push(v),
                    Err(e) => {
                        return ReplayStatus::Unreplayable {
                            reason: format!("invalid arg #{i}: {e}"),
                        };
                    }
                }
            }
            machine.call(func, &parsed)
        }
        EvalOp::CallIn { module, func, args } => {
            let mut parsed = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                let Some(val_str) = a.as_present() else {
                    return ReplayStatus::Unreplayable {
                        reason: format!(
                            "arg #{i} omitted ({})",
                            a.omitted_reason().unwrap_or("unknown")
                        ),
                    };
                };
                match parse_data_value(val_str) {
                    Ok(v) => parsed.push(v),
                    Err(e) => {
                        return ReplayStatus::Unreplayable {
                            reason: format!("invalid arg #{i}: {e}"),
                        };
                    }
                }
            }
            machine.call_in(module, func, &parsed)
        }
    };

    let actual_output = match record.meta.output_mode {
        OutputMode::Buffer => machine.output().to_owned(),
        OutputMode::Sink => std::mem::take(&mut *sink_buf.borrow_mut()),
    };

    // 結果の比較
    match (&record.outcome, eval_res) {
        (RecordedOutcome::Value(RecordedField::Present(exp_str)), Ok(actual_val)) => {
            let exp_val = match parse_data_value(exp_str) {
                Ok(v) => v,
                Err(e) => {
                    return ReplayStatus::Unreplayable {
                        reason: format!("invalid expected value: {e}"),
                    };
                }
            };
            if !values_equal_exact(&exp_val, &actual_val) {
                return ReplayStatus::Mismatched {
                    reason: format!("value mismatch: expected {exp_str}, got {actual_val}"),
                };
            }
        }
        (RecordedOutcome::Error(exp_err), Err(actual_err)) => {
            let actual_rec = RecordedError::from_error(&actual_err);
            if actual_rec != *exp_err {
                return ReplayStatus::Mismatched {
                    reason: format!(
                        "error mismatch: expected [{}: {}:{}] {}, got [{}: {}:{}] {}",
                        exp_err.rule,
                        exp_err.line,
                        exp_err.col,
                        exp_err.message,
                        actual_rec.rule,
                        actual_rec.line,
                        actual_rec.col,
                        actual_rec.message
                    ),
                };
            }
        }
        (RecordedOutcome::Value(RecordedField::Present(exp_str)), Err(actual_err)) => {
            return ReplayStatus::Mismatched {
                reason: format!("expected value {exp_str}, got error: {actual_err}"),
            };
        }
        (RecordedOutcome::Error(exp_err), Ok(actual_val)) => {
            return ReplayStatus::Mismatched {
                reason: format!(
                    "expected error [{}] {}, got value {actual_val}",
                    exp_err.rule, exp_err.message
                ),
            };
        }
        (RecordedOutcome::Value(RecordedField::Omitted(r)), _) => {
            return ReplayStatus::Unreplayable {
                reason: format!("expected result omitted ({r})"),
            };
        }
    }

    // 出力の比較
    if let RecordedField::Present(exp_out) = &record.output
        && actual_output != *exp_out
    {
        return ReplayStatus::Mismatched {
            reason: format!(
                "output mismatch: expected {:?}, got {:?}",
                exp_out, actual_output
            ),
        };
    }

    ReplayStatus::Matched
}

pub(super) fn resolve_and_verify_module(
    m: &RecordedModule,
    options: &ReplayOptions,
    hash_mismatches: &mut Vec<String>,
) -> Result<Option<String>, ReplayFatalError> {
    let source = match &m.source {
        Some(RecordedField::Present(s)) => s.clone(),
        Some(RecordedField::Omitted(_)) | None => {
            let Some(found) = find_external_module(&m.name, &options.module_paths)? else {
                return Ok(None);
            };
            found
        }
    };
    let actual_hash = sha256_hex(source.as_bytes());
    if actual_hash != m.sha256 {
        if options.allow_hash_mismatch {
            if !hash_mismatches.contains(&m.name) {
                hash_mismatches.push(m.name.clone());
            }
        } else {
            return Err(ReplayFatalError::ModuleHashMismatch {
                name: m.name.clone(),
                expected: m.sha256.clone(),
                actual: actual_hash,
            });
        }
    }
    Ok(Some(source))
}

fn find_external_module(name: &str, dirs: &[PathBuf]) -> Result<Option<String>, ReplayFatalError> {
    // プレフィックス付きパス（例: `std:gui/window` -> `std/gui/window.rin`）と相対パス（`app/math` -> `app/math.rin`）
    let rel_path = name.replace(':', "/");
    for dir in dirs {
        let candidate = Path::new(dir).join(format!("{rel_path}.rin"));
        if candidate.is_file() {
            return fs::read_to_string(&candidate).map(Some).map_err(|e| {
                ReplayFatalError::ModuleReadError {
                    name: name.to_owned(),
                    message: e.to_string(),
                }
            });
        }
    }
    Ok(None)
}

pub(super) fn apply_meta_builder<'a>(
    builder: &mut Builder<'a>,
    meta: &RecordMeta,
    current_output_mode: &mut OutputMode,
    sink_buf: &Rc<RefCell<String>>,
    sink_iter: &mut std::slice::IterMut<'a, SharedReplaySink>,
) -> Result<(), String> {
    builder.set_math_fma(meta.math_fma);
    let stdin = meta.stdin.as_present().ok_or_else(|| {
        format!(
            "stdin omitted ({})",
            meta.stdin.omitted_reason().unwrap_or("?")
        )
    })?;
    builder.set_stdin(stdin).map_err(|e| e.to_string())?;
    let io_args = meta.io_args.as_present().ok_or_else(|| {
        format!(
            "io_args omitted ({})",
            meta.io_args.omitted_reason().unwrap_or("?")
        )
    })?;
    let arg_refs: Vec<&str> = io_args.iter().map(String::as_str).collect();
    builder.set_args(&arg_refs).map_err(|e| e.to_string())?;
    sink_buf.borrow_mut().clear();
    match meta.output_mode {
        OutputMode::Buffer => {
            if *current_output_mode != OutputMode::Buffer {
                builder.set_output_sink(None);
                *current_output_mode = OutputMode::Buffer;
            }
            if !meta.prev_output_buffered {
                let _ = builder.take_output();
            }
        }
        OutputMode::Sink => {
            builder.set_output_sink(Some(sink_iter.next().unwrap()));
            *current_output_mode = OutputMode::Sink;
        }
    }
    Ok(())
}

fn apply_meta_machine<'a>(
    machine: &mut Machine<'a>,
    meta: &RecordMeta,
    current_output_mode: &mut OutputMode,
    sink_buf: &Rc<RefCell<String>>,
    sink_iter: &mut std::slice::IterMut<'a, SharedReplaySink>,
) -> Result<(), String> {
    machine.set_math_fma(meta.math_fma);
    let stdin = meta.stdin.as_present().ok_or_else(|| {
        format!(
            "stdin omitted ({})",
            meta.stdin.omitted_reason().unwrap_or("?")
        )
    })?;
    machine.set_stdin(stdin).map_err(|e| e.to_string())?;
    let io_args = meta.io_args.as_present().ok_or_else(|| {
        format!(
            "io_args omitted ({})",
            meta.io_args.omitted_reason().unwrap_or("?")
        )
    })?;
    let arg_refs: Vec<&str> = io_args.iter().map(String::as_str).collect();
    machine.set_args(&arg_refs).map_err(|e| e.to_string())?;
    sink_buf.borrow_mut().clear();
    match meta.output_mode {
        OutputMode::Buffer => {
            if *current_output_mode != OutputMode::Buffer {
                machine.set_output_sink(None);
                *current_output_mode = OutputMode::Buffer;
            }
            if !meta.prev_output_buffered {
                let _ = machine.take_output();
            }
        }
        OutputMode::Sink => {
            machine.set_output_sink(Some(sink_iter.next().unwrap()));
            *current_output_mode = OutputMode::Sink;
        }
    }
    Ok(())
}

pub(super) fn collect_builder_output(
    builder: &mut Builder<'_>,
    mode: OutputMode,
    sink_buf: &Rc<RefCell<String>>,
) -> String {
    match mode {
        OutputMode::Buffer => builder.output().to_owned(),
        OutputMode::Sink => std::mem::take(&mut *sink_buf.borrow_mut()),
    }
}

pub(super) fn verify_setup_result(
    entry: &SetupEntry,
    actual: Result<Value, crate::Error>,
    actual_out: &str,
    _sink_buf: &Rc<RefCell<String>>,
) -> Result<(), String> {
    match (&entry.outcome, actual) {
        (RecordedOutcome::Value(RecordedField::Present(exp_str)), Ok(actual_val)) => {
            let exp_val = parse_data_value(exp_str).map_err(|e| e.to_string())?;
            if !values_equal_exact(&exp_val, &actual_val) {
                return Err(format!("expected {exp_str}, got {actual_val}"));
            }
        }
        (RecordedOutcome::Value(RecordedField::Omitted(_)), Ok(_)) => {}
        (RecordedOutcome::Error(exp_err), Err(actual_err)) => {
            let actual_rec = RecordedError::from_error(&actual_err);
            if actual_rec != *exp_err {
                return Err(format!(
                    "expected error [{}] {}, got [{}] {}",
                    exp_err.rule, exp_err.message, actual_rec.rule, actual_rec.message
                ));
            }
        }
        (RecordedOutcome::Value(_), Err(e)) => {
            return Err(format!("expected ok, got error: {e}"));
        }
        (RecordedOutcome::Error(e), Ok(v)) => {
            return Err(format!(
                "expected error [{}] {}, got {v}",
                e.rule, e.message
            ));
        }
    }
    if let RecordedField::Present(exp_out) = &entry.output
        && actual_out != exp_out
    {
        return Err(format!(
            "output mismatch: expected {:?}, got {:?}",
            exp_out, actual_out
        ));
    }
    Ok(())
}

pub(super) fn eval_op_label(op: &EvalOp) -> String {
    match op {
        EvalOp::Eval { .. } => "eval".to_owned(),
        EvalOp::EvalWith { .. } => "eval-with".to_owned(),
        EvalOp::Call { func, .. } => format!("call {func}"),
        EvalOp::CallIn { module, func, .. } => format!("call-in {module}.{func}"),
    }
}

/// `-0.0` と `+0.0` をビットレベルで区別し、`NaN == NaN` を一致とみなす厳密な値比較。
pub fn values_equal_exact(a: &Value, b: &Value) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((lhs, rhs)) = stack.pop() {
        match (lhs, rhs) {
            (Value::Void, Value::Void) | (Value::None, Value::None) => {}
            (Value::Int(x), Value::Int(y)) if x == y => {}
            (Value::Float(x), Value::Float(y)) => {
                if x.is_nan() && y.is_nan() {
                    continue;
                }
                if x.to_bits() != y.to_bits() {
                    return false;
                }
            }
            (Value::Bool(x), Value::Bool(y)) if x == y => {}
            (Value::Char(x), Value::Char(y)) if x == y => {}
            (Value::Text(x), Value::Text(y)) if x == y => {}
            (Value::Ident(x), Value::Ident(y)) if x == y => {}
            (Value::Builtin(x), Value::Builtin(y)) if x == y => {}
            (Value::List(x), Value::List(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (xi, yi) in x.iter().zip(y.iter()) {
                    stack.push((xi, yi));
                }
            }
            (Value::Array(x), Value::Array(y)) | (Value::Tuple(x), Value::Tuple(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (xi, yi) in x.iter().zip(y.iter()) {
                    stack.push((xi, yi));
                }
            }
            (
                Value::Struct {
                    name: xn,
                    fields: xf,
                },
                Value::Struct {
                    name: yn,
                    fields: yf,
                },
            ) => {
                if xn != yn || xf.len() != yf.len() {
                    return false;
                }
                for ((xk, xv), (yk, yv)) in xf.iter().zip(yf.iter()) {
                    if xk != yk {
                        return false;
                    }
                    stack.push((xv, yv));
                }
            }
            (
                Value::Variant {
                    type_name: xt,
                    variant: xv,
                    data: xd,
                },
                Value::Variant {
                    type_name: yt,
                    variant: yv,
                    data: yd,
                },
            ) => {
                if xt != yt || xv != yv {
                    return false;
                }
                match (xd, yd) {
                    (Some(x), Some(y)) => stack.push((x, y)),
                    (None, None) => {}
                    _ => return false,
                }
            }
            (Value::Some(x), Value::Some(y))
            | (Value::Ok(x), Value::Ok(y))
            | (Value::Err(x), Value::Err(y)) => {
                stack.push((x, y));
            }
            _ => return false,
        }
    }
    true
}
