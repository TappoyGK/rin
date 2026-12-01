//! 実行記録の再生・検証エンジン（`rin replay` および Rust API）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::alloc::HeapAllocator;
use crate::eval::{Builder, Machine, OutputSink};
use crate::value::Value;

use super::FORMAT_VERSION;
use super::format::parse_data_value;
use super::hook::{OutputMode, ResourceReplay};
use super::recorders::{
    EvalOp, EvalRecord, RecordMeta, RecordedError, RecordedField, RecordedModule, RecordedOutcome,
    Recording, SetupEntry, SetupOp,
};
use super::sha256::sha256_hex;

/// 再生時のオプション。
#[derive(Clone, Debug, Default)]
pub struct ReplayOptions {
    /// 埋め込みソースがないモジュールを探索するディレクトリ群（`--module-path DIR`）。
    pub module_paths: Vec<PathBuf>,
    /// 指定した 1 始まり連番のレコードのみを再生・検証する（`--only N`）。
    pub only: Option<usize>,
    /// モジュールソースの SHA-256 不一致をエラー終了せず続行する（`--allow-hash-mismatch`）。
    pub allow_hash_mismatch: bool,
}

/// 1 件の評価レコードの再生結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayStatus {
    /// 結果（または期待エラー）および出力が記録と完全一致した。
    Matched,
    /// 再生は実行できたが、結果または出力が記録と一致しなかった。
    Mismatched { reason: String },
    /// 記録の欠落・保証対象外・`start_live_bytes` 不一致・ヘッダ復元不能等により再生・比較できない。
    Unreplayable { reason: String },
}

/// レコード 1 件分の再生レポート。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayEntry {
    pub index: usize,
    pub op_label: String,
    pub status: ReplayStatus,
}

/// 再生全体のレポート。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayReport {
    pub format_version: u32,
    pub recorded_rin_version: String,
    pub current_rin_version: String,
    /// 記録時の `rin` バージョンと現在のバージョンが異なるか（元の完全再現とは区別して注記する）。
    pub version_mismatch: bool,
    /// `--allow-hash-mismatch` によりハッシュ不一致を許容して続行したモジュール名一覧。
    pub hash_mismatches: Vec<String>,
    pub entries: Vec<ReplayEntry>,
}

impl ReplayReport {
    /// 対象レコードがすべて `Matched` かを返す（対象 0 件の場合も `true`）。
    pub fn all_matched(&self) -> bool {
        self.entries
            .iter()
            .all(|e| matches!(e.status, ReplayStatus::Matched))
    }

    /// CLI 終了コード（全一致 `0`・不一致または再生不能あり `1`）を返す。
    pub fn exit_code(&self) -> u8 {
        if self.all_matched() { 0 } else { 1 }
    }
}

/// 実行前検証で中断する致命的エラー（CLI 終了コード 2）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayFatalError {
    ModuleReadError {
        name: String,
        message: String,
    },
    ModuleHashMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    OnlyRecordNotFound(usize),
}

impl fmt::Display for ReplayFatalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModuleReadError { name, message } => {
                write!(f, "failed to read module '{name}': {message}")
            }
            Self::ModuleHashMismatch {
                name,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "module '{name}' SHA-256 mismatch (expected {expected}, actual {actual}); pass --allow-hash-mismatch to override"
                )
            }
            Self::OnlyRecordNotFound(n) => {
                write!(f, "record #{n} not found in recording")
            }
        }
    }
}

impl std::error::Error for ReplayFatalError {}

struct SharedReplaySink(Rc<RefCell<String>>);

impl OutputSink for SharedReplaySink {
    fn write_output(&mut self, bytes: &[u8]) {
        if let Ok(s) = std::str::from_utf8(bytes) {
            self.0.borrow_mut().push_str(s);
        }
    }
}

