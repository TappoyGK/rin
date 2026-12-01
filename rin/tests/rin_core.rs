use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RinAllocator, RinErrorKind, rin_as_int, rin_bind, rin_build, rin_call, rin_call_in,
    rin_config_default, rin_cons, rin_drop, rin_eval, rin_free, rin_freeze, rin_int,
    rin_last_error, rin_new, rin_nil,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, Permissions, parse_imports_iter};

#[test]
fn explicit_shadowing_of_core_via_def_defn_bind_and_import() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    assert_eq!(b.permissions(), Permissions::none());

    // モジュール内で core と同名の len / push を定義し、内部では rin:core を使う
    b.load_module_ref(
        "deck",
        r#"
        (import rin:core)
        (defschema Deck (struct Deck (cards (list i64))))
        (defn len ((d Deck)) -> i64
          (core.len d.cards))
        (defn push ((d Deck) (c i64)) -> Deck
          (with d { cards: (core.push d.cards c) }))
        "#,
    )
    .unwrap();

    // 列挙取り込みで core の len / push を隠蔽できる
    let v = b
        .eval_ref(
            r#"
            (import deck (Deck len push))
            (import rin:core)
            (let (d (push Deck { cards: [1 2] } 3))
              (tuple (len d) (core.len [10 20 30 40])))
            "#,
        )
        .unwrap();
    let t = v.as_tuple().unwrap();
    assert_eq!(t.get(0).unwrap().as_int(), Some(3));
    assert_eq!(t.get(1).unwrap().as_int(), Some(4));

    // ホスト bind_val でも core 名を隠蔽でき、2 回目は衝突エラー [expr.def]
    let v42 = b.val_int(42);
    b.bind_val("abs", "i64", v42).unwrap();
    assert_eq!(b.eval_ref("abs").unwrap().as_int(), Some(42));
    let err = b.bind_val("abs", "i64", v42).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.def");
    b.release_val(v42);

    // 末尾名・指定別名でも core 名を隠蔽できる
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.load_module_ref("util/len", "(def v 7)").unwrap();
    assert_eq!(
        b2.eval_ref("(import util/len) len.v").unwrap().as_int(),
        Some(7)
    );
    assert_eq!(b2.eval_ref("len.v").unwrap().as_int(), Some(7));
    assert_eq!(
        b2.eval_ref("(import util/len as get) get.v")
            .unwrap()
            .as_int(),
        Some(7)
    );
}

#[test]
fn same_unit_forward_ref_and_existing_closure_capture_isolation() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 同一評価単位で後続に def がある名前は定義前に core へフォールバックしない
    let err = b.eval_ref("(def n (len [1 2])) (def len 10)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.name");

    // 自己参照の def も core へフォールバックしない
    let err = b.eval_ref("(def len (len [1 2]))").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.name");

    // 同一評価単位内の defn 前方参照・相互再帰はユーザー定義を指す
    let v = b
        .eval_ref(
            r#"
            (defn use_len ((x i64)) -> i64 (len x))
            (defn len ((x i64)) -> i64 (+ x 100))
            (use_len 5)
            "#,
        )
        .unwrap();
    assert_eq!(v.as_int(), Some(105));

    // 別評価単位で後から core 名を隠蔽しても、既存関数・クロージャの捕捉先は変わらない
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.eval_ref("(defn orig_len ((xs (list i64))) -> i64 (len xs))")
        .unwrap();
    b2.eval_ref("(def orig_closure (fn ((xs (list i64))) -> i64 (len xs)))")
        .unwrap();
    b2.eval_ref("(def len 999)").unwrap();
    assert_eq!(b2.eval_ref("len").unwrap().as_int(), Some(999));
    assert_eq!(b2.eval_ref("(orig_len [1 2 3])").unwrap().as_int(), Some(3));
    assert_eq!(
        b2.eval_ref("(orig_closure [1 2 3 4])").unwrap().as_int(),
        Some(4)
    );

    // 大域で core 名を隠蔽しても、別モジュール内の暗黙 core 参照には影響しない
    b2.load_module_ref("other", "(defn f ((xs (list i64))) -> i64 (len xs))")
        .unwrap();
    let mut m2 = b2.into_machine();
    let e1 = m2.val_int(1);
    let e2 = m2.val_int(2);
    let lst = m2.val_list(&[e1, e2]).unwrap();
    assert_eq!(
        m2.call_in_ref("other", "f", &[lst]).unwrap().as_int(),
        Some(2)
    );
    m2.release_val(lst);
    m2.release_val(e1);
    m2.release_val(e2);
}

