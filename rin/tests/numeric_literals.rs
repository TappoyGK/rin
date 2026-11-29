use std::ffi::CString;
use std::ptr;

#[cfg(feature = "std-value")]
use rin::Limits;
use rin::ffi::{
    RinAllocator, RinErrorKind, rin_config_default, rin_drop, rin_free, rin_ident, rin_last_error,
    rin_new,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, parse_imports_iter};

#[test]
fn integer_radices_underscores_ranges_and_trailing_chars() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 正常系: 10・2・8・16進、`_` 区切り、先頭 `-`、`i64::MIN` / `i64::MAX`
    let cases: &[(&str, i64)] = &[
        ("0", 0),
        ("-0", 0),
        ("1_000_000", 1_000_000),
        ("-9_223_372_036_854_775_808", i64::MIN),
        ("9_223_372_036_854_775_807", i64::MAX),
        ("0b0", 0),
        ("0b1010_0101", 0b1010_0101),
        ("-0b101", -5),
        (
            "-0b10000000_00000000_00000000_00000000_00000000_00000000_00000000_00000000",
            i64::MIN,
        ),
        (
            "0b1111111_11111111_11111111_11111111_11111111_11111111_11111111_11111111",
            i64::MAX,
        ),
        ("0o0", 0),
        ("0o7_55", 0o755),
        ("-0o755", -0o755),
        ("-0o1000000000000000000000", i64::MIN),
        ("0o777777777777777777777", i64::MAX),
        ("0x0", 0),
        ("0xdead_BEEF", 0xdead_beef),
        ("0x1e3", 0x1e3),
        ("-0x10", -16),
        ("-0x8000_0000_0000_0000", i64::MIN),
        ("0x7fff_ffff_ffff_ffff", i64::MAX),
    ];
    for &(src, expected) in cases {
        let v = b
            .eval_ref(src)
            .unwrap_or_else(|e| panic!("failed for '{src}': {e}"));
        assert_eq!(v.as_int(), Some(expected), "src: {src}");
    }

    // 異常系: `_` 違反・大文字接頭辞・基数外数字・範囲外・直後の識別子文字
    let bad_ints = [
        "1__0",
        "1_",
        "-1_",
        "0b",
        "0o",
        "0x",
        "-0b",
        "-0o",
        "-0x",
        "0b_1",
        "0o_7",
        "0x_1",
        "0b1__0",
        "0o7__7",
        "0x1__f",
        "0b1_",
        "0o7_",
        "0x1_",
        "0B1",
        "0O7",
        "0X10",
        "0b102",
        "0o78",
        "0x1g",
        "0x1e-3",
        "0b1e3",
        "0x8000000000000000",
        "0o1000000000000000000000",
        "9223372036854775808",
        "-9223372036854775809",
        "-0x8000000000000001",
        "1a",
        "[1-2]",
        "0x1.0",
    ];
    for src in bad_ints {
        let err = b
            .eval_ref(src)
            .expect_err(&format!("expected [src.int] error for '{src}'"));
        assert_eq!(err.kind(), ErrorKind::Lex, "src: {src}, err: {err}");
        assert_eq!(err.rule(), "src.int", "src: {src}, err: {err}");
    }

    // 変数があっても 2 トークンに分割されず字句エラーになる
    b.eval_ref("(def a 5) (def b101 7) (def x10 3)").unwrap();
    for src in ["[1a]", "(+ 1a)", "0b101a", "[-0x10g]"] {
        let err = b
            .eval_ref(src)
            .expect_err(&format!("expected lex error for '{src}'"));
        assert_eq!(err.kind(), ErrorKind::Lex, "src: {src}, err: {err}");
    }
}

