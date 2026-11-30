use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RIN_PERM_IO, RinAllocator, RinErrorKind, rin_build, rin_call_in, rin_config_default, rin_eval,
    rin_free, rin_freeze, rin_last_error, rin_load, rin_new, rin_permissions,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, Permission, Permissions, Span};

#[test]
fn permissions_value_type_and_env_accessors() {
    let none = Permissions::none();
    assert_eq!(none, Permissions::default());
    assert!(!none.is_enabled(Permission::Io));

    let with_io = none.enable(Permission::Io);
    assert!(with_io.is_enabled(Permission::Io));
    assert!(!none.is_enabled(Permission::Io));

    let disabled = with_io.disable(Permission::Io);
    assert_eq!(disabled, none);
    assert!(!disabled.is_enabled(Permission::Io));

    let mut alloc = HeapAllocator;
    let b_default = Builder::new(Config::default(), &mut alloc);
    assert_eq!(b_default.permissions(), Permissions::none());
    let m_default = b_default.into_machine();
    assert_eq!(m_default.permissions(), Permissions::none());

    let mut alloc2 = HeapAllocator;
    let b_io = Builder::new(
        Config {
            permissions: with_io,
            ..Config::default()
        },
        &mut alloc2,
    );
    assert_eq!(b_io.permissions(), with_io);
    let m_io = b_io.into_machine();
    assert_eq!(m_io.permissions(), with_io);
}

#[test]
fn denied_rin_io_imports_preflight_and_local_shadowing() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 未許可環境での rin:io import は 4 形態すべて評価前の型エラー [env.permission-denied]
    for src in [
        "(import rin:io) (if false (io.print \"hi\") 0)",
        "(import rin:io as debug) (defn f () -> i64 (debug.print \"hi\") 0) 0",
        "(import rin:io (print)) (def p print) 0",
        "(import rin:io as *) 0",
    ] {
        let err = b
            .eval_ref(src)
            .expect_err(&format!("expected permission-denied for: {src}"));
        assert_eq!(err.kind(), ErrorKind::Type, "src: {src}, err: {err}");
        assert_eq!(
            err.rule(),
            "env.permission-denied",
            "src: {src}, err: {err}"
        );
        assert!(
            err.message().contains("rin:io"),
            "src: {src}, msg: {}",
            err.message()
        );
    }

    // 未知の rin: モジュールは [expr.module]
    let err = b.eval_ref("(import rin:unknown)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // rin: 接頭辞の利用者モジュール読み込みは許可有無によらず [expr.module]
    let err = b.load_module_ref("rin:io", "(def x 1)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.kind(), ErrorKind::Runtime);

    // load_modules: 未許可の rin:io があると他モジュールの本体実行前に [env.permission-denied] 型エラー
    let err = b
        .load_modules_ref(&[
            ("a/boom", "(def boom (/ 1 0))"),
            ("z/use_io", "(import rin:io) (def x 1)"),
        ])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "env.permission-denied");
    assert_eq!(err.module(), Some("z/use_io"));

    // 未許可環境でも局所束縛・引用識別子・文字列は許可を要求しない
    b.eval_ref("(defschema Box (struct Box (print i64)))")
        .unwrap();
    let v = b.eval_ref("(let (io Box { print: 7 }) io.print)").unwrap();
    assert_eq!(v.as_int(), Some(7));
    assert_eq!(b.eval_ref("'io").unwrap().as_ident(), Some("io"));
    assert_eq!(b.eval_ref("\"rin:io\"").unwrap().as_text(), Some("rin:io"));

    // 凍結後・未許可環境での call_in_ref("rin:io", ...) は位置 0:0 の実行時エラー [env.permission-denied]
    let mut m = b.into_machine();
    let err = m.call_in_ref("rin:io", "print", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "env.permission-denied");
    assert_eq!(err.at(), Span::default());
    assert!(err.message().contains("rin:io"), "msg: {}", err.message());
}

