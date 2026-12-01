//! ゼロヒープ・借用ベースの記録フック API（Rust trait と C FFI の共通土台）。

use std::ffi::c_void;
use std::fmt;

use crate::error::ErrorRef;
use crate::math::MathFma;
use crate::permissions::Config;
use crate::pool::Pool;
use crate::typecheck::{TypeEnv, TypeHandle, TypeRef};
use crate::value_ref::{Val, ValueRef};

/// `rin:io` の出力方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// 評価器内部の出力バッファへ蓄積する。
    Buffer,
    /// ホストの `OutputSink` コールバックへ直接ストリーミングする。
    Sink,
}

impl OutputMode {
    /// S 式データ形式での表記。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Buffer => "buffer",
            Self::Sink => "sink",
        }
    }
}

/// 資源状態の完全再生が保証対象外となる理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnverifiedReason {
    /// 凍結までの準備操作に保証対象外の経路が含まれていた。
    SetupNotVerified,
    /// 操作開始時にホストが保持する `Val` / C の所有値ハンドルが 1 個以上あった。
    LiveHostHandles,
    /// 操作自体が借用 API・`Val` ハンドル・型ハンドル・C FFI 等の非同一取り込み経路だった。
    NonOwnedPath,
}

impl UnverifiedReason {
    /// S 式データ形式での表記。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SetupNotVerified => "setup_not_verified",
            Self::LiveHostHandles => "live_host_handles",
            Self::NonOwnedPath => "non_owned_path",
        }
    }
}

/// 資源状態を今回の記録から復元できるかの保守的判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceReplay {
    /// 3 条件すべてを満たし、資源状態の復元が保証対象であることを確認済み。
    Verified,
    /// 保証対象外または確認不能。
    Unverified(UnverifiedReason),
}

/// 記録される 1 件の操作に付随する共通メタ情報（借用ビュー）。
pub struct RecordMetaRef<'a> {
    /// 操作実行時の `MathFma` 設定。
    pub math_fma: MathFma,
    /// 操作実行時の `(io.stdin)` 入力テキスト。
    pub stdin: &'a str,
    /// 操作実行時の `(io.args)` 入力リスト（`ValueRef` で走査可能）。
    pub io_args: ValueRef<'a>,
    /// 操作実行時の出力方式（バッファ／シンク）。
    pub output_mode: OutputMode,
    /// 操作開始時点（出力リセット前）に出力バッファが確保されていたか。
    pub prev_output_buffered: bool,
    /// 操作開始時点（引数取り込み・前回結果解放・出力リセットより前）の `live_bytes()`。
    pub start_live_bytes: usize,
    /// 資源状態の完全再生可否の保守的判定。
    pub resource_replay: ResourceReplay,
}

/// 記録フックへ渡される値への借用ビュー（ゼロヒープ・所有型の両方に対応）。
#[derive(Clone, Copy)]
pub enum RecordValueRef<'a> {
    /// 評価器プール上の値への借用ビュー（ゼロヒープ）。
    Pool(ValueRef<'a>),
    /// 所有型 `Value` への借用（`std-value` フィーチャ有効時）。
    #[cfg(feature = "std-value")]
    Owned(&'a crate::Value),
}

/// 記録フックへ渡される型表現への借用ビュー（ゼロヒープ）。
#[derive(Clone, Copy)]
pub enum RecordTypeRef<'a> {
    /// 型式文字列。
    Str(&'a str),
    /// 事前解決済み [`TypeHandle`] から復元した型参照。
    Resolved(TypeRef<'a>),
    /// 無効な [`TypeHandle`]（別環境由来など）。
    InvalidHandle,
}

impl fmt::Display for RecordTypeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => f.write_str(s),
            Self::Resolved(tr) => fmt::Display::fmt(tr, f),
            Self::InvalidHandle => f.write_str("<invalid-type-handle>"),
        }
    }
}

/// 記録フックへ渡される関数引数リストへの借用ビュー（ゼロヒープ）。
#[derive(Clone, Copy)]
pub struct RecordArgsRef<'a> {
    inner: RecordArgsInner<'a>,
}

#[derive(Clone, Copy)]
enum RecordArgsInner<'a> {
    Vals {
        vals: &'a [Val],
        pool: &'a Pool<'a>,
    },
    #[cfg(feature = "std-value")]
    Owned(&'a [crate::Value]),
}