#[test]
fn float_literals_underscores_overflow_and_specials() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 正常系
    assert_eq!(b.eval_ref("1_0.5_0").unwrap().as_float(), Some(10.5));
    assert_eq!(b.eval_ref("1.0e1_0").unwrap().as_float(), Some(1.0e10));
    assert_eq!(b.eval_ref("1.0e+3").unwrap().as_float(), Some(1000.0));
    assert_eq!(b.eval_ref("1.0e-3").unwrap().as_float(), Some(0.001));
    assert_eq!(
        b.eval_ref("1.7976931348623157e308").unwrap().as_float(),
        Some(f64::MAX)
    );
    assert_eq!(
        b.eval_ref("5.0e-324").unwrap().as_float(),
        Some(f64::from_bits(1))
    );
    let neg_zero = b.eval_ref("-0.0").unwrap().as_float().unwrap();
    assert!(neg_zero == 0.0 && neg_zero.is_sign_negative());
    let underflow_neg = b.eval_ref("-1.0e-400").unwrap().as_float().unwrap();
    assert!(underflow_neg == 0.0 && underflow_neg.is_sign_negative());
    assert_eq!(
        b.eval_ref("-inf").unwrap().as_float(),
        Some(f64::NEG_INFINITY)
    );
    assert!(b.eval_ref("-nan").unwrap().as_float().unwrap().is_nan());

    // `-inf` / `-nan` は束縛位置では識別子でないため構文エラー（`[src.keywords]` ではない）
    for src in ["(let (-inf 1) 1)", "(def -nan 1)"] {
        let err = b.eval_ref(src).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Parse, "src: {src}");
        assert_eq!(err.rule(), "src.syntax", "src: {src}");
    }
    // `-info` / `-nanx` / `_1` は識別子のまま
    assert_eq!(
        b.eval_ref("(let (_1 10 -info 20 -nanx 30) (+ _1 -info -nanx))")
            .unwrap()
            .as_int(),
        Some(60)
    );

    // 異常系: 小数点必須・小文字 e 限定・`_` 規則・オーバーフロー・直後の文字
    for src in [
        "1e3", "1E3", "1.0E3", ".5", "-.5", "1.", "1.e3", "1_.5", "1._5", "1__0.5", "1.5_",
        "1.5__0", "1.0e_3", "1.0e+_3", "1.0e-_3", "1.0e3_", "1.0e1__0", "1.0e", "1.0e+", "1.0a",
        "1.0-2", "1.0.2", "1.0e400", "-1.0e400",
    ] {
        let err = b
            .eval_ref(src)
            .expect_err(&format!("expected [src.float] error for '{src}'"));
        assert_eq!(err.kind(), ErrorKind::Lex, "src: {src}, err: {err}");
        assert_eq!(err.rule(), "src.float", "src: {src}, err: {err}");
    }

    // parse_imports_iter も `-inf` / `-nan` を評価側と同じく [src.syntax] で拒否
    for src in ["(import -inf)", "(import -nan)"] {
        let parse_err = parse_imports_iter(src).next().unwrap().unwrap_err();
        let eval_err = b.eval_ref(src).unwrap_err();
        assert_eq!(parse_err.kind, eval_err.kind(), "src: {src}");
        assert_eq!(parse_err.rule(), eval_err.rule(), "src: {src}");
        assert_eq!(parse_err.at, eval_err.at(), "src: {src}");
        assert_eq!(parse_err.message(), eval_err.message(), "src: {src}");
    }
}

