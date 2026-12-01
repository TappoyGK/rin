//! `std-value` 向けの実行記録データ構造・`RingRecorder`・`ErrorRecorder`。

use std::collections::VecDeque;
use std::fmt;

use crate::error::{ErrorKind, ErrorRef};
use crate::math::MathFma;
use crate::permissions::Config;
use crate::value_ref::ValueRef;

use super::FORMAT_VERSION;
use super::format::{parse_recording, serialize_record_value, serialize_recording};
use super::hook::{
    EvalEventRef, EvalOpKindRef, OutputMode, RecordHook, RecordMetaRef, RecordValueRef,
    ResourceReplay, SetupEventRef, SetupOpKindRef,
};
use super::sha256::sha256_hex;

/// 記録時の 3 つの独立上限（1 件あたり・凍結ヘッダ・保持全体）とモジュールソース埋め込み設定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordLimits {
    /// 上限 1: 1 件のレコード（および各フィールド）の最大バイト数上限。
    pub max_record_bytes: usize,
    /// 上限 1: 1 値の直列化時に走査する最大ノード数上限（共有 DAG の展開爆発防止）。
    pub max_value_nodes: usize,
    /// 上限 2: 凍結ヘッダ全体の最大バイト数上限。
    pub max_header_bytes: usize,
    /// 上限 3: 保持する凍結後評価レコードの最大件数。
    pub max_records: usize,
    /// 上限 3: 保持する凍結後評価レコードの合計バイト数上限。
    pub max_total_bytes: usize,
    /// 凍結ヘッダにモジュールソース本文を埋め込むか（既定 `true`）。
    pub embed_module_sources: bool,
}

impl Default for RecordLimits {
    fn default() -> Self {
        Self {
            max_record_bytes: 1024 * 1024,
            max_value_nodes: 4096,
            max_header_bytes: 4 * 1024 * 1024,
            max_records: 64,
            max_total_bytes: 16 * 1024 * 1024,
            embed_module_sources: true,
        }
    }
}

/// 記録フィールドの値（保持済み、または上限・直列化不能による省略マーカー）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedField<T> {
    /// 値が欠落なく記録されている。
    Present(T),
    /// 上限超過や直列化不能により省略された（理由識別子）。
    Omitted(String),
}

impl<T> RecordedField<T> {
    pub fn as_present(&self) -> Option<&T> {
        match self {
            Self::Present(v) => Some(v),
            Self::Omitted(_) => None,
        }
    }

    pub fn omitted_reason(&self) -> Option<&str> {
        match self {
            Self::Present(_) => None,
            Self::Omitted(r) => Some(r.as_str()),
        }
    }
}

/// `[eval.determinism]` のバックトレース 1 フレーム。
pub type RecordedFrame = crate::StackFrame;

/// `[eval.determinism]` の全フィールドを保持する記録エラー。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedError {
    pub kind: ErrorKind,
    pub line: usize,
    pub col: usize,
    pub rule: String,
    pub message: String,
    pub module: Option<String>,
    pub backtrace: Vec<RecordedFrame>,
    pub omitted_frames: usize,
}

impl RecordedError {
    pub(crate) fn from_error_ref(err: ErrorRef<'_>) -> Self {
        Self::from_error(&err.to_error())
    }

    pub(crate) fn from_error(err: &crate::Error) -> Self {
        Self {
            kind: err.kind,
            line: err.at.line,
            col: err.at.col,
            rule: err.rule().to_owned(),
            message: err.message.clone(),
            module: err.module().map(str::to_owned),
            backtrace: err.backtrace().to_vec(),
            omitted_frames: err.omitted_frames(),
        }
    }
}

/// 操作の結果（専用 S 式データ形式の値文字列、または全フィールド付きエラー）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedOutcome {
    Value(RecordedField<String>),
    Error(RecordedError),
}

