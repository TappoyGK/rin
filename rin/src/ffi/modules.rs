//! C FFI の複数モジュール一括読み込みと先頭 `import` 抽出 API。

use std::alloc::Layout;
use std::ffi::{CStr, c_char};
use std::ptr::NonNull;

use crate::alloc::Allocator;
use crate::error::Span;

use super::{Rin, RinErrorKind, RinEvalResult, RinState, begin_operation};

const STACK_FFI_MODULES: usize = 16;

/// `rin_load_modules` に渡す 1 件のモジュール定義。
#[repr(C)]
pub struct RinModuleSource {
    pub name: *const c_char,
    pub source: *const c_char,
}

/// `rin_parse_imports` の取り込み形態。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RinImportKind {
    Tail = 0,
    Alias = 1,
    Names = 2,
    Glob = 3,
}

/// `rin_parse_imports` の列挙名 1 件。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RinImportNameSlice {
    pub offset: usize,
    pub len: usize,
    pub line: usize,
    pub col: usize,
}

/// `rin_parse_imports` の 1 件の `import` 宣言。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RinImportSpec {
    pub path_offset: usize,
    pub path_len: usize,
    pub line: usize,
    pub col: usize,
    pub kind: RinImportKind,
    pub alias_offset: usize,
    pub alias_len: usize,
    pub names_start: usize,
    pub names_len: usize,
}

