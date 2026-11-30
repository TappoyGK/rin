use std::ffi::{CStr, CString};
use std::ptr;

use rin::ffi::{
    RinAllocator, RinErrorKind, RinMathFma, rin_as_float, rin_build, rin_call, rin_call_in,
    rin_config_default, rin_drop, rin_eval, rin_float, rin_fn_arity_in, rin_fn_sig_format_in,
    rin_free, rin_freeze, rin_last_error, rin_new, rin_set_math_fma,
};
use rin::{Builder, Config, ErrorKind, HeapAllocator, Limits, MathFma, Permissions};

#[test]
fn rin_math_four_import_forms_and_reimport_noop() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    assert_eq!(b.permissions(), Permissions::none());

    // 1. 末尾名（修飾）
    let v = b
        .eval_ref(
            r#"
            (import rin:math)
            (tuple math.pi (math.sin 0.0) (math.cos 0.0) (math.sqrt 9.0) (math.floor 1.8) (math.ceil 1.2))
            "#,
        )
        .unwrap();
    let elems = v.as_tuple().unwrap();
    assert_eq!(elems.len(), 6);
    assert_eq!(elems.get(0).unwrap().as_float(), Some(std::f64::consts::PI));
    assert_eq!(elems.get(1).unwrap().as_float(), Some(0.0));
    assert_eq!(elems.get(2).unwrap().as_float(), Some(1.0));
    assert_eq!(elems.get(3).unwrap().as_float(), Some(3.0));
    assert_eq!(elems.get(4).unwrap().as_float(), Some(1.0));
    assert_eq!(elems.get(5).unwrap().as_float(), Some(2.0));

    // 同一対象の重複 import は無操作
    b.eval_ref("(import rin:math)").unwrap();

    // 2. 指定別名（修飾）
    let v = b.eval_ref("(import rin:math as m) (m.sqrt 16.0)").unwrap();
    assert_eq!(v.as_float(), Some(4.0));

    // 3. 名前の列挙（非修飾）
    let v = b
        .eval_ref("(import rin:math (sin pi)) (+ (sin 0.0) pi)")
        .unwrap();
    assert_eq!(v.as_float(), Some(std::f64::consts::PI));

    // 4. 全公開名（非修飾）: 同一評価・後続評価・凍結後のすべてで使えること
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.eval_ref("(import rin:math as *)").unwrap();
    assert_eq!(b2.eval_ref("(sin 0.0)").unwrap().as_float(), Some(0.0));
    assert_eq!(
        b2.eval_ref("pi").unwrap().as_float(),
        Some(std::f64::consts::PI)
    );
    let v = b2
        .eval_ref("(+ (+ (sin 0.0) (cos 0.0)) (+ (sqrt 4.0) (+ (floor 1.9) (ceil 1.1))))")
        .unwrap();
    assert_eq!(v.as_float(), Some(6.0));
    let mut m2 = b2.into_machine();
    assert_eq!(
        m2.eval_ref("(sin 0.5)")
            .unwrap()
            .as_float()
            .map(f64::to_bits),
        Some(rin::math::sin(0.5, MathFma::Strict).to_bits())
    );
    assert_eq!(
        m2.eval_ref("pi").unwrap().as_float(),
        Some(std::f64::consts::PI)
    );
    assert_eq!(
        m2.eval_ref("(map sqrt [4.0 9.0])")
            .unwrap()
            .as_list()
            .unwrap()
            .map(|x| x.as_float().unwrap())
            .collect::<Vec<_>>(),
        vec![2.0, 3.0]
    );
}

#[test]
fn rin_math_alias_folding_respects_shadowing_and_deep_nesting() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);
    b.eval_ref("(import rin:math)").unwrap();
    b.eval_ref("(defschema Box (struct Box (sin i64)))")
        .unwrap();

    // 局所束縛で math をシャドーイングしたときは構造体フィールド参照が優先される
    let v = b.eval_ref("(let (math Box { sin: 42 }) math.sin)").unwrap();
    assert_eq!(v.as_int(), Some(42));

    // 深いネスト（反復コンパイラ経路）でも math.sin / math.pi が正しく畳み込まれる
    let v = b
        .eval_ref("(let (a 1) (let (b 2) (let (c 3) (let (d 4) (+ (math.sin 0.0) math.pi)))))")
        .unwrap();
    assert_eq!(v.as_float(), Some(std::f64::consts::PI));

    // eval_with_vals の初期束縛で math をシャドーイングしたときも正しく構造体を読む
    let mut m = b.into_machine();
    let f_val = m.val_int(77);
    let box_val = m.val_struct("Box", &[("sin", f_val)]).unwrap();
    let res = m
        .eval_with_vals("math.sin", &[("math", "Box", box_val)])
        .unwrap();
    assert_eq!(res.as_int(), Some(77));
    m.release_val(box_val);
    m.release_val(f_val);
}

