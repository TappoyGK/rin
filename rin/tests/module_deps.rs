use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RinAllocator, RinErrorKind, RinImportKind, RinImportNameSlice, RinImportSpec, RinModuleSource,
    rin_as_int, rin_build, rin_eval, rin_free, rin_freeze, rin_last_error, rin_limits_default,
    rin_load, rin_load_modules, rin_new, rin_parse_imports,
};
use rin::{Builder, ErrorKind, HeapAllocator, ImportKindRef, Limits, Span, parse_imports_iter};

#[test]
fn path_validation_and_rin_prefix_reservation() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Limits::default(), &mut alloc);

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

    // `:` の前後の空白は構文エラー
    for bad_src in [
        "(import std :gui/window)",
        "(import std: gui/window)",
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
}

#[test]
fn four_import_forms_types_no_reexport_and_frozen_inheritance() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Limits::default(), &mut alloc);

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
    let mut b = Builder::new(Limits::default(), &mut alloc);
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
    let err = b.eval_ref("(import rin:io)").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
}

#[test]
fn load_modules_deterministic_order_cycles_and_atomic_rollback() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Limits::default(), &mut alloc);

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
}

#[test]
fn parse_imports_zero_heap_and_c_ffi() {
    let src = r#"
        ; 先頭コメント
        (import a/util)
        (import b/util as b)
        (import game/core (HitCtx clamp))
        (import rin:core (and or))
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
    assert_eq!(
        paths,
        vec!["a/util", "b/util", "game/core", "rin:core", "rin:io"]
    );
    assert_eq!(enum_names, vec!["HitCtx", "clamp", "and", "or"]);

    // C FFI: rin_parse_imports の容量不足（戻り値 1・切り詰めなし）→ リトライ成功（戻り値 0）
    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    unsafe {
        let r = rin_new(rin_limits_default(), default_alloc);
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
        assert_eq!(imp_count, 5);
        assert_eq!(name_count, 4);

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
        assert_eq!(imps[4].kind, RinImportKind::Glob);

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
