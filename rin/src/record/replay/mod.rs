//! 実行記録の再生・検証エンジン（`rin replay` および Rust API）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use crate::alloc::HeapAllocator;
use crate::eval::{Builder, Machine, OutputSink};
use crate::value::Value;

mod verify;

use super::FORMAT_VERSION;
use super::format::parse_data_value;
use super::hook::{OutputMode, ResourceReplay};
use super::types::{EvalRecord, Recording, SetupOp};
pub use verify::values_equal_exact;
use verify::{
    apply_meta_builder, collect_builder_output, eval_op_label, replay_one_record,
    resolve_and_verify_module, verify_setup_result,
};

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

pub(super) struct SharedReplaySink(pub(super) Rc<RefCell<String>>);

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