impl<'a> RecordArgsRef<'a> {
    pub(crate) fn from_vals(vals: &'a [Val], pool: &'a Pool<'_>) -> Self {
        // SAFETY: `Pool<'p>` のライフタイム `'p` は共有参照として `'a` に縮小できる（`ValueRef::new` と同じ）。
        let pool: &'a Pool<'a> = unsafe { std::mem::transmute(pool) };
        Self {
            inner: RecordArgsInner::Vals { vals, pool },
        }
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn from_owned(vals: &'a [crate::Value]) -> Self {
        Self {
            inner: RecordArgsInner::Owned(vals),
        }
    }

    /// 引数の個数を返す。
    pub fn len(&self) -> usize {
        match self.inner {
            RecordArgsInner::Vals { vals, .. } => vals.len(),
            #[cfg(feature = "std-value")]
            RecordArgsInner::Owned(vals) => vals.len(),
        }
    }

    /// 引数が空かを返す。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `index` 番目の引数への借用ビューを返す。
    pub fn get(&self, index: usize) -> Option<RecordValueRef<'a>> {
        match self.inner {
            RecordArgsInner::Vals { vals, pool } => vals
                .get(index)
                .map(|v| RecordValueRef::Pool(ValueRef::new(v.0, pool))),
            #[cfg(feature = "std-value")]
            RecordArgsInner::Owned(vals) => vals.get(index).map(RecordValueRef::Owned),
        }
    }
}

/// 記録フックへ渡される `eval_with` 一時束縛リストへの借用ビュー（ゼロヒープ）。
#[derive(Clone, Copy)]
pub struct RecordBindingsRef<'a> {
    inner: RecordBindingsInner<'a>,
}

#[derive(Clone, Copy)]
enum RecordBindingsInner<'a> {
    Vals {
        bindings: &'a [(&'a str, &'a str, Val)],
        pool: &'a Pool<'a>,
    },
    TypedVals {
        bindings: &'a [(&'a str, TypeHandle, Val)],
        type_env: &'a TypeEnv,
        pool: &'a Pool<'a>,
    },
    #[cfg(feature = "std-value")]
    Owned(&'a [(&'a str, &'a str, crate::Value)]),
    #[cfg(feature = "std-value")]
    TypedOwned {
        bindings: &'a [(&'a str, TypeHandle, crate::Value)],
        type_env: &'a TypeEnv,
    },
}

impl<'a> RecordBindingsRef<'a> {
    pub(crate) fn from_vals(bindings: &'a [(&'a str, &'a str, Val)], pool: &'a Pool<'_>) -> Self {
        // SAFETY: `Pool<'p>` のライフタイム `'p` は共有参照として `'a` に縮小できる（`ValueRef::new` と同じ）。
        let pool: &'a Pool<'a> = unsafe { std::mem::transmute(pool) };
        Self {
            inner: RecordBindingsInner::Vals { bindings, pool },
        }
    }

    pub(crate) fn from_typed_vals(
        bindings: &'a [(&'a str, TypeHandle, Val)],
        type_env: &'a TypeEnv,
        pool: &'a Pool<'_>,
    ) -> Self {
        // SAFETY: `Pool<'p>` のライフタイム `'p` は共有参照として `'a` に縮小できる（`ValueRef::new` と同じ）。
        let pool: &'a Pool<'a> = unsafe { std::mem::transmute(pool) };
        Self {
            inner: RecordBindingsInner::TypedVals {
                bindings,
                type_env,
                pool,
            },
        }
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn from_owned(bindings: &'a [(&'a str, &'a str, crate::Value)]) -> Self {
        Self {
            inner: RecordBindingsInner::Owned(bindings),
        }
    }

    #[cfg(feature = "std-value")]
    pub(crate) fn from_typed_owned(
        bindings: &'a [(&'a str, TypeHandle, crate::Value)],
        type_env: &'a TypeEnv,
    ) -> Self {
        Self {
            inner: RecordBindingsInner::TypedOwned { bindings, type_env },
        }
    }

    /// 束縛の個数を返す。
    pub fn len(&self) -> usize {
        match self.inner {
            RecordBindingsInner::Vals { bindings, .. } => bindings.len(),
            RecordBindingsInner::TypedVals { bindings, .. } => bindings.len(),
            #[cfg(feature = "std-value")]
            RecordBindingsInner::Owned(bindings) => bindings.len(),
            #[cfg(feature = "std-value")]
            RecordBindingsInner::TypedOwned { bindings, .. } => bindings.len(),
        }
    }

    /// 束縛が空かを返す。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `index` 番目の束縛 `(name, type_expr, value)` を返す。
    pub fn get(&self, index: usize) -> Option<(&'a str, RecordTypeRef<'a>, RecordValueRef<'a>)> {
        match self.inner {
            RecordBindingsInner::Vals { bindings, pool } => {
                let (name, ty, val) = *bindings.get(index)?;
                Some((
                    name,
                    RecordTypeRef::Str(ty),
                    RecordValueRef::Pool(ValueRef::new(val.0, pool)),
                ))
            }
            RecordBindingsInner::TypedVals {
                bindings,
                type_env,
                pool,
            } => {
                let (name, ty, val) = *bindings.get(index)?;
                let ty_ref = if type_env.is_valid_handle(ty) {
                    RecordTypeRef::Resolved(TypeRef::new(type_env, ty.id))
                } else {
                    RecordTypeRef::InvalidHandle
                };
                Some((
                    name,
                    ty_ref,
                    RecordValueRef::Pool(ValueRef::new(val.0, pool)),
                ))
            }
            #[cfg(feature = "std-value")]
            RecordBindingsInner::Owned(bindings) => {
                let (name, ty, val) = bindings.get(index)?;
                Some((*name, RecordTypeRef::Str(ty), RecordValueRef::Owned(val)))
            }
            #[cfg(feature = "std-value")]
            RecordBindingsInner::TypedOwned { bindings, type_env } => {
                let (name, ty, val) = bindings.get(index)?;
                let ty_ref = if type_env.is_valid_handle(*ty) {
                    RecordTypeRef::Resolved(TypeRef::new(type_env, ty.id))
                } else {
                    RecordTypeRef::InvalidHandle
                };
                Some((*name, ty_ref, RecordValueRef::Owned(val)))
            }
        }
    }
}

