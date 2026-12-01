use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RinAllocator, RinErrorKind, RinImportKind, RinImportNameSlice, RinImportSpec, RinModuleSource,
    rin_as_int, rin_build, rin_config_default, rin_eval, rin_free, rin_freeze, rin_last_error,
    rin_load, rin_load_modules, rin_new, rin_parse_imports,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, ImportKindRef, Span, parse_imports_iter};

#[test]
fn path_validation_and_rin_prefix_reservation() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    for bad in [
        "", "/a", "a/", "a//b", "A/b", "a/B", "a-b", "a:b:c", "std:", ":a", ".", "..", "a/.",
        "rin:io", "rin:core",
    ] {
        let err = b
            .load_module_ref(bad, "(def x 1)")
            .expect_err(&format!("expected error for path '{bad}'"));
        assert_eq!(err.kind(), ErrorKind::Runtime, "path: {bad}");
        assert_eq!(err.rule(), "expr.module", "path: {bad}");
        assert_eq!(err.at(), Span::default(), "path: {bad}");
    }

    // パス位置では予約語と同じ綴りを許容する
    b.load_module_ref("game/match", "(def score 42)").unwrap();
    b.load_module_ref("true", "(def ok_v 7)").unwrap();
    b.load_module_ref("std:gui/window", "(def width 800)")
        .unwrap();

    // 末尾名が予約語の (import game/match) は [src.keywords] の構文エラー
    let err = b.eval_ref("(import game/match)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Parse);
    assert_eq!(err.rule(), "src.keywords");

    // 別名指定や非修飾取り込みは受理される
    b.eval_ref("(import game/match as m) (import true as t) (import std:gui/window)")
        .unwrap();
    assert_eq!(
        b.eval_ref("(+ m.score (+ t.ok_v window.width))")
            .unwrap()
            .as_int(),
        Some(849)
    );

    // `:`・`/` の前後の空白や不正なパス・別名は構文エラー
    for bad_src in [
        "(import std :gui/window)",
        "(import std: gui/window)",
        "(import a / b)",
        "(import a:b:c)",
        "(import a/b ())",
        "(import a/b as BadAlias)",
        "(import a/b as a-b)",
    ] {
        let err = b
            .eval_ref(bad_src)
            .expect_err(&format!("expected parse error for: {bad_src}"));
        assert_eq!(err.kind(), ErrorKind::Parse, "src: {bad_src}");
        assert_eq!(err.rule(), "expr.module", "src: {bad_src}");
    }

    // 指摘 1 / 段階 2 指摘 5: `(import ./a)` / `(import .a)` / `(import.a)` や
    // 特殊形式キーワード直後に `.` が続く形も未知名の型エラーではなく構文エラーとして報告される
    for (src, col) in [
        ("(import ./a)", 9),
        ("(import .a)", 9),
        ("(import.a)", 8),
        ("(import.a/b)", 8),
        ("(def w0 1) (import ./a)", 20),
        ("(def.a 1)", 5),
        ("(if.a 1 2 3)", 4),
        ("(if . a 1 2 3)", 5),
        ("(let.a (x 1) x)", 5),
    ] {
        let err = b
            .eval_ref(src)
            .expect_err(&format!("expected parse error for: {src}"));
        assert_eq!(err.kind(), ErrorKind::Parse, "src: {src}, err: {err}");
        assert_eq!(err.at(), Span { line: 1, col }, "src: {src}, err: {err}");
    }
    for (src, col) in [("(import ./a)", 9), ("(import.a)", 8), ("(import -1)", 9)] {
        let parse_err = parse_imports_iter(src)
            .next()
            .unwrap()
            .expect_err(&format!("expected parse_imports_iter error for {src}"));
        assert_eq!(parse_err.kind, ErrorKind::Parse, "src: {src}");
        assert_eq!(parse_err.rule(), "src.syntax", "src: {src}");
        assert_eq!(parse_err.at, Span { line: 1, col }, "src: {src}");

        let eval_err = b
            .eval_ref(src)
            .expect_err(&format!("expected eval_ref error for {src}"));
        assert_eq!(eval_err.kind(), ErrorKind::Parse, "src: {src}");
        assert_eq!(eval_err.rule(), "src.syntax", "src: {src}");
        assert_eq!(eval_err.at(), Span { line: 1, col }, "src: {src}");
    }

    // 段階 4 指摘 1: パスの直後に `-` と数字が続く場合もパニックせず [expr.module] 構文エラー
    for src in ["(import a -1)", "(import a -1 as b)"] {
        let parse_err = parse_imports_iter(src)
            .next()
            .unwrap()
            .expect_err(&format!("expected parse_imports_iter error for {src}"));
        assert_eq!(parse_err.kind, ErrorKind::Parse, "src: {src}");
        assert_eq!(parse_err.rule(), "expr.module", "src: {src}");
        assert_eq!(parse_err.at, Span { line: 1, col: 11 }, "src: {src}");

        let eval_err = b
            .eval_ref(src)
            .expect_err(&format!("expected eval_ref error for {src}"));
        assert_eq!(eval_err.kind(), ErrorKind::Parse, "src: {src}");
        assert_eq!(eval_err.rule(), "expr.module", "src: {src}");
        assert_eq!(eval_err.at(), Span { line: 1, col: 11 }, "src: {src}");

        let c_src = CString::new(src).unwrap();
        let mut imp_count = 99usize;
        let mut name_count = 99usize;
        let rc = unsafe {
            rin_parse_imports(
                ptr::null_mut(),
                c_src.as_ptr(),
                ptr::null_mut(),
                0,
                &mut imp_count,
                ptr::null_mut(),
                0,
                &mut name_count,
            )
        };
        assert_eq!(rc, -1, "src: {src}");
        assert_eq!(imp_count, 99, "src: {src}");
        assert_eq!(name_count, 99, "src: {src}");
    }

    // 段階 5 指摘 1: FF (U+000C) を空白として読み飛ばす（取りこぼさない）
    let ff_src = "\x0c(import a/util)\x0c(import\x0cb/util)";
    let ff_paths: Vec<&str> = parse_imports_iter(ff_src)
        .map(|item| item.expect("FF whitespace should be skipped").path)
        .collect();
    assert_eq!(ff_paths, vec!["a/util", "b/util"]);

    // 段階 5 指摘 2: 不正な import 群で parse_imports_iter と Builder::eval_ref の
    // kind / rule / at / message がすべて一致することを確認
    for src in [
        "(import a: b)",
        "(import rin: )",
        "(import rin:io :io)",
        "(import std :gui/window)",
        "(import a:b:c)",
        "(import a')",
        "(import a as b')",
        "(import a (b'))",
        "(import a as' b)",
        "(import' a)",
        "(import ./a)",
        "(import .a)",
        "(import.a)",
        "(import -1)",
        "(import 1a)",
        "(import -1a)",
        "(import a -1)",
        "(import a -1a)",
        "(import a as 1a)",
        "(import a (1a))",
        "(import a as 0x)",
        "(import .5)",
        "(import a as b 1a)",
        "(import a as * 0x)",
        "(import a (x) 1.0e400)",
        "(import a as b.5)",
        "(import -.5)",
        "(import a as -.5)",
        "(import a -.5)",
        "(import a (-.5))",
        "(import a / util)",
        "(import A/b)",
        "(import a/b ())",
        "(import a/b as BadAlias)",
        "(import a/b as if)",
        "(import game/match)",
    ] {
        let parse_err = parse_imports_iter(src)
            .next()
            .unwrap()
            .expect_err(&format!("expected parse_imports_iter error for {src}"));
        let eval_err = b
            .eval_ref(src)
            .expect_err(&format!("expected eval_ref error for {src}"));
        assert_eq!(parse_err.kind, eval_err.kind(), "kind mismatch for {src}");
        assert_eq!(parse_err.rule(), eval_err.rule(), "rule mismatch for {src}");
        assert_eq!(parse_err.at, eval_err.at(), "span mismatch for {src}");
        assert_eq!(
            parse_err.message(),
            eval_err.message(),
            "message mismatch for {src}"
        );
    }

    // `rin:core` からの列挙取り込みでは `and`/`or` が例外として受理される（他モジュールでは [src.keywords]）
    b.eval_ref("(import rin:core (and or))").unwrap();
    assert!(
        parse_imports_iter("(import rin:core (and or))")
            .next()
            .unwrap()
            .is_ok()
    );
    let parse_err = parse_imports_iter("(import other (and))")
        .next()
        .unwrap()
        .expect_err("expected keyword error for other (and)");
    assert_eq!(parse_err.kind, ErrorKind::Parse);
    assert_eq!(parse_err.rule(), "src.keywords");
}