/// 記録を再生・検証して [`ReplayReport`] を返す。
pub fn replay(
    recording: &Recording,
    options: &ReplayOptions,
) -> Result<ReplayReport, ReplayFatalError> {
    let targets: Vec<&EvalRecord> = match options.only {
        Some(n) => {
            let found = recording
                .records
                .iter()
                .find(|r| r.index == n)
                .ok_or(ReplayFatalError::OnlyRecordNotFound(n))?;
            vec![found]
        }
        None => recording.records.iter().collect(),
    };

    let current_rin_version = env!("CARGO_PKG_VERSION").to_owned();
    let version_mismatch = recording.header.rin_version != current_rin_version;

    let make_all_unreplayable =
        |reason: String, hash_mismatches: Vec<String>| -> Result<ReplayReport, ReplayFatalError> {
            let entries = if targets.is_empty() {
                vec![ReplayEntry {
                    index: 0,
                    op_label: "env".to_owned(),
                    status: ReplayStatus::Unreplayable { reason },
                }]
            } else {
                targets
                    .iter()
                    .map(|r| ReplayEntry {
                        index: r.index,
                        op_label: eval_op_label(&r.op),
                        status: ReplayStatus::Unreplayable {
                            reason: reason.clone(),
                        },
                    })
                    .collect()
            };
            Ok(ReplayReport {
                format_version: recording.header.format_version,
                recorded_rin_version: recording.header.rin_version.clone(),
                current_rin_version: current_rin_version.clone(),
                version_mismatch,
                hash_mismatches,
                entries,
            })
        };

    if recording.header.format_version != FORMAT_VERSION {
        return make_all_unreplayable(
            format!(
                "unsupported recording format version {} (supported: {FORMAT_VERSION})",
                recording.header.format_version
            ),
            Vec::new(),
        );
    }

    // 1. 実行前に全モジュールのソースを解決し、UTF-8 厳密バイト列で SHA-256 を検証する。
    let mut resolved_modules: HashMap<(usize, usize), String> = HashMap::new();
    let mut hash_mismatches: Vec<String> = Vec::new();
    for (setup_idx, entry) in recording.header.setup.iter().enumerate() {
        match &entry.op {
            SetupOp::LoadModule(m) => {
                match resolve_and_verify_module(m, options, &mut hash_mismatches)? {
                    Some(src) => {
                        resolved_modules.insert((setup_idx, 0), src);
                    }
                    None => {
                        return make_all_unreplayable(
                            format!(
                                "module '{}' not found (no embedded source and not found in --module-path)",
                                m.name
                            ),
                            hash_mismatches,
                        );
                    }
                }
            }
            SetupOp::LoadModules(ms) => {
                for (mod_idx, m) in ms.iter().enumerate() {
                    match resolve_and_verify_module(m, options, &mut hash_mismatches)? {
                        Some(src) => {
                            resolved_modules.insert((setup_idx, mod_idx), src);
                        }
                        None => {
                            return make_all_unreplayable(
                                format!(
                                    "module '{}' not found (no embedded source and not found in --module-path)",
                                    m.name
                                ),
                                hash_mismatches,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(reason) = &recording.header.header_truncated {
        return make_all_unreplayable(
            format!("freeze header truncated ({reason})"),
            hash_mismatches,
        );
    }

    // 2. シンク出力用バッファと各操作用のシンクハンドルを事前確保（100% safe Rust）。
    let sink_count = recording.header.setup.len() + targets.len();
    let sink_buf = Rc::new(RefCell::new(String::new()));
    let mut sinks: Vec<SharedReplaySink> = (0..sink_count)
        .map(|_| SharedReplaySink(Rc::clone(&sink_buf)))
        .collect();
    let mut sink_iter = sinks.iter_mut();

    let mut alloc = HeapAllocator;
    let mut builder = Some(Builder::new(recording.header.config, &mut alloc));
    let mut machine: Option<Machine<'_>> = None;
    let mut current_output_mode = OutputMode::Buffer;

    // 3. 凍結ヘッダ（準備操作列）を先頭から順に再生する。
    for (setup_idx, entry) in recording.header.setup.iter().enumerate() {
        let Some(b) = builder.as_mut() else {
            return make_all_unreplayable(
                "setup operation appeared after freeze".to_owned(),
                hash_mismatches,
            );
        };

        if let Err(reason) = apply_meta_builder(
            b,
            &entry.meta,
            &mut current_output_mode,
            &sink_buf,
            &mut sink_iter,
        ) {
            return make_all_unreplayable(
                format!("setup meta unreplayable: {reason}"),
                hash_mismatches,
            );
        }

        if entry.meta.resource_replay == ResourceReplay::Verified {
            let actual_live = b.live_bytes();
            if actual_live != entry.meta.start_live_bytes {
                return make_all_unreplayable(
                    format!(
                        "start_live_bytes mismatch during setup (recorded {}, actual {})",
                        entry.meta.start_live_bytes, actual_live
                    ),
                    hash_mismatches,
                );
            }
        }

        match &entry.op {
            SetupOp::Bind {
                name,
                type_expr,
                value,
            } => {
                let Some(val_str) = value.as_present() else {
                    return make_all_unreplayable(
                        format!("setup bind '{name}' value omitted"),
                        hash_mismatches,
                    );
                };
                let val = match parse_data_value(val_str) {
                    Ok(v) => v,
                    Err(e) => {
                        return make_all_unreplayable(
                            format!("setup bind '{name}' invalid value: {e}"),
                            hash_mismatches,
                        );
                    }
                };
                let res = b.bind(name, type_expr.as_str(), &val).map(|()| Value::Void);
                if let Err(reason) = verify_setup_result(entry, res, "", &sink_buf) {
                    return make_all_unreplayable(
                        format!("setup bind '{name}' did not reproduce: {reason}"),
                        hash_mismatches,
                    );
                }
            }
            SetupOp::LoadModule(m) => {
                let src = &resolved_modules[&(setup_idx, 0)];
                let res = b.load_module(&m.name, src).map(|()| Value::Void);
                let out = collect_builder_output(b, entry.meta.output_mode, &sink_buf);
                if let Err(reason) = verify_setup_result(entry, res, &out, &sink_buf) {
                    return make_all_unreplayable(
                        format!("setup load_module '{}' did not reproduce: {reason}", m.name),
                        hash_mismatches,
                    );
                }
            }
            SetupOp::LoadModules(ms) => {
                let pairs: Vec<(&str, &str)> = ms
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (m.name.as_str(), resolved_modules[&(setup_idx, i)].as_str()))
                    .collect();
                let res = b.load_modules(&pairs).map(|()| Value::Void);
                let out = collect_builder_output(b, entry.meta.output_mode, &sink_buf);
                if let Err(reason) = verify_setup_result(entry, res, &out, &sink_buf) {
                    return make_all_unreplayable(
                        format!("setup load_modules did not reproduce: {reason}"),
                        hash_mismatches,
                    );
                }
            }
            SetupOp::Eval { source } => {
                let Some(src) = source.as_present() else {
                    return make_all_unreplayable(
                        "setup eval source omitted".to_owned(),
                        hash_mismatches,
                    );
                };
                let res = b.eval(src);
                let out = collect_builder_output(b, entry.meta.output_mode, &sink_buf);
                if let Err(reason) = verify_setup_result(entry, res, &out, &sink_buf) {
                    return make_all_unreplayable(
                        format!("setup eval did not reproduce: {reason}"),
                        hash_mismatches,
                    );
                }
            }
            SetupOp::Freeze => {
                let b_owned = builder.take().unwrap();
                match b_owned.freeze() {
                    Ok(m) => {
                        machine = Some(m);
                    }
                    Err(e) => {
                        if let Err(reason) = verify_setup_result(entry, Err(e), "", &sink_buf) {
                            return make_all_unreplayable(
                                format!("setup freeze did not reproduce: {reason}"),
                                hash_mismatches,
                            );
                        }
                    }
                }
            }
        }
    }

    let Some(mut m) = machine else {
        return make_all_unreplayable(
            "recording header did not reach freeze".to_owned(),
            hash_mismatches,
        );
    };

    // 4. 凍結後の評価レコードを 1 件ずつ再生・比較する。
    let mut entries = Vec::with_capacity(targets.len());
    for record in targets {
        let label = eval_op_label(&record.op);
        let status = replay_one_record(
            &mut m,
            record,
            &mut current_output_mode,
            &sink_buf,
            &mut sink_iter,
        );
        entries.push(ReplayEntry {
            index: record.index,
            op_label: label,
            status,
        });
    }

    Ok(ReplayReport {
        format_version: recording.header.format_version,
        recorded_rin_version: recording.header.rin_version.clone(),
        current_rin_version,
        version_mismatch,
        hash_mismatches,
        entries,
    })
}

fn replay_one_record<'a>(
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

fn resolve_and_verify_module(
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

fn apply_meta_builder<'a>(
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

fn collect_builder_output(
    builder: &mut Builder<'_>,
    mode: OutputMode,
    sink_buf: &Rc<RefCell<String>>,
) -> String {
    match mode {
        OutputMode::Buffer => builder.output().to_owned(),
        OutputMode::Sink => std::mem::take(&mut *sink_buf.borrow_mut()),
    }
}

fn verify_setup_result(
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

fn eval_op_label(op: &EvalOp) -> String {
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
