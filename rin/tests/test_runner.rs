use rin::test::{
    AssertionKind, MAX_FAILURES_PER_TEST, MAX_VALUE_DISPLAY_BYTES, TestStatus, run, run_filtered,
};
use rin::{
    Builder, Config, ErrorKind, HeapAllocator, Limits, Value, eval, parse_imports,
    parse_imports_iter,
};

#[test]
fn collects_assertions_in_control_flow_and_continues_after_failure() {
    let source = r#"
(import rin:test)
(def x 5)
(deftest "multiple"
  (let (n 2)
    (test.assert_eq (+ x n) 8)
    (test.assert false)
    (if false (test.assert false) (test.assert true))
    (test.assert_eq (test.assert_eq n 2) (when false 1))))
(deftest "next" (test.assert_eq x 5))
"#;
    let r = run(&[("checks.rin", source)], &[], Limits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.tests.len(), 2);
    assert_eq!(r.tests[0].status, TestStatus::Failed);
    assert_eq!(r.tests[0].failures.len(), 2);
    assert_eq!(r.tests[0].omitted_failures, 0);
    let f = &r.tests[0].failures[0];
    assert_eq!(f.assertion, AssertionKind::AssertEq);
    assert_eq!(f.actual, "7");
    assert_eq!(f.expected, "8");
    assert!(!f.actual_truncated);
    assert!(!f.expected_truncated);
    assert_eq!(f.module, None);
    assert_eq!((f.at.line, f.at.col), (6, 5));
    let f2 = &r.tests[0].failures[1];
    assert_eq!(f2.assertion, AssertionKind::Assert);
    assert_eq!(f2.actual, "false");
    assert_eq!(f2.expected, "true");
    assert_eq!(r.tests[1].status, TestStatus::Passed);
}

#[test]
fn tests_get_fresh_environments_and_step_budgets() {
    let source = r#"
(import rin:test)
(def x 1)
(deftest "first" (def y 2) (test.assert_eq (+ x y) 3))
(deftest "second" (def y 10) (test.assert_eq (+ x y) 11))
"#;
    assert!(run(&[("fresh", source)], &[], Limits::default()).is_success());
    let source =
        "(import rin:test) (deftest \"a\" (test.assert true)) (deftest \"b\" (test.assert true))";
    let report = run(
        &[("steps", source)],
        &[],
        Limits {
            steps: 10,
            ..Limits::default()
        },
    );
    assert!(report.is_success(), "{report:?}");
    let report = run(
        &[("steps", source)],
        &[],
        Limits {
            steps: 1,
            ..Limits::default()
        },
    );
    assert!(
        report
            .tests
            .iter()
            .all(|t| t.error.as_ref().unwrap().kind == ErrorKind::TooManySteps)
    );
}

#[test]
fn runtime_error_preserves_prior_failures_and_other_tests_run() {
    let r = run(
        &[(
            "errors",
            "(import rin:test) (deftest \"bad\" (test.assert false) (/ 1 0)) (deftest \"ok\" (test.assert true))",
        )],
        &[],
        Limits::default(),
    );
    assert_eq!(r.tests[0].status, TestStatus::Error);
    assert_eq!(r.tests[0].failures.len(), 1);
    assert_eq!(r.tests[0].error.as_ref().unwrap().kind, ErrorKind::Runtime);
    assert_eq!(r.tests[1].status, TestStatus::Passed);

    let r = run(
        &[(
            "types",
            "(import rin:test) (deftest \"bad\" (test.assert_eq 1 true))",
        )],
        &[],
        Limits::default(),
    );
    assert_eq!(r.tests[0].error.as_ref().unwrap().kind, ErrorKind::Type);
    assert_eq!(r.tests[0].error.as_ref().unwrap().rule(), "test.assert");
}

