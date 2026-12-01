//! バイトコード VM の実行環境 `Builder`・`Machine` と `Runner` を定義する。

mod builtins;
mod host_api;
pub use host_api::TypeArg;
mod host_vals;
mod io;
pub use io::OutputSink;
pub(crate) use io::{IoBuffer, IoState, OutputTarget};
mod machine;
mod modules;
mod ops;
mod record_wire;
mod runner;
mod vm;

use crate::alloc::Allocator;
#[cfg(feature = "std-value")]
use crate::alloc::HeapAllocator;
use crate::bytecode::{
    BuiltinId, Capture, Chunk, FnProtoPtr, STATIC_SYM_COUNT, SymTable, static_sym_name,
};
#[cfg(feature = "std-value")]
use crate::compiler::compile_program_parts;
use crate::compiler::{
    InitialBindingNames, UsedBindings, compile_program, compile_program_with_bindings,
};
use crate::diagnostic::{write_available, write_suggest};
#[cfg(feature = "std-value")]
use crate::error::Error;
use crate::error::{ErrRecorded, ErrorKind, ErrorRef, Limits, Span};
use crate::math::MathFma;
use crate::mem::{AllocCore, RawMap, RawStr, RawVec, WorkArena, fnv1a_bytes};
use crate::parser::{parse_program_work, parse_type_expr_work};
use crate::permissions::{
    Config, Permission, Permissions, RIN_IO_EXPORT_NAMES, RIN_MATH_EXPORT_NAMES,
    RIN_TEST_EXPORT_NAMES, RIN_TEXT_EXPORT_NAMES, RinMathExport, builtin_module_permission,
    is_pure_builtin_module, is_test_builtin_module, lookup_rin_core_export, lookup_rin_io_export,
    lookup_rin_math_export, lookup_rin_test_export, lookup_rin_text_export,
};
use crate::pool::{Obj, Pool, RVal};
use crate::typecheck::{
    CheckOptions, FnSig, ModuleTypeEnv, PermTypeNode, TY_F64, TypeEnv, ValBinding,
    check_program_work, check_rval_against_type, check_rval_against_type_expr, math_unary_fn_sig,
    math_unary_fn_type_node, reject_fn_in_perm_type, resolve_type_expr_perm, ty_for_builtin,
    validate_boundary_type_expr,
};
#[cfg(feature = "std-value")]
use crate::value::Value;
use crate::value_ref::{Val, ValueRef};

/// 既定の `HeapAllocator` を用いて Rin ソースを評価する。
///
/// 読み込み段階の環境で 1 回評価する（`def`・`defn` 等も書ける）。
#[cfg(feature = "std-value")]
pub fn eval_with(
    source: &str,
    bindings: &[(&str, &str, Value)],
    limits: Limits,
) -> Result<Value, Error> {
    let mut alloc = HeapAllocator;
    eval_with_allocator(source, bindings, limits, &mut alloc)
}

/// 呼び出し側が指定した `Allocator` を用いて Rin ソースを評価する。
///
/// 読み込み段階の環境で 1 回評価する（`def`・`defn` 等も書ける）。
#[cfg(feature = "std-value")]
pub fn eval_with_allocator(
    source: &str,
    bindings: &[(&str, &str, Value)],
    limits: Limits,
    alloc: &mut dyn Allocator,
) -> Result<Value, Error> {
    for (k, _, _) in bindings {
        if crate::lexer::is_keyword(k) {
            return Err(Error::new(
                "src.keywords",
                ErrorKind::Runtime,
                Span::default(),
                format!("cannot bind reserved keyword '{k}'"),
            ));
        }
    }
    let mut builder = Builder::new(
        Config {
            limits,
            ..Config::default()
        },
        alloc,
    );
    for (k, ty, v) in bindings {
        builder.bind(k, *ty, v)?;
    }
    builder.eval(source)
}

