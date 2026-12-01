//! 環境生成時の設定（[`Config`]）と権限付き組み込みモジュールの許可集合（[`Permission`]・[`Permissions`]）。

use crate::error::Limits;
use crate::mem::MemoryConfig;

/// C FFI でも共有する `rin:io` 許可ビット。
pub const RIN_PERM_IO: u32 = 1 << 0;

const ALL_PERM_BITS: u32 = RIN_PERM_IO;

/// ホストが実行環境ごとに有効・無効を選べる権限付き組み込みモジュール。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Permission {
    /// 標準入出力・引数モジュール（`rin:io`）。
    Io,
}

impl Permission {
    #[inline]
    pub(crate) const fn bit(self) -> u32 {
        match self {
            Self::Io => RIN_PERM_IO,
        }
    }

    /// 対応する組み込みモジュールパス（例: `"rin:io"`）。
    #[inline]
    pub(crate) const fn module_path(self) -> &'static str {
        match self {
            Self::Io => "rin:io",
        }
    }
}

/// 実行環境に許可された権限付き組み込みモジュールの集合。既定は空（許可なし）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Permissions {
    bits: u32,
}

impl Permissions {
    /// 何も許可しない空の許可集合を返す。
    #[inline]
    pub const fn none() -> Self {
        Self { bits: 0 }
    }

    /// 指定した権限を有効にした新しい許可集合を返す。
    #[inline]
    pub const fn enable(self, perm: Permission) -> Self {
        Self {
            bits: self.bits | perm.bit(),
        }
    }

    /// 指定した権限を無効にした新しい許可集合を返す。
    #[inline]
    pub const fn disable(self, perm: Permission) -> Self {
        Self {
            bits: self.bits & !perm.bit(),
        }
    }

    /// 指定した権限が有効かどうかを返す。
    #[inline]
    pub const fn is_enabled(&self, perm: Permission) -> bool {
        (self.bits & perm.bit()) != 0
    }

    /// ビット表現から許可集合を構築する。未知のビットが含まれる場合は `None`。
    #[inline]
    pub(crate) const fn from_bits(bits: u32) -> Option<Self> {
        if (bits & !ALL_PERM_BITS) != 0 {
            None
        } else {
            Some(Self { bits })
        }
    }

    /// 許可集合のビット表現を返す。
    #[inline]
    pub(crate) const fn bits(&self) -> u32 {
        self.bits
    }
}

/// 環境生成時の統合設定（実行上限・メモリ領域設定・権限許可集合）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub memory: MemoryConfig,
    pub permissions: Permissions,
}

/// 組み込みモジュールパス（`rin:*`）に対応する権限を返す。純粋組み込みまたは未知のパスなら `None`。
#[inline]
pub(crate) fn builtin_module_permission(path: &str) -> Option<Permission> {
    match path {
        "rin:io" => Some(Permission::Io),
        _ => None,
    }
}

/// 権限不要で常時利用できる純粋組み込みモジュールかどうかを返す。
#[inline]
pub(crate) fn is_pure_builtin_module(path: &str) -> bool {
    matches!(path, "rin:core" | "rin:math" | "rin:text")
}

/// テスト実行環境専用の組み込みモジュールかどうかを返す。
#[inline]
pub(crate) fn is_test_builtin_module(path: &str) -> bool {
    path == "rin:test"
}

/// `rin:test` の公開シンボル名一覧（ASCII 辞書順）。
pub(crate) const RIN_TEST_EXPORT_NAMES: [&str; 5] = [
    "assert",
    "assert_eq",
    "capture_output",
    "with_args",
    "with_stdin",
];

/// `rin:test` の公開シンボルを名前で検索する。
#[inline]
pub(crate) fn lookup_rin_test_export(name: &str) -> Option<crate::bytecode::BuiltinId> {
    use crate::bytecode::BuiltinId;
    match name {
        "assert" => Some(BuiltinId::TestAssert),
        "assert_eq" => Some(BuiltinId::TestAssertEq),
        "capture_output" => Some(BuiltinId::TestCaptureOutput),
        "with_args" => Some(BuiltinId::TestWithArgs),
        "with_stdin" => Some(BuiltinId::TestWithStdin),
        _ => None,
    }
}

