//! C FFI の `rin:io` 入出力設定・出力取得・出力シンク API。

use std::ffi::c_void;

use super::{Rin, RinState, begin_operation};

/// C FFI 出力先シンクのコールバック型。
///
/// 渡される `data[0..len]` は有効な UTF-8 であり、コールバック実行中のみ有効。
/// コールバック内から同じ `Rin` への再入・設定変更を行ってはならない。
pub type RinOutputSinkFn =
    unsafe extern "C" fn(user_data: *mut c_void, data: *const u8, len: usize);

/// `rin:io` の標準入力（`io.stdin`）を設定する（読み込み段階・実行段階の両方で利用可能）。
///
/// `data` と `len` でバイト列を受け取るため、途中の NUL バイトも保持される。
/// `len > 0` で `data == NULL` または不正 UTF-8 の場合はホスト引数エラーを記録して `false` を返す。
/// 確保に失敗した場合は元の設定を維持して `false` を返す。
///
/// # Safety
/// `machine` は有効な `Rin` ポインタ（または NULL）、`len > 0` のとき `data` は `len` バイト以上の有効な読み取り可能領域でなければならない。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_set_stdin(machine: *mut Rin, data: *const u8, len: usize) -> bool {
    let Some(m) = (unsafe { begin_operation(machine) }) else {
        return false;
    };
    let bytes = if len == 0 {
        &[]
    } else if data.is_null() {
        m.record_host_error("null stdin pointer with non-zero length");
        return false;
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    let Ok(s) = std::str::from_utf8(bytes) else {
        m.record_host_error("invalid UTF-8 in stdin");
        return false;
    };
    let res = match m.state.as_mut().expect("Rin state present") {
        RinState::Building(b) => b.set_stdin_ref(s),
        RinState::Frozen(fm) => fm.set_stdin_ref(s),
    };
    if let Err(e) = res {
        m.last_error.set_from_ref(e);
        m.has_error = true;
        return false;
    }
    true
}

/// `rin:io` のコマンドライン引数（`io.args`）を設定する（読み込み段階・実行段階の両方で利用可能）。
///
/// 各引数は `args[i]` と `lens[i]` でバイト列を受け取るため、途中の NUL バイトも保持される。
/// NULL 引数または不正 UTF-8 の場合はホスト引数エラーを記録して `false` を返す。
/// 確保に失敗した場合は元の設定を維持して `false` を返す。
///
/// # Safety
/// `machine` は有効な `Rin` ポインタ（または NULL）。`count > 0` のとき `args`・`lens` は各 `count` 要素以上、
/// 各 `lens[i] > 0` のとき `args[i]` は `lens[i]` バイト以上の有効な領域でなければならない。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_set_args(
    machine: *mut Rin,
    args: *const *const u8,
    lens: *const usize,
    count: usize,
) -> bool {
    let Some(m) = (unsafe { begin_operation(machine) }) else {
        return false;
    };
    if count > 0 && (args.is_null() || lens.is_null()) {
        m.record_host_error("null args/lens pointer with non-zero count");
        return false;
    }
    let arg_ptrs = if count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args, count) }
    };
    let arg_lens = if count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(lens, count) }
    };
    // 事前に全要素の NULL / UTF-8 妥当性を検証し、失敗時は元の設定を変更しない
    for i in 0..count {
        let len = arg_lens[i];
        if len == 0 {
            continue;
        }
        let ptr = arg_ptrs[i];
        if ptr.is_null() {
            m.record_host_error("null arg element pointer with non-zero length");
            return false;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        if std::str::from_utf8(bytes).is_err() {
            m.record_host_error("invalid UTF-8 in args");
            return false;
        }
    }
    let rev_iter = (0..count).rev().map(|i| {
        let len = arg_lens[i];
        if len == 0 {
            ""
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(arg_ptrs[i], len) };
            // SAFETY: 直前のループで全要素の UTF-8 妥当性を検証済み。
            unsafe { std::str::from_utf8_unchecked(bytes) }
        }
    });
    let res = match m.state.as_mut().expect("Rin state present") {
        RinState::Building(b) => b.set_args_rev_iter_ref(rev_iter),
        RinState::Frozen(fm) => fm.set_args_rev_iter_ref(rev_iter),
    };
    if let Err(e) = res {
        m.last_error.set_from_ref(e);
        m.has_error = true;
        return false;
    }
    true
}

/// 直前の最外側評価・呼び出し・読み込み操作の出力を UTF-8 バイト列として借用する。
///
/// 返されたポインタは次の評価・呼び出し・状態変更操作または `rin_free` まで有効。
/// 評価結果および `rin_last_error` を消さない。
/// `Permission::Io` が無効な場合、または出力先シンク設定時は空文字列（`out_len = 0`）を返す。
/// `machine == NULL` の場合は `out_len != NULL` なら `*out_len = 0` を書いて `NULL` を返す。
/// `machine != NULL` で `out_len == NULL` の場合は長さの書き込みを省略して有効なポインタを返す。
///
/// # Safety
/// `machine` と `out_len` は有効なポインタ（または NULL）でなければならない。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_last_output(machine: *const Rin, out_len: *mut usize) -> *const u8 {
    let Some(m) = (unsafe { machine.as_ref() }) else {
        if !out_len.is_null() {
            unsafe { *out_len = 0 };
        }
        return std::ptr::null();
    };
    let s = match m.state_ref() {
        RinState::Building(b) => b.output(),
        RinState::Frozen(fm) => fm.output(),
    };
    if !out_len.is_null() {
        unsafe { *out_len = s.len() };
    }
    s.as_ptr()
}

/// 出力先シンクを設定する（`write == NULL` でバッファ方式に戻す）。
///
/// 読み込み段階・実行段階の両方で利用できる。
///
/// # Safety
/// `machine` は有効な `Rin` ポインタ（または NULL）。非 NULL の `write` と `user_data` は
/// シンク解除または `rin_free` まで有効でなければならない。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_set_output_sink(
    machine: *mut Rin,
    write: Option<RinOutputSinkFn>,
    user_data: *mut c_void,
) -> bool {
    let Some(m) = (unsafe { begin_operation(machine) }) else {
        return false;
    };
    match m.state.as_mut().expect("Rin state present") {
        RinState::Building(b) => b.set_c_output_sink(write, user_data),
        RinState::Frozen(fm) => fm.set_c_output_sink(write, user_data),
    }
    true
}