/// 読み込み段階の Rin 環境。
///
/// `bind`・`load_module`・`eval` で大域環境とモジュールを構築し、
/// [`Builder::freeze`] で実行専用の [`Machine`] へ移行する。
pub struct Builder<'a> {
    inner: EnvState<'a>,
}

/// 凍結された実行段階の Rin 環境。
///
/// 大域環境と読み込み済みモジュールを変更せず、各評価は互いに独立して実行される。
/// 読み込み済みのすべてのモジュールは `import` なしで `mod_name.symbol` として参照できる。
pub struct Machine<'a> {
    inner: EnvState<'a>,
}

/// 永続領域 (`PermArena`) 上に配置する環境スロット。
///
/// ユーザー定義変数 (`id >= STATIC_SYM_COUNT`) を `dynamic` に、
/// `core` 名を隠蔽した束縛 (`id < STATIC_SYM_COUNT`) を遅延確保の `shadowed` に格納する。
#[derive(Clone, Copy)]
pub(crate) struct EnvSlots {
    shadowed: RawVec<Option<RVal>>,
    dynamic: RawVec<Option<RVal>>,
}

impl EnvSlots {
    pub(crate) const fn new() -> Self {
        Self {
            shadowed: RawVec::new(),
            dynamic: RawVec::new(),
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, id: u32) -> Option<RVal> {
        if id >= STATIC_SYM_COUNT {
            let idx = (id - STATIC_SYM_COUNT) as usize;
            if idx < self.dynamic.len() {
                self.dynamic.get_copy(idx)
            } else {
                None
            }
        } else {
            let idx = id as usize;
            if idx < self.shadowed.len() {
                self.shadowed.get_copy(idx)
            } else {
                None
            }
        }
    }

    pub(crate) fn set(
        &mut self,
        pool: &mut Pool<'_>,
        id: u32,
        val: RVal,
        span: Span,
    ) -> Result<Option<RVal>, ErrRecorded> {
        if id >= STATIC_SYM_COUNT {
            set_slot_perm(&mut self.dynamic, pool, id - STATIC_SYM_COUNT, val, span)
        } else {
            set_slot_perm(&mut self.shadowed, pool, id, val, span)
        }
    }

    /// 追加確保なしで指定スロットの束縛を取り消し、保持値を解放する。
    pub(crate) fn unset_no_alloc(&mut self, pool: &mut Pool<'_>, id: u32) {
        let slot = if id >= STATIC_SYM_COUNT {
            let idx = (id - STATIC_SYM_COUNT) as usize;
            self.dynamic.as_mut_slice().get_mut(idx)
        } else {
            self.shadowed.as_mut_slice().get_mut(id as usize)
        };
        if let Some(slot) = slot
            && let Some(v) = slot.take()
        {
            pool.release_val(v);
        }
    }

    pub(crate) fn clear(&mut self, pool: &mut Pool<'_>) {
        for slot in self.shadowed.as_mut_slice() {
            if let Some(v) = slot.take() {
                pool.release_val(v);
            }
        }
        for slot in self.dynamic.as_mut_slice() {
            if let Some(v) = slot.take() {
                pool.release_val(v);
            }
        }
    }

    pub(crate) fn iter_defined(&self) -> impl Iterator<Item = (u32, RVal)> + '_ {
        let shadowed = self
            .shadowed
            .as_slice()
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.map(|val| (i as u32, val)));
        let dynamic = self
            .dynamic
            .as_slice()
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.map(|val| (STATIC_SYM_COUNT + i as u32, val)));
        shadowed.chain(dynamic)
    }
}

/// 永続領域 (`PermArena`) 上に配置する読み込み済みモジュール表。
pub(super) struct ModuleTable {
    ids: RawMap<RawStr, u32>,
    names: RawVec<RawStr>,
    vals: RawVec<Option<RVal>>,
    envs: RawVec<EnvSlots>,
}

impl ModuleTable {
    pub(super) const fn new() -> Self {
        Self {
            ids: RawMap::new(),
            names: RawVec::new(),
            vals: RawVec::new(),
            envs: RawVec::new(),
        }
    }