/// 準備操作（凍結前の `Builder` 操作）の種別（借用ビュー）。
pub enum SetupOpKindRef<'a> {
    /// `Builder::bind` / `bind_val`
    Bind {
        name: &'a str,
        type_expr: RecordTypeRef<'a>,
        value: RecordValueRef<'a>,
    },
    /// `Builder::load_module` / `load_module_ref`
    LoadModule { name: &'a str, source: &'a str },
    /// `Builder::load_modules` / `load_modules_ref`
    LoadModules { modules: &'a [(&'a str, &'a str)] },
    /// `Builder::eval` / `eval_ref`
    Eval { source: &'a str },
    /// `Builder::freeze` / `into_machine`
    Freeze,
}

/// 準備操作の記録イベント（借用ビュー）。
pub struct SetupEventRef<'a> {
    pub kind: SetupOpKindRef<'a>,
    pub meta: RecordMetaRef<'a>,
    /// 成功時の結果値（`bind` / `load_module` / `load_modules` / `freeze` は void）、
    /// または失敗時のエラー。
    pub result: Result<RecordValueRef<'a>, ErrorRef<'a>>,
    /// バッファ方式時の出力（シンク方式時は空。シンク出力は `on_output_chunk` で通知される）。
    pub output: &'a str,
}

/// 凍結後の評価操作の種別（借用ビュー）。
pub enum EvalOpKindRef<'a> {
    /// `Machine::eval` / `eval_ref`
    Eval { source: &'a str },
    /// `Machine::eval_with` / `eval_with_vals`
    EvalWith {
        source: &'a str,
        bindings: RecordBindingsRef<'a>,
    },
    /// `Machine::call` / `call_ref`
    Call {
        func: &'a str,
        args: RecordArgsRef<'a>,
    },
    /// `Machine::call_in` / `call_in_ref`
    CallIn {
        module: &'a str,
        func: &'a str,
        args: RecordArgsRef<'a>,
    },
}

/// 凍結後の評価記録イベント（借用ビュー）。
pub struct EvalEventRef<'a> {
    pub kind: EvalOpKindRef<'a>,
    pub meta: RecordMetaRef<'a>,
    pub result: Result<RecordValueRef<'a>, ErrorRef<'a>>,
    /// バッファ方式時の出力（シンク方式時は空。シンク出力は `on_output_chunk` で通知される）。
    pub output: &'a str,
}

/// 評価器からホストへ操作記録を通知するゼロヒープ借用フック。
///
/// フック内から同じ評価器へ再入してはならない。
pub trait RecordHook {
    /// `Builder::set_recorder` 設定時に 1 回だけ呼ばれる。
    fn on_env_init(&mut self, config: &Config, rin_version: &str);

    /// 1 操作の開始時に呼ばれる（シンク方式の出力チャンク蓄積バッファのリセット用）。
    fn on_op_start(&mut self, _frozen: bool) {}

    /// シンク方式で出力チャンクが流れたときに同期呼び出しされる。
    fn on_output_chunk(&mut self, _bytes: &[u8]) {}