#[test]
fn rin_math_first_class_values_and_typechecking() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // 修飾・非修飾の両方で第 1 級関数値として高階関数に渡せる
    let v = b
        .eval_ref(
            r#"
            (import rin:math)
            (import rin:math (cos floor ceil sqrt))
            (tuple
              (map math.sin [0.0 0.0])
              (map cos [0.0])
              (map floor [1.8 -1.2])
              (map ceil [1.2 -1.8])
              (map sqrt [4.0 9.0]))
            "#,
        )
        .unwrap();
    let t = v.as_tuple().unwrap();
    let s: Vec<f64> = t
        .get(0)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_float().unwrap())
        .collect();
    assert_eq!(s, vec![0.0, 0.0]);
    let c: Vec<f64> = t
        .get(1)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_float().unwrap())
        .collect();
    assert_eq!(c, vec![1.0]);
    let fl: Vec<f64> = t
        .get(2)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_float().unwrap())
        .collect();
    assert_eq!(fl, vec![1.0, -2.0]);
    let ce: Vec<f64> = t
        .get(3)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_float().unwrap())
        .collect();
    assert_eq!(ce, vec![2.0, -1.0]);
    let sq: Vec<f64> = t
        .get(4)
        .unwrap()
        .as_list()
        .unwrap()
        .map(|x| x.as_float().unwrap())
        .collect();
    assert_eq!(sq, vec![2.0, 3.0]);

    // 型不一致・引数個数誤りは [expr.call] の型エラー
    let err = b.eval_ref("(math.sin 1)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.call");
    let err = b.eval_ref("(math.sin 1.0 2.0)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.call");
    let err = b.eval_ref("(math.pi 1.0)").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.call");

    // 存在しないシンボル参照・列挙は [expr.module] 型エラー＋公開一覧ヒント
    let err = b.eval_ref("math.tan").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message()
            .contains("exports: ceil, cos, floor, pi, sin, sqrt"),
        "unexpected message: {}",
        err.message()
    );

    let err = b.eval_ref("(import rin:math (tan)) 0").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(err.rule(), "expr.module");
}

#[test]
fn core_vs_rin_math_boundary_and_user_definitions() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // abs は core に残る（import なしで使える）
    assert_eq!(b.eval_ref("(abs -42)").unwrap().as_int(), Some(42));
    assert_eq!(b.eval_ref("(abs -2.5)").unwrap().as_float(), Some(2.5));

    // pi / sin / cos / sqrt / floor / ceil は未 import だと [expr.name] の型エラー
    for src in [
        "pi",
        "(sin 0.0)",
        "(cos 0.0)",
        "(sqrt 4.0)",
        "(floor 1.5)",
        "(ceil 1.5)",
    ] {
        let err = b.eval_ref(src).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Type, "src: {src}, err: {err}");
        assert_eq!(err.rule(), "expr.name", "src: {src}, err: {err}");
    }

    // ユーザーが独自に pi や sin を定義・bind できる
    b.eval_ref("(def pi 3)").unwrap();
    b.eval_ref("(defn sin ((x i64)) -> i64 (+ x 1))").unwrap();
    assert_eq!(b.eval_ref("(+ pi (sin 10))").unwrap().as_int(), Some(14));

    let v = b.val_int(99);
    b.bind_val("cos", "i64", v).unwrap();
    b.release_val(v);
    assert_eq!(b.eval_ref("cos").unwrap().as_int(), Some(99));

    // 未実装の rin:text / rin:dict / rin:bit は未知の組み込みモジュールとして [expr.module]
    for path in ["rin:text", "rin:dict", "rin:bit"] {
        let src = format!("(import {path}) 0");
        let err = b.eval_ref(&src).unwrap_err();
        assert_eq!(err.rule(), "expr.module", "path: {path}, err: {err}");
    }

    // 近い名前のモジュールタイポには rin:math が候補に出る
    let err = b.eval_ref("(import rin:mat) 0").unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message().contains("did you mean 'rin:math'?"),
        "unexpected message: {}",
        err.message()
    );
}