    pub(super) fn get_id(&self, name: &str) -> Option<u32> {
        let hash = fnv1a_bytes(name.as_bytes());
        self.ids.get_by(hash, |k| k.as_str() == name)
    }

    pub(super) fn get_val(&self, name: &str) -> Option<RVal> {
        let id = self.get_id(name)?;
        self.vals.as_slice()[id as usize]
    }

    pub(super) fn name(&self, id: u32) -> &str {
        self.names.as_slice()[id as usize].as_str()
    }

    pub(super) fn loaded_names(&self) -> impl Iterator<Item = &str> {
        let names = self.names.as_slice();
        let vals = self.vals.as_slice();
        (0..names.len()).filter_map(move |i| vals[i].map(|_| names[i].as_str()))
    }

    /// 候補提示用のモジュール名一覧（未登録の純粋組み込み・許可済み権限付き組み込み・テスト組み込みも含む）。
    pub(super) fn loaded_names_with_permissions(
        &self,
        permissions: Permissions,
        test_env: bool,
    ) -> impl Iterator<Item = &str> {
        let pending_core = self.get_val("rin:core").is_none().then_some("rin:core");
        let pending_math = self.get_val("rin:math").is_none().then_some("rin:math");
        let pending_text = self.get_val("rin:text").is_none().then_some("rin:text");
        let pending_io = (permissions.is_enabled(Permission::Io)
            && self.get_val(Permission::Io.module_path()).is_none())
        .then_some(Permission::Io.module_path());
        let pending_test = (test_env && self.get_val("rin:test").is_none()).then_some("rin:test");
        self.loaded_names()
            .chain(pending_core)
            .chain(pending_math)
            .chain(pending_text)
            .chain(pending_io)
            .chain(pending_test)
    }

