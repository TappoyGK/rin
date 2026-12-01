//! `std-value` 向けの実行記録データ型（`Recording`・`RecordLimits`・`RecordStatus` 等）。

use std::fmt;

use crate::error::{ErrorKind, ErrorRef};
use crate::math::MathFma;
use crate::permissions::Config;

use super::format::{parse_recording, serialize_recording};
use super::hook::{OutputMode, ResourceReplay};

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