/// 各操作に付随するメタ情報。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordMeta {
    pub math_fma: MathFma,
    pub stdin: RecordedField<String>,
    pub io_args: RecordedField<Vec<String>>,
    pub output_mode: OutputMode,
    pub prev_output_buffered: bool,
    pub start_live_bytes: usize,
    pub resource_replay: ResourceReplay,
}

/// 記録されたモジュール参照（完全パス・UTF-8 厳密バイト列の SHA-256・任意埋め込みソース）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedModule {
    pub name: String,
    pub sha256: String,
    pub source: Option<RecordedField<String>>,
}

/// 凍結前の準備操作（API 呼び出し単位・順序保持）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupOp {
    Bind {
        name: String,
        type_expr: String,
        value: RecordedField<String>,
    },
    LoadModule(RecordedModule),
    LoadModules(Vec<RecordedModule>),
    Eval {
        source: RecordedField<String>,
    },
    Freeze,
}

/// 凍結前の準備操作 1 件の完全な記録。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupEntry {
    pub op: SetupOp,
    pub meta: RecordMeta,
    pub outcome: RecordedOutcome,
    pub output: RecordedField<String>,
}

/// 凍結後の評価操作の種別と入力。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalOp {
    Eval {
        source: RecordedField<String>,
    },
    EvalWith {
        source: RecordedField<String>,
        bindings: Vec<(String, String, RecordedField<String>)>,
    },
    Call {
        func: String,
        args: Vec<RecordedField<String>>,
    },
    CallIn {
        module: String,
        func: String,
        args: Vec<RecordedField<String>>,
    },
}

/// 凍結後の評価 1 件の記録。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalRecord {
    /// 記録元セッションでの 1 始まり連番。
    pub index: usize,
    pub op: EvalOp,
    pub meta: RecordMeta,
    pub outcome: RecordedOutcome,
    pub output: RecordedField<String>,
}

/// 凍結ヘッダ（環境設定と凍結までの全準備操作列）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvHeader {
    pub format_version: u32,
    pub rin_version: String,
    pub config: Config,
    pub setup: Vec<SetupEntry>,
    /// `max_header_bytes` 超過により一部準備操作が省略された場合の理由。
    pub header_truncated: Option<String>,
}

/// 凍結ヘッダと評価レコード列からなる実行記録全体。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub header: EnvHeader,
    pub records: Vec<EvalRecord>,
    /// 上限超過やフィルタリングで保持されなかった凍結後評価レコード件数。
    pub omitted_records: usize,
}

impl Recording {
    /// 記録を専用 S 式データ形式のテキストへ変換する。
    pub fn to_source(&self) -> String {
        serialize_recording(self)
    }

    /// 専用 S 式データ形式のテキストから [`Recording`] を復元する（Rin ソースとしての評価は一切行わない）。
    pub fn parse(source: &str) -> Result<Self, RecordParseError> {
        parse_recording(source)
    }
}

/// 専用 S 式データ形式のパースエラー。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordParseError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl fmt::Display for RecordParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for RecordParseError {}

/// レコーダの記録状況スナップショット。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordStatus {
    /// これまでに発生した凍結後評価の総件数。
    pub recorded_count: usize,
    /// 現在バッファに保持している凍結後評価レコード件数。
    pub retained_count: usize,
    /// 押し出し・上限超過・フィルタで保持されなかった凍結後評価レコード件数。
    pub dropped_count: usize,
    /// 凍結ヘッダの概算バイト数。
    pub header_bytes: usize,
    /// 凍結ヘッダが `max_header_bytes` で打ち切られたか。
    pub header_truncated: bool,
    /// 保持中レコードの概算合計バイト数。
    pub records_bytes: usize,
}

/// 共通の記録バッファ実装（`RingRecorder` / `ErrorRecorder` の内部）。
struct RecorderCore {
    limits: RecordLimits,
    header: EnvHeader,
    header_bytes: usize,
    records: VecDeque<(EvalRecord, usize)>,
    records_bytes: usize,
    next_index: usize,
    dropped_count: usize,
    sink_buf: String,
    sink_omitted: Option<String>,
    errors_only: bool,
}