    pub(super) fn ensure_module(
        &mut self,
        pool: &mut Pool<'_>,
        name: &str,
    ) -> Result<u32, ErrRecorded> {
        if let Some(id) = self.get_id(name) {
            return Ok(id);
        }
        let id = self.names.len() as u32;
        let Some(raw) = RawStr::from_perm(&mut pool.perm, &mut pool.core, name) else {
            return Err(pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        };
        if self
            .names
            .push_perm(&mut pool.perm, &mut pool.core, raw)
            .is_none()
        {
            return Err(pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        }
        if self
            .vals
            .push_perm(&mut pool.perm, &mut pool.core, None)
            .is_none()
        {
            self.names.pop();
            return Err(pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        }
        if self
            .envs
            .push_perm(&mut pool.perm, &mut pool.core, EnvSlots::new())
            .is_none()
        {
            self.vals.pop();
            self.names.pop();
            return Err(pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        }
        let hash = fnv1a_bytes(name.as_bytes());
        if self
            .ids
            .insert_perm(&mut pool.perm, &mut pool.core, hash, raw, id, |a, b| {
                a.as_str() == b.as_str()
            })
            .is_none()
        {
            self.envs.pop();
            self.vals.pop();
            self.names.pop();
            return Err(pool.core.err_str(
                "eval.limits",
                ErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            ));
        }
        Ok(id)
    }

    pub(super) fn env(&self, id: u32) -> &EnvSlots {
        &self.envs.as_slice()[id as usize]
    }

    pub(super) fn set_env_slot(
        &mut self,
        pool: &mut Pool<'_>,
        mod_id: u32,
        sym_id: u32,
        val: RVal,
        span: Span,
    ) -> Result<Option<RVal>, ErrRecorded> {
        self.envs.as_mut_slice()[mod_id as usize].set(pool, sym_id, val, span)
    }

    pub(super) fn clear_env(&mut self, id: u32, pool: &mut Pool<'_>) {
        self.envs.as_mut_slice()[id as usize].clear(pool);
    }

    pub(super) fn set_val(&mut self, id: u32, val: RVal) -> Option<RVal> {
        self.vals.as_mut_slice()[id as usize].replace(val)
    }

    pub(super) fn unset_val(&mut self, id: u32, pool: &mut Pool<'_>) {
        if let Some(v) = self.vals.as_mut_slice()[id as usize].take() {
            pool.release_val(v);
        }
    }

    pub(super) fn release_all(&mut self, pool: &mut Pool<'_>) {
        for slot in self.vals.as_mut_slice() {
            if let Some(v) = slot.take() {
                pool.release_val(v);
            }
        }
        for env in self.envs.as_mut_slice() {
            env.clear(pool);
        }
    }
}

pub(super) struct EnvState<'a> {
    config: Config,
    limits: Limits,
    permissions: Permissions,
    test_env: bool,
    math_fma: MathFma,
    pool: Pool<'a>,
    syms: SymTable,
    globals: EnvSlots,
    global_sigs: RawVec<Option<FnSig>>,
    shadowed_global_sigs: RawVec<Option<FnSig>>,
    modules: ModuleTable,
    type_env: TypeEnv,
    last_result: RVal,
    last_steps_left: usize,
    pub(super) io: IoState<'a>,
    pub(super) recorder: Option<crate::record::RecordTarget<'a>>,
    pub(super) has_started: bool,
    pub(super) live_host_handles: usize,
    pub(super) setup_resource_verified: bool,
    pub(super) last_op_prev_output_buffered: bool,
    #[cfg(feature = "std-value")]
    test_failures: Option<crate::test::TestFailureLog>,
}

#[inline(always)]
pub(crate) fn global_slot(globals: &EnvSlots, id: u32) -> Option<RVal> {
    if let Some(v) = globals.get(id) {
        return Some(v);
    }
    BuiltinId::CORE_ALL
        .get(id as usize)
        .copied()
        .map(RVal::Builtin)
}

fn global_bound_names<'a>(
    syms: &'a SymTable,
    globals: &'a EnvSlots,
) -> impl Iterator<Item = &'a str> + 'a {
    let statics = (0..STATIC_SYM_COUNT).filter_map(|id| -> Option<&'a str> { static_sym_name(id) });
    let dynamics = globals
        .dynamic
        .as_slice()
        .iter()
        .enumerate()
        .filter_map(|(i, value)| value.and_then(|_| syms.name(STATIC_SYM_COUNT + i as u32)));
    statics.chain(dynamics)
}

fn env_bound_names<'a>(
    syms: &'a SymTable,
    env: &'a EnvSlots,
) -> impl Iterator<Item = &'a str> + 'a {
    env.iter_defined().filter_map(|(id, _)| syms.name(id))
}

fn set_slot_perm(
    slots: &mut RawVec<Option<RVal>>,
    pool: &mut Pool<'_>,
    id: u32,
    val: RVal,
    span: Span,
) -> Result<Option<RVal>, ErrRecorded> {
    let idx = id as usize;
    if idx >= slots.len()
        && slots
            .resize_perm(&mut pool.perm, &mut pool.core, idx + 1, None)
            .is_none()
    {
        return Err(pool.core.err_str(
            "eval.limits",
            ErrorKind::TooMuchMemory,
            span,
            "memory limit exceeded",
        ));
    }
    Ok(slots.as_mut_slice()[idx].replace(val))
}

#[derive(Clone, Copy)]
pub(super) enum CallOrigin {
    Rin(Span),
    Host,
    Builtin { id: BuiltinId, at: Span },
}

/// 作業領域 (`WorkArena`) 上の値スタック（`if spilled` 分岐を無くしホットパスを最速化する）。
pub(super) type ValueStack = crate::mem::RawVec<RVal>;

pub(super) struct Runner<'a, 'p> {
    pub(super) limits: Limits,
    pub(super) math_fma: MathFma,
    pub(super) steps_left: usize,
    pub(super) depth: usize,
    pub(super) frozen: bool,
    pub(super) pool: &'a mut Pool<'p>,
    pub(super) syms: &'a SymTable,
    pub(super) globals: &'a mut EnvSlots,
    pub(super) modules: &'a mut ModuleTable,
    pub(super) active_module: Option<u32>,
    pub(super) export_list: Option<RawVec<RawStr>>,
    /// 読み込み段階の 1 回の `eval` 中に新規追加した大域束縛 ID（失敗時に無確保で取り消す）。
    pub(super) added_globals: RawVec<u32>,
    pub(super) stack: ValueStack,
    pub(super) io: &'a mut IoState<'p>,
    pub(super) recorder: Option<&'a mut crate::record::RecordTarget<'p>>,
    #[cfg(feature = "std-value")]
    pub(super) test_failures: Option<&'a mut crate::test::TestFailureLog>,
}

/// 構造体フィールド `(name, val)` を `WorkArena` 上の安定マージソートで O(F log F) 整列する。
/// 同名フィールドの相対順序（後ろ勝ち）を保つ。
pub(super) fn sort_field_pairs_work<'s>(
    slice: &mut [(&'s str, RVal)],
    work: &mut WorkArena,
    core: &mut AllocCore<'_>,
) -> Option<()> {
    const MIN_RUN: usize = 16;
    let n = slice.len();
    if n < 2 {
        return Some(());
    }
    // すでに昇順（重複ありを含む）なら F-1 回の比較のみで即終了する。
    if slice.windows(2).all(|w| w[0].0 <= w[1].0) {
        return Some(());
    }
    if n <= MIN_RUN {
        for cur in 1..n {
            let item = slice[cur];
            let mut lo = 0;
            let mut hi = cur;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if slice[mid].0 > item.0 {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            if lo < cur {
                slice.copy_within(lo..cur, lo + 1);
                slice[lo] = item;
            }
        }
        return Some(());
    }
    let mark = work.mark(core);
    let mut scratch = RawVec::<(&'s str, RVal)>::new();
    scratch.resize_work(work, core, n, ("", RVal::Void))?;
    let buf = scratch.as_mut_slice();

    // MIN_RUN ごとに安定二分挿入ソート
    let mut start = 0;
    while start < n {
        let end = (start + MIN_RUN).min(n);
        for cur in (start + 1)..end {
            let item = slice[cur];
            let mut lo = start;
            let mut hi = cur;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if slice[mid].0 > item.0 {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            if lo < cur {
                slice.copy_within(lo..cur, lo + 1);
                slice[lo] = item;
            }
        }
        start = end;
    }

    // ピンポン安定マージ
    let mut width = MIN_RUN;
    let mut from_slice = true;
    while width < n {
        let (src, dst): (&[_], &mut [_]) = if from_slice {
            (&*slice, &mut *buf)
        } else {
            (&*buf, &mut *slice)
        };
        let mut left = 0;
        while left < n {
            let mid = (left + width).min(n);
            let right = (left + 2 * width).min(n);
            if mid >= right || src[mid - 1].0 <= src[mid].0 {
                dst[left..right].copy_from_slice(&src[left..right]);
            } else {
                let mut i = left;
                let mut j = mid;
                let mut k = left;
                while i < mid && j < right {
                    if src[i].0 <= src[j].0 {
                        dst[k] = src[i];
                        i += 1;
                    } else {
                        dst[k] = src[j];
                        j += 1;
                    }
                    k += 1;
                }
                if i < mid {
                    let rem = mid - i;
                    dst[k..k + rem].copy_from_slice(&src[i..mid]);
                    k += rem;
                }
                if j < right {
                    let rem = right - j;
                    dst[k..k + rem].copy_from_slice(&src[j..right]);
                }
            }
            left += 2 * width;
        }
        width *= 2;
        from_slice = !from_slice;
    }
    if !from_slice {
        slice.copy_from_slice(buf);
    }
    work.rewind(core, mark);
    Some(())
}

#[derive(Clone, Copy)]
pub(super) enum FrameSource<'a> {
    Top(&'a Chunk),
    Proto(FnProtoPtr),
}