#[test]
fn ident_boundary_zero_heap_and_c_ffi() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    let rejected = [
        "",
        "1",
        "1a",
        "-1",
        "-1e3",
        "-1_",
        "-9223372036854775809",
        "-0x10",
        "true",
        "false",
        "none",
        "inf",
        "nan",
        "-inf",
        "-nan",
    ];
    let accepted = ["_1", "-info", "-nanx", "-", "if", "and", "or"];

    for s in rejected {
        // ゼロヒープ Rust API: val_ident
        let err = b
            .val_ident(s)
            .expect_err(&format!("val_ident should reject '{s}'"));
        assert_eq!(err.kind(), ErrorKind::Runtime, "ident: {s}");
        assert_eq!(err.rule(), "host.value", "ident: {s}");
    }
    for s in accepted {
        let v = b
            .val_ident(s)
            .unwrap_or_else(|e| panic!("val_ident should accept '{s}': {e}"));
        assert_eq!(b.value_ref(v).as_ident(), Some(s));
        b.release_val(v);
    }

    // パターンの `'ident` でもリテラル語 7 種を構文エラーとして拒否する
    for lit in ["true", "false", "none", "inf", "nan", "-inf", "-nan"] {
        let src = format!("(match 'a ('{lit} 1) (_ 0))");
        let err = b
            .eval_ref(&src)
            .expect_err(&format!("pattern ''{lit} should be rejected"));
        assert_eq!(err.kind(), ErrorKind::Parse, "pattern: '{lit}");
        assert_eq!(err.rule(), "src.syntax", "pattern: '{lit}");
        assert_eq!(
            err.message(),
            "expected identifier after ''' in pattern",
            "pattern: '{lit}"
        );
    }
    for ok_ident in ["_1", "-info", "-nanx", "if"] {
        let src = format!("(match '{ok_ident} ('{ok_ident} 1) (_ 0))");
        let v = b
            .eval_ref(&src)
            .unwrap_or_else(|e| panic!("pattern ''{ok_ident} should succeed: {e}"));
        assert_eq!(v.as_int(), Some(1), "pattern: '{ok_ident}");
    }

    // C FFI: rin_ident
    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    unsafe {
        let r = rin_new(rin_config_default(), default_alloc);
        assert!(!r.is_null());
        for s in rejected {
            let cs = CString::new(s).unwrap();
            assert!(rin_ident(r, cs.as_ptr()).is_null(), "rin_ident '{s}'");
            let err = &*rin_last_error(r);
            assert_eq!(err.kind, RinErrorKind::Host, "rin_ident '{s}'");
        }
        for s in accepted {
            let cs = CString::new(s).unwrap();
            let v = rin_ident(r, cs.as_ptr());
            assert!(!v.is_null(), "rin_ident '{s}'");
            rin_drop(r, v);
        }
        rin_free(r);
    }
}

#[cfg(feature = "std-value")]
#[test]
fn value_ident_display_roundtrip_and_formatter() {
    use rin::{Value, eval, eval_with, fmt::format};

    // Value::Ident 境界検査
    for bad in [
        "-1", "-1e3", "true", "false", "none", "inf", "nan", "-inf", "-nan",
    ] {
        let err =
            eval_with("x", &[("x", "ident", Value::ident(bad))], Limits::default()).unwrap_err();
        assert_eq!(err.rule(), "host.value", "Value::Ident('{bad}')");
    }
    for good in ["_1", "-info", "-nanx", "if"] {
        let v = eval_with(
            "x",
            &[("x", "ident", Value::ident(good))],
            Limits::default(),
        )
        .unwrap();
        assert_eq!(v, Value::ident(good));
    }

    // [value.display] f64 往復保証（最大有限値・最小正非正規化数・-0.0・±inf・リスト・NaN）
    let f64_samples = [
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        -f64::from_bits(1),
        0.0,
        -0.0,
        1.0,
        -1.0,
        1.5e-8,
        1.0e21,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for x in f64_samples {
        let displayed = Value::Float(x).to_string();
        let reparsed = eval(&displayed)
            .unwrap_or_else(|e| panic!("failed to reparse '{displayed}' for {x:?}: {e}"));
        let Value::Float(y) = reparsed else {
            panic!("expected Float for '{displayed}', got {reparsed:?}");
        };
        assert_eq!(
            x.to_bits(),
            y.to_bits(),
            "bit mismatch on roundtrip for '{displayed}'"
        );
    }
    // NaN の表示 `nan` は読み直すと NaN になる
    let nan_disp = Value::Float(f64::NAN).to_string();
    assert_eq!(nan_disp, "nan");
    let Value::Float(nan_re) = eval(&nan_disp).unwrap() else {
        panic!("expected Float(NaN)");
    };
    assert!(nan_re.is_nan());

    // リストを含む複合値の往復
    let list_val = Value::list(vec![
        Value::Float(f64::MAX),
        Value::Float(f64::from_bits(1)),
        Value::Float(-0.0),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
    ]);
    let list_disp = list_val.to_string();
    let list_re = eval(&list_disp).unwrap();
    assert_eq!(list_re.to_string(), list_disp);

    // フォーマッタが 2・8・16 進と -inf / -nan をそのまま保持する
    let src = "[0b1010_0101 -0o755 0xFF_00 -0x8000000000000000 -inf -nan]\n";
    let formatted = format(src).unwrap();
    assert_eq!(formatted, src);
    assert_eq!(format(&formatted).unwrap(), formatted);
}
