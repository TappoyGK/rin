use std::ptr;

use rin::ffi::{
    RIN_PERM_IO, RinAllocator, RinErrorKind, rin_build, rin_call_in, rin_config_default, rin_drop,
    rin_eval, rin_free, rin_freeze, rin_last_error, rin_last_output, rin_new, rin_set_args,
    rin_set_output_sink, rin_set_stdin, rin_text,
};
use rin::{
    ArenaAllocator, Builder, Config, ErrorKind, HeapAllocator, Limits, OutputSink, Permission,
    Permissions,
};

fn io_config(limits: Limits) -> Config {
    Config {
        limits,
        permissions: Permissions::none().enable(Permission::Io),
        ..Config::default()
    }
}

struct VecSink(Vec<u8>);

impl OutputSink for VecSink {
    fn write_output(&mut self, bytes: &[u8]) {
        assert!(
            std::str::from_utf8(bytes).is_ok(),
            "sink received non-UTF-8"
        );
        self.0.extend_from_slice(bytes);
    }
}

#[test]
fn print_println_eval_order_format_and_zero_args() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(io_config(Limits::default()), &mut alloc);
    b.eval_ref("(import rin:io)").unwrap();

    // 0 args
    b.eval_ref("(io.print)").unwrap();
    assert_eq!(b.output(), "");
    b.eval_ref("(io.println)").unwrap();
    assert_eq!(b.output(), "\n");

    // Left-to-right argument evaluation BEFORE writing
    // ((io.print "outer" (let (_ (io.print "inner")) 7))) => "innerouter7"
    b.eval_ref(r#"(io.print "outer" (let (_ (io.print "inner")) 7))"#)
        .unwrap();
    assert_eq!(b.output(), "innerouter7");

    // Error while evaluating later argument: nothing written for that print call
    let err = b.eval_ref(r#"(io.print "nope" (/ 1 0))"#).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(b.output(), "");

    // Top-level 6 basic types vs nested / compound [io.format]
    b.eval_ref("(defschema Point (struct Point (x i64) (y i64)))")
        .unwrap();
    b.eval_ref("(defschema Opt2 (variant Opt2 (Empty) (Val i64)))")
        .unwrap();
    b.eval_ref(
        r#"
        (io.println 42 " " 3.5 " " true " " \a " " "hi\nthere" " " 'foo)
        (io.println ['foo] " " ["a\nb"] " " (tuple 1 'bar) " " (some "x") " " none)
        (io.println Point { x: 1 y: 2 } " " Opt2.Empty " " Opt2.Val(9))
        "#,
    )
    .unwrap();
    assert_eq!(
        b.output(),
        "42 3.5 true a hi\nthere foo\n['foo] [\"a\\nb\"] (tuple 1 'bar) some(\"x\") none\nPoint { x: 1 y: 2 } Opt2.Empty Opt2.Val(9)\n"
    );

    // First-class function value
    b.eval_ref(r#"(let (p io.print) (p "first-" "class"))"#)
        .unwrap();
    assert_eq!(b.output(), "first-class");
}

#[test]
fn output_buffer_reset_and_preservation_on_errors_and_rollback() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(io_config(Limits::default()), &mut alloc);
    b.eval_ref("(import rin:io)").unwrap();

    // Preserved on runtime error after partial output
    b.eval_ref(r#"(io.print "before") (/ 1 0)"#).unwrap_err();
    assert_eq!(b.output(), "before");

    // Reset at start of next eval; preflight syntax/type error leaves output empty
    let err = b.eval_ref("(+ 1 \"bad\")").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Type);
    assert_eq!(b.output(), "");

    // load_modules concatenates output across modules, and preserves it on rollback
    let err = b
        .load_modules_ref(&[
            (
                "a",
                r#"(import rin:io) (def x (let (_ (io.print "A:")) 1))"#,
            ),
            (
                "b",
                r#"(import rin:io) (import a) (def y (let (_ (io.print "B:")) (/ 1 0)))"#,
            ),
        ])
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Runtime);
    assert_eq!(b.output(), "A:B:");

    // Successful load_modules resets previous output and concatenates both modules
    b.load_modules_ref(&[
        ("a", r#"(import rin:io) (def x (let (_ (io.print "A1:")) 1))"#),
        (
            "b",
            r#"(import rin:io) (import a) (def y (let (_ (io.print "B1")) a.x)) (defn speak ((s text)) -> void (io.print s))"#,
        ),
    ])
    .unwrap();
    assert_eq!(b.output(), "A1:B1");

    // Frozen Machine: call / call_in / eval / eval_with each reset output
    b.eval_ref(r#"(defn greet () -> void (io.print "hello"))"#)
        .unwrap();
    let mut m = b.into_machine();
    m.call_ref("greet", &[]).unwrap();
    assert_eq!(m.output(), "hello");

    let msg = m.val_text("from-mod").unwrap();
    m.call_in_ref("b", "speak", &[msg]).unwrap();
    m.release_val(msg);
    assert_eq!(m.output(), "from-mod");

    let s = m.val_text("direct").unwrap();
    m.call_in_ref("rin:io", "println", &[s]).unwrap();
    m.release_val(s);
    assert_eq!(m.output(), "direct\n");

    let x = m.val_int(99);
    m.eval_with_vals(r#"(io.print "x=" x)"#, &[("x", "i64", x)])
        .unwrap();
    assert_eq!(m.output(), "x=99");
}

#[test]
fn stdin_and_args_persistence_freeze_nul_and_oom() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(io_config(Limits::default()), &mut alloc);
    b.eval_ref("(import rin:io)").unwrap();

    // Defaults
    assert_eq!(b.eval_ref("(io.stdin)").unwrap().as_text(), Some(""));
    assert_eq!(b.eval_ref("(len (io.args))").unwrap().as_int(), Some(0));

    // Set stdin (with NUL) and args, persist across evals and freeze
    b.set_stdin_ref("line1\0line2").unwrap();
    b.set_args_ref(&["--flag", "a\0b"]).unwrap();

    b.eval_ref("(def saved (io.stdin))").unwrap();
    b.eval_ref("(defn current () -> text (io.stdin))").unwrap();
    assert_eq!(b.eval_ref("saved").unwrap().as_text(), Some("line1\0line2"));
    assert_eq!(
        b.eval_ref("(current)").unwrap().as_text(),
        Some("line1\0line2")
    );

    let mut m = b.into_machine();
    assert_eq!(m.eval_ref("saved").unwrap().as_text(), Some("line1\0line2"));
    assert_eq!(
        m.eval_ref("(current)").unwrap().as_text(),
        Some("line1\0line2")
    );
    assert_eq!(
        m.eval_ref("(get (io.args) 1)")
            .unwrap()
            .as_some()
            .unwrap()
            .as_text(),
        Some("a\0b")
    );

    // Updating stdin after freeze changes (current) but not saved
    m.set_stdin_ref("updated").unwrap();
    assert_eq!(m.eval_ref("saved").unwrap().as_text(), Some("line1\0line2"));
    assert_eq!(m.eval_ref("(current)").unwrap().as_text(), Some("updated"));

    // OOM on set_stdin_ref / set_args_ref preserves previous values
    let mut small_alloc = HeapAllocator;
    let mut b_small = Builder::new(
        io_config(Limits {
            memory_bytes: 16 * 1024,
            ..Limits::default()
        }),
        &mut small_alloc,
    );
    b_small.eval_ref("(import rin:io)").unwrap();
    b_small.set_stdin_ref("keep-me").unwrap();
    b_small.set_args_ref(&["keep-arg"]).unwrap();

    let huge = "x".repeat(32 * 1024);
    let err = b_small.set_stdin_ref(&huge).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooMuchMemory);
    let err = b_small.set_args_ref(&[&huge]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooMuchMemory);

    assert_eq!(
        b_small.eval_ref("(io.stdin)").unwrap().as_text(),
        Some("keep-me")
    );
    assert_eq!(
        b_small
            .eval_ref("(get (io.args) 0)")
            .unwrap()
            .as_some()
            .unwrap()
            .as_text(),
        Some("keep-arg")
    );
}

#[test]
fn args_parsing_all_four_classifications() {
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(io_config(Limits::default()), &mut alloc);
    b.eval_ref("(import rin:io)").unwrap();
    b.set_args_ref(&[
        "--verbose",
        "--out=first",
        "--out=a=b",
        "--empty=",
        "--=not-an-opt",
        "-v",
        "-",
        "-5",
        "",
        "pos1",
        "--",
        "--after-flag",
        "--out=ignored",
        "--",
        "pos2",
    ])
    .unwrap();

    assert_eq!(
        b.eval_ref("(io.flag \"verbose\")").unwrap().as_bool(),
        Some(true)
    );
    assert_eq!(
        b.eval_ref("(io.flag \"after-flag\")").unwrap().as_bool(),
        Some(false)
    );
    assert_eq!(
        b.eval_ref("(io.flag \"out\")").unwrap().as_bool(),
        Some(false)
    );
    assert_eq!(b.eval_ref("(io.flag \"\")").unwrap().as_bool(), Some(false));

    assert_eq!(
        b.eval_ref("(io.opt \"out\")")
            .unwrap()
            .as_some()
            .unwrap()
            .as_text(),
        Some("a=b")
    );
    assert_eq!(
        b.eval_ref("(io.opt \"empty\")")
            .unwrap()
            .as_some()
            .unwrap()
            .as_text(),
        Some("")
    );
    assert!(b.eval_ref("(io.opt \"missing\")").unwrap().is_none());
    assert_eq!(
        b.eval_ref("(io.opt \"\")")
            .unwrap()
            .as_some()
            .unwrap()
            .as_text(),
        Some("not-an-opt")
    );
    assert_eq!(
        b.eval_ref("(== (io.opts \"\") [\"not-an-opt\"])")
            .unwrap()
            .as_bool(),
        Some(true)
    );

    assert_eq!(
        b.eval_ref("(== (io.opts \"out\") [\"first\" \"a=b\"])")
            .unwrap()
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        b.eval_ref(
            r#"(== (io.positional) ["-v" "-" "-5" "" "pos1" "--after-flag" "--out=ignored" "--" "pos2"])"#
        )
        .unwrap()
        .as_bool(),
        Some(true)
    );
}

#[test]
fn streaming_dag_print_respects_step_and_memory_limits_and_preserves_utf8() {
    // Shared DAG: 20 levels => 2^20 leaves if expanded
    let dag_src = r#"
        (import rin:io)
        (let (x0 ["あ" "い"]
              x1 [x0 x0]
              x2 [x1 x1]
              x3 [x2 x2]
              x4 [x3 x3]
              x5 [x4 x4]
              x6 [x5 x5]
              x7 [x6 x6]
              x8 [x7 x7]
              x9 [x8 x8]
              x10 [x9 x9])
          (io.print x10))
    "#;

    // Hits TooManySteps cleanly and preserves valid UTF-8 prefix
    let mut alloc = HeapAllocator;
    let mut b = Builder::new(
        io_config(Limits {
            steps: 500,
            ..Limits::default()
        }),
        &mut alloc,
    );
    let err = b.eval_ref(dag_src).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooManySteps);
    assert!(!b.output().is_empty());
    assert!(b.output().starts_with("[[[["));

    // Hits TooMuchMemory cleanly in buffer mode and preserves valid UTF-8 prefix
    let mut alloc2 = HeapAllocator;
    let mut b2 = Builder::new(
        io_config(Limits {
            steps: 1_000_000,
            memory_bytes: 32 * 1024,
            ..Limits::default()
        }),
        &mut alloc2,
    );
    let err = b2.eval_ref(dag_src).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooMuchMemory);
    assert!(!b2.output().is_empty());
    assert!(b2.output().starts_with("[[[["));
}