impl RecorderCore {
    fn new(limits: RecordLimits, errors_only: bool) -> Self {
        Self {
            limits,
            header: EnvHeader {
                format_version: FORMAT_VERSION,
                rin_version: env!("CARGO_PKG_VERSION").to_owned(),
                config: Config::default(),
                setup: Vec::new(),
                header_truncated: None,
            },
            header_bytes: 0,
            records: VecDeque::new(),
            records_bytes: 0,
            next_index: 1,
            dropped_count: 0,
            sink_buf: String::new(),
            sink_omitted: None,
            errors_only,
        }
    }

    fn status(&self) -> RecordStatus {
        RecordStatus {
            recorded_count: self.next_index - 1,
            retained_count: self.records.len(),
            dropped_count: self.dropped_count,
            header_bytes: self.header_bytes,
            header_truncated: self.header.header_truncated.is_some(),
            records_bytes: self.records_bytes,
        }
    }

    fn recording(&self) -> Recording {
        Recording {
            header: self.header.clone(),
            records: self.records.iter().map(|(r, _)| r.clone()).collect(),
            omitted_records: self.dropped_count,
        }
    }

    fn capture_string(&self, s: &str) -> RecordedField<String> {
        if s.len() > self.limits.max_record_bytes {
            RecordedField::Omitted("max_record_bytes".to_owned())
        } else {
            RecordedField::Present(s.to_owned())
        }
    }

    fn capture_io_args(&self, v: ValueRef<'_>) -> RecordedField<Vec<String>> {
        let mut out = Vec::new();
        let mut total = 0usize;
        if let Some(iter) = v.as_list() {
            for item in iter {
                if let Some(s) = item.as_text() {
                    total = total.saturating_add(s.len() + 4);
                    if total > self.limits.max_record_bytes {
                        return RecordedField::Omitted("max_record_bytes".to_owned());
                    }
                    out.push(s.to_owned());
                }
            }
        }
        RecordedField::Present(out)
    }

    fn capture_meta(&self, meta: &RecordMetaRef<'_>) -> RecordMeta {
        RecordMeta {
            math_fma: meta.math_fma,
            stdin: self.capture_string(meta.stdin),
            io_args: self.capture_io_args(meta.io_args),
            output_mode: meta.output_mode,
            prev_output_buffered: meta.prev_output_buffered,
            start_live_bytes: meta.start_live_bytes,
            resource_replay: meta.resource_replay,
        }
    }

    fn capture_output(&mut self, mode: OutputMode, buf_output: &str) -> RecordedField<String> {
        match mode {
            OutputMode::Buffer => self.capture_string(buf_output),
            OutputMode::Sink => {
                if let Some(reason) = self.sink_omitted.take() {
                    self.sink_buf.clear();
                    RecordedField::Omitted(reason)
                } else {
                    RecordedField::Present(std::mem::take(&mut self.sink_buf))
                }
            }
        }
    }

    fn capture_outcome(&self, res: &Result<RecordValueRef<'_>, ErrorRef<'_>>) -> RecordedOutcome {
        match res {
            Ok(v) => RecordedOutcome::Value(serialize_record_value(
                *v,
                self.limits.max_value_nodes,
                self.limits.max_record_bytes,
            )),
            Err(e) => RecordedOutcome::Error(RecordedError::from_error_ref(*e)),
        }
    }

    fn capture_module(&self, name: &str, source: &str) -> RecordedModule {
        let hash = sha256_hex(source.as_bytes());
        let src = if self.limits.embed_module_sources {
            if source.len() > self.limits.max_header_bytes {
                Some(RecordedField::Omitted("max_header_bytes".to_owned()))
            } else {
                Some(RecordedField::Present(source.to_owned()))
            }
        } else {
            None
        };
        RecordedModule {
            name: name.to_owned(),
            sha256: hash,
            source: src,
        }
    }