#[test]
fn deftest_and_rin_test_are_rejected_outside_test_env() {
    // deftest is rejected as Parse error outside test env
    let err = eval("(deftest \"x\" true)").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Parse);
    assert_eq!(err.rule(), "test.deftest");
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let err = builder
        .load_module("m", "(deftest \"x\" true)")
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Parse);
    assert_eq!(err.rule(), "test.deftest");

    // (import rin:test ...) is rejected as Type error [test.assert] outside test env
    for src in [
        "(import rin:test)",
        "(import rin:test as t)",
        "(import rin:test (assert assert_eq))",
        "(import rin:test as *)",
    ] {
        let err = eval(src).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Type, "{src}: {err}");
        assert_eq!(err.rule(), "test.assert", "{src}: {err}");
    }

    // load_modules rejects (import rin:test) before any module body runs
    let mut alloc = HeapAllocator;
    let mut builder = Builder::new(Config::default(), &mut alloc);
    let err = builder
        .load_modules(&[("a", "(/ 1 0)"), ("b", "(import rin:test) (def x 1)")])
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Type, "{err}");
    assert_eq!(err.rule(), "test.assert", "{err}");

    // call_in / call_in_ref on rin:test returns Runtime [test.assert] at 0:0
    let mut alloc = HeapAllocator;
    let builder = Builder::new(Config::default(), &mut alloc);
    let mut machine = builder.freeze().unwrap();
    let err = machine
        .call_in("rin:test", "assert", &[Value::Bool(true)])
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Runtime, "{err}");
    assert_eq!(err.rule(), "test.assert", "{err}");
    assert_eq!((err.at.line, err.at.col), (0, 0));

    let err = machine
        .call_in_ref("rin:test", "assert_eq", &[])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime, "{err}");
    assert_eq!(err.rule(), "test.assert", "{err}");
    assert_eq!((err.at().line, err.at().col), (0, 0));

    // parse_imports / parse_imports_iter accepts (import rin:test)
    let imports = parse_imports("(import rin:test) (def x 1)").unwrap();
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].path, "rin:test");
    let seen: Vec<_> = parse_imports_iter("(import rin:test as t)")
        .map(|r| r.unwrap().path.to_owned())
        .collect();
    assert_eq!(seen, vec!["rin:test".to_owned()]);

    // C FFI rin_call_in on rin:test returns RIN_ERR_RUNTIME [test.assert] at 0:0
    let r = rin::ffi::rin_new(
        rin::ffi::rin_config_default(),
        rin::ffi::RinAllocator {
            alloc: None,
            dealloc: None,
            ctx: std::ptr::null_mut(),
        },
    );
    assert!(!r.is_null());
    let m = std::ffi::CString::new("rin:test").unwrap();
    let f = std::ffi::CString::new("assert").unwrap();
    let res = unsafe { rin::ffi::rin_call_in(r, m.as_ptr(), f.as_ptr(), std::ptr::null(), 0) };
    assert!(!res.ok);
    let err = unsafe { &*rin::ffi::rin_last_error(r) };
    assert_eq!(err.kind, rin::ffi::RinErrorKind::Runtime);
    assert_eq!((err.line, err.col), (0, 0));
    let rule = unsafe { std::ffi::CStr::from_ptr(err.rule) }
        .to_str()
        .unwrap();
    assert_eq!(rule, "test.assert");
    unsafe { rin::ffi::rin_free(r) };
}

