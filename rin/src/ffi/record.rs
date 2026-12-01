//! C FFI の実行記録フック設定 API（`rin_set_recorder`）。

use super::{Rin, RinState, begin_operation};
pub use crate::record::RinRecorderCallbacks;

/// C FFI 用の実行記録コールバックを設定する（`callbacks == NULL` で解除）。
///
/// 最初の操作（`rin_bind`・`rin_load`・`rin_load_modules`・`rin_build`・`rin_resolve_type`・
/// `rin_freeze` 等）より前に呼び出す必要がある。凍結後または初回操作後に呼び出した場合は
/// エラーを記録して `false` を返す。
///
/// 設定したコールバックは `rin_freeze` 後の評価操作にも引き継がれる。
/// コールバック内から同じ `Rin` への再入・設定変更を行ってはならない。
///
/// # Safety
/// `machine` は有効な `Rin` ポインタ（または NULL）。`callbacks` が非 NULL の場合、
/// 有効な `RinRecorderCallbacks` を指していなければならない。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_set_recorder(
    machine: *mut Rin,
    callbacks: *const RinRecorderCallbacks,
) -> bool {
    let Some(m) = (unsafe { begin_operation(machine) }) else {
        return false;
    };
    let cbs = if callbacks.is_null() {
        None
    } else {
        Some(unsafe { *callbacks })
    };
    match m.state.as_mut().expect("Rin state present") {
        RinState::Building(b) => match b.set_c_recorder(cbs) {
            Ok(()) => true,
            Err(e) => {
                m.last_error.set_from_ref(e);
                m.has_error = true;
                false
            }
        },
        RinState::Frozen(_) => {
            m.record_host_error("recorder must be set before freeze");
            false
        }
    }
}