#[test]
fn enabled_rin_io_distinguishes_undefined_from_denied_and_reimport_is_noop() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(
        Config {
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        },
        &mut alloc,
    );

    // 許可ありでも rin: 接頭辞の利用者モジュール読み込みは [expr.module] で拒否
    let err = b.load_module_ref("rin:io", "(def x 1)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // 許可ありでも import していない io.print は未束縛（[expr.name]）
    let err = b.eval_ref("io.print").unwrap_err();
    assert_eq!(err.rule(), "expr.name");

    // 許可あり・再 import 無操作・別名・as * は受理
    b.eval_ref("(import rin:io) (import rin:io) (import rin:io as debug) (import rin:io as *)")
        .unwrap();

    // 許可あり・存在するシンボル (print) は受理、未定義シンボル (nonexistent) は [expr.module]
    b.eval_ref("(import rin:io (print))").unwrap();
    let err = b.eval_ref("(import rin:io (nonexistent))").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.module");

    let err = b.eval_ref("io.nonexistent").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.module");

    // 許可あり環境での未知 rin: 名の import にも rin:io が候補提示される
    let err = b.eval_ref("(import rin:oi)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("did you mean 'rin:io'?"),
        "msg: {}",
        err.message()
    );

    // load_modules の候補には同じ呼び出しの他モジュールと許可済み rin:io を含め、自分自身は含めない
    let err = b
        .load_modules_ref(&[("app", "(import apx) (def v 1)"), ("apz", "(def w 1)")])
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("did you mean 'apz'?"),
        "msg: {}",
        err.message()
    );
    assert!(
        !err.message().contains("'app'"),
        "self module should not be suggested: {}",
        err.message()
    );

    // load_modules でも許可済み rin:io を依存として受理
    b.load_modules_ref(&[("app/dbg", "(import rin:io as d) (def answer 42)")])
        .unwrap();
    let v = b.eval_ref("(import app/dbg) dbg.answer").unwrap();
    assert_eq!(v.as_int(), Some(42));

    // 凍結後：大域 import を引き継ぎ、存在するシンボルは成功、未定義参照は [expr.module]
    let mut m = b.into_machine();
    m.eval_ref("(debug.print \"ok\")").unwrap();
    assert_eq!(m.output(), "ok");
    let err = m.eval_ref("debug.nonexistent").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.module");

    // ホスト直接呼び出し：許可あり・未定義は位置 0:0 の [expr.module] 実行時エラー
    let err = m.call_in_ref("rin:io", "nonexistent", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at(), Span::default());
    let imported_msg = err.message().to_owned();

    // 許可あり・一度も import していない凍結環境でも call_in_ref("rin:io", ...) は同一メッセージの [expr.module]
    let mut alloc2 = HeapAllocator;
    let b2 = Builder::new(
        Config {
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        },
        &mut alloc2,
    );
    let mut m2 = b2.into_machine();
    let err = m2.call_in_ref("rin:io", "nonexistent", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at(), Span::default());
    assert_eq!(err.message(), imported_msg);

    // 未知の rin: 名に対する候補提示も、事前評価の有無によらず一致する
    let foo_msg_after_eval = m
        .call_in_ref("rin:foo", "f", &[])
        .unwrap_err()
        .message()
        .to_owned();
    let foo_msg_fresh = m2
        .call_in_ref("rin:foo", "f", &[])
        .unwrap_err()
        .message()
        .to_owned();
    assert_eq!(foo_msg_fresh, foo_msg_after_eval);
    assert!(
        foo_msg_fresh.contains("did you mean 'rin:io'?"),
        "msg: {foo_msg_fresh}"
    );
}