#[test]
fn check_and_check_eq_are_ordinary_identifiers_everywhere() {
    let normal = r#"
(defn check ((x i64)) -> i64 (+ x 1))
(defn check_eq ((a i64) (b i64)) -> bool (== a b))
(if (check_eq (check 1) 2) 42 0)
"#;
    assert_eq!(eval(normal).unwrap(), Value::Int(42));

    for source in [
        r#"(import rin:test) (defn check ((x i64)) -> i64 (+ x 1)) (deftest "fn" (test.assert_eq (check 1) 2))"#,
        r#"(import rin:test) (defn check_eq ((a i64) (b i64)) -> bool (== a b)) (deftest "fn2" (test.assert (check_eq 3 3)))"#,
        r#"(import rin:test) (deftest "x" (let (check 1) (test.assert_eq check 1)))"#,
        r#"(import rin:test) (deftest "y" (let (f (fn (check) check)) (test.assert_eq (f 2) 2)))"#,
        r#"(import rin:test) (deftest "capture" (let (check 3 f (fn () check)) (test.assert_eq (f) 3)))"#,
        r#"(import rin:test) (deftest "match" (match some(4) (some(check) (test.assert_eq check 4)) (none (test.assert false))))"#,
        r#"(import rin:test) (def check 5) (deftest "global" (test.assert_eq check 5))"#,
        r#"(import rin:test) (deftest "names" (let (check 1 check_eq 2) (test.assert (== (+ check check_eq) 3))))"#,
    ] {
        let report = run(&[("bindings", source)], &[], Limits::default());
        assert!(report.is_success(), "{source}: {report:?}");
    }

    // deftest remains reserved
    let reserved = run(
        &[(
            "reserved",
            r#"(import rin:test) (deftest "names" (let (deftest 1) (test.assert (== deftest 1))))"#,
        )],
        &[],
        Limits::default(),
    );
    assert_eq!(reserved.errors.len(), 1);
    assert_eq!(reserved.errors[0].error.kind, ErrorKind::Parse);
    assert_eq!(reserved.errors[0].error.rule(), "src.keywords");
}

#[test]
fn deftest_structure_validation() {
    // 0 deftest in test file -> [test.deftest] prep error
    for source in ["", "(def x 1)", "(import rin:test) (test.assert true)"] {
        let r = run(&[("empty.rin", source)], &[], Limits::default());
        assert_eq!(r.errors.len(), 1, "{source}: {r:?}");
        assert_eq!(r.errors[0].error.rule(), "test.deftest", "{source}: {r:?}");
        assert!(r.tests.is_empty());
    }

    // 0 test files or filter excluding all tests is NOT an error
    assert!(run(&[], &[], Limits::default()).is_success());
    let filtered = run_filtered(
        &[(
            "t.rin",
            "(import rin:test) (deftest \"a\" (test.assert true))",
        )],
        &[],
        Limits::default(),
        Some("nomatch"),
    );
    assert!(filtered.is_success(), "{filtered:?}");
    assert!(filtered.tests.is_empty());

    // invalid deftest forms -> [test.deftest]
    for source in [
        "(deftest 1 true)",
        "(deftest \"x\" (if false (deftest \"nested\") 1))",
        "(deftest \"x\") (deftest \"x\")",
        "(deftest \"x\" (import rin:test))",
        "(deftest \"x\" (export foo))",
    ] {
        let r = run(&[("bad.rin", source)], &[], Limits::default());
        assert_eq!(r.errors.len(), 1, "{source}: {r:?}");
        assert_eq!(r.errors[0].error.rule(), "test.deftest", "{source}: {r:?}");
        assert!(r.tests.is_empty());
    }

    // import after deftest -> [expr.module]
    let r = run(
        &[("late_import.rin", "(deftest \"a\" true) (import rin:test)")],
        &[],
        Limits::default(),
    );
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert_eq!(r.errors[0].error.rule(), "expr.module");
}

#[test]
fn modules_are_loaded_by_dependency_and_errors_have_sources() {
    let modules = [
        ("a", "(import b) (defn double ((x i64)) -> i64 (+ x b.n))"),
        ("b", "(def n 3)"),
    ];
    let r = run(
        &[(
            "modules",
            "(import rin:test) (import a) (deftest \"works\" (test.assert_eq (a.double 3) 6))",
        )],
        &modules,
        Limits::default(),
    );
    assert!(r.is_success(), "{r:?}");
    for modules in [
        vec![("a", "(import missing)")],
        vec![("a", "(import b)"), ("b", "(import a)")],
        vec![("a", "1"), ("a", "2")],
    ] {
        let r = run(&[], &modules, Limits::default());
        assert_eq!(r.errors.len(), 1);
        assert_eq!(r.errors[0].error.rule(), "test.modules");
    }
    let r = run(
        &[("t", "(import m) (deftest \"error\" (m.fail))")],
        &[("m", "(defn fail () -> i64 (/ 1 0))")],
        Limits::default(),
    );
    assert_eq!(r.tests[0].error.as_ref().unwrap().module(), Some("m"));
    assert!(!r.tests[0].error.as_ref().unwrap().backtrace().is_empty());
}