#[test]
fn four_import_forms_types_no_reexport_and_frozen_inheritance() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    b.load_modules_ref(&[
        (
            "game/types",
            r#"
            (defschema HitCtx (struct HitCtx (dmg i64)))
            (defschema Elem (variant Elem (Fire i64) (Ice)))
            (defn clamp ((v i64)) -> i64 (if (< v 0) 0 v))
            (def hidden 999)
            (export HitCtx Elem clamp)
            "#,
        ),
        (
            "game/logic",
            r#"
            (import game/types as t)
            (import game/types (HitCtx Elem clamp))
            (defn apply ((c HitCtx) (e Elem)) -> i64
              (match e
                (Elem.Fire(n) (clamp (+ c.dmg n)))
                (Elem.Ice (t.clamp c.dmg))))
            "#,
        ),
        ("a/util", "(def val 10) (defn tag () -> i64 1)"),
        ("b/util", "(def val 20) (defn tag () -> i64 2)"),
    ])
    .unwrap();

    // 非修飾 import したシンボルは再公開されない（暗黙でも明示でも不可）
    let err = b
        .load_module_ref("bad/reexp", "(import a/util (val)) (export val)")
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // 同一モジュールに対する修飾 + 列挙 + as * の併用と重複無操作
    b.eval_ref(
        r#"
        (import game/types as gt)
        (import game/types (HitCtx HitCtx))
        (import game/types as *)
        (import game/logic)
        (import a/util as a)
        (import b/util as b)
        (def ctx HitCtx { dmg: 12 })
        "#,
    )
    .unwrap();

    // 型同一性：gt.HitCtx と非修飾 HitCtx は同一型として扱われる
    assert_eq!(
        b.eval_ref("(logic.apply ctx gt.Elem.Fire(5))")
            .unwrap()
            .as_int(),
        Some(17)
    );
    assert_eq!(
        b.eval_ref("(logic.apply gt.HitCtx { dmg: -3 } Elem.Ice)")
            .unwrap()
            .as_int(),
        Some(0)
    );

    // 凍結後：読み込み段階で大域 import した別名・非修飾値・非修飾型が引き継がれる
    let mut m = b.into_machine();
    assert_eq!(
        m.eval_ref("(+ (logic.apply HitCtx { dmg: a.val } Elem.Fire(b.val)) (clamp -1))")
            .unwrap()
            .as_int(),
        Some(30)
    );
    // game/logic が内部で import した clamp は game/logic からは再公開されない
    let err = m.eval_ref("logic.clamp").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
}

