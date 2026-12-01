//! 実行記録（`RecordHook`・`RingRecorder`・`ErrorRecorder`・C FFI）と再生（`replay`）の統合テスト。

use std::ffi::c_void;

use rin::record::{
    EvalEventRef, RecordHook, ResourceReplay, RinRecorderCallbacks, SetupEventRef, UnverifiedReason,
};
use rin::{Builder, Config, HeapAllocator, OutputSink, Permission, Permissions};

struct CountingHook {
    init_calls: usize,
    op_starts: usize,
    setup_events: usize,
    eval_events: usize,
    sink_chunks: Vec<u8>,
    last_eval_replay: Option<ResourceReplay>,
}

impl CountingHook {
    fn new() -> Self {
        Self {
            init_calls: 0,
            op_starts: 0,
            setup_events: 0,
            eval_events: 0,
            sink_chunks: Vec::new(),
            last_eval_replay: None,
        }
    }
}

impl RecordHook for CountingHook {
    fn on_env_init(&mut self, _config: &Config, rin_version: &str) {
        assert!(!rin_version.is_empty());
        self.init_calls += 1;
    }

    fn on_op_start(&mut self, _frozen: bool) {
        self.op_starts += 1;
    }

    fn on_output_chunk(&mut self, bytes: &[u8]) {
        self.sink_chunks.extend_from_slice(bytes);
    }

    fn on_setup_op(&mut self, _event: &SetupEventRef<'_>) {
        self.setup_events += 1;
    }

    fn on_eval_record(&mut self, event: &EvalEventRef<'_>) {
        self.eval_events += 1;
        self.last_eval_replay = Some(event.meta.resource_replay);
    }
}