#[test]
fn c_ffi_config_permissions_unknown_bits_and_call_in() {
    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    unsafe {
        assert_eq!(rin_permissions(ptr::null()), 0);

        // 未知ビットは NULL で拒否
        let mut bad_cfg = rin_config_default();
        bad_cfg.permissions = 1u32 << 1;
        assert!(rin_new(bad_cfg, default_alloc).is_null());

        bad_cfg.permissions = u32::MAX;
        assert!(rin_new(bad_cfg, default_alloc).is_null());

        // 既定（許可なし）
        let r = rin_new(rin_config_default(), default_alloc);
        assert!(!r.is_null());
        assert_eq!(rin_permissions(r), 0);

        let imp_src = CString::new("(import rin:io)").unwrap();
        let res = rin_build(r, imp_src.as_ptr());
        assert!(!res.ok);
        let err = &*rin_last_error(r);
        assert_eq!(err.kind, RinErrorKind::Type);
        assert_eq!(
            CStr::from_ptr(err.rule).to_str().unwrap(),
            "env.permission-denied"
        );

        // 凍結前の rin_call_in("rin:io", "print") -> Runtime [env.permission-denied] 0:0
        let res = rin_call_in(r, c"rin:io".as_ptr(), c"print".as_ptr(), ptr::null(), 0);
        assert!(!res.ok);
        let err = &*rin_last_error(r);
        assert_eq!(err.kind, RinErrorKind::Runtime);
        assert_eq!(
            CStr::from_ptr(err.rule).to_str().unwrap(),
            "env.permission-denied"
        );
        assert_eq!(err.line, 0);
        assert_eq!(err.col, 0);

        // 凍結後の rin_call_in("rin:io", "print") -> 同様に Runtime [env.permission-denied] 0:0
        assert!(rin_freeze(r));
        assert_eq!(rin_permissions(r), 0);
        let res = rin_call_in(r, c"rin:io".as_ptr(), c"print".as_ptr(), ptr::null(), 0);
        assert!(!res.ok);
        let err = &*rin_last_error(r);
        assert_eq!(err.kind, RinErrorKind::Runtime);
        assert_eq!(
            CStr::from_ptr(err.rule).to_str().unwrap(),
            "env.permission-denied"
        );
        assert_eq!(err.line, 0);
        assert_eq!(err.col, 0);
        rin_free(r);

        // RIN_PERM_IO 許可あり
        let mut io_cfg = rin_config_default();
        io_cfg.permissions = RIN_PERM_IO;
        let r_io = rin_new(io_cfg, default_alloc);
        assert!(!r_io.is_null());
        assert_eq!(rin_permissions(r_io), RIN_PERM_IO);

        assert!(!rin_load(r_io, c"rin:io".as_ptr(), c"(def x 1)".as_ptr()).ok);
        let err = &*rin_last_error(r_io);
        assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "expr.module");

        assert!(rin_build(r_io, imp_src.as_ptr()).ok);
        // 凍結前 rin_call_in -> 許可あり・存在すれば成功、未定義は expr.module
        let res = rin_call_in(r_io, c"rin:io".as_ptr(), c"print".as_ptr(), ptr::null(), 0);
        assert!(res.ok);
        let res = rin_call_in(
            r_io,
            c"rin:io".as_ptr(),
            c"nonexistent".as_ptr(),
            ptr::null(),
            0,
        );
        assert!(!res.ok);
        let err = &*rin_last_error(r_io);
        assert_eq!(err.kind, RinErrorKind::Runtime);
        assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "expr.module");

        assert!(rin_freeze(r_io));
        assert_eq!(rin_permissions(r_io), RIN_PERM_IO);
        let res = rin_eval(r_io, c"io.nonexistent".as_ptr());
        assert!(!res.ok);
        let err = &*rin_last_error(r_io);
        assert_eq!(err.kind, RinErrorKind::Type);
        assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "expr.module");

        let res = rin_call_in(
            r_io,
            c"rin:io".as_ptr(),
            c"nonexistent".as_ptr(),
            ptr::null(),
            0,
        );
        assert!(!res.ok);
        let err = &*rin_last_error(r_io);
        assert_eq!(err.kind, RinErrorKind::Runtime);
        assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "expr.module");

        rin_free(r_io);
    }
}

#[cfg(feature = "std-value")]
#[test]
fn std_value_convenience_eval_and_machine_call_in() {
    use rin::{Limits, eval, eval_with, eval_with_allocator};

    // 簡易評価関数は既定で許可なし（Permissions::none()）
    for err in [
        eval("(import rin:io) 0").unwrap_err(),
        eval_with("(import rin:io) 0", &[], Limits::default()).unwrap_err(),
        {
            let mut alloc = HeapAllocator;
            eval_with_allocator("(import rin:io) 0", &[], Limits::default(), &mut alloc)
                .unwrap_err()
        },
    ] {
        assert_eq!(err.kind, ErrorKind::Type);
        assert_eq!(err.rule(), "env.permission-denied");
    }

    // Machine::call_in（所有型 API）の未許可 vs 許可あり未定義
    let mut alloc = HeapAllocator;
    let mut m_denied = Builder::new(Config::default(), &mut alloc)
        .freeze()
        .unwrap();
    let err = m_denied.call_in("rin:io", "print", &[]).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "env.permission-denied");
    assert_eq!(err.at, Span::default());

    let mut alloc2 = HeapAllocator;
    let mut m_ok = Builder::new(
        Config {
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        },
        &mut alloc2,
    )
    .freeze()
    .unwrap();
    assert!(m_ok.call_in("rin:io", "print", &[]).is_ok());
    let err = m_ok.call_in("rin:io", "nonexistent", &[]).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at, Span::default());
}