#[test]
fn collision_rules_and_leading_only_import() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    b.load_modules_ref(&[
        ("a/m", "(defschema T (struct T (x i64))) (def v 1)"),
        ("b/m", "(defschema T (struct T (x i64))) (def v 1)"),
    ])
    .unwrap();

    // 異なるモジュールからの同名非修飾 import は [expr.module]
    let err = b.eval_ref("(import a/m (v)) (import b/m (v))").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    let err = b
        .eval_ref("(import a/m as *) (import b/m as *)")
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    let err = b.eval_ref("(import a/m (T)) (import b/m (T))").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // 異なるモジュールへの同じ別名は [expr.module]
    let err = b.eval_ref("(import a/m) (import b/m)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // 後続の def / defn / defschema との衝突はそれぞれの宣言規則名で報告される
    let err = b.eval_ref("(import a/m (v)) (def v 2)").unwrap_err();
    assert_eq!(err.rule(), "expr.def");
    let err = b
        .eval_ref("(import a/m (v)) (defn v () -> i64 2)")
        .unwrap_err();
    assert_eq!(err.rule(), "expr.defn");
    let err = b
        .eval_ref("(import a/m (T)) (defschema T (struct T (x i64)))")
        .unwrap_err();
    assert_eq!(err.rule(), "type.defschema");

    // 先頭以外の import は構文エラー [expr.module]
    let err = b.eval_ref("(def x 1) (import a/m)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Parse);
    assert_eq!(err.rule(), "expr.module");

    // 未知の rin: モジュールは [expr.module]
    let err = b.eval_ref("(import rin:unknown)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    // 指摘 2: 既存定義との衝突診断に取り込み先モジュールパスが出る
    b.eval_ref("(def v 1) (def zz 1)").unwrap();
    let err = b.eval_ref("(import a/m as *)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("from 'a/m'") && err.message().contains("1:1"),
        "unexpected message: {}",
        err.message()
    );
    let err = b.eval_ref("(import a/m (v))").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("from 'a/m'") && err.message().contains("1:1"),
        "unexpected message: {}",
        err.message()
    );
    let err = b.eval_ref("(import a/m as zz)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("for 'a/m'") && err.message().contains("1:1"),
        "unexpected message: {}",
        err.message()
    );

    // 指摘 2: 逆向き（import 済みの名前への bind_val）でも取り込み先と import 位置が出る
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.load_module_ref("a/util", "(def f 1)").unwrap();
    b2.eval_ref("(import a/util as u)\n(import a/util (f))")
        .unwrap();
    let v1 = b2.val_int(10);
    let err = b2.bind_val("u", "i64", v1).unwrap_err();
    assert_eq!(err.rule(), "expr.def");
    assert_eq!(err.at(), Span::default());
    assert!(
        err.message().contains("'a/util'") && err.message().contains("1:19"),
        "unexpected bind alias collision message: {}",
        err.message()
    );
    let err = b2.bind_val("f", "i64", v1).unwrap_err();
    assert_eq!(err.rule(), "expr.def");
    assert_eq!(err.at(), Span::default());
    assert!(
        err.message().contains("'a/util'") && err.message().contains("2:17"),
        "unexpected bind symbol collision message: {}",
        err.message()
    );
}

#[test]
fn load_modules_deterministic_order_cycles_and_atomic_rollback() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 循環の検出（完全パスと経路を含む）
    let err = b
        .load_modules_ref(&[
            ("b/mod", "(import a/mod) (def y 1)"),
            ("a/mod", "(import b/mod) (def x 1)"),
        ])
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("a/mod -> b/mod -> a/mod"),
        "unexpected cycle message: {}",
        err.message()
    );

    // 自己 import も循環として検出
    let err = b
        .load_modules_ref(&[("self/m", "(import self/m) (def x 1)")])
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(err.message().contains("self/m -> self/m"));

    // 途中実行時エラー（2 番目のモジュールでゼロ除算）でも 1 番目の登録がすべて取り消され、再試行できる
    let err = b
        .load_modules_ref(&[
            ("z/bad", "(import a/base) (def boom (/ base.x 0))"),
            ("a/base", "(defschema S (struct S (n i64))) (def x 5)"),
        ])
        .unwrap_err();
    assert_eq!(err.rule(), "op.arith");

    // a/base は取り消されているため unknown module になり、同じ名前で再読み込みできる
    let err = b.eval_ref("(import a/base)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    b.load_modules_ref(&[
        ("z/bad", "(import a/base as base) (def v (+ base.x 1))"),
        ("a/base", "(defschema S (struct S (n i64))) (def x 5)"),
    ])
    .unwrap();
    b.eval_ref("(import z/bad as z)").unwrap();
    assert_eq!(b.eval_ref("z.v").unwrap().as_int(), Some(6));

    // 指摘 3: 入力内の重複・登録済みモジュールとの衝突は位置 0:0 の [expr.module]
    let err = b
        .load_modules_ref(&[("dup/m", "(def a 1)"), ("dup/m", "(def a 2)")])
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at(), Span::default());

    let err = b.load_modules_ref(&[("a/base", "(def x 9)")]).unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at(), Span::default());

    // 指摘 3: 依存の欠落はインポート元モジュールと import の位置を報告する
    let err = b
        .load_modules_ref(&[
            ("a/boom", "(def x (/ 1 0))"),
            ("b/need", "\n(import missing/dep)\n(def y 1)"),
        ])
        .unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.module(), Some("b/need"));
    assert_eq!(err.at(), Span { line: 2, col: 9 });
    assert!(
        err.message().contains("missing/dep"),
        "unexpected missing dep message: {}",
        err.message()
    );

    // 指摘 3 / 段階 2 指摘 1: 完全パスの ASCII 辞書順
    // 1) 依存なしの同順位で入力順によらず "a/first" が "z/second" より先に実行される
    let err = b
        .load_modules_ref(&[
            ("z/second", "(def x (/ 1 0))"),
            ("a/first", "(def y (/ 1 0))"),
        ])
        .unwrap_err();
    assert_eq!(err.rule(), "op.arith");
    assert_eq!(err.module(), Some("a/first"));

    // 2) 後から準備完了になった "b" が、先に準備完了だった "z" より辞書順で前なら "a" -> "b" -> "z" の順で読み込まれる
    let err = b
        .load_modules_ref(&[
            ("z", "(def x (/ 1 0))"),
            ("b", "(import a) (def x (/ 1 0))"),
            ("a", "(def x 1)"),
        ])
        .unwrap_err();
    assert_eq!(err.rule(), "op.arith");
    assert_eq!(err.module(), Some("b"));

    // 指摘 3: 本体実行前検査（非修飾衝突・自定義衝突・未公開列挙・未知 rin:）は
    // 別モジュールの `(def boom (/ 1 0))` より先に報告される
    type ModuleEntry = (&'static str, &'static str);
    let preflight_cases: &[(&str, &[ModuleEntry], &str)] = &[
        (
            "unqualified import collision",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(def v 1)"),
                ("m/two", "(def v 2)"),
                ("z/use", "(import m/one (v)) (import m/two (v)) (def r v)"),
            ],
            "expr.module",
        ),
        (
            "own def collision",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(def v 1)"),
                ("z/use", "(import m/one (v)) (def v 2)"),
            ],
            "expr.def",
        ),
        (
            "own defn collision",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(def v 1)"),
                ("z/use", "(import m/one (v)) (defn v () -> i64 2)"),
            ],
            "expr.defn",
        ),
        (
            "own defschema collision",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(defschema T (struct T (x i64)))"),
                (
                    "z/use",
                    "(import m/one (T)) (defschema T (struct T (y i64)))",
                ),
            ],
            "type.defschema",
        ),
        (
            "unexported enumerated symbol",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(def pub_v 1) (def sec_v 2) (export pub_v)"),
                ("z/use", "(import m/one (sec_v)) (def r sec_v)"),
            ],
            "expr.module",
        ),
        (
            "unknown rin builtin module",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("z/use", "(import rin:unknown) (def r 1)"),
            ],
            "expr.module",
        ),
        (
            "nested import inside expression",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("m/one", "(def v 1)"),
                ("z/use", "(def w (let (q 1) (import m/one)))"),
            ],
            "expr.module",
        ),
        (
            "nested export inside expression",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("z/use", "(def w (let (q 1) (export w)))"),
            ],
            "expr.module",
        ),
        (
            "nested def inside expression",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("z/use", "(def w (fn ((x i64)) -> i64 (def y 1) x))"),
            ],
            "expr.def",
        ),
        (
            "nested defn inside expression",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                ("z/use", "(def w (let (q 1) (defn f () -> i64 1)))"),
            ],
            "expr.defn",
        ),
        (
            "nested defschema inside expression",
            &[
                ("a/boom", "(def boom (/ 1 0))"),
                (
                    "z/use",
                    "(def w (let (q 1) (defschema S (struct S (x i64)))))",
                ),
            ],
            "type.defschema",
        ),
    ];
    for (label, mods, expected_rule) in preflight_cases {
        let err = b
            .load_modules_ref(mods)
            .expect_err(&format!("expected preflight error for {label}"));
        assert_eq!(err.rule(), *expected_rule, "case: {label}, err: {err}");
        assert_eq!(err.module(), Some("z/use"), "case: {label}, err: {err}");
    }
}

