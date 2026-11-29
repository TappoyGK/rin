//! 末尾呼び出しのフレーム置換でも、呼び出し先と引数の所有権を保つ。
use rin::{Builder, Config, ErrorKind, HeapAllocator, Limits, Value};

#[test]
fn tail_calls_keep_captures_and_arguments_alive() {
    let cases = [
        (
            "(defn t () -> i64 (let (big [1] f (fn (x) (len big))) (f 0)))",
            "(t)",
            vec![],
            Value::Int(1),
        ),
        (
            "(defn t ((big (list i64))) -> i64 (let (f (fn (x) (len big))) (f 0)))",
            "(t [1])",
            vec![rin::eval("[1]").unwrap()],
            Value::Int(1),
        ),
        (
            "(defn t () -> i64 (let (big [1]) ((fn (x) (len big)) 0)))",
            "(t)",
            vec![],
            Value::Int(1),
        ),
        (
            "(defn t () -> i64 (let (big [1] f (fn (x) (len big))) (+ 0 (f 0))))",
            "(t)",
            vec![],
            Value::Int(1),
        ),
        (
            "(defn t () -> i64 (let (n 5 f (fn (x) n)) (f 0)))",
            "(t)",
            vec![],
            Value::Int(5),
        ),
        // 引数とキャプチャが同じ値を指し、ヒープ値そのものを返す。
        (
            "(defn t () -> (list i64) (let (big [1 2] f (fn (x) (if (== x big) x []))) (f big)))",
            "(t)",
            vec![],
            rin::eval("[1 2]").unwrap(),
        ),
        // 末尾呼び出し先が、さらにキャプチャを持つクロージャを返す。
        (
            "(defn make () -> (fn (i64) i64) (let (big [1 2] f (fn (x) (fn ((y i64)) -> i64 (len big)))) (f 0))) (defn t () -> i64 (let (g (make)) (g 0)))",
            "(t)",
            vec![],
            Value::Int(2),
        ),
        // map から入った関数の中でも、末尾呼び出し先の寿命を保つ。
        (
            "(defn t () -> (list i64) (map (fn (n) (let (big [n] f (fn (x) (len big))) (f 0))) [1 2 3]))",
            "(t)",
            vec![],
            rin::eval("[1 1 1]").unwrap(),
        ),
        // 前の呼び出し先が捕捉しているクロージャへ、さらに末尾呼び出しする。
        (
            "(defn t () -> i64 (let (big [1 2] h (fn (y) (len big)) g (fn (x) (h x))) (g 0)))",
            "(t)",
            vec![],
            Value::Int(2),
        ),
        // 保持用のスタック位置を残したまま、通常呼び出しから命令ループへ戻る。
        (
            "(defn identity ((x (list i64))) -> (list i64) x) (defn t () -> i64 (let (big [1 2] f (fn (x) (+ (len big) (len (identity big))))) (f 0)))",
            "(t)",
            vec![],
            Value::Int(4),
        ),
        // 同一のクロージャへ繰り返し末尾呼び出しする。
        (
            "(defn repeat ((n i64) (f (fn (i64) i64))) -> i64 (if (== n 0) (f 0) (repeat (- n 1) f))) (defn t () -> i64 (let (big [1 2] f (fn ((x i64)) -> i64 (len big))) (repeat 1000 f)))",
            "(t)",
            vec![],
            Value::Int(2),
        ),
        // 呼び出し先と捕捉値を繰り返し交換し、古い値を溜め込まない。
        (
            "(defn hop ((n i64) (xs (list i64))) -> (list i64) (if (== n 0) xs (let (big [n] f (fn (x) (hop x big))) (f (- n 1))))) (defn t () -> (list i64) (hop 1000 []))",
            "(t)",
            vec![],
            rin::eval("[1]").unwrap(),
        ),
    ];
    for (definitions, call, args, expected) in cases {
        for from_host in [false, true] {
            let mut alloc = HeapAllocator;
            let mut machine = Builder::new(
                Config {
                    limits: Limits {
                        memory_bytes: 64 * 1024,
                        ..Limits::default()
                    },
                    ..Config::default()
                },
                &mut alloc,
            );
            machine.eval(definitions).unwrap();
            let mut machine = machine.freeze().unwrap();
            let before = machine.live_bytes();
            for _ in 0..3 {
                let value = if from_host {
                    machine.call("t", &args)
                } else {
                    machine.eval(call)
                }
                .unwrap();
                assert_eq!(value, expected, "{definitions}, host={from_host}");
                assert_eq!(
                    machine.live_bytes(),
                    before,
                    "{definitions}, host={from_host}"
                );
            }
        }
    }
}

#[test]
fn tail_call_errors_release_captures() {
    for (body, ret_ty, kind, rule) in [
        ("(/ (len big) 0)", "i64", ErrorKind::Runtime, "op.arith"),
        ("(loop big)", "i64", ErrorKind::TooManySteps, "eval.limits"),
        (
            "(map (fn (y) (loop big)) [0])",
            "(list i64)",
            ErrorKind::TooManySteps,
            "eval.limits",
        ),
        (
            "(range 0 100000)",
            "(list i64)",
            ErrorKind::TooMuchMemory,
            "eval.limits",
        ),
    ] {
        for from_host in [false, true] {
            let mut alloc = HeapAllocator;
            let mut machine = Builder::new(
                Config {
                    limits: Limits {
                        steps: if kind == ErrorKind::TooMuchMemory {
                            200_000
                        } else {
                            2000
                        },
                        memory_bytes: 64 * 1024,
                        ..Limits::default()
                    },
                    ..Config::default()
                },
                &mut alloc,
            );
            machine
                .eval(&format!(
                    "(defn loop ((x (list i64))) -> i64 (loop x)) (defn t () -> {ret_ty} (let (big [1] f (fn (x) {body})) (f 0)))"
                ))
                .unwrap();
            let mut machine = machine.freeze().unwrap();
            let before = machine.live_bytes();
            let error = if from_host {
                machine.call("t", &[])
            } else {
                machine.eval("(t)")
            }
            .unwrap_err();
            assert_eq!(error.kind, kind);
            assert_eq!(error.rule(), rule);
            assert!(!error.backtrace().is_empty());
            assert_eq!(machine.live_bytes(), before);
            assert_eq!(machine.eval("(+ 1 2)").unwrap(), Value::Int(3));
        }
    }
}
