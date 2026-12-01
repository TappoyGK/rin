use std::ffi::{CStr, CString};
use std::ptr;

#[cfg(feature = "std-value")]
use rin::Limits;
use rin::ffi::{
    RinAllocator, RinBinding, RinErrorKind, RinResolvedBinding, RinType, rin_bind,
    rin_bind_resolved, rin_bool, rin_call, rin_config_default, rin_drop, rin_eval_with,
    rin_eval_with_resolved, rin_free, rin_freeze, rin_int, rin_last_error, rin_new,
    rin_resolve_type,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, Span};

const ALL_KEYWORDS: [&str; 32] = [
    "def",
    "defn",
    "defschema",
    "fn",
    "let",
    "if",
    "when",
    "match",
    "with",
    "import",
    "export",
    "quote",
    "quasiquote",
    "unquote",
    "unquote_splicing",
    "tuple",
    "field",
    "index",
    "variant",
    "struct",
    "true",
    "false",
    "none",
    "some",
    "ok",
    "err",
    "inf",
    "nan",
    "and",
    "or",
    "deftest",
    "->",
];

fn assert_parse_keyword_err_at(source: &str, expected_line: usize, expected_col: usize) {
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let err = builder
        .eval_ref(source)
        .expect_err(&format!("expected parse error for: {source}"));
    assert_eq!(err.kind(), ErrorKind::Parse, "source: {source}");
    assert_eq!(err.rule(), "src.keywords", "source: {source}");
    assert_eq!(
        err.at(),
        Span {
            line: expected_line,
            col: expected_col
        },
        "source: {source}"
    );
}

fn assert_parse_keyword_err(source: &str, expected_col: usize) {
    assert_parse_keyword_err_at(source, 1, expected_col);
}

#[test]
fn all_32_keywords_rejected_in_all_source_binding_positions() {
    for kw in ALL_KEYWORDS {
        assert_parse_keyword_err(&format!("(def {kw} 1)"), 6);
        assert_parse_keyword_err(&format!("(def {kw} i64 1)"), 6);
        assert_parse_keyword_err(&format!("(defn {kw} () -> i64 1)"), 7);
        assert_parse_keyword_err(&format!("(defn f (({kw} i64)) -> i64 1)"), 11);
        assert_parse_keyword_err(&format!("(defn f ((x i64) ({kw} i64)) -> i64 1)"), 19);
        assert_parse_keyword_err(&format!("(fn ({kw}) 1)"), 6);
        assert_parse_keyword_err(&format!("(fn (x {kw}) 1)"), 8);
        assert_parse_keyword_err(&format!("(fn (({kw} i64)) -> i64 1)"), 7);
        assert_parse_keyword_err(&format!("(fn ((x i64) ({kw} i64)) -> i64 1)"), 15);
        assert_parse_keyword_err(&format!("(let ({kw} 1) 0)"), 7);
        assert_parse_keyword_err(&format!("(let (x 1 {kw} 2) 0)"), 11);
        if kw != "->" {
            assert_parse_keyword_err(&format!("(import {kw})"), 9);
            assert_parse_keyword_err(&format!("(import game/{kw})"), 9);
        }
        assert_parse_keyword_err(&format!("(import a as {kw})"), 14);
        assert_parse_keyword_err(&format!("(match some(1) (some({kw}) 1) (none 0))"), 22);
        assert_parse_keyword_err(&format!("(match ok(1) (ok({kw}) 1) (err(_) 0))"), 18);
        assert_parse_keyword_err(&format!("(match err(1) (err({kw}) 1) (ok(_) 0))"), 20);
        assert_parse_keyword_err(&format!("(match x (E.A({kw}) 1))"), 15);
        assert_parse_keyword_err(&format!("(match x (m.E.A({kw}) 1))"), 17);
        for dt in ["i64", "f64", "bool", "char", "text", "ident", "list"] {
            assert_parse_keyword_err(&format!("(match '1 ({dt}({kw}) 1) (_ 0))"), 13 + dt.len());
        }
        if !matches!(kw, "true" | "false" | "none") {
            assert_parse_keyword_err(&format!("(match 1 ({kw} 1))"), 11);
        }
    }
    // 2 行目以降の行・列位置の検証
    assert_parse_keyword_err_at("(def x 1)\n  (let (if 1) if)", 2, 9);
    assert_parse_keyword_err_at("(def x 1)\n(def y 2)\n    (defn and () -> i64 0)", 3, 11);
}

#[test]
fn keyword_binding_checked_before_eval_in_dead_code_and_unquote() {
    assert_parse_keyword_err("(if false (let (if 1) if) 42)", 17);
    assert_parse_keyword_err("(defn unused () -> i64 (let (and 1) 0)) 42", 30);
    assert_parse_keyword_err("`(a ,(let (if 1) if))", 12);
    assert_parse_keyword_err("`(a ,@(let (or []) or))", 13);
}