/// `rin:io` の公開シンボル名一覧（ASCII 辞書順）。
pub(crate) const RIN_IO_EXPORT_NAMES: [&str; 8] = [
    "args",
    "flag",
    "opt",
    "opts",
    "positional",
    "print",
    "println",
    "stdin",
];

/// `rin:io` の公開シンボルを名前で検索する。
#[inline]
pub(crate) fn lookup_rin_io_export(name: &str) -> Option<crate::bytecode::BuiltinId> {
    use crate::bytecode::BuiltinId;
    match name {
        "args" => Some(BuiltinId::IoArgs),
        "flag" => Some(BuiltinId::IoFlag),
        "opt" => Some(BuiltinId::IoOpt),
        "opts" => Some(BuiltinId::IoOpts),
        "positional" => Some(BuiltinId::IoPositional),
        "print" => Some(BuiltinId::IoPrint),
        "println" => Some(BuiltinId::IoPrintln),
        "stdin" => Some(BuiltinId::IoStdin),
        _ => None,
    }
}

/// `rin:core` の公開シンボルを名前で検索する。
#[inline]
pub(crate) fn lookup_rin_core_export(name: &str) -> Option<crate::bytecode::BuiltinId> {
    crate::bytecode::static_sym_id(name).and_then(|id| {
        crate::bytecode::BuiltinId::CORE_ALL
            .get(id as usize)
            .copied()
    })
}

/// `rin:math` の公開シンボル名一覧（ASCII 辞書順）。
pub(crate) const RIN_MATH_EXPORT_NAMES: [&str; 6] = ["ceil", "cos", "floor", "pi", "sin", "sqrt"];

/// `rin:math` の公開シンボル種別。
#[derive(Clone, Copy)]
pub(crate) enum RinMathExport {
    Fn(crate::bytecode::BuiltinId),
    ConstF64(f64),
}

/// `rin:math` の公開シンボルを名前で検索する。
#[inline]
pub(crate) fn lookup_rin_math_export(name: &str) -> Option<RinMathExport> {
    use crate::bytecode::BuiltinId;
    match name {
        "ceil" => Some(RinMathExport::Fn(BuiltinId::Ceil)),
        "cos" => Some(RinMathExport::Fn(BuiltinId::Cos)),
        "floor" => Some(RinMathExport::Fn(BuiltinId::Floor)),
        "pi" => Some(RinMathExport::ConstF64(std::f64::consts::PI)),
        "sin" => Some(RinMathExport::Fn(BuiltinId::Sin)),
        "sqrt" => Some(RinMathExport::Fn(BuiltinId::Sqrt)),
        _ => None,
    }
}

/// `rin:text` の公開シンボル名一覧（ASCII 辞書順）。
pub(crate) const RIN_TEXT_EXPORT_NAMES: [&str; 13] = [
    "ascii_lower",
    "ascii_upper",
    "concat",
    "ends_with",
    "includes",
    "join",
    "parse_f64",
    "parse_i64",
    "split",
    "starts_with",
    "trim",
    "trim_end",
    "trim_start",
];

/// `rin:text` の公開シンボルを名前で検索する。
#[inline]
pub(crate) fn lookup_rin_text_export(name: &str) -> Option<crate::bytecode::BuiltinId> {
    use crate::bytecode::BuiltinId;
    match name {
        "ascii_lower" => Some(BuiltinId::TextAsciiLower),
        "ascii_upper" => Some(BuiltinId::TextAsciiUpper),
        "concat" => Some(BuiltinId::TextConcat),
        "ends_with" => Some(BuiltinId::TextEndsWith),
        "includes" => Some(BuiltinId::TextIncludes),
        "join" => Some(BuiltinId::TextJoin),
        "parse_f64" => Some(BuiltinId::TextParseF64),
        "parse_i64" => Some(BuiltinId::TextParseI64),
        "split" => Some(BuiltinId::TextSplit),
        "starts_with" => Some(BuiltinId::TextStartsWith),
        "trim" => Some(BuiltinId::TextTrim),
        "trim_end" => Some(BuiltinId::TextTrimEnd),
        "trim_start" => Some(BuiltinId::TextTrimStart),
        _ => None,
    }
}
