//! 専用 S 式データ形式の有界直列化とデータ専用パーサ（Rin 評価は一切行わない）。

mod parse;
mod serialize;
mod value_parse;
mod value_ser;

use std::fmt;

use crate::error::ErrorKind;

pub(crate) use parse::parse_recording;
pub(crate) use serialize::serialize_recording;
pub use value_parse::parse_data_value;
pub(crate) use value_ser::serialize_record_value;

pub(super) struct RinStrDisplay<'a>(pub(super) &'a str);
impl fmt::Display for RinStrDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_str(f, self.0)
    }
}

pub(super) fn error_kind_as_str(k: ErrorKind) -> &'static str {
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

pub(super) fn parse_error_kind(s: &str) -> Option<ErrorKind> {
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