#[test]
fn glob_import_order_independent_core_collision_and_rin_core_glob() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    b.load_module_ref("deck", "(defn len ((x i64)) -> i64 (+ x 1))")
        .unwrap();

    // 通常の as * は core 衝突で拒否
    let err = b.eval_ref("(import deck as *) (len 1)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");

    // 順序非依存: 先に列挙で len を取り込んでいても、直後の as * は core との別対象衝突で拒否
    let err = b
        .eval_ref("(import deck (len)) (import deck as *) (len 1)")
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");

    // load_modules の事前検査でも同様に順序非依存で拒否し、他モジュールの本体を実行しない
    let err = b
        .load_modules_ref(&[
            ("a/boom", "(def boom (/ 1 0))"),
            ("z/user", "(import deck (len)) (import deck as *) (def x 1)"),
        ])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.module(), Some("z/user"));

    // 一方、(import rin:core as *) は元の core と同一対象のため成功し、後続評価・凍結後も使える
    b.eval_ref("(import rin:core as *)").unwrap();
    assert_eq!(b.eval_ref("(len [1 2 3])").unwrap().as_int(), Some(3));
    assert_eq!(
        b.eval_ref("(fold and true [true false])")
            .unwrap()
            .as_bool(),
        Some(false)
    );
    let mut m = b.into_machine();
    assert_eq!(m.eval_ref("(len [1 2])").unwrap().as_int(), Some(2));

    // 同じ環境に同名のユーザー定義がある場合は (import rin:core as *) が衝突で拒否される
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.eval_ref("(def len 10)").unwrap();
    let err = b2.eval_ref("(import rin:core as *)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
}

#[test]
fn syntax_boundary_and_and_or_exception_rules() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 値名 `list` を隠蔽しても構文位置（[1 2], (list i64), quote, datum パターン list(xs)）は変わらない
    let v = b
        .eval_ref(
            r#"
            (def list 99)
            (def xs (list i64) [1 2 3])
            (def matched
              (match '(10 20)
                (list(ys) (len ys))
                (_ 0)))
            (tuple list (len xs) matched)
            "#,
        )
        .unwrap();
    let t = v.as_tuple().unwrap();
    assert_eq!(t.get(0).unwrap().as_int(), Some(99));
    assert_eq!(t.get(1).unwrap().as_int(), Some(3));
    assert_eq!(t.get(2).unwrap().as_int(), Some(2));

    // and / or は別対象への束縛（def / defn / bind / 他モジュール import）は引き続き [src.keywords]
    for src in [
        "(def and 1)",
        "(def or 1)",
        "(defn and ((x bool)) -> bool x)",
        "(import m (and))",
        "(import m as or)",
    ] {
        let err = b.eval_ref(src).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Parse, "src: {src}, err: {err}");
        assert_eq!(err.rule(), "src.keywords", "src: {src}, err: {err}");
    }
    let v1 = b.val_int(1);
    let err = b.bind_val("and", "i64", v1).unwrap_err();
    assert_eq!(err.rule(), "src.keywords");
    b.release_val(v1);

    // 一方、(import rin:core (and or)) は parse_imports_iter と eval の両方で受理される
    let mut iter = parse_imports_iter("(import rin:core (and or))");
    let imp = iter.next().unwrap().expect("rin:core (and or) allowed");
    assert_eq!(imp.path, "rin:core");
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    assert_eq!(
        b2.eval_ref("(import rin:core (and or)) (fold and true [true true])")
            .unwrap()
            .as_bool(),
        Some(true)
    );
    // 短絡特殊形式 (and false ...) は引き続き短絡評価する
    assert_eq!(
        b2.eval_ref("(and false (== (/ 1 0) 1))").unwrap().as_bool(),
        Some(false)
    );

    // 修飾呼び出し (core.and ...) / (core.or ...) は通常関数呼び出しとして短絡評価しない
    b2.eval_ref("(import rin:core)").unwrap();
    let err = b2.eval_ref("(core.and false (== (/ 1 0) 1))").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "op.arith");
    let err = b2.eval_ref("(core.or true (== (/ 1 0) 1))").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "op.arith");

    // 第 1 級関数値として渡せる + core ローカルシャドーイング時は構造体フィールドが優先される
    b2.eval_ref("(defschema Box (struct Box (len i64)))")
        .unwrap();
    let v = b2
        .eval_ref("(tuple (map core.len [[1] [2 3]]) (let (core Box { len: 55 }) core.len))")
        .unwrap();
    let t = v.as_tuple().unwrap();
    let lens: Vec<i64> = t
        .get(0)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_int().unwrap())
        .collect();
    assert_eq!(lens, vec![1, 2]);
    assert_eq!(t.get(1).unwrap().as_int(), Some(55));

    // モジュール候補ヒントに rin:core が含まれる
    let err = b2.eval_ref("(import rin:cor) 0").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("did you mean 'rin:core'?"),
        "unexpected message: {}",
        err.message()
    );
}