    fn on_env_init(&mut self, config: &Config, rin_version: &str) {
        self.header.config = *config;
        self.header.rin_version = rin_version.to_owned();
        self.header.setup.clear();
        self.header.header_truncated = None;
        self.header_bytes = 256;
    }

    fn on_op_start(&mut self) {
        self.sink_buf.clear();
        self.sink_omitted = None;
    }

    fn on_output_chunk(&mut self, bytes: &[u8]) {
        if self.sink_omitted.is_some() {
            return;
        }
        if self.sink_buf.len().saturating_add(bytes.len()) > self.limits.max_record_bytes {
            self.sink_buf.clear();
            self.sink_omitted = Some("max_record_bytes".to_owned());
            return;
        }
        if let Ok(s) = std::str::from_utf8(bytes) {
            self.sink_buf.push_str(s);
        }
    }

    fn on_setup_op(&mut self, event: &SetupEventRef<'_>) {
        let output = self.capture_output(event.meta.output_mode, event.output);
        if self.header.header_truncated.is_some() {
            return;
        }
        let op = match event.kind {
            SetupOpKindRef::Bind {
                name,
                type_expr,
                value,
            } => SetupOp::Bind {
                name: name.to_owned(),
                type_expr: type_expr.to_string(),
                value: serialize_record_value(
                    value,
                    self.limits.max_value_nodes,
                    self.limits.max_record_bytes,
                ),
            },
            SetupOpKindRef::LoadModule { name, source } => {
                SetupOp::LoadModule(self.capture_module(name, source))
            }
            SetupOpKindRef::LoadModules { modules } => SetupOp::LoadModules(
                modules
                    .iter()
                    .map(|&(name, source)| self.capture_module(name, source))
                    .collect(),
            ),
            SetupOpKindRef::Eval { source } => SetupOp::Eval {
                source: self.capture_string(source),
            },
            SetupOpKindRef::Freeze => SetupOp::Freeze,
        };
        let entry = SetupEntry {
            op,
            meta: self.capture_meta(&event.meta),
            outcome: self.capture_outcome(&event.result),
            output,
        };
        let est = estimate_setup_entry_bytes(&entry);
        if self.header_bytes.saturating_add(est) > self.limits.max_header_bytes {
            self.header.header_truncated = Some("max_header_bytes".to_owned());
            return;
        }
        self.header_bytes = self.header_bytes.saturating_add(est);
        self.header.setup.push(entry);
    }