#[test]
fn rin_test_all_import_forms_helpers_first_class_and_module_top_level() {
    let modules = [(
        "helper",
        r#"
(import rin:test as t)
(t.assert_eq 1 10)
(defn expect_even ((n i64)) -> void
  (t.assert_eq (% n 2) 0))
"#,
    )];
    let source = r#"
(import rin:test)
(import rin:test (assert assert_eq))
(import rin:test as *)
(import helper)

(def setup_check (test.assert_eq 2 20))

(defn local_helper ((x i64)) -> void
  (assert_eq x 99))

(deftest "order and provenance"
  (helper.expect_even 3)
  (local_helper 4)
  (map test.assert [true false true])
  (test.assert_eq 'a 'b))
"#;
    let r = run(&[("full_test.rin", source)], &modules, Limits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.tests.len(), 1);
    let t = &r.tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    assert_eq!(t.failures.len(), 6, "{:#?}", t.failures);

    // 1. helper module top-level
    assert_eq!(t.failures[0].module.as_deref(), Some("helper"));
    assert_eq!(t.failures[0].actual, "1");
    assert_eq!(t.failures[0].expected, "10");

    // 2. test setup top-level
    assert_eq!(t.failures[1].module, None);
    assert_eq!(t.failures[1].actual, "2");
    assert_eq!(t.failures[1].expected, "20");

    // 3. helper module function (with backtrace)
    assert_eq!(t.failures[2].module.as_deref(), Some("helper"));
    assert_eq!(t.failures[2].actual, "1");
    assert_eq!(t.failures[2].expected, "0");
    assert!(
        !t.failures[2].backtrace.is_empty(),
        "expected backtrace for helper module failure"
    );

    // 4. local helper function (with backtrace)
    assert_eq!(t.failures[3].module, None);
    assert_eq!(t.failures[3].actual, "4");
    assert_eq!(t.failures[3].expected, "99");
    assert!(
        !t.failures[3].backtrace.is_empty(),
        "expected backtrace for local helper failure"
    );

    // 5. first-class (map test.assert ...)
    assert_eq!(t.failures[4].assertion, AssertionKind::Assert);
    assert_eq!(t.failures[4].actual, "false");
    assert_eq!(t.failures[4].expected, "true");

    // 6. datum assert_eq
    assert_eq!(t.failures[5].assertion, AssertionKind::AssertEq);
    assert_eq!(t.failures[5].actual, "'a");
    assert_eq!(t.failures[5].expected, "'b");
}

#[test]
fn module_load_failure_is_preserved_when_module_load_later_errors() {
    let modules = [(
        "broken",
        r#"
(import rin:test)
(def _a (test.assert false))
(def _b (/ 1 0))
"#,
    )];
    let source = r#"
(import broken)
(deftest "after broken module" true)
"#;
    let r = run(&[("t.rin", source)], &modules, Limits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.tests.len(), 1);
    let t = &r.tests[0];
    assert_eq!(t.status, TestStatus::Error);
    assert_eq!(t.failures.len(), 1);
    assert_eq!(t.failures[0].module.as_deref(), Some("broken"));
    assert_eq!(t.error.as_ref().unwrap().kind, ErrorKind::Runtime);
}

#[test]
fn filters_skip_execution_but_not_syntax_validation() {
    let r = run_filtered(
        &[(
            "filter",
            "(import rin:test) (deftest \"bad\" (/ 1 0)) (deftest \"good\" (test.assert true))",
        )],
        &[],
        Limits::default(),
        Some("oo"),
    );
    assert_eq!(r.tests.len(), 1);
    assert_eq!(r.tests[0].name, "good");
    assert!(r.is_success());
    let r = run_filtered(
        &[("bad", "(deftest 123 true)")],
        &[],
        Limits::default(),
        Some("good"),
    );
    assert!(!r.is_success());
}

