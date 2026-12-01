//! 実行記録のフック・専用 S 式データ形式・レコーダおよび再生機能。

#[cfg(feature = "std-value")]
mod format;
mod hook;
#[cfg(feature = "std-value")]
mod recorders;
#[cfg(feature = "std-value")]
mod replay;
pub mod sha256;
#[cfg(feature = "std-value")]
mod types;

#[cfg(feature = "std-value")]
pub use format::parse_data_value;
pub(crate) use hook::RecordTarget;
pub use hook::{
    EvalEventRef, EvalOpKindRef, OutputMode, RecordArgsRef, RecordBindingsRef, RecordHook,
    RecordMetaRef, RecordTypeRef, RecordValueRef, ResourceReplay, RinRecorderCallbacks,
    SetupEventRef, SetupOpKindRef, UnverifiedReason,
};
#[cfg(feature = "std-value")]
pub use recorders::{ErrorRecorder, RingRecorder};
#[cfg(feature = "std-value")]
pub use replay::{
    ReplayEntry, ReplayFatalError, ReplayOptions, ReplayReport, ReplayStatus, replay,
    values_equal_exact,
};
#[cfg(feature = "std-value")]
pub use types::{
    EnvHeader, EvalOp, EvalRecord, RecordLimits, RecordMeta, RecordParseError, RecordStatus,
    RecordedError, RecordedField, RecordedFrame, RecordedModule, RecordedOutcome, Recording,
    SetupEntry, SetupOp,
};

/// 記録形式の現行バージョン。
pub const FORMAT_VERSION: u32 = 1;