    fn on_eval_record(&mut self, event: &EvalEventRef<'_>) {
        let output = self.capture_output(event.meta.output_mode, event.output);
        let index = self.next_index;
        self.next_index += 1;

        if self.errors_only && event.result.is_ok() {
            self.dropped_count += 1;
            return;
        }

        let op = match event.kind {
            EvalOpKindRef::Eval { source } => EvalOp::Eval {
                source: self.capture_string(source),
            },
            EvalOpKindRef::EvalWith { source, bindings } => {
                let mut vec = Vec::with_capacity(bindings.len());
                for i in 0..bindings.len() {
                    if let Some((bname, bty, bval)) = bindings.get(i) {
                        vec.push((
                            bname.to_owned(),
                            bty.to_string(),
                            serialize_record_value(
                                bval,
                                self.limits.max_value_nodes,
                                self.limits.max_record_bytes,
                            ),
                        ));
                    }
                }
                EvalOp::EvalWith {
                    source: self.capture_string(source),
                    bindings: vec,
                }
            }
            EvalOpKindRef::Call { func, args } => {
                let mut vec = Vec::with_capacity(args.len());
                for i in 0..args.len() {
                    if let Some(arg) = args.get(i) {
                        vec.push(serialize_record_value(
                            arg,
                            self.limits.max_value_nodes,
                            self.limits.max_record_bytes,
                        ));
                    }
                }
                EvalOp::Call {
                    func: func.to_owned(),
                    args: vec,
                }
            }
            EvalOpKindRef::CallIn { module, func, args } => {
                let mut vec = Vec::with_capacity(args.len());
                for i in 0..args.len() {
                    if let Some(arg) = args.get(i) {
                        vec.push(serialize_record_value(
                            arg,
                            self.limits.max_value_nodes,
                            self.limits.max_record_bytes,
                        ));
                    }
                }
                EvalOp::CallIn {
                    module: module.to_owned(),
                    func: func.to_owned(),
                    args: vec,
                }
            }
        };

        let mut record = EvalRecord {
            index,
            op,
            meta: self.capture_meta(&event.meta),
            outcome: self.capture_outcome(&event.result),
            output,
        };

        // 上限 1: レコード全体が max_record_bytes を超える場合は結果・出力を省略マーカーで縮める。
        let mut est = estimate_eval_record_bytes(&record);
        if est > self.limits.max_record_bytes {
            if let RecordedField::Present(_) = record.output {
                record.output = RecordedField::Omitted("max_record_bytes".to_owned());
                est = estimate_eval_record_bytes(&record);
            }
            if est > self.limits.max_record_bytes
                && let RecordedOutcome::Value(RecordedField::Present(_)) = record.outcome
            {
                record.outcome =
                    RecordedOutcome::Value(RecordedField::Omitted("max_record_bytes".to_owned()));
                est = estimate_eval_record_bytes(&record);
            }
        }

        // 上限 3: max_records / max_total_bytes
        if self.limits.max_records == 0 || est > self.limits.max_total_bytes {
            self.dropped_count += 1;
            return;
        }
        while self.records.len() >= self.limits.max_records
            || self.records_bytes.saturating_add(est) > self.limits.max_total_bytes
        {
            if let Some((_, old_bytes)) = self.records.pop_front() {
                self.records_bytes = self.records_bytes.saturating_sub(old_bytes);
                self.dropped_count += 1;
            } else {
                break;
            }
        }
        self.records_bytes = self.records_bytes.saturating_add(est);
        self.records.push_back((record, est));
    }
}

fn estimate_field_bytes(f: &RecordedField<String>) -> usize {
    match f {
        RecordedField::Present(s) => s.len() + 4,
        RecordedField::Omitted(r) => r.len() + 16,
    }
}

fn estimate_meta_bytes(m: &RecordMeta) -> usize {
    let args_bytes = match &m.io_args {
        RecordedField::Present(v) => v.iter().map(|s| s.len() + 4).sum::<usize>(),
        RecordedField::Omitted(r) => r.len() + 16,
    };
    128 + estimate_field_bytes(&m.stdin) + args_bytes
}

fn estimate_outcome_bytes(o: &RecordedOutcome) -> usize {
    match o {
        RecordedOutcome::Value(v) => 16 + estimate_field_bytes(v),
        RecordedOutcome::Error(e) => {
            128 + e.rule.len()
                + e.message.len()
                + e.module.as_deref().map_or(0, str::len)
                + e.backtrace
                    .iter()
                    .map(|f| {
                        64 + f.name.as_deref().map_or(0, str::len)
                            + f.module.as_deref().map_or(0, str::len)
                            + f.caller_module.as_deref().map_or(0, str::len)
                            + f.via_builtin.as_deref().map_or(0, str::len)
                    })
                    .sum::<usize>()
        }
    }
}

fn estimate_module_bytes(m: &RecordedModule) -> usize {
    96 + m.name.len() + m.sha256.len() + m.source.as_ref().map_or(0, estimate_field_bytes)
}

