use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RinAllocator, RinErrorKind, rin_as_bool, rin_as_text, rin_build, rin_call, rin_call_in,
    rin_config_default, rin_drop, rin_eval, rin_free, rin_freeze, rin_int, rin_last_error, rin_new,
    rin_text,
};
use rin::{ArenaAllocator, Builder, Config, ErrorKind};
#[cfg(feature = "std-value")]
use rin::{HeapAllocator, Limits, Value, eval};

#[cfg(feature = "std-value")]
#[test]
fn rin_text_four_import_forms_and_standalone_glob() {
    let v = eval(
        r#"
        (import rin:text)
        (import rin:text as t)
        (import rin:text (split join))
        (import rin:text as *)
        (tuple
          (text.concat "a" "b")
          (t.trim "  hi  ")
          (join (split "x,y" ",") "-")
          (includes "hello" "ell")
          (ascii_upper "ab"))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::text("ab"),
            Value::text("hi"),
            Value::text("x-y"),
            Value::Bool(true),
            Value::text("AB"),
        ])
    );

    // 単独 (import rin:text as *) が core と衝突しない
    let v = eval(
        r#"
        (import rin:text as *)
        (tuple (concat) (trim_start "  a") (trim_end "a  ") (starts_with "ab" "a") (ends_with "ab" "b"))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::text(""),
            Value::text("a"),
            Value::text("a"),
            Value::Bool(true),
            Value::Bool(true),
        ])
    );
}

#[cfg(feature = "std-value")]
#[test]
fn rin_text_first_class_values_and_core_to_text_shadowing() {
    let v = eval(
        r#"
        (import rin:text)
        (tuple
          (map text.trim [" a " "\tb\n"])
          (fold text.concat "" ["x" "y" "z"])
          (map to_text [1 2 3])
          (map text.parse_i64 ["10" "bad"]))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::list(vec![Value::text("a"), Value::text("b")]),
            Value::text("xyz"),
            Value::list(vec![Value::text("1"), Value::text("2"), Value::text("3"),]),
            Value::list(vec![Value::some(Value::Int(10)), Value::None]),
        ])
    );

    // to_text を隠蔽しても rin:core から到達可能
    let v = eval(
        r#"
        (import rin:core)
        (defn to_text ((x i64)) -> text "custom")
        (tuple (to_text 7) (core.to_text 7))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![Value::text("custom"), Value::text("7")])
    );

    // to_text に複合型を渡すと型エラー [fn.convert]
    let err = eval("(to_text [1 2])").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Type);
    assert_eq!(err.rule(), "fn.convert");
}

#[cfg(feature = "std-value")]
#[test]
fn rin_text_split_join_trim_search_case_edge_cases() {
    let v = eval(
        r#"
        (import rin:text as *)
        (tuple
          (concat)
          (concat "only")
          (concat "a\0" "b" "あ")
          (join [] ",")
          (join [""] ",")
          (join ["" ""] ",")
          (split "" ",")
          (split ",a,," ",")
          (split "aaa" "aa")
          (== (join (split ",a,,b," ",") ",") ",a,,b,")
          (== (join (split "a\0b\0" "\0") "\0") "a\0b\0")
          (trim " \t\n\u{c}\rabc \t\n\u{c}\r")
          (trim "\u{b}\u{a0}\u{3000}x\u{3000}\u{a0}\u{b}")
          (trim_start " \t a \t ")
          (trim_end " \t a \t ")
          (tuple (includes "" "") (includes "a" "") (starts_with "" "") (ends_with "" ""))
          (tuple (includes "é" "e\u{301}") (includes "a\0b" "\0") (includes "Abc" "abc"))
          (tuple (ascii_upper "aZ0!éあ\0") (ascii_lower "aZ0!éあ\0")))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::text(""),
            Value::text("only"),
            Value::text("a\0bあ"),
            Value::text(""),
            Value::text(""),
            Value::text(","),
            Value::list(vec![Value::text("")]),
            Value::list(vec![
                Value::text(""),
                Value::text("a"),
                Value::text(""),
                Value::text(""),
            ]),
            Value::list(vec![Value::text(""), Value::text("a")]),
            Value::Bool(true),
            Value::Bool(true),
            Value::text("abc"),
            Value::text("\u{b}\u{a0}\u{3000}x\u{3000}\u{a0}\u{b}"),
            Value::text("a \t "),
            Value::text(" \t a"),
            Value::tuple(vec![
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(true),
            ]),
            Value::tuple(vec![
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(false),
            ]),
            Value::tuple(vec![Value::text("AZ0!éあ\0"), Value::text("az0!éあ\0"),]),
        ])
    );

    // 空区切り split（(split "" "") を含む）は実行時エラー [fn.text]
    for src in [
        r#"(import rin:text) (text.split "abc" "")"#,
        r#"(import rin:text) (text.split "" "")"#,
    ] {
        let err = eval(src).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime, "{src}: {err}");
        assert_eq!(err.rule(), "fn.text", "{src}: {err}");
    }
}