#[test]
fn output_sink_and_zero_heap_arena_equivalence() {
    // Buffer mode vs Sink mode equivalence on ArenaAllocator
    let mut buf1 = vec![0u8; 256 * 1024];
    let mut arena1 = ArenaAllocator::new(&mut buf1);
    let mut b1 = Builder::new(io_config(Limits::default()), &mut arena1);
    b1.eval_ref(r#"(import rin:io) (io.println "こんにちは" " " [1 2 3])"#)
        .unwrap();
    let expected = b1.output().to_owned();

    let mut buf2 = vec![0u8; 256 * 1024];
    let mut arena2 = ArenaAllocator::new(&mut buf2);
    let mut sink = VecSink(Vec::new());
    {
        let mut b2 = Builder::new(io_config(Limits::default()), &mut arena2);
        b2.set_output_sink(Some(&mut sink));
        b2.eval_ref(r#"(import rin:io) (io.println "こんにちは" " " [1 2 3])"#)
            .unwrap();
        // Sink mode does not buffer internally
        assert_eq!(b2.output(), "");

        // Switch back to buffer mode after freeze
        let mut m2 = b2.into_machine();
        m2.eval_ref(r#"(io.print "after-freeze")"#).unwrap();
        assert_eq!(m2.output(), "");
        m2.set_output_sink(None);
        m2.eval_ref(r#"(io.print "buffered-now")"#).unwrap();
        assert_eq!(m2.output(), "buffered-now");
    }
    assert_eq!(
        String::from_utf8(sink.0).unwrap(),
        format!("{expected}after-freeze")
    );
}

#[test]
fn c_ffi_io_stdin_args_output_and_sink() {
    unsafe extern "C" fn capture_cb(ctx: *mut core::ffi::c_void, data: *const u8, len: usize) {
        unsafe {
            let out = &mut *(ctx as *mut Vec<u8>);
            let slice = core::slice::from_raw_parts(data, len);
            out.extend_from_slice(slice);
        }
    }

    let default_alloc = RinAllocator {
        ctx: ptr::null_mut(),
        alloc: None,
        dealloc: None,
    };

    unsafe {
        let mut cfg = rin_config_default();
        cfg.permissions = RIN_PERM_IO;
        let r = rin_new(cfg, default_alloc);
        assert!(!r.is_null());

        // set_stdin with embedded NUL
        let stdin_bytes = b"hi\0there";
        assert!(rin_set_stdin(r, stdin_bytes.as_ptr(), stdin_bytes.len()));

        // set_args with explicit lengths
        let a0 = b"--verbose";
        let a1 = b"--k=v";
        let ptrs = [a0.as_ptr(), a1.as_ptr()];
        let lens = [a0.len(), a1.len()];
        assert!(rin_set_args(r, ptrs.as_ptr(), lens.as_ptr(), ptrs.len()));

        assert!(
            rin_build(
                r,
                c"(import rin:io) (io.print (io.stdin) \"|\" (io.flag \"verbose\") \"|\" (io.opt \"k\"))"
                    .as_ptr()
            )
            .ok
        );
        let mut out_len = 0usize;
        let out_ptr = rin_last_output(r, &mut out_len);
        assert!(!out_ptr.is_null());
        let out_slice = core::slice::from_raw_parts(out_ptr, out_len);
        assert_eq!(out_slice, b"hi\0there|true|some(\"v\")");

        // set_args with explicit lens (including embedded NUL)
        let b0 = b"x\0y";
        let b_ptrs = [b0.as_ptr()];
        let b_lens = [b0.len()];
        assert!(rin_set_args(r, b_ptrs.as_ptr(), b_lens.as_ptr(), 1));

        // Freeze and test sink callback + rin_call_in
        assert!(rin_freeze(r));
        let mut sink_buf: Vec<u8> = Vec::new();
        assert!(rin_set_output_sink(
            r,
            Some(capture_cb),
            (&mut sink_buf as *mut Vec<u8>).cast()
        ));
        assert!(rin_eval(r, c"(io.print (get (io.args) 0))".as_ptr()).ok);
        // Sink mode leaves rin_last_output empty
        let mut len_after_sink = 99usize;
        let _ = rin_last_output(r, &mut len_after_sink);
        assert_eq!(len_after_sink, 0);
        assert_eq!(sink_buf, b"some(\"x\\0y\")");

        // Unset sink and call_in rin:io.print
        assert!(rin_set_output_sink(r, None, ptr::null_mut()));
        let arg = rin_text(r, c"via-call-in".as_ptr());
        let args = [arg as *const _];
        let res = rin_call_in(r, c"rin:io".as_ptr(), c"print".as_ptr(), args.as_ptr(), 1);
        assert!(res.ok);
        rin_drop(r, arg);
        let out_ptr = rin_last_output(r, &mut out_len);
        let out_slice = core::slice::from_raw_parts(out_ptr, out_len);
        assert_eq!(out_slice, b"via-call-in");

        // rin_last_output NULL handling
        let mut null_len = 123usize;
        assert!(rin_last_output(ptr::null(), &mut null_len).is_null());
        assert_eq!(null_len, 0);
        assert!(rin_last_output(ptr::null(), ptr::null_mut()).is_null());
        assert!(!rin_last_output(r, ptr::null_mut()).is_null());

        // Invalid UTF-8 rejected with Host error
        let bad = [0xffu8, 0xfeu8];
        assert!(!rin_set_stdin(r, bad.as_ptr(), bad.len()));
        assert_eq!((*rin_last_error(r)).kind, RinErrorKind::Host);

        rin_free(r);
    }
}

#[cfg(feature = "std-value")]
#[test]
fn test_runner_io_helpers_nesting_permissions_and_64k_truncation() {
    use rin::test::{MAX_TEST_OUTPUT_BYTES, TestOptions, TestStatus, run_with_options};

    // 1. rin:test does NOT auto-grant Permission::Io
    let report = run_with_options(
        &[(
            "denied_test.rin",
            r#"
            (import rin:test)
            (import rin:io)
            (deftest "needs allow io"
              (io.print "x"))
            "#,
        )],
        &[],
        &TestOptions::default(),
    );
    assert_eq!(report.tests.len(), 1);
    assert_eq!(report.tests[0].status, TestStatus::Error);
    assert_eq!(
        report.tests[0].error.as_ref().unwrap().rule(),
        "env.permission-denied"
    );

    // 2. capture_output / with_stdin / with_args nesting, restoration on error, default stdin/args
    let opts = TestOptions {
        limits: Limits::default(),
        filter: None,
        permissions: Permissions::none().enable(Permission::Io),
        stdin: "default-in",
        args: &["--default"],
    };
    let report = run_with_options(
        &[(
            "helpers_test.rin",
            r#"
            (import rin:test)
            (import rin:io)
            (import util)

            (def _setup (io.print "setup:"))

            (deftest "nested capture and overrides"
              (test.assert_eq (io.stdin) "default-in")
              (test.assert (io.flag "default"))
              (let (outer (test.capture_output (fn ()
                            (io.print "A:")
                            (let (inner (test.capture_output (fn ()
                                          (test.with_stdin "in2" (fn ()
                                            (test.with_args ["--x=1"] (fn ()
                                              (io.print (io.stdin) ":" (io.opt "x")))))))))
                              (io.print "[" inner "]:"))
                            (io.print (io.stdin) ":" (io.flag "default")))))
                (test.assert_eq outer "A:[in2:some(\"1\")]:default-in:true"))
              (io.print "uncaught"))

            (deftest "preserves uncaught output on error"
              (io.print "before-err")
              (/ 1 0))
            "#,
        )],
        &[(
            "util",
            r#"
            (import rin:io)
            (def _mod (io.print "mod:"))
            "#,
        )],
        &opts,
    );
    assert_eq!(report.tests.len(), 2);
    assert_eq!(report.tests[0].status, TestStatus::Passed);
    assert_eq!(report.tests[0].output, "mod:setup:uncaught");
    assert!(!report.tests[0].output_truncated);

    assert_eq!(report.tests[1].status, TestStatus::Error);
    assert_eq!(report.tests[1].output, "mod:setup:before-err");
    assert!(!report.tests[1].output_truncated);

    // 3. Exact 64 KiB -> output_truncated == false; > 64 KiB across multi-byte UTF-8 -> truncated == true
    //    and subsequent shorter ASCII chars are NOT appended after truncation.
    let opts_big = TestOptions {
        limits: Limits {
            steps: 2_000_000,
            memory_bytes: 32 * 1024 * 1024,
            ..Limits::default()
        },
        filter: None,
        permissions: Permissions::none().enable(Permission::Io),
        stdin: "",
        args: &[],
    };
    let report = run_with_options(
        &[(
            "trunc_test.rin",
            r#"
            (import rin:test)
            (import rin:io)

            (defn repeat ((s text) (n i64)) -> void
              (if (> n 0)
                (let (_ (io.print s))
                  (repeat s (- n 1)))
                (io.print)))

            (deftest "exact 64k"
              (repeat "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" 2048))

            (deftest "utf8 boundary truncation does not resume"
              (repeat "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" 2047)
              (io.print "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
              ;; 65534 bytes so far; next 3-byte char crosses 65536 -> truncates at 65534
              (io.print "あ")
              ;; Even though 1-byte "Z" would fit in 2 remaining bytes, must NOT append!
              (io.print "Z"))
            "#,
        )],
        &[],
        &opts_big,
    );
    assert_eq!(report.tests.len(), 2);
    assert_eq!(report.tests[0].status, TestStatus::Passed);
    assert_eq!(report.tests[0].output.len(), MAX_TEST_OUTPUT_BYTES);
    assert!(!report.tests[0].output_truncated);

    assert_eq!(report.tests[1].status, TestStatus::Passed);
    assert_eq!(report.tests[1].output.len(), MAX_TEST_OUTPUT_BYTES - 2);
    assert!(report.tests[1].output_truncated);
    assert!(!report.tests[1].output.ends_with('Z'));
}