#[test]
fn assertions_work_in_closures_and_iterative_compilation() {
    let nested = format!(
        "{}(test.assert false){}",
        "(when true ".repeat(50),
        ")".repeat(50)
    );
    let source = format!(
        "(import rin:test) (deftest \"deep\" {nested} (map (fn (x) (test.assert_eq x 1)) [1 2 3]))"
    );
    let r = run(&[("deep", &source)], &[], Limits::default());
    assert_eq!(r.tests[0].status, TestStatus::Failed);
    assert_eq!(r.tests[0].failures.len(), 3);
}

#[test]
fn depth_and_memory_limits_are_errors() {
    let r = run(
        &[(
            "depth",
            "(defn f ((x i64)) -> i64 (+ 1 (f x))) (deftest \"depth\" (f 0))",
        )],
        &[],
        Limits {
            depth: 4,
            ..Limits::default()
        },
    );
    assert_eq!(r.tests[0].error.as_ref().unwrap().kind, ErrorKind::TooDeep);
    let r = run(
        &[(
            "memory",
            "(import rin:test) (deftest \"memory\" (test.assert_eq [1 2 3] [1 2 3]))",
        )],
        &[],
        Limits {
            memory_bytes: 0,
            ..Limits::default()
        },
    );
    assert_eq!(
        r.tests[0].error.as_ref().unwrap().kind,
        ErrorKind::TooMuchMemory
    );
}

#[test]
fn failure_recording_caps_at_64_and_counts_omitted_failures() {
    let mut body = String::from("(import rin:test)\n(deftest \"many\"\n");
    for i in 0..65 {
        body.push_str(&format!("  (test.assert_eq {i} 999)\n"));
    }
    body.push_str(")\n");

    let r = run(&[("many_test.rin", &body)], &[], Limits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.tests.len(), 1);
    let t = &r.tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    assert_eq!(t.failures.len(), MAX_FAILURES_PER_TEST);
    assert_eq!(t.omitted_failures, 1);
    assert_eq!(t.failures[0].actual, "0");
    assert_eq!(t.failures[63].actual, "63");

    // When followed by a runtime error, omitted_failures is preserved and status is Error
    let body_err = format!(
        "{}(deftest \"many_err\"\n{}\n  (/ 1 0))\n",
        "(import rin:test)\n",
        (0..66)
            .map(|i| format!("  (test.assert_eq {i} 999)"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let r = run(&[("many_err_test.rin", &body_err)], &[], Limits::default());
    assert_eq!(r.tests[0].status, TestStatus::Error);
    assert_eq!(r.tests[0].failures.len(), MAX_FAILURES_PER_TEST);
    assert_eq!(r.tests[0].omitted_failures, 2);
}

#[test]
fn huge_shared_dag_value_is_formatted_bounded_without_explosion() {
    // Build a 20-level shared DAG of nested lists (~2^20 leaves if expanded!)
    let mut source = String::from("(import rin:test)\n(deftest \"dag\"\n  (let (x [1 2]");
    for _ in 0..20 {
        source.push_str(" x [x x]");
    }
    source.push_str(")\n    (test.assert_eq x []))\n)\n");

    let r = run(&[("dag_test.rin", &source)], &[], Limits::default());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.tests.len(), 1);
    let t = &r.tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    assert_eq!(t.failures.len(), 1);
    let f = &t.failures[0];
    assert!(f.actual_truncated, "expected actual_truncated=true");
    assert!(!f.expected_truncated, "expected expected_truncated=false");
    assert!(
        f.actual.len() <= MAX_VALUE_DISPLAY_BYTES,
        "actual len {} > {}",
        f.actual.len(),
        MAX_VALUE_DISPLAY_BYTES
    );
    assert!(f.actual.ends_with("..."), "actual: {}", f.actual);
    assert_eq!(f.expected, "[]");
}