#[test]
fn frozen_inheritance_host_call_in_and_reflection_without_import() {
    let mut alloc = HeapAllocator;
    let b = Builder::new(Config::default(), &mut alloc);

    // ソースで import していなくても fn_sig_in / type_of_in で参照できる
    let sig = b.fn_sig_in("rin:math", "sin").expect("sin sig");
    assert_eq!(sig.param_count(), 1);
    assert_eq!(sig.ret_type().to_string(), "f64");
    assert!(b.fn_sig_in("rin:math", "pi").is_none());
    assert!(b.fn_sig_in("rin:math", "tan").is_none());

    assert_eq!(b.type_of_in("rin:math", "pi").unwrap().to_string(), "f64");
    assert_eq!(
        b.type_of_in("rin:math", "cos").unwrap().to_string(),
        "(fn (f64) f64)"
    );
    assert!(b.type_of_in("rin:math", "tan").is_none());

    // 凍結後・未 import でも call_in_ref("rin:math", ...) で直接呼び出せる
    let mut m = b.into_machine();
    let x = m.val_float(9.0);
    let r = m.call_in_ref("rin:math", "sqrt", &[x]).unwrap();
    assert_eq!(r.as_float(), Some(3.0));
    m.release_val(x);

    // 未 import 環境で call_ref("sin", ...) は未定義エラー
    let zero = m.val_float(0.0);
    let err = m.call_ref("sin", &[zero]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.name");

    // 存在しないシンボル・非関数（pi）への call_in_ref
    let err = m.call_in_ref("rin:math", "tan", &[zero]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.module");
    assert!(
        err.message()
            .contains("exports: ceil, cos, floor, pi, sin, sqrt"),
        "unexpected message: {}",
        err.message()
    );

    let err = m.call_in_ref("rin:math", "pi", &[]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(err.rule(), "expr.call");
    m.release_val(zero);

    // 読み込み段階で大域 import した rin:math は凍結後もそのまま使える
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(Config::default(), &mut alloc2);
    b2.eval_ref("(import rin:math)").unwrap();
    b2.eval_ref("(import rin:math (sin))").unwrap();
    let mut m2 = b2.into_machine();
    assert_eq!(
        m2.eval_ref("(map math.cos [0.0])")
            .unwrap()
            .as_list()
            .unwrap()
            .next()
            .unwrap()
            .as_float(),
        Some(1.0)
    );
    assert_eq!(m2.eval_ref("(sin 0.0)").unwrap().as_float(), Some(0.0));
}

#[test]
fn load_modules_depends_on_rin_math_and_respects_limits_and_fma() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(Config::default(), &mut alloc);

    // load_modules で複数モジュールから rin:math に依存できる（権限不要）
    b.load_modules_ref(&[
        (
            "geom/circle",
            r#"
            (import rin:math (pi))
            (defn area ((r f64)) -> f64 (* pi (* r r)))
            "#,
        ),
        (
            "geom/main",
            r#"
            (import geom/circle)
            (import rin:math)
            (defn unit_area () -> f64 (+ (circle.area 1.0) (math.sin 0.0)))
            "#,
        ),
    ])
    .unwrap();

    let mut m = b.into_machine();
    let res = m.call_in_ref("geom/main", "unit_area", &[]).unwrap();
    assert_eq!(res.as_float(), Some(std::f64::consts::PI));

    // MathFma 設定が call_in_ref("rin:math", "sin", ...) にも反映される
    let arg = m.val_float(1.23456789);
    m.set_math_fma(MathFma::Strict);
    let strict_bits = m
        .call_in_ref("rin:math", "sin", &[arg])
        .unwrap()
        .as_float()
        .unwrap()
        .to_bits();
    assert_eq!(
        strict_bits,
        rin::math::sin(1.23456789, MathFma::Strict).to_bits()
    );
    m.set_math_fma(MathFma::Fused);
    let fused_bits = m
        .call_in_ref("rin:math", "sin", &[arg])
        .unwrap()
        .as_float()
        .unwrap()
        .to_bits();
    assert_eq!(
        fused_bits,
        rin::math::sin(1.23456789, MathFma::Fused).to_bits()
    );
    m.release_val(arg);

    // steps 上限が rin:math 呼び出しにも効く
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(
        Config {
            limits: Limits {
                steps: 2,
                ..Limits::default()
            },
            ..Config::default()
        },
        &mut alloc2,
    );
    b2.eval_ref("(import rin:math)").unwrap();
    let mut m2 = b2.into_machine();
    let err = m2
        .eval_ref("(+ (math.sin 0.0) (+ (math.cos 0.0) (math.sqrt 4.0)))")
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooManySteps);
}

#[test]
fn ffi_rin_math_pre_and_post_freeze_without_import() {
    let cfg = rin_config_default();
    let alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };
    let r = rin_new(cfg, alloc);
    assert!(!r.is_null());

    let mod_math = CString::new("rin:math").unwrap();
    let fn_sin = CString::new("sin").unwrap();
    let fn_sqrt = CString::new("sqrt").unwrap();
    let fn_tan = CString::new("tan").unwrap();

    // 凍結前・未 import でも rin_fn_arity_in / rin_fn_sig_format_in / rin_call_in が動く
    let mut arity = 0usize;
    assert!(unsafe { rin_fn_arity_in(r, mod_math.as_ptr(), fn_sin.as_ptr(), &mut arity) });
    assert_eq!(arity, 1);
    let mut buf = [0u8; 64];
    let n = unsafe {
        rin_fn_sig_format_in(
            r,
            mod_math.as_ptr(),
            fn_sin.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    assert!(n > 0);
    let sig_str = unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_str()
        .unwrap();
    assert_eq!(sig_str, "((x f64)) -> f64");

    let v9 = unsafe { rin_float(r, 9.0) };
    let args = [v9 as *const _];
    let res = unsafe { rin_call_in(r, mod_math.as_ptr(), fn_sqrt.as_ptr(), args.as_ptr(), 1) };
    assert!(res.ok);
    let mut out = 0.0;
    assert!(unsafe { rin_as_float(r, res.value, &mut out) });
    assert_eq!(out, 3.0);

    // 凍結前・未 import で rin_call("sin", ...) は未定義エラー
    let res = unsafe { rin_call(r, fn_sin.as_ptr(), args.as_ptr(), 1) };
    assert!(!res.ok);
    let err = unsafe { &*rin_last_error(r) };
    assert_eq!(err.kind, RinErrorKind::Runtime);

    // 凍結後も rin_call_in と rin_set_math_fma が動く
    assert!(unsafe { rin_freeze(r) });
    assert!(unsafe { rin_set_math_fma(r, RinMathFma::Fused as i32) });
    let res = unsafe { rin_call_in(r, mod_math.as_ptr(), fn_sin.as_ptr(), args.as_ptr(), 1) };
    assert!(res.ok);
    assert!(unsafe { rin_as_float(r, res.value, &mut out) });
    assert_eq!(out.to_bits(), rin::math::sin(9.0, MathFma::Fused).to_bits());

    // 不存在シンボルは [expr.module]
    let res = unsafe { rin_call_in(r, mod_math.as_ptr(), fn_tan.as_ptr(), args.as_ptr(), 1) };
    assert!(!res.ok);
    let err = unsafe { &*rin_last_error(r) };
    let rule = unsafe { CStr::from_ptr(err.rule) }.to_str().unwrap();
    assert_eq!(rule, "expr.module");

    unsafe { rin_drop(r, v9) };
    unsafe { rin_free(r) };

    // 読み込み段階で import した rin:math は凍結後の rin_eval に引き継がれる
    let r2 = rin_new(cfg, alloc);
    let build_src = CString::new("(import rin:math)").unwrap();
    let res = unsafe { rin_build(r2, build_src.as_ptr()) };
    assert!(res.ok);
    assert!(unsafe { rin_freeze(r2) });
    let eval_src = CString::new("(math.floor 3.9)").unwrap();
    let res = unsafe { rin_eval(r2, eval_src.as_ptr()) };
    assert!(res.ok);
    assert!(unsafe { rin_as_float(r2, res.value, &mut out) });
    assert_eq!(out, 3.0);
    let _ = ptr::null::<u8>();
    unsafe { rin_free(r2) };
}

#[cfg(feature = "std-value")]
#[test]
fn rin_test_runner_supports_rin_math_modules() {
    let report = rin::test::run(
        &[(
            "math_test.rin",
            r#"
            (import rin:test)
            (import m)
            (deftest "uses rin:math"
              (test.assert_eq (m.hyp 3.0 4.0) 5.0))
            "#,
        )],
        &[(
            "m",
            r#"
            (import rin:math (sqrt))
            (defn hyp ((a f64) (b f64)) -> f64 (sqrt (+ (* a a) (* b b))))
            "#,
        )],
        Limits::default(),
    );
    assert!(report.is_success(), "report: {report:#?}");
    assert_eq!(report.tests.len(), 1);
}

#[cfg(feature = "std-value")]
#[test]
fn host_call_in_value_api_for_rin_math() {
    let mut alloc = HeapAllocator;
    let b = Builder::new(Config::default(), &mut alloc);
    let mut m = b.freeze().unwrap();
    let res = m
        .call_in("rin:math", "ceil", &[rin::Value::Float(2.1)])
        .unwrap();
    assert_eq!(res, rin::Value::Float(3.0));
    let err = m.call_in("rin:math", "unknown", &[]).unwrap_err();
    assert_eq!(err.rule(), "expr.module");
    assert_eq!(err.at, rin::Span::default());
}