fn estimate_setup_entry_bytes(e: &SetupEntry) -> usize {
    let op_bytes = match &e.op {
        SetupOp::Bind {
            name,
            type_expr,
            value,
        } => 48 + name.len() + type_expr.len() + estimate_field_bytes(value),
        SetupOp::LoadModule(m) => 32 + estimate_module_bytes(m),
        SetupOp::LoadModules(ms) => 32 + ms.iter().map(estimate_module_bytes).sum::<usize>(),
        SetupOp::Eval { source } => 32 + estimate_field_bytes(source),
        SetupOp::Freeze => 24,
    };
    op_bytes
        + estimate_meta_bytes(&e.meta)
        + estimate_outcome_bytes(&e.outcome)
        + estimate_field_bytes(&e.output)
}

fn estimate_eval_record_bytes(r: &EvalRecord) -> usize {
    let op_bytes = match &r.op {
        EvalOp::Eval { source } => 32 + estimate_field_bytes(source),
        EvalOp::EvalWith { source, bindings } => {
            32 + estimate_field_bytes(source)
                + bindings
                    .iter()
                    .map(|(n, t, v)| 32 + n.len() + t.len() + estimate_field_bytes(v))
                    .sum::<usize>()
        }
        EvalOp::Call { func, args } => {
            32 + func.len() + args.iter().map(estimate_field_bytes).sum::<usize>()
        }
        EvalOp::CallIn { module, func, args } => {
            32 + module.len() + func.len() + args.iter().map(estimate_field_bytes).sum::<usize>()
        }
    };
    op_bytes
        + estimate_meta_bytes(&r.meta)
        + estimate_outcome_bytes(&r.outcome)
        + estimate_field_bytes(&r.output)
}

/// 直近 N 件・合計バイト上限内で凍結後評価をリングバッファ保持するレコーダ。
pub struct RingRecorder {
    core: RecorderCore,
}

impl RingRecorder {
    pub fn new(limits: RecordLimits) -> Self {
        Self {
            core: RecorderCore::new(limits, false),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(RecordLimits::default())
    }

    pub fn status(&self) -> RecordStatus {
        self.core.status()
    }

    pub fn recording(&self) -> Recording {
        self.core.recording()
    }

    pub fn to_source(&self) -> String {
        self.core.recording().to_source()
    }
}

impl RecordHook for RingRecorder {
    fn on_env_init(&mut self, config: &Config, rin_version: &str) {
        self.core.on_env_init(config, rin_version);
    }

    fn on_op_start(&mut self, _frozen: bool) {
        self.core.on_op_start();
    }

    fn on_output_chunk(&mut self, bytes: &[u8]) {
        self.core.on_output_chunk(bytes);
    }

    fn on_setup_op(&mut self, event: &SetupEventRef<'_>) {
        self.core.on_setup_op(event);
    }

    fn on_eval_record(&mut self, event: &EvalEventRef<'_>) {
        self.core.on_eval_record(event);
    }
}

/// エラーが発生した凍結後評価のみを保持するレコーダ（凍結ヘッダは常に全件記録）。
pub struct ErrorRecorder {
    core: RecorderCore,
}

impl ErrorRecorder {
    pub fn new(limits: RecordLimits) -> Self {
        Self {
            core: RecorderCore::new(limits, true),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(RecordLimits::default())
    }

    pub fn status(&self) -> RecordStatus {
        self.core.status()
    }

    pub fn recording(&self) -> Recording {
        self.core.recording()
    }

    pub fn to_source(&self) -> String {
        self.core.recording().to_source()
    }
}

impl RecordHook for ErrorRecorder {
    fn on_env_init(&mut self, config: &Config, rin_version: &str) {
        self.core.on_env_init(config, rin_version);
    }

    fn on_op_start(&mut self, _frozen: bool) {
        self.core.on_op_start();
    }

    fn on_output_chunk(&mut self, bytes: &[u8]) {
        self.core.on_output_chunk(bytes);
    }

    fn on_setup_op(&mut self, event: &SetupEventRef<'_>) {
        self.core.on_setup_op(event);
    }

    fn on_eval_record(&mut self, event: &EvalEventRef<'_>) {
        self.core.on_eval_record(event);
    }
}