#[test]
fn host_call_vs_call_in_rin_core_and_ffi() {
    // 1. 未 import・未隠蔽環境での call_in_ref("rin:core", ...)
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    assert!(b.fn_sig_in("rin:core", "len").is_none());
    assert!(b.type_of_in("rin:core", "len").is_none());

    // 大域で len をユーザー関数で隠蔽、abs を非関数（i64）で隠蔽
    b.eval_ref("(defn len ((x i64)) -> i64 (+ x 10))").unwrap();
    b.eval_ref("(def abs 42)").unwrap();

    let mut m = b.into_machine();
    let v5 = m.val_int(5);
    let lst = m.val_list(&[v5, v5]).unwrap();

    // call_ref("len", ...) はユーザー定義を呼ぶ
    assert_eq!(m.call_ref("len", &[v5]).unwrap().as_int(), Some(15));
    // call_ref("abs", ...) は非関数エラー [expr.call]（元の core へ再探索しない）
    let err = m.call_ref("abs", &[v5]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.call");

    // call_in_ref("rin:core", ...) は大域隠蔽・未 import によらず常に元の core 組み込みを呼ぶ
    assert_eq!(
        m.call_in_ref("rin:core", "len", &[lst]).unwrap().as_int(),
        Some(2)
    );
    let vm5 = m.val_int(-5);
    assert_eq!(
        m.call_in_ref("rin:core", "abs", &[vm5]).unwrap().as_int(),
        Some(5)
    );
    let err = m.call_in_ref("rin:core", "nosuch", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert!(err.message().contains("exports:"), "msg: {}", err.message());

    m.release_val(vm5);
    m.release_val(lst);
    m.release_val(v5);

    // 2. C FFI: rin_bind / rin_call vs rin_call_in("rin:core", ...)
    let cfg = rin_config_default();
    let alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    let r = rin_new(cfg, alloc);
    assert!(!r.is_null());

    let core_mod = CString::new("rin:core").unwrap();
    let fn_len = CString::new("len").unwrap();
    let fn_abs = CString::new("abs").unwrap();

    // rin_bind で abs を非関数 i64 に隠蔽
    let v9 = unsafe { rin_int(r, 9) };
    assert!(unsafe { rin_bind(r, fn_abs.as_ptr(), c"i64".as_ptr(), v9) });
    assert!(unsafe { rin_build(r, c"(defn len ((x i64)) -> i64 (+ x 20))".as_ptr()) }.ok);
    assert!(unsafe { rin_freeze(r) });

    // rin_call("len", [9]) -> 29（ユーザー定義）
    let args = [v9 as *const _];
    let res = unsafe { rin_call(r, fn_len.as_ptr(), args.as_ptr(), 1) };
    assert!(res.ok);
    let mut out = 0i64;
    assert!(unsafe { rin_as_int(r, res.value, &mut out) });
    assert_eq!(out, 29);

    // rin_call("abs", [9]) -> 非関数エラー [expr.call]
    let res = unsafe { rin_call(r, fn_abs.as_ptr(), args.as_ptr(), 1) };
    assert!(!res.ok);
    let err = unsafe { &*rin_last_error(r) };
    assert_eq!(err.kind, RinErrorKind::Runtime);
    assert_eq!(
        unsafe { CStr::from_ptr(err.rule) }.to_str().unwrap(),
        "expr.call"
    );

    // rin_call_in("rin:core", "len", [[9]]) -> 1（元の core.len）
    let nil = unsafe { rin_nil(r) };
    let list1 = unsafe { rin_cons(r, v9, nil) };
    let list_args = [list1 as *const _];
    let res = unsafe { rin_call_in(r, core_mod.as_ptr(), fn_len.as_ptr(), list_args.as_ptr(), 1) };
    assert!(res.ok);
    assert!(unsafe { rin_as_int(r, res.value, &mut out) });
    assert_eq!(out, 1);

    // rin_call_in("rin:core", "abs", [-9]) -> 9（元の core.abs）
    let vm9 = unsafe { rin_int(r, -9) };
    let neg_args = [vm9 as *const _];
    let res = unsafe { rin_call_in(r, core_mod.as_ptr(), fn_abs.as_ptr(), neg_args.as_ptr(), 1) };
    assert!(res.ok);
    assert!(unsafe { rin_as_int(r, res.value, &mut out) });
    assert_eq!(out, 9);

    // 凍結後の評価でも隠蔽と rin:core が正しく動く
    let res = unsafe { rin_eval(r, c"(+ abs (len 1))".as_ptr()) };
    assert!(res.ok);
    assert!(unsafe { rin_as_int(r, res.value, &mut out) });
    assert_eq!(out, 30);

    unsafe { rin_drop(r, vm9) };
    unsafe { rin_drop(r, list1) };
    unsafe { rin_drop(r, nil) };
    unsafe { rin_drop(r, v9) };
    unsafe { rin_free(r) };
}

#[cfg(feature = "std-value")]
#[test]
fn std_value_call_and_call_in_rin_core_and_parse_imports() {
    let specs = rin::parse_imports("(import rin:core (and or))").unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].path, "rin:core");

    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    b.eval("(defn len ((x i64)) -> i64 (+ x 1))").unwrap();
    let mut m = b.freeze().unwrap();
    assert_eq!(
        m.call("len", &[rin::Value::Int(10)]).unwrap(),
        rin::Value::Int(11)
    );
    assert_eq!(
        m.call_in(
            "rin:core",
            "len",
            &[rin::Value::list(vec![
                rin::Value::Int(1),
                rin::Value::Int(2),
                rin::Value::Int(3),
            ])]
        )
        .unwrap(),
        rin::Value::Int(3)
    );
}