#[test]
fn parse_imports_zero_heap_and_c_ffi() {
    let src = r#"
        ; 先頭コメント
        (import a/util)
        (import b/util as b)
        (import game/core (HitCtx clamp))
        (import rin:io as *)
        (def x 1)
        (import ignored/after)
        (unterminated
    "#;

    // ゼロヒープ反復子
    let mut paths = Vec::new();
    let mut enum_names = Vec::new();
    for item in parse_imports_iter(src) {
        let imp = item.expect("valid leading import");
        paths.push(imp.path);
        if let ImportKindRef::Names(iter) = imp.kind {
            for n in iter {
                enum_names.push(n.name);
            }
        }
    }
    assert_eq!(paths, vec!["a/util", "b/util", "game/core", "rin:io"]);
    assert_eq!(enum_names, vec!["HitCtx", "clamp"]);

    // C FFI: rin_parse_imports の容量不足（戻り値 1・切り詰めなし）→ リトライ成功（戻り値 0）
    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    unsafe {
        let r = rin_new(rin_config_default(), default_alloc);
        assert!(!r.is_null());
        let c_src = CString::new(src).unwrap();
        let mut imp_count = 0usize;
        let mut name_count = 0usize;
        let rc = rin_parse_imports(
            r,
            c_src.as_ptr(),
            ptr::null_mut(),
            0,
            &mut imp_count,
            ptr::null_mut(),
            0,
            &mut name_count,
        );
        assert_eq!(rc, 1);
        assert_eq!(imp_count, 4);
        assert_eq!(name_count, 2);

        let mut imps = vec![
            RinImportSpec {
                path_offset: 0,
                path_len: 0,
                line: 0,
                col: 0,
                kind: RinImportKind::Tail,
                alias_offset: 0,
                alias_len: 0,
                names_start: 0,
                names_len: 0,
            };
            imp_count
        ];
        let mut names = vec![
            RinImportNameSlice {
                offset: 0,
                len: 0,
                line: 0,
                col: 0,
            };
            name_count
        ];
        let rc = rin_parse_imports(
            r,
            c_src.as_ptr(),
            imps.as_mut_ptr(),
            imps.len(),
            &mut imp_count,
            names.as_mut_ptr(),
            names.len(),
            &mut name_count,
        );
        assert_eq!(rc, 0);
        assert_eq!(
            &src[imps[0].path_offset..imps[0].path_offset + imps[0].path_len],
            "a/util"
        );
        assert_eq!(imps[0].kind, RinImportKind::Tail);
        assert_eq!(
            &src[imps[1].alias_offset..imps[1].alias_offset + imps[1].alias_len],
            "b"
        );
        assert_eq!(imps[1].kind, RinImportKind::Alias);
        assert_eq!(imps[2].kind, RinImportKind::Names);
        assert_eq!(imps[2].names_len, 2);
        let n0 = names[imps[2].names_start];
        assert_eq!(&src[n0.offset..n0.offset + n0.len], "HitCtx");
        assert_eq!(imps[3].kind, RinImportKind::Glob);

        // C FFI: rin_load_modules + rin_freeze
        let mods = [
            RinModuleSource {
                name: c"b/app".as_ptr(),
                source: c"(import a/lib (base)) (def out (+ base 5))".as_ptr(),
            },
            RinModuleSource {
                name: c"a/lib".as_ptr(),
                source: c"(def base 10)".as_ptr(),
            },
        ];
        assert!(rin_load_modules(r, mods.as_ptr(), mods.len()).ok);
        // rin: 接頭辞は C FFI でも拒否
        assert!(!rin_load(r, c"rin:io".as_ptr(), c"(def x 1)".as_ptr()).ok);
        let err = &*rin_last_error(r);
        assert_eq!(err.kind, RinErrorKind::Runtime);
        assert_eq!(CStr::from_ptr(err.rule).to_str().unwrap(), "expr.module");

        assert!(rin_build(r, c"(import b/app as app)".as_ptr()).ok);
        assert!(rin_freeze(r));
        let res = rin_eval(r, c"app.out".as_ptr());
        assert!(res.ok);
        let mut out = 0;
        assert!(rin_as_int(r, res.value, &mut out));
        assert_eq!(out, 15);
        rin_free(r);
    }
}

#[cfg(feature = "std-value")]
#[test]
fn owned_parse_imports_and_formatter_preservation() {
    use rin::{ImportSpecKind, fmt::format, parse_imports};

    let src = "(import rin:io as debug)\n(import a/util (x y))\n(import b/util as *)\n";
    let specs = parse_imports(src).unwrap();
    assert_eq!(specs.len(), 3);
    assert_eq!(specs[0].path, "rin:io");
    assert_eq!(
        specs[0].kind,
        ImportSpecKind::Alias {
            alias: "debug".into()
        }
    );
    assert_eq!(
        specs[1].kind,
        ImportSpecKind::Names(vec!["x".into(), "y".into()])
    );
    assert_eq!(specs[2].kind, ImportSpecKind::Glob);

    // フォーマッタが `rin:io` に空白を入れず、4 形態すべてを保持する
    let formatted = format(src).unwrap();
    assert!(
        formatted.contains("(import rin:io as debug)"),
        "{formatted}"
    );
    assert_eq!(format(&formatted).unwrap(), formatted);
}

#[test]
fn explicit_exports_multiple_duplicate_values_and_types() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    let mod_src = r#"
(defschema PubPoint (struct PubPoint (x i64) (y i64)))
(defschema PrivPoint (struct PrivPoint (z i64)))
(defschema PubTag (variant PubTag (A) (B i64)))
(defschema PrivTag (variant PrivTag (C)))

(def pub_val 10)
(def priv_val 99)

(defn pub_fn ((p PubPoint)) -> i64 (+ p.x p.y))
(defn priv_fn () -> i64 priv_val)

(export pub_val PubPoint pub_val)
(export pub_fn PubTag PubPoint pub_fn)
"#;
    b.load_module_ref("demo/exp", mod_src).unwrap();

    // 公開した値（def・defn）と型（struct・variant）はすべて参照できる
    let res = b
        .eval_ref(
            r#"
(import demo/exp)
(let (p exp.PubPoint { x: exp.pub_val y: 5 }
      t exp.PubTag.B(3))
  (+ (exp.pub_fn p) (match t (exp.PubTag.A 0) (exp.PubTag.B(n) n))))
"#,
        )
        .unwrap();
    assert_eq!(res.as_int(), Some(18));

    // 非公開の値・関数・型は公開されない（exports ヒントにも重複や非公開名が出ない）
    let err = b.eval_ref("exp.priv_val").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    let exports_part = err
        .message()
        .split_once("exports: ")
        .map(|(_, rhs)| rhs)
        .unwrap_or_else(|| panic!("missing exports hint: {}", err.message()));
    assert_eq!(exports_part, "pub_fn, pub_val");

    let err = b.eval_ref("exp.priv_fn").unwrap_err();
    assert_eq!(err.rule(), "expr.module");

    let err = b.eval_ref("exp.PrivPoint { z: 1 }").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);

    let err = b.eval_ref("exp.PrivTag.C").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);

    // 多数の定義と全 export を含むモジュールも問題なく読み込める
    let mut big_src = String::new();
    for i in 0..300 {
        big_src.push_str(&format!("(defn f{i} () -> i64 {i})\n"));
    }
    big_src.push_str("(export");
    for i in 0..300 {
        big_src.push_str(&format!(" f{i}"));
    }
    big_src.push_str(")\n");

    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(
        Config {
            limits: rin::Limits {
                steps: 1_000_000,
                memory_bytes: 32 * 1024 * 1024,
                ..rin::Limits::default()
            },
            ..Config::default()
        },
        &mut alloc2,
    );
    b2.load_module_ref("big/mod", &big_src).unwrap();
    let v = b2
        .eval_ref("(import big/mod) (+ (mod.f0) (mod.f299))")
        .unwrap();
    assert_eq!(v.as_int(), Some(299));
}