struct VecSink(Vec<u8>);
impl OutputSink for VecSink {
    fn write_output(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

#[test]
fn zero_heap_hook_and_sink_chunks_and_late_set_rejected() {
    let mut hook = CountingHook::new();
    let mut sink = VecSink(Vec::new());
    let mut alloc = HeapAllocator;
    let cfg = Config {
        permissions: Permissions::none().enable(Permission::Io),
        ..Config::default()
    };
    let mut builder = Builder::new(cfg, &mut alloc);
    builder.set_recorder(Some(&mut hook)).unwrap();
    builder.set_output_sink(Some(&mut sink));

    builder
        .eval_ref("(import rin:io) (io.print \"hi\")")
        .unwrap();
    // 最初の操作後の set_recorder はエラー
    assert!(builder.set_recorder(None).is_err());

    let mut machine = builder.into_machine();
    let res = machine.eval_ref("(+ 1 2)").unwrap();
    assert_eq!(res.as_int(), Some(3));
    drop(machine);

    assert_eq!(hook.init_calls, 1);
    assert_eq!(hook.setup_events, 2); // eval_ref + into_machine
    assert_eq!(hook.eval_events, 1);
    assert_eq!(hook.sink_chunks, b"hi");
    assert_eq!(sink.0, b"hi");
    assert_eq!(
        hook.last_eval_replay,
        Some(ResourceReplay::Unverified(
            UnverifiedReason::SetupNotVerified
        ))
    );
}

#[test]
fn c_ffi_set_recorder_receives_events_and_rejects_late_calls() {
    struct CState {
        inits: usize,
        starts: usize,
        chunks: Vec<u8>,
        setup_events: usize,
        eval_events: usize,
    }
    unsafe extern "C" fn on_init(ud: *mut c_void, _v: *const u8, len: usize) {
        let st = unsafe { &mut *(ud as *mut CState) };
        assert!(len > 0);
        st.inits += 1;
    }
    unsafe extern "C" fn on_start(ud: *mut c_void, _frozen: bool) {
        let st = unsafe { &mut *(ud as *mut CState) };
        st.starts += 1;
    }
    unsafe extern "C" fn on_chunk(ud: *mut c_void, data: *const u8, len: usize) {
        let st = unsafe { &mut *(ud as *mut CState) };
        st.chunks
            .extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    }
    unsafe extern "C" fn on_event(
        ud: *mut c_void,
        frozen: bool,
        _kind: *const u8,
        kind_len: usize,
        ok: bool,
        _start_live_bytes: usize,
        resource_verified: bool,
        _output: *const u8,
        _output_len: usize,
    ) {
        let st = unsafe { &mut *(ud as *mut CState) };
        assert!(kind_len > 0);
        assert!(ok);
        // C FFI 経路は常に保守的に unverified
        assert!(!resource_verified);
        if frozen {
            st.eval_events += 1;
        } else {
            st.setup_events += 1;
        }
    }

    let mut state = CState {
        inits: 0,
        starts: 0,
        chunks: Vec::new(),
        setup_events: 0,
        eval_events: 0,
    };
    let cbs = RinRecorderCallbacks {
        user_data: (&mut state as *mut CState).cast(),
        on_env_init: Some(on_init),
        on_op_start: Some(on_start),
        on_output_chunk: Some(on_chunk),
        on_event: Some(on_event),
    };

    unsafe {
        let mut cfg = rin::ffi::rin_config_default();
        cfg.permissions = rin::ffi::RIN_PERM_IO;
        let alloc = rin::ffi::RinAllocator {
            ctx: std::ptr::null_mut(),
            alloc: None,
            dealloc: None,
        };
        let m = rin::ffi::rin_new(cfg, alloc);
        assert!(!m.is_null());
        assert!(rin::ffi::rin_set_recorder(m, &cbs));

        let build_src = c"(defn f ((x i64)) -> i64 (+ x 1))";
        assert!(rin::ffi::rin_build(m, build_src.as_ptr()).ok);
        // 初回操作後の再設定・解除は拒否
        assert!(!rin::ffi::rin_set_recorder(m, std::ptr::null()));

        assert!(rin::ffi::rin_freeze(m));
        // 凍結後も拒否
        assert!(!rin::ffi::rin_set_recorder(m, &cbs));

        let eval_src = c"(f 41)";
        assert!(rin::ffi::rin_eval(m, eval_src.as_ptr()).ok);
        rin::ffi::rin_free(m);
    }

    assert_eq!(state.inits, 1);
    assert_eq!(state.setup_events, 2); // build + freeze
    assert_eq!(state.eval_events, 1);
    assert_eq!(state.starts, 3);
}

#[cfg(feature = "std-value")]
mod std_value_tests {
    use std::collections::BTreeMap;

    use rin::record::{
        ErrorRecorder, RecordLimits, RecordedField, RecordedOutcome, Recording, ReplayFatalError,
        ReplayOptions, ReplayStatus, ResourceReplay, RingRecorder, UnverifiedReason,
        parse_data_value, replay, values_equal_exact,
    };
    use rin::{
        Builder, Config, HeapAllocator, MathFma, OutputSink, Permission, Permissions, Value,
    };

    struct CaptureSink(String);
    impl OutputSink for CaptureSink {
        fn write_output(&mut self, bytes: &[u8]) {
            self.0.push_str(std::str::from_utf8(bytes).unwrap());
        }
    }

    #[test]
    fn full_roundtrip_and_replay_matched() {
        let mut rec = RingRecorder::with_defaults();
        let mut sink = CaptureSink(String::new());
        let mut alloc = HeapAllocator;
        let cfg = Config {
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        };
        let mut b = Builder::new(cfg, &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();

        b.bind("base", "i64", &Value::Int(10)).unwrap();
        // 接頭辞付き完全パス（埋め込みソースで任意パス復元）
        b.load_module(
            "std:gui/window",
            "(defschema Rect (struct Rect (w i64) (h i64))) (defn area ((r Rect)) -> i64 (* r.w r.h)) (export Rect area)",
        )
        .unwrap();
        // load_modules は 1 操作として記録（個別 load_module へ分解しない）
        b.load_modules(&[
            ("app/b", "(import app/a) (defn double-inc ((x i64)) -> i64 (* 2 (a.inc x))) (export double-inc)"),
            ("app/a", "(defn inc ((x i64)) -> i64 (+ x 1)) (export inc)"),
        ])
        .unwrap();
        // 失敗した準備操作も記録・再生される
        assert!(b.eval("(def base 99)").is_err());
        b.eval("(import rin:io) (import app/b) (defn greet ((who text)) -> text (io.print \"hello \") (io.println who) who)")
            .unwrap();

        let mut m = b.freeze().unwrap();

        // 1. Buffer モードで eval + io.stdin + io.args + MathFma::Fused
        m.set_math_fma(MathFma::Fused);
        m.set_stdin("in-data").unwrap();
        m.set_args(&["a", "b"]).unwrap();
        let v1 = m.eval("(+ base (b.double-inc 4))").unwrap();
        assert_eq!(v1, Value::Int(20));

        // 2. eval_with
        let v2 = m
            .eval_with("(+ base y)", &[("y", "i64", Value::Int(5))])
            .unwrap();
        assert_eq!(v2, Value::Int(15));

        // 3. Sink モードで call（出力チャンクがそのまま記録される）
        m.set_output_sink(Some(&mut sink));
        let v3 = m.call("greet", &[Value::text("world")]).unwrap();
        assert_eq!(v3, Value::text("world"));

        // 4. Buffer モードへ戻して call_in（構造体引数）
        m.set_output_sink(None);
        let mut fields = BTreeMap::new();
        fields.insert("w".to_owned(), Value::Int(3));
        fields.insert("h".to_owned(), Value::Int(4));
        let rect = Value::structure("Rect", fields);
        let v4 = m.call_in("std:gui/window", "area", &[rect]).unwrap();
        assert_eq!(v4, Value::Int(12));

        // 5. 期待エラーの記録（再生時は完全一致で Matched）
        assert!(m.eval("(/ 1 0)").is_err());

        drop(m);
        assert_eq!(sink.0, "hello world\n");

        let src = rec.to_source();
        let parsed = Recording::parse(&src).unwrap();
        assert_eq!(parsed.header.setup.len(), 6); // bind + load_module + load_modules + failed eval + eval + freeze
        assert_eq!(parsed.records.len(), 5);

        let report = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(!report.version_mismatch);
        assert!(report.hash_mismatches.is_empty());
        assert!(report.all_matched(), "report: {report:?}");
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn special_values_bit_exact_and_nan_equality() {
        let mut rec = RingRecorder::with_defaults();
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        b.eval("(defschema Shape (variant Shape (Unit) (Circle f64)))")
            .unwrap();
        let mut m = b.freeze().unwrap();

        assert!(m.eval("-0.0").is_ok());
        assert!(m.eval("(/ 1.0 0.0)").is_ok()); // inf
        assert!(m.eval("(/ -1.0 0.0)").is_ok()); // -inf
        assert!(m.eval("(/ 0.0 0.0)").is_ok()); // nan
        assert!(m.eval("(list->array [1 2 3])").is_ok());
        assert!(
            m.eval("(tuple 'sym \\newline \"a\\nb\" (some 1) none (ok true) (err \"e\"))")
                .is_ok()
        );
        assert!(m.eval("(variant Shape Circle 2.5)").is_ok());
        assert!(m.eval("(variant Shape Unit)").is_ok());
        drop(m);

        let parsed = Recording::parse(&rec.to_source()).unwrap();
        let report = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(report.all_matched(), "report: {report:?}");

        // -0.0 vs +0.0 は不一致、NaN vs NaN は一致
        assert!(!values_equal_exact(&Value::Float(-0.0), &Value::Float(0.0)));
        assert!(values_equal_exact(&Value::Float(-0.0), &Value::Float(-0.0)));
        assert!(values_equal_exact(
            &Value::Float(f64::NAN),
            &Value::Float(f64::NAN)
        ));

        // -0.0 の期待値を 0.0 に書き換えると Mismatched になる
        let mut tampered = parsed.clone();
        tampered.records[0].outcome =
            RecordedOutcome::Value(RecordedField::Present("0.0".to_owned()));
        let report2 = replay(&tampered, &ReplayOptions::default()).unwrap();
        assert!(matches!(
            report2.entries[0].status,
            ReplayStatus::Mismatched { .. }
        ));
    }

    #[test]
    fn error_recorder_keeps_only_errors_and_full_header() {
        let mut rec = ErrorRecorder::with_defaults();
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        b.eval("(defn boom ((x i64)) -> i64 (/ 10 x))").unwrap();
        let mut m = b.freeze().unwrap();
        assert_eq!(m.call("boom", &[Value::Int(2)]).unwrap(), Value::Int(5));
        assert!(m.call("boom", &[Value::Int(0)]).is_err());
        drop(m);

        let st = rec.status();
        assert_eq!(st.recorded_count, 2);
        assert_eq!(st.retained_count, 1);
        assert_eq!(st.dropped_count, 1);

        let parsed = Recording::parse(&rec.to_source()).unwrap();
        assert_eq!(parsed.records.len(), 1);
        assert_eq!(parsed.records[0].index, 2);
        let report = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(report.all_matched(), "report: {report:?}");
    }

    #[test]
    fn shared_dag_stopped_by_max_value_nodes_without_explosion() {
        let limits = RecordLimits {
            max_value_nodes: 64,
            ..RecordLimits::default()
        };
        let mut rec = RingRecorder::new(limits);
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        let mut m = b.freeze().unwrap();
        let _ = m
            .eval(
                "(let (a [1 2])
                   (let (b [a a])
                     (let (c [b b])
                       (let (d [c c])
                         (let (e [d d])
                           (let (f [e e])
                             (let (g [f f])
                               (let (h [g g]) [h h]))))))))",
            )
            .unwrap();
        drop(m);

        let parsed = Recording::parse(&rec.to_source()).unwrap();
        assert_eq!(
            parsed.records[0].outcome,
            RecordedOutcome::Value(RecordedField::Omitted("max_value_nodes".to_owned()))
        );
        let report = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(matches!(
            report.entries[0].status,
            ReplayStatus::Unreplayable { .. }
        ));
    }

    #[test]
    fn three_limits_header_truncation_and_ring_eviction() {
        // 上限 2: max_header_bytes
        let mut rec_hdr = RingRecorder::new(RecordLimits {
            max_header_bytes: 128,
            ..RecordLimits::default()
        });
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec_hdr)).unwrap();
        b.eval("(def x 1)").unwrap();
        let mut m = b.freeze().unwrap();
        let _ = m.eval("x").unwrap();
        drop(m);
        assert!(rec_hdr.status().header_truncated);
        let parsed_hdr = Recording::parse(&rec_hdr.to_source()).unwrap();
        let rep_hdr = replay(&parsed_hdr, &ReplayOptions::default()).unwrap();
        assert!(matches!(
            rep_hdr.entries[0].status,
            ReplayStatus::Unreplayable { .. }
        ));

        // 上限 3: max_records
        let mut rec_ring = RingRecorder::new(RecordLimits {
            max_records: 2,
            ..RecordLimits::default()
        });
        let mut alloc2 = HeapAllocator;
        let mut b2 = Builder::new(Config::default(), &mut alloc2);
        b2.set_recorder(Some(&mut rec_ring)).unwrap();
        let mut m2 = b2.freeze().unwrap();
        for i in 1..=5 {
            let _ = m2.eval(&format!("{i}")).unwrap();
        }
        drop(m2);
        let parsed_ring = Recording::parse(&rec_ring.to_source()).unwrap();
        assert_eq!(parsed_ring.omitted_records, 3);
        assert_eq!(parsed_ring.records.len(), 2);
        assert_eq!(parsed_ring.records[0].index, 4);
        assert_eq!(parsed_ring.records[1].index, 5);
    }

    #[test]
    fn resource_replay_three_conditions_and_start_live_bytes_mismatch() {
        let mut rec = RingRecorder::with_defaults();
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        let mut m = b.freeze().unwrap();

        // 条件 2: live_host_handles > 0
        let held = m.val_text("held").unwrap();
        let _ = m.eval("1").unwrap();
        m.release_val(held);

        // 条件 3: 非所有経路 (eval_ref)
        let _ = m.eval_ref("2").unwrap();

        // すべて満たす正常操作
        let _ = m.eval("3").unwrap();
        drop(m);

        let parsed = Recording::parse(&rec.to_source()).unwrap();
        assert_eq!(
            parsed.records[0].meta.resource_replay,
            ResourceReplay::Unverified(UnverifiedReason::LiveHostHandles)
        );
        assert_eq!(
            parsed.records[1].meta.resource_replay,
            ResourceReplay::Unverified(UnverifiedReason::NonOwnedPath)
        );
        assert_eq!(
            parsed.records[2].meta.resource_replay,
            ResourceReplay::Verified
        );

        let report = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(matches!(
            report.entries[0].status,
            ReplayStatus::Unreplayable { .. }
        ));
        assert!(matches!(
            report.entries[1].status,
            ReplayStatus::Unreplayable { .. }
        ));
        assert_eq!(report.entries[2].status, ReplayStatus::Matched);

        // start_live_bytes 不一致は Unreplayable
        let mut tampered = parsed.clone();
        tampered.records[2].meta.start_live_bytes += 1;
        let rep2 = replay(
            &tampered,
            &ReplayOptions {
                only: Some(3),
                ..ReplayOptions::default()
            },
        )
        .unwrap();
        match &rep2.entries[0].status {
            ReplayStatus::Unreplayable { reason } => {
                assert!(reason.contains("start_live_bytes mismatch"), "{reason}");
            }
            other => panic!("expected Unreplayable, got {other:?}"),
        }
    }

    #[test]
    fn hash_mismatch_rejected_by_default_and_allowed_with_flag() {
        let mut rec = RingRecorder::with_defaults();
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        b.load_module("app/m", "(defn f () -> i64 1) (export f)")
            .unwrap();
        let mut m = b.freeze().unwrap();
        assert_eq!(m.call_in("app/m", "f", &[]).unwrap(), Value::Int(1));
        drop(m);

        let mut parsed = Recording::parse(&rec.to_source()).unwrap();
        // 埋め込みソースの SHA-256 を改ざん
        if let rin::record::SetupOp::LoadModule(ref mut md) = parsed.header.setup[0].op {
            md.sha256 = "0".repeat(64);
        }
        let err = replay(&parsed, &ReplayOptions::default()).unwrap_err();
        assert!(matches!(err, ReplayFatalError::ModuleHashMismatch { .. }));

        let rep = replay(
            &parsed,
            &ReplayOptions {
                allow_hash_mismatch: true,
                ..ReplayOptions::default()
            },
        )
        .unwrap();
        assert!(rep.all_matched());
        assert_eq!(rep.hash_mismatches, vec!["app/m".to_owned()]);
    }

    #[test]
    fn version_mismatch_is_annotated_and_data_parser_rejects_rin_expr() {
        let mut rec = RingRecorder::with_defaults();
        let mut alloc = HeapAllocator;
        let mut b = Builder::new(Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        let mut m = b.freeze().unwrap();
        let _ = m.eval("42").unwrap();
        drop(m);

        let mut parsed = Recording::parse(&rec.to_source()).unwrap();
        parsed.header.rin_version = "0.0.1-old".to_owned();
        let rep = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(rep.version_mismatch);
        assert!(rep.all_matched());

        // 専用データパーサは Rin の式評価やテンプレートを受け付けない
        assert!(parse_data_value("(+ 1 2)").is_err());
        assert!(parse_data_value("(def x 1)").is_err());
    }

    #[test]
    fn consecutive_buffer_output_evals_and_into_machine_replay_matched() {
        // 指摘 1: バッファ出力後に take_output せず続けて評価しても全件再生が Matched になる
        let mut rec = RingRecorder::with_defaults();
        {
            let mut alloc = HeapAllocator;
            let mut b = Builder::new(
                Config {
                    permissions: Permissions::none().enable(Permission::Io),
                    ..Config::default()
                },
                &mut alloc,
            );
            b.set_recorder(Some(&mut rec)).unwrap();
            b.eval("(import rin:io)").unwrap();
            // 指摘 3: 所有経路のみで構築して into_machine() で凍結しても Verified になる
            let mut m = b.into_machine();
            let _ = m.eval("(io.print \"out\")").unwrap();
            let _ = m.eval("2").unwrap();
        }
        let parsed = Recording::parse(&rec.to_source()).unwrap();
        assert_eq!(
            parsed.records[0].meta.resource_replay,
            ResourceReplay::Verified
        );
        assert_eq!(
            parsed.records[1].meta.resource_replay,
            ResourceReplay::Verified
        );
        let rep = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert!(rep.all_matched(), "report: {rep:?}");

        // 評価のあいだに take_output() を呼ぶホストの記録も全件 Matched になる
        let mut rec2 = RingRecorder::with_defaults();
        {
            let mut alloc = HeapAllocator;
            let mut b = Builder::new(
                Config {
                    permissions: Permissions::none().enable(Permission::Io),
                    ..Config::default()
                },
                &mut alloc,
            );
            b.set_recorder(Some(&mut rec2)).unwrap();
            b.eval("(import rin:io)").unwrap();
            let mut m = b.freeze().unwrap();
            let _ = m.eval("(io.print \"out\")").unwrap();
            assert_eq!(m.take_output(), "out");
            let _ = m.eval("2").unwrap();
            let _ = m.eval("(io.print \"again\")").unwrap();
            let _ = m.eval("3").unwrap();
        }
        let parsed2 = Recording::parse(&rec2.to_source()).unwrap();
        let rep2 = replay(&parsed2, &ReplayOptions::default()).unwrap();
        assert!(rep2.all_matched(), "report2: {rep2:?}");
    }

    #[test]
    fn docs_recording_example_replays_cleanly() {
        let doc = include_str!("../../docs/recording.md");
        let start = doc
            .find("```lisp\n(rin-recording")
            .expect("docs/recording.md must contain ```lisp (rin-recording example");
        let after_fence = &doc[start + "```lisp\n".len()..];
        let end = after_fence
            .find("\n```")
            .expect("unclosed ```lisp code block in docs/recording.md");
        let example = &after_fence[..end];

        let parsed = Recording::parse(example).expect("docs/recording.md example must parse");
        let rep = replay(&parsed, &ReplayOptions::default())
            .expect("docs/recording.md example must replay without fatal error");
        assert!(
            !rep.version_mismatch,
            "example rin-version out of date: {rep:?}"
        );
        assert!(rep.hash_mismatches.is_empty(), "hash mismatch: {rep:?}");
        assert!(rep.all_matched(), "example replay failed: {rep:?}");
        assert_eq!(rep.exit_code(), 0);
    }

    #[test]
    fn unknown_format_version_and_missing_external_module_are_unreplayable() {
        let mut rec = RingRecorder::new(RecordLimits {
            embed_module_sources: false,
            ..RecordLimits::default()
        });
        {
            let mut alloc = HeapAllocator;
            let mut b = Builder::new(Config::default(), &mut alloc);
            b.set_recorder(Some(&mut rec)).unwrap();
            b.load_module("p/c", "(defn f () -> i64 1) (export f)")
                .unwrap();
            let mut m = b.freeze().unwrap();
            let _ = m.call_in("p/c", "f", &[]).unwrap();
        }
        let parsed = Recording::parse(&rec.to_source()).unwrap();

        // 指摘 2: モジュール未発見は Unreplayable（終了コード 1）
        let rep_missing = replay(&parsed, &ReplayOptions::default()).unwrap();
        assert_eq!(rep_missing.exit_code(), 1);
        assert!(matches!(
            rep_missing.entries[0].status,
            ReplayStatus::Unreplayable { .. }
        ));

        // 指摘 2: 未知の format-version は Unreplayable（終了コード 1）
        let mut v2 = parsed.clone();
        v2.header.format_version = 2;
        let rep_v2 = replay(&v2, &ReplayOptions::default()).unwrap();
        assert_eq!(rep_v2.exit_code(), 1);
        assert!(matches!(
            rep_v2.entries[0].status,
            ReplayStatus::Unreplayable { .. }
        ));
    }
}