/// 複数モジュールを依存順（同順位は完全パスの ASCII 辞書順）で一括読み込みする。
///
/// # Safety
/// `machine` は NULL または排他的に利用できる有効なポインタとする。
/// `module_count > 0` のとき `modules` は `module_count` 個の有効な `RinModuleSource` を指すこと。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_load_modules(
    machine: *mut Rin,
    modules: *const RinModuleSource,
    module_count: usize,
) -> RinEvalResult {
    // SAFETY: 呼び出し側が machine の有効性と排他的アクセスを保証する。
    let Some(m) = (unsafe { begin_operation(machine) }) else {
        return RinEvalResult::failure();
    };
    if module_count > 0 && modules.is_null() {
        m.record_host_error("null pointer argument");
        return RinEvalResult::failure();
    }
    if matches!(m.state_ref(), RinState::Frozen(_)) {
        m.record_simple_error(
            "env.frozen",
            RinErrorKind::Runtime,
            Span::default(),
            "cannot load modules in a frozen environment",
        );
        return RinEvalResult::failure();
    }
    if module_count == 0 {
        return RinEvalResult {
            ok: true,
            value: std::ptr::null(),
        };
    }

    type ModEntry<'a> = (&'a str, &'a str);
    let mut stack_buf: [ModEntry<'_>; STACK_FFI_MODULES] = [("", ""); STACK_FFI_MODULES];
    let mut heap_ptr: Option<(NonNull<ModEntry<'_>>, Layout)> = None;
    let slice_mut: &mut [ModEntry<'_>] = if module_count <= STACK_FFI_MODULES {
        &mut stack_buf[..module_count]
    } else {
        let Ok(layout) = Layout::array::<ModEntry<'_>>(module_count) else {
            m.record_simple_error(
                "eval.limits",
                RinErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            );
            return RinEvalResult::failure();
        };
        let mut calloc = m.alloc;
        let Some(raw) = calloc.alloc(layout) else {
            m.record_simple_error(
                "eval.limits",
                RinErrorKind::TooMuchMemory,
                Span::default(),
                "memory limit exceeded",
            );
            return RinEvalResult::failure();
        };
        let ptr = raw.cast::<ModEntry<'_>>();
        heap_ptr = Some((ptr, layout));
        // SAFETY: `module_count` 要素分の有効領域を確保済み。
        unsafe { std::slice::from_raw_parts_mut(ptr.as_ptr(), module_count) }
    };

    let raw_modules = unsafe { std::slice::from_raw_parts(modules, module_count) };
    let mut valid = true;
    for (dst, src_mod) in slice_mut.iter_mut().zip(raw_modules.iter()) {
        if src_mod.name.is_null() || src_mod.source.is_null() {
            m.record_host_error("null pointer argument");
            valid = false;
            break;
        }
        let (Ok(name), Ok(src)) = (
            unsafe { CStr::from_ptr(src_mod.name) }.to_str(),
            unsafe { CStr::from_ptr(src_mod.source) }.to_str(),
        ) else {
            m.record_host_error("invalid UTF-8 argument");
            valid = false;
            break;
        };
        *dst = (name, src);
    }

    let ok = if valid {
        match m.state.as_mut().expect("Rin state present") {
            RinState::Building(b) => match b.load_modules_ref(slice_mut) {
                Ok(()) => true,
                Err(e) => {
                    m.last_error.set_from_ref(e);
                    m.has_error = true;
                    false
                }
            },
            RinState::Frozen(_) => unreachable!(),
        }
    } else {
        false
    };

    if let Some((ptr, layout)) = heap_ptr {
        let mut calloc = m.alloc;
        // SAFETY: `calloc.alloc(layout)` で確保したポインタを解放する。
        unsafe { calloc.dealloc(ptr.cast::<u8>(), layout) };
    }

    if ok {
        RinEvalResult {
            ok: true,
            value: std::ptr::null(),
        }
    } else {
        RinEvalResult::failure()
    }
}

/// ソース先頭の `import` 宣言列をゼロヒープで抽出する。
///
/// 戻り値: `0`（成功）、`1`（容量不足・切り詰めず必要件数を出力）、`-1`（エラー）。
///
/// # Safety
/// `rin` は NULL または有効な `Rin *`。`source` は NUL 終端 UTF-8 文字列。
/// `out_import_count` / `out_name_count` は有効な書き込み先ポインタ。
/// `import_cap > 0` なら `out_imports` は `import_cap` 要素分、`name_cap > 0` なら `out_names` は `name_cap` 要素分の書き込み先。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rin_parse_imports(
    rin: *mut Rin,
    source: *const c_char,
    out_imports: *mut RinImportSpec,
    import_cap: usize,
    out_import_count: *mut usize,
    out_names: *mut RinImportNameSlice,
    name_cap: usize,
    out_name_count: *mut usize,
) -> std::ffi::c_int {
    let mut m = if rin.is_null() {
        None
    } else {
        // SAFETY: 呼び出し側が rin の有効性を保証する。
        unsafe { begin_operation(rin) }
    };
    if source.is_null()
        || out_import_count.is_null()
        || out_name_count.is_null()
        || (import_cap > 0 && out_imports.is_null())
        || (name_cap > 0 && out_names.is_null())
    {
        if let Some(m) = m.as_mut() {
            m.record_host_error("null pointer argument");
        }
        return -1;
    }
    let Ok(src) = unsafe { CStr::from_ptr(source) }.to_str() else {
        if let Some(m) = m.as_mut() {
            m.record_host_error("invalid UTF-8 source");
        }
        return -1;
    };

    // 1 パス目で件数と妥当性を検証する（容量不足時も切り詰めず必要件数を返すため）。
    let mut total_imports = 0usize;
    let mut total_names = 0usize;
    for item in crate::parse_imports_iter(src) {
        let imp = match item {
            Ok(imp) => imp,
            Err(e) => {
                if let Some(m) = m.as_mut() {
                    let kind = match e.kind {
                        crate::ErrorKind::Lex => RinErrorKind::Lex,
                        crate::ErrorKind::Parse => RinErrorKind::Parse,
                        crate::ErrorKind::Type => RinErrorKind::Type,
                        crate::ErrorKind::Runtime => RinErrorKind::Runtime,
                        crate::ErrorKind::TooManySteps => RinErrorKind::TooManySteps,
                        crate::ErrorKind::TooDeep => RinErrorKind::TooDeep,
                        crate::ErrorKind::TooMuchMemory => RinErrorKind::TooMuchMemory,
                    };
                    m.record_simple_error(e.rule(), kind, e.at, e.message());
                }
                return -1;
            }
        };
        total_imports += 1;
        if let crate::ImportKindRef::Names(names) = imp.kind {
            total_names += names.count();
        }
    }

    // SAFETY: 非 NULL 検査済み。
    unsafe {
        *out_import_count = total_imports;
        *out_name_count = total_names;
    }
    if total_imports > import_cap || total_names > name_cap {
        return 1;
    }

    // 2 パス目で出力配列へ書き込む。
    let mut name_idx = 0usize;
    for (imp_idx, item) in crate::parse_imports_iter(src).enumerate() {
        let imp = item.expect("validated in pass 1");
        let (kind, alias_offset, alias_len, names_start, names_len) = match imp.kind {
            crate::ImportKindRef::Tail { alias_range, .. } => (
                RinImportKind::Tail,
                alias_range.0,
                alias_range.1 - alias_range.0,
                0,
                0,
            ),
            crate::ImportKindRef::Alias { alias_range, .. } => (
                RinImportKind::Alias,
                alias_range.0,
                alias_range.1 - alias_range.0,
                0,
                0,
            ),
            crate::ImportKindRef::Names(names) => {
                let start = name_idx;
                for n in names {
                    // SAFETY: `total_names <= name_cap` 検証済み。
                    unsafe {
                        out_names.add(name_idx).write(RinImportNameSlice {
                            offset: n.range.0,
                            len: n.range.1 - n.range.0,
                            line: n.span.line,
                            col: n.span.col,
                        });
                    }
                    name_idx += 1;
                }
                (RinImportKind::Names, 0, 0, start, name_idx - start)
            }
            crate::ImportKindRef::Glob => (RinImportKind::Glob, 0, 0, 0, 0),
        };
        // SAFETY: `total_imports <= import_cap` 検証済み。
        unsafe {
            out_imports.add(imp_idx).write(RinImportSpec {
                path_offset: imp.path_range.0,
                path_len: imp.path_range.1 - imp.path_range.0,
                line: imp.span.line,
                col: imp.span.col,
                kind,
                alias_offset,
                alias_len,
                names_start,
                names_len,
            });
        }
    }
    0
}