#[test]
fn allowed_non_binding_contexts_and_non_keywords() {
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let src = r#"
(defschema Box (struct Box (if i64) (and bool)))
(let (b Box { if: 7 and: true }
      b2 (with b { if: 9 })
      check 1
      check_eq 2
      i64 3
      list 4
      open_struct 5
      as 6)
  (and
    (== 'if 'if)
    (== 'and 'and)
    (== (quote (def if 1)) ['def 'if 1])
    (== `(let (if 1) if) ['let ['if 1] 'if])
    (== (text->ident "if") some('if))
    (== b.if 7)
    (== b.and true)
    (== b2.if 9)
    (== (match true (true 1) (false 0)) 1)
    (== (match none (none 0) (some(_) 1)) 0)
    (== (fold and true [true false]) false)
    (== (fold or false [false true]) true)
    (== (and false (== (/ 1 0) 1)) false)
    (== (or true (== (/ 1 0) 1)) true)
    (== (+ check check_eq i64 list open_struct as) 21)))
"#;
    let res = builder.eval_ref(src).expect("allowed contexts should pass");
    assert_eq!(res.as_bool(), Some(true));

    // not は予約語ではないため局所束縛でシャドーイングできる（イシュー「現在の問題 2」）
    let res = builder
        .eval_ref("(let (not (fn ((p i64)) -> i64 (+ p 1))) (not 1))")
        .expect("shadowing not should succeed");
    assert_eq!(res.as_int(), Some(2));

    // 関数値として呼ぶ and・or は短絡評価しない
    let err = builder
        .eval_ref("(let (f and) (f false (== (/ 1 0) 1)))")
        .expect_err("first-class and must evaluate all args");
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "op.arith");

    let err = builder
        .eval_ref("(let (f or) (f true (== (/ 1 0) 1)))")
        .expect_err("first-class or must evaluate all args");
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "op.arith");
}

#[test]
fn zero_heap_host_api_rejects_all_keywords_without_running_source_or_mutating_env() {
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let ty_i64 = builder.resolve_type("i64").expect("resolve i64");
    let one = builder.val_int(1);

    for kw in ALL_KEYWORDS {
        let err = builder
            .bind_val(kw, "i64", one)
            .expect_err(&format!("bind_val(&str) should reject {kw}"));
        assert_eq!(err.kind(), ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at(), Span::default());

        let err = builder
            .bind_val(kw, ty_i64, one)
            .expect_err(&format!("bind_val(TypeHandle) should reject {kw}"));
        assert_eq!(err.kind(), ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at(), Span::default());
    }

    // 失敗した bind により環境が壊れていないこと
    assert_eq!(
        builder.eval_ref("(if true 10 20)").unwrap().as_int(),
        Some(10)
    );

    let mut machine = builder.into_machine();
    let one = machine.val_int(1);
    for kw in ALL_KEYWORDS {
        // ソースにゼロ除算が含まれていても、評価前に src.keywords で拒否される
        let err = machine
            .eval_with_vals("(/ 1 0)", &[(kw, "i64", one)])
            .expect_err(&format!("eval_with_vals(&str) should reject {kw}"));
        assert_eq!(err.kind(), ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at(), Span::default());

        let err = machine
            .eval_with_vals("(/ 1 0)", &[(kw, ty_i64, one)])
            .expect_err(&format!("eval_with_vals(TypeHandle) should reject {kw}"));
        assert_eq!(err.kind(), ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at(), Span::default());
    }

    // call("and", ...) は予約語でも組み込み関数呼び出しとして許可される
    let t = machine.val_bool(true);
    let f = machine.val_bool(false);
    assert_eq!(
        machine.call_ref("and", &[t, f]).unwrap().as_bool(),
        Some(false)
    );
    assert_eq!(
        machine.call_ref("or", &[t, f]).unwrap().as_bool(),
        Some(true)
    );

    // 予約語より前の束縛に型の誤りや無効な TypeHandle があっても [src.keywords] が優先される
    let err = machine
        .eval_with_vals("7", &[("a", "Nosuch", one), ("if", "i64", one)])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at(), Span::default());

    let mut other_alloc = HeapAllocator;
    let mut other_builder = Builder::new(Config::default(), &mut other_alloc);
    let foreign_ty = other_builder.resolve_type("i64").expect("foreign i64");
    let err = machine
        .eval_with_vals("7", &[("a", foreign_ty, one), ("if", ty_i64, one)])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at(), Span::default());
}

#[cfg(feature = "std-value")]
#[test]
fn std_value_host_api_rejects_keywords() {
    use rin::{Value, eval_with};

    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let ty_i64 = builder.resolve_type("i64").expect("resolve i64");

    for kw in ["if", "and", "or", "true", "deftest", "->"] {
        let err = builder.bind(kw, "i64", &Value::Int(1)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at, Span::default());

        let err = builder.bind(kw, ty_i64, &Value::Int(1)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at, Span::default());

        let err =
            eval_with("(/ 1 0)", &[(kw, "i64", Value::Int(1))], Limits::default()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at, Span::default());
    }

    let mut machine = builder.freeze().unwrap();
    for kw in ["if", "and", "or", "true", "deftest", "->"] {
        let err = machine
            .eval_with("(/ 1 0)", &[(kw, "i64", Value::Int(1))])
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at, Span::default());

        let err = machine
            .eval_with("(/ 1 0)", &[(kw, ty_i64, Value::Int(1))])
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Runtime);
        assert_eq!(err.rule(), "src.keywords");
        assert_eq!(err.at, Span::default());
    }

    // std-value 経路でも、予約語より前の束縛に型の誤りや別環境の TypeHandle があっても [src.keywords] が優先される
    let err = machine
        .eval_with(
            "7",
            &[("a", "Nosuch", Value::Int(1)), ("if", "i64", Value::Int(1))],
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at, Span::default());

    let mut other_alloc = HeapAllocator;
    let mut other_builder = Builder::new(Config::default(), &mut other_alloc);
    let foreign_ty = other_builder.resolve_type("i64").expect("foreign i64");
    let err = machine
        .eval_with(
            "7",
            &[
                ("a", foreign_ty, Value::Int(1)),
                ("if", ty_i64, Value::Int(1)),
            ],
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at, Span::default());

    let err = eval_with(
        "7",
        &[("a", "Nosuch", Value::Int(1)), ("if", "i64", Value::Int(1))],
        Limits::default(),
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at, Span::default());

    // TypeHandle 版 eval_with で先行束縛の pool.import が OOM 失敗しても、後ろに予約語があれば [src.keywords] が返る
    let mut small_alloc = HeapAllocator;
    let mut small_builder = Builder::new(
        Config {
            limits: Limits {
                memory_bytes: 256 * 1024,
                ..Limits::default()
            },
            ..Config::default()
        },
        &mut small_alloc,
    );
    let ty_text = small_builder.resolve_type("text").expect("resolve text");
    let ty_small_i64 = small_builder.resolve_type("i64").expect("resolve i64");
    let mut small_machine = small_builder.freeze().unwrap();
    let big_text = Value::Text("a".repeat(4 * 1024 * 1024).into());
    let err = small_machine
        .eval_with(
            "7",
            &[
                ("a", ty_text, big_text),
                ("if", ty_small_i64, Value::Int(1)),
            ],
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime);
    assert_eq!(err.rule(), "src.keywords");
    assert_eq!(err.at, Span::default());
}

#[test]
fn c_ffi_rejects_keywords_on_bind_and_eval_with() {
    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    unsafe {
        let r = rin_new(rin_config_default(), default_alloc);
        assert!(!r.is_null());

        let mut ty_i64 = RinType { id: 0, env_id: 0 };
        let ty_str = CString::new("i64").unwrap();
        assert!(rin_resolve_type(r, ty_str.as_ptr(), &mut ty_i64));

        let val = rin_int(r, 1);
        assert!(!val.is_null());

        for kw in ["if", "and", "or", "true", "deftest", "->"] {
            let name = CString::new(kw).unwrap();

            assert!(!rin_bind(r, name.as_ptr(), ty_str.as_ptr(), val));
            let err = &*rin_last_error(r);
            assert_eq!(err.kind, RinErrorKind::Runtime);
            assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "src.keywords");
            assert_eq!((err.line, err.col), (0, 0));

            assert!(!rin_bind_resolved(r, name.as_ptr(), ty_i64, val));
            let err = &*rin_last_error(r);
            assert_eq!(err.kind, RinErrorKind::Runtime);
            assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "src.keywords");
            assert_eq!((err.line, err.col), (0, 0));
        }

        assert!(rin_freeze(r));
        let div0 = CString::new("(/ 1 0)").unwrap();
        for kw in ["if", "and", "or", "true", "deftest", "->"] {
            let name = CString::new(kw).unwrap();

            let b = RinBinding {
                name: name.as_ptr(),
                type_expr: ty_str.as_ptr(),
                value: val,
            };
            let res = rin_eval_with(r, div0.as_ptr(), &b, 1);
            assert!(!res.ok);
            let err = &*rin_last_error(r);
            assert_eq!(err.kind, RinErrorKind::Runtime);
            assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "src.keywords");
            assert_eq!((err.line, err.col), (0, 0));

            let rb = RinResolvedBinding {
                name: name.as_ptr(),
                ty: ty_i64,
                value: val,
            };
            let res = rin_eval_with_resolved(r, div0.as_ptr(), &rb, 1);
            assert!(!res.ok);
            let err = &*rin_last_error(r);
            assert_eq!(err.kind, RinErrorKind::Runtime);
            assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "src.keywords");
            assert_eq!((err.line, err.col), (0, 0));
        }

        // rin_call("and", ...) は引き続き許可される
        let fn_and = CString::new("and").unwrap();
        let t = rin_bool(r, true);
        let f = rin_bool(r, false);
        let args = [t as *const _, f as *const _];
        let res = rin_call(r, fn_and.as_ptr(), args.as_ptr(), 2);
        assert!(res.ok);

        rin_drop(r, t);
        rin_drop(r, f);
        rin_drop(r, val);
        rin_free(r);
    }
}