#[cfg(feature = "std-value")]
#[test]
fn rin_text_parse_i64_and_parse_f64_strict_rules_and_roundtrip() {
    let v = eval(
        r#"
        (import rin:text as *)
        (tuple
          (parse_i64 "0")
          (parse_i64 "-0")
          (parse_i64 "9223372036854775807")
          (parse_i64 "-9223372036854775808")
          (parse_i64 "1_000_000")
          (parse_i64 "9223372036854775808")
          (parse_i64 "-9223372036854775809")
          (parse_i64 "")
          (parse_i64 "+1")
          (parse_i64 " 1")
          (parse_i64 "1 ")
          (parse_i64 "1\0")
          (parse_i64 "0x10")
          (parse_i64 "1__0")
          (parse_i64 "_1")
          (parse_i64 "1_")
          (parse_i64 "-_1")
          (parse_i64 "1.0"))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::some(Value::Int(0)),
            Value::some(Value::Int(0)),
            Value::some(Value::Int(i64::MAX)),
            Value::some(Value::Int(i64::MIN)),
            Value::some(Value::Int(1_000_000)),
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
        ])
    );

    // parse_f64: 整数形（i64 範囲外含む）、小数形、指数形、特殊値、-0.0、拒否例
    let v = eval(
        r#"
        (import rin:text as *)
        (tuple
          (parse_f64 "1")
          (parse_f64 "-42")
          (parse_f64 "1_000")
          (parse_f64 "9223372036854775808")
          (parse_f64 "1_0.5_0")
          (parse_f64 "1.0e1_0")
          (parse_f64 "1.0e+3")
          (parse_f64 "1.0e-7")
          (parse_f64 "inf")
          (parse_f64 "-inf")
          (parse_f64 "1e3")
          (parse_f64 "1.0E3")
          (parse_f64 ".5")
          (parse_f64 "1.")
          (parse_f64 "1._5")
          (parse_f64 "1_.5")
          (parse_f64 "1.0e_3")
          (parse_f64 "1.0e+_3")
          (parse_f64 "1.0e3_")
          (parse_f64 "+1.0")
          (parse_f64 "1.0e400")
          (parse_f64 "1.0e9999999999999999999999999999")
          (parse_f64 "Inf")
          (parse_f64 "NaN")
          (parse_f64 " 1.0")
          (parse_f64 "1.0 ")
          (parse_f64 "1.0\0"))
        "#,
    )
    .unwrap();
    assert_eq!(
        v,
        Value::tuple(vec![
            Value::some(Value::Float(1.0)),
            Value::some(Value::Float(-42.0)),
            Value::some(Value::Float(1000.0)),
            Value::some(Value::Float(9223372036854775808.0)),
            Value::some(Value::Float(10.5)),
            Value::some(Value::Float(10_000_000_000.0)),
            Value::some(Value::Float(1000.0)),
            Value::some(Value::Float(1.0e-7)),
            Value::some(Value::Float(f64::INFINITY)),
            Value::some(Value::Float(f64::NEG_INFINITY)),
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
            Value::None,
        ])
    );

    // -0.0 の符号保存と nan / -nan、および to_text 往復
    for src in [
        r#"(import rin:text) (text.parse_f64 "-0")"#,
        r#"(import rin:text) (text.parse_f64 "-0.0")"#,
        r#"(import rin:text) (text.parse_f64 "-1.0e-1000")"#,
        r#"(import rin:text) (text.parse_f64 (to_text -0.0))"#,
    ] {
        let Value::Some(inner) = eval(src).unwrap() else {
            panic!("expected Some for {src}");
        };
        let Value::Float(x) = **inner else {
            panic!("expected Float for {src}");
        };
        assert_eq!(x, 0.0, "{src}");
        assert!(x.is_sign_negative(), "expected -0.0 for {src}");
    }
    for src in [
        r#"(import rin:text) (text.parse_f64 "nan")"#,
        r#"(import rin:text) (text.parse_f64 "-nan")"#,
        r#"(import rin:text) (text.parse_f64 (to_text nan))"#,
    ] {
        let Value::Some(inner) = eval(src).unwrap() else {
            panic!("expected Some for {src}");
        };
        let Value::Float(x) = **inner else {
            panic!("expected Float for {src}");
        };
        assert!(x.is_nan(), "expected NaN for {src}");
    }
    for x in [
        0.0,
        1.5,
        -42.25,
        1.0e21,
        1.0e-7,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let mut alloc = HeapAllocator;
        let builder = Builder::new(Config::default(), &mut alloc);
        let mut machine = builder.into_machine();
        let s = machine.call("to_text", &[Value::Float(x)]).unwrap();
        let parsed = machine.call_in("rin:text", "parse_f64", &[s]).unwrap();
        let Value::Some(inner) = parsed else {
            panic!("roundtrip failed for {x}");
        };
        let Value::Float(y) = **inner else {
            panic!("expected Float for {x}");
        };
        assert_eq!(y.to_bits(), x.to_bits(), "roundtrip mismatch for {x}");
    }
}