    /// 凍結前の準備操作（失敗を含む）が完了したときに呼ばれる。
    fn on_setup_op(&mut self, event: &SetupEventRef<'_>);

    /// 凍結後の評価操作（失敗を含む）が完了したときに呼ばれる。
    fn on_eval_record(&mut self, event: &EvalEventRef<'_>);
}

/// C FFI 向けの記録コールバック構造体。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RinRecorderCallbacks {
    pub user_data: *mut c_void,
    /// 環境初期化時（`rin_set_recorder` 呼び出し時）に呼ばれる（任意）。
    pub on_env_init: Option<
        unsafe extern "C" fn(
            user_data: *mut c_void,
            rin_version: *const u8,
            rin_version_len: usize,
        ),
    >,
    /// 1 操作の開始時に呼ばれる（任意）。
    pub on_op_start: Option<unsafe extern "C" fn(user_data: *mut c_void, frozen: bool)>,
    /// シンク方式の出力チャンク通知（任意）。
    pub on_output_chunk:
        Option<unsafe extern "C" fn(user_data: *mut c_void, data: *const u8, len: usize)>,
    /// 操作完了通知（`frozen == false` は準備操作、`true` は凍結後評価、`ok` は成否、`kind` は操作種別名 UTF-8、`output` はバッファ出力 UTF-8）。
    pub on_event: Option<
        unsafe extern "C" fn(
            user_data: *mut c_void,
            frozen: bool,
            kind: *const u8,
            kind_len: usize,
            ok: bool,
            start_live_bytes: usize,
            resource_verified: bool,
            output: *const u8,
            output_len: usize,
        ),
    >,
}

/// 評価器内部で保持する記録フックの表現（Rust trait または C FFI コールバック）。
pub(crate) enum RecordTarget<'a> {
    Rust(&'a mut dyn RecordHook),
    C(RinRecorderCallbacks),
}

impl RecordTarget<'_> {
    #[inline]
    pub(crate) fn on_env_init(&mut self, config: &Config, rin_version: &str) {
        match self {
            Self::Rust(h) => h.on_env_init(config, rin_version),
            Self::C(cb) => {
                if let Some(f) = cb.on_env_init {
                    unsafe { f(cb.user_data, rin_version.as_ptr(), rin_version.len()) };
                }
            }
        }
    }

    #[inline]
    pub(crate) fn on_op_start(&mut self, frozen: bool) {
        match self {
            Self::Rust(h) => h.on_op_start(frozen),
            Self::C(cb) => {
                if let Some(f) = cb.on_op_start {
                    unsafe { f(cb.user_data, frozen) };
                }
            }
        }
    }

    #[inline]
    pub(crate) fn on_output_chunk(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self {
            Self::Rust(h) => h.on_output_chunk(bytes),
            Self::C(cb) => {
                if let Some(f) = cb.on_output_chunk {
                    unsafe { f(cb.user_data, bytes.as_ptr(), bytes.len()) };
                }
            }
        }
    }

    pub(crate) fn on_setup_op(&mut self, event: &SetupEventRef<'_>) {
        match self {
            Self::Rust(h) => h.on_setup_op(event),
            Self::C(cb) => {
                if let Some(f) = cb.on_event {
                    let kind = match event.kind {
                        SetupOpKindRef::Bind { .. } => "bind",
                        SetupOpKindRef::LoadModule { .. } => "load_module",
                        SetupOpKindRef::LoadModules { .. } => "load_modules",
                        SetupOpKindRef::Eval { .. } => "eval",
                        SetupOpKindRef::Freeze => "freeze",
                    };
                    let verified = matches!(event.meta.resource_replay, ResourceReplay::Verified);
                    unsafe {
                        f(
                            cb.user_data,
                            false,
                            kind.as_ptr(),
                            kind.len(),
                            event.result.is_ok(),
                            event.meta.start_live_bytes,
                            verified,
                            event.output.as_ptr(),
                            event.output.len(),
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn on_eval_record(&mut self, event: &EvalEventRef<'_>) {
        match self {
            Self::Rust(h) => h.on_eval_record(event),
            Self::C(cb) => {
                if let Some(f) = cb.on_event {
                    let kind = match event.kind {
                        EvalOpKindRef::Eval { .. } => "eval",
                        EvalOpKindRef::EvalWith { .. } => "eval_with",
                        EvalOpKindRef::Call { .. } => "call",
                        EvalOpKindRef::CallIn { .. } => "call_in",
                    };
                    let verified = matches!(event.meta.resource_replay, ResourceReplay::Verified);
                    unsafe {
                        f(
                            cb.user_data,
                            true,
                            kind.as_ptr(),
                            kind.len(),
                            event.result.is_ok(),
                            event.meta.start_live_bytes,
                            verified,
                            event.output.as_ptr(),
                            event.output.len(),
                        );
                    }
                }
            }
        }
    }
}