#[cfg(feature = "std-value")]
#[test]
fn rin_text_limits_steps_and_memory_are_errors_not_none() {
    // parse_i64 / parse_f64 は steps 不足で none にならず TooManySteps を返す
    for src in [
        r#"(import rin:text) (text.parse_i64 "12345678901234567890")"#,
        r#"(import rin:text) (text.parse_f64 "12345678901234567890.5")"#,
        r#"(import rin:text) (text.includes "aaaaaaaaaaaaaaaaaaaa" "bbbbbbbbbb")"#,
        r#"(import rin:text) (text.split "a,b,c,d,e,f,g,h" ",")"#,
        r#"(import rin:text) (text.concat "aaaaaaaaaa" "bbbbbbbbbb")"#,
        r#"(to_text "12345678901234567890")"#,
    ] {
        let mut alloc = HeapAllocator;
        let mut builder = Builder::new(
            Config {
                limits: Limits {
                    steps: 5,
                    ..Limits::default()
                },
                ..Config::default()
            },
            &mut alloc,
        );
        let err = builder.eval(src).unwrap_err();
        assert_eq!(err.kind, ErrorKind::TooManySteps, "{src}: {err}");
    }

    // メモリ上限不足は TooMuchMemory
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(
        Config {
            limits: Limits {
                memory_bytes: 200,
                ..Limits::default()
            },
            ..Config::default()
        },
        &mut alloc,
    );
    let err = builder
        .eval(r#"(import rin:text) (text.parse_f64 "1_0.5_0")"#)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::TooMuchMemory, "{err}");
}

#[test]
fn zero_heap_and_c_ffi_rin_text_and_to_text_without_import() {
    // ゼロヒープ Rust API（ArenaAllocator）で未 import のまま call_in_ref("rin:text", ...) / call_ref("to_text", ...)
    let mut buf = vec![0u8; 256 * 1024];
    let mut alloc = ArenaAllocator::new(&mut buf);
    let builder = Builder::new(Config::default(), &mut alloc);
    let mut machine = builder.into_machine();

    let s1 = machine.val_text("  hello  ").unwrap();
    let trimmed = machine
        .call_in_ref("rin:text", "trim", &[s1])
        .unwrap()
        .as_text()
        .unwrap()
        .to_owned();
    assert_eq!(trimmed, "hello");

    let n = machine.val_int(123);
    let txt = machine
        .call_ref("to_text", &[n])
        .unwrap()
        .as_text()
        .unwrap()
        .to_owned();
    assert_eq!(txt, "123");

    // 存在しないシンボルは [expr.module]
    let err = machine.call_in_ref("rin:text", "nope", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");

    // C FFI: rin_call_in("rin:text", ...) と rin_call("to_text", ...)（凍結前・凍結後）
    let r = rin_new(
        rin_config_default(),
        RinAllocator {
            alloc: None,
            dealloc: None,
            ctx: ptr::null_mut(),
        },
    );
    assert!(!r.is_null());
    let mod_text = CString::new("rin:text").unwrap();
    let fn_inc = CString::new("includes").unwrap();
    let fn_to_text = CString::new("to_text").unwrap();
    let s_hay = CString::new("hello world").unwrap();
    let s_ndl = CString::new("world").unwrap();

    let v_hay = unsafe { rin_text(r, s_hay.as_ptr()) };
    let v_ndl = unsafe { rin_text(r, s_ndl.as_ptr()) };
    let args = [v_hay as *const _, v_ndl as *const _];
    let res = unsafe { rin_call_in(r, mod_text.as_ptr(), fn_inc.as_ptr(), args.as_ptr(), 2) };
    assert!(res.ok);
    let mut b = false;
    assert!(unsafe { rin_as_bool(r, res.value, &mut b) });
    assert!(b);

    assert!(unsafe { rin_freeze(r) });
    let v_num = unsafe { rin_int(r, 99) };
    let num_args = [v_num as *const _];
    let res = unsafe { rin_call(r, fn_to_text.as_ptr(), num_args.as_ptr(), 1) };
    assert!(res.ok);
    let mut len_out: usize = 0;
    let ptr_out = unsafe { rin_as_text(r, res.value, &mut len_out) };
    assert!(!ptr_out.is_null());
    let s_out =
        unsafe { std::str::from_utf8(std::slice::from_raw_parts(ptr_out, len_out)).unwrap() };
    assert_eq!(s_out, "99");

    // 不存在シンボルは [expr.module]
    let fn_bad = CString::new("nope").unwrap();
    let res = unsafe { rin_call_in(r, mod_text.as_ptr(), fn_bad.as_ptr(), ptr::null(), 0) };
    assert!(!res.ok);
    let err = unsafe { &*rin_last_error(r) };
    assert_eq!(err.kind, RinErrorKind::Runtime);
    let rule = unsafe { CStr::from_ptr(err.rule) }.to_str().unwrap();
    assert_eq!(rule, "expr.module");

    // 読み込み段階で import した rin:text は凍結後の rin_eval に引き継がれる
    let r2 = rin_new(
        rin_config_default(),
        RinAllocator {
            alloc: None,
            dealloc: None,
            ctx: ptr::null_mut(),
        },
    );
    let build_src = CString::new("(import rin:text)").unwrap();
    assert!(unsafe { rin_build(r2, build_src.as_ptr()) }.ok);
    assert!(unsafe { rin_freeze(r2) });
    let eval_src = CString::new(r#"(text.ascii_upper "ok")"#).unwrap();
    let res = unsafe { rin_eval(r2, eval_src.as_ptr()) };
    assert!(res.ok);
    let mut len2: usize = 0;
    let ptr2 = unsafe { rin_as_text(r2, res.value, &mut len2) };
    assert!(!ptr2.is_null());
    let s2 = unsafe { std::str::from_utf8(std::slice::from_raw_parts(ptr2, len2)).unwrap() };
    assert_eq!(s2, "OK");

    unsafe { rin_drop(r, v_hay) };
    unsafe { rin_drop(r, v_ndl) };
    unsafe { rin_drop(r, v_num) };
    unsafe { rin_free(r) };
    unsafe { rin_free(r2) };
}
