use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rin-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn write(&self, path: &str, source: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rin"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
    fn run_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = Command::new(env!("CARGO_BIN_EXE_rin"))
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
        child.wait_with_output().unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn discovery_filter_module_loading_and_json() {
    let f = Fixture::new();
    f.write(
        "nested/a_test.rin",
        "(import rin:test) (import a) (deftest \"日本語 good\" (test.assert_eq a.n 4)) (deftest \"bad\" (test.assert false))",
    );
    f.write("ignored.rin", "invalid (");
    f.write("target/skip_test.rin", "invalid (");
    f.write("modules/a.rin", "(import b) (def n (+ b.n 1))");
    f.write("modules/b.rin", "(def n 3)");
    let out = f.run(&[
        "test",
        ".",
        "nested",
        "--module-path",
        "modules",
        "--filter",
        "good",
        "--format",
        "json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.matches("\"status\":").count(), 1);
    assert!(text.contains("\"name\":\"日本語 good\""));
    assert!(text.contains("\"omitted_failures\":0"));
    let out = f.run(&["test", "--module-path", "modules", "--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"status\":\"FAIL\""));
    assert!(text.contains("\"assertion\":\"assert\""));
    assert!(text.contains("\"actual\":\"false\""));
    assert!(text.contains("\"actual_truncated\":false"));
    assert!(text.contains("\"expected_truncated\":false"));
}

#[test]
fn limits_diagnostics_and_exit_codes() {
    let f = Fixture::new();
    f.write(
        "a_test.rin",
        "(import rin:test) (deftest \"fail\" (test.assert false) (/ 1 0))",
    );
    let out = f.run(&["test"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("assert failed"));
    assert!(text.contains("[test.assert]"));
    assert!(text.contains('^'));
    assert!(text.contains("1 errors"));
    let out = f.run(&[
        "test", "--steps", "0", "--depth", "3", "--memory", "64K", "--format", "json",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"kind\":\"TooManySteps\""), "got: {text}");
    let out = f.run(&["test", "missing.rin", "--format", "json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .starts_with("{\"success\":false,")
    );
    assert_eq!(f.run(&["test", "--steps", "no"]).status.code(), Some(2));
}

#[test]
fn failure_backtrace_truncation_and_omitted_failures_in_text_and_json() {
    let f = Fixture::new();
    f.write(
        "modules/h.rin",
        "(import rin:test)\n(defn check_val ((x i64)) -> void (test.assert_eq x 0))\n",
    );
    let mut body = String::from(
        "(import rin:test)\n(import h)\n(deftest \"helper_bt\"\n  (h.check_val 42))\n(deftest \"cap_and_trunc\"\n",
    );
    body.push_str("  (let (x [1 2]");
    for _ in 0..16 {
        body.push_str(" x [x x]");
    }
    body.push_str(") (test.assert_eq x []))\n");
    for i in 0..64 {
        body.push_str(&format!("  (test.assert_eq {i} 999)\n"));
    }
    body.push_str(")\n");
    f.write("diag_test.rin", &body);

    let out = f.run(&["test", "--module-path", "modules"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("h 2:35:"), "text:\n{text}");
    assert!(text.contains("in h.check_val"), "text:\n{text}");
    assert!(text.contains("(truncated)"), "text:\n{text}");
    assert!(
        text.contains("... and 1 more failure(s) omitted"),
        "text:\n{text}"
    );

    let out = f.run(&["test", "--module-path", "modules", "--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"module\":\"h\""), "json:\n{json}");
    assert!(
        json.contains("\"assertion\":\"assert_eq\""),
        "json:\n{json}"
    );
    assert!(json.contains("\"actual_truncated\":true"), "json:\n{json}");
    assert!(
        json.contains("\"expected_truncated\":false"),
        "json:\n{json}"
    );
    assert!(json.contains("\"omitted_failures\":1"), "json:\n{json}");
    assert!(json.contains("\"name\":\"check_val\""), "json:\n{json}");
}

#[test]
fn explicit_files_and_syntax_errors() {
    let f = Fixture::new();
    f.write(
        "explicit.rin",
        "(import rin:test) (deftest \"a\" (test.assert true))",
    );
    assert!(f.run(&["test", "explicit.rin"]).status.success());
    f.write(
        "bad_test.rin",
        "(import rin:test) (deftest \"bad\" (test.assert))",
    );
    let out = f.run(&["test", "--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"rule\":\"test.assert\""));
    // テストファイルに deftest が 0 件の場合は準備エラー [test.deftest]
    let f2 = Fixture::new();
    f2.write("empty_test.rin", "(def x 1)");
    let out = f2.run(&["test", "--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"rule\":\"test.deftest\""));
}

#[test]
fn formatter_check_write_and_invalid_file_protection() {
    let f = Fixture::new();
    f.write("a.rin", "( + 1  2 )");
    f.write(
        "nested/b_test.rin",
        "(import rin:test) (deftest \"x\"(test.assert true))",
    );
    f.write("target/ignored.rin", "(");
    let out = f.run(&["fmt", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("b_test.rin")
    );
    assert_eq!(fs::read_to_string(f.0.join("a.rin")).unwrap(), "( + 1  2 )");
    let out = f.run(&["fmt"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(f.0.join("a.rin")).unwrap(), "(+ 1 2)\n");
    assert!(f.run(&["fmt", "--check"]).status.success());
    f.write("a.rin", "( + 1 2 )");
    f.write("z.rin", "(");
    let out = f.run(&["fmt"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_to_string(f.0.join("a.rin")).unwrap(), "( + 1 2 )");
    assert_eq!(fs::read_to_string(f.0.join("z.rin")).unwrap(), "(");
}

#[test]
fn formatter_stdin_help_and_options() {
    use std::io::Write;
    use std::process::Stdio;
    let f = Fixture::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rin"))
        .args(["fmt", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"[1  2]").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"[1 2]\n");
    assert!(f.run(&["fmt", "--help"]).status.success());
    for args in [
        vec!["fmt", "--check", "--check"],
        vec!["fmt", "--steps", "1"],
        vec!["fmt", "-", "a.rin"],
        vec!["fmt", "--check=true"],
    ] {
        assert_eq!(f.run(&args).status.code(), Some(2), "{args:?}");
    }
    f.write("--name.rin", "[1 2]");
    assert!(f.run(&["fmt", "--", "--name.rin"]).status.success());
}

#[cfg(unix)]
#[test]
fn formatter_preserves_permissions_and_skips_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::new();
    f.write("a.rin", "[1 2]");
    fs::set_permissions(f.0.join("a.rin"), fs::Permissions::from_mode(0o640)).unwrap();
    symlink(".", f.0.join("loop")).unwrap();
    assert!(f.run(&["fmt"]).status.success());
    assert_eq!(
        fs::metadata(f.0.join("a.rin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 2);
}

#[test]
fn formatter_explicit_paths_and_stdin_marker() {
    let f = Fixture::new();
    f.write("-", "[1  2]");
    f.write("source", "[3  4]");
    for args in [
        vec!["fmt", "--check", "./-"],
        vec!["fmt", "--check", "--", "-"],
    ] {
        let output = f.run(&args);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains('/'));
    }
    assert!(f.run(&["fmt", "--", "-", "source"]).status.success());
    assert_eq!(fs::read_to_string(f.0.join("-")).unwrap(), "[1 2]\n");
    assert_eq!(fs::read_to_string(f.0.join("source")).unwrap(), "[3 4]\n");
    assert_eq!(f.run(&["fmt", "-", "source"]).status.code(), Some(2));
    assert_eq!(f.run(&["fmt", "-", "-"]).status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn formatter_rejects_explicit_symlinks() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    f.write("real.rin", "[1 2]");
    symlink("real.rin", f.0.join("link.rin")).unwrap();
    symlink(".", f.0.join("directory")).unwrap();
    for path in ["link.rin", "directory"] {
        for check in [true, false] {
            let args = if check {
                vec!["fmt", "--check", path]
            } else {
                vec!["fmt", path]
            };
            let output = f.run(&args);
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("symlink"));
        }
    }
    assert_eq!(fs::read_to_string(f.0.join("real.rin")).unwrap(), "[1 2]");
}

#[test]
fn test_allow_io_cli_text_and_json_output() {
    let f = Fixture::new();
    f.write(
        "io_test.rin",
        r#"
(import rin:test)
(import rin:io)

(deftest "passes with output"
  (io.println "hidden-on-pass")
  (test.assert true))

(deftest "fails with output"
  (io.println "shown-on-fail")
  (test.assert false))
"#,
    );

    // Without --allow io: fails with exit code 1 (env.permission-denied)
    let denied = f.run(&["test", "io_test.rin"]);
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    assert!(
        String::from_utf8_lossy(&denied.stdout).contains("env.permission-denied"),
        "stdout: {}",
        String::from_utf8_lossy(&denied.stdout)
    );

    // Unknown --allow value: exit code 2
    let unknown = f.run(&["test", "--allow", "net", "io_test.rin"]);
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");

    // With --allow io (repeatable) in text format: FAIL shows output, ok does not
    let text_out = f.run(&["test", "--allow", "io", "--allow", "io", "io_test.rin"]);
    assert_eq!(text_out.status.code(), Some(1), "{text_out:?}");
    let text_stdout = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        text_stdout.contains("shown-on-fail"),
        "expected FAIL output in text: {text_stdout}"
    );
    assert!(
        !text_stdout.contains("hidden-on-pass"),
        "did not expect ok output in text: {text_stdout}"
    );

    // With --allow io in JSON format: clean JSON with output & output_truncated on every test
    let json_out = f.run(&["test", "--allow", "io", "--format", "json", "io_test.rin"]);
    assert_eq!(json_out.status.code(), Some(1), "{json_out:?}");
    let json_stdout = String::from_utf8_lossy(&json_out.stdout);
    assert!(
        json_stdout.trim_start().starts_with('{'),
        "raw print output must not precede JSON: {json_stdout}"
    );
    assert!(
        json_stdout.contains("\"output\":\"hidden-on-pass\\n\""),
        "json: {json_stdout}"
    );
    assert!(
        json_stdout.contains("\"output\":\"shown-on-fail\\n\""),
        "json: {json_stdout}"
    );
    assert!(
        json_stdout.contains("\"output_truncated\":false"),
        "json: {json_stdout}"
    );
}

#[test]
fn run_basic_print_result_err_contract_args_and_stdin() {
    let f = Fixture::new();

    // 1. Normal execution with io.print, -- args, piped stdin, and integer return (exit 0)
    f.write(
        "main.rin",
        r#"
(import rin:io)
(io.println (io.stdin) "|" (io.flag "v") "|" (io.opt "k") "|" (io.positional))
42
"#,
    );
    let out = f.run_with_stdin(
        &["run", "main.rin", "--", "--v", "--k=hello", "pos1"],
        b"piped-in",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "piped-in|true|some(\"hello\")|[\"pos1\"]\n"
    );

    // 2. --print-result prints non-void result (ok(v) preserved), omits void
    f.write("ok_val.rin", "ok(\"yes\")");
    let out = f.run_with_stdin(&["run", "--print-result", "ok_val.rin"], b"");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok(\"yes\")\n");

    f.write("void_val.rin", "(import rin:io) (io.print \"hi\")");
    let out = f.run_with_stdin(&["run", "--print-result", "void_val.rin"], b"");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi");

    // 3. Final value err(v): prints v in [io.format] + newline to stderr, exit 1, not duplicated to stdout
    f.write(
        "err_val.rin",
        "(import rin:io) (io.print \"out\") err(\"bad input\")",
    );
    let out = f.run_with_stdin(&["run", "--print-result", "err_val.rin"], b"");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "out");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "bad input\n");

    // 4. Invalid UTF-8 on piped stdin -> exit 2
    let out = f.run_with_stdin(&["run", "ok_val.rin"], &[0xff, 0xfe]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("UTF-8"));
}

#[test]
fn run_module_resolution_unused_ambiguous_prefix_and_result_budget() {
    let f = Fixture::new();

    // Unused broken module in --module-path must NOT be executed
    f.write("m1/used.rin", "(def x 10)");
    f.write("m1/unused_boom.rin", "(def boom (/ 1 0))");
    f.write("use_mod.rin", "(import used) (+ used.x 5)");
    let out = f.run_with_stdin(
        &[
            "run",
            "--module-path",
            "m1",
            "--print-result",
            "use_mod.rin",
        ],
        b"",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "15\n");

    // Duplicate module path across different roots -> ambiguous error
    f.write("m2/used.rin", "(def x 20)");
    let out = f.run_with_stdin(
        &[
            "run",
            "--module-path",
            "m1",
            "--module-path",
            "m2",
            "use_mod.rin",
        ],
        b"",
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("ambiguous module 'used'"));

    // Unsupported module prefix (non-rin:) -> error (exit 1)
    f.write("bad_prefix.rin", "(import std:gui/window) 1");
    let out = f.run_with_stdin(&["run", "--module-path", "m1", "bad_prefix.rin"], b"");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported module prefix"));

    // Result formatting respects remaining step budget on shared DAG
    f.write(
        "big_dag.rin",
        r#"
(let (a ["x" "y"]
      b [a a]
      c [b b]
      d [c c]
      e [d d]
      f [e e]
      g [f f]
      h [g g]
      i [h h]
      j [i i])
  j)
"#,
    );
    let out = f.run_with_stdin(
        &["run", "--steps", "200", "--print-result", "big_dag.rin"],
        b"",
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("step limit exceeded"));
}

#[test]
fn repl_multiline_meta_commands_redef_display_failure_and_no_prompt_when_piped() {
    let f = Fixture::new();
    f.write("helper.rin", "(defn double ((x i64)) -> i64 (* x 2))");
    f.write("in.txt", "hello-from-file");

    let script = r#"
(import rin:io)
(def a 10)
(def a 20)
(+ a
   5)
"unterminated normal string
"""
:reset
line2
"""
:load "helper.rin"
(double a)
:stdin "in.txt"
(io.stdin)
:args ["--flag" "--k=val" "pos"]
(tuple (io.flag "flag") (io.opt "k") (io.positional))
:stdin "nonexistent.txt"
(io.stdin)
:args [invalid]
(io.flag "flag")
:help
:reset
a
(import rin:io)
(io.stdin)
(io.args)
err("normal-value-in-repl")
:quit
"#;

    let out = f.run_with_stdin(&["repl"], script.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // No prompts on piped stdin
    assert!(!stderr.contains("rin> "), "unexpected prompt: {stderr}");
    assert!(!stderr.contains("...> "), "unexpected prompt: {stderr}");

    // Redefinition error and unterminated normal string diagnosed immediately
    assert!(stderr.contains("expr.def"), "stderr: {stderr}");
    assert!(stderr.contains("src.string"), "stderr: {stderr}");
    // Unknown name 'a' after :reset
    assert!(stderr.contains("expr.name"), "stderr: {stderr}");

    // Multiline addition, multiline string containing `:reset` literally, :load, :stdin, :args, err() display
    assert!(stdout.contains("15\n"), "stdout: {stdout}");
    assert!(stdout.contains("\":reset\\nline2\"\n"), "stdout: {stdout}");
    assert!(stdout.contains("20\n"), "stdout: {stdout}");
    assert!(stdout.contains("\"hello-from-file\"\n"), "stdout: {stdout}");
    assert!(
        stdout.contains("(tuple true some(\"val\") [\"pos\"])\n"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Meta-commands"), "stdout: {stdout}");
    assert!(stdout.contains("\"\"\n[]\n"), "stdout: {stdout}");
    assert!(
        stdout.contains("err(\"normal-value-in-repl\")\n"),
        "stdout: {stdout}"
    );

    // Display failure on huge shared DAG preserves committed binding in REPL
    let dag_repl = r#"
(def big (let (a ["x" "y"] b [a a] c [b b] d [c c] e [d d] f [e e] g [f f] h [g g] i [h h]) i))
big
(len big)
:quit
"#;
    let out = f.run_with_stdin(&["repl", "--steps", "200"], dag_repl.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("evaluation succeeded, but failed to display result"),
        "stderr: {stderr}"
    );
    assert!(
        stdout.contains("2\n"),
        "binding 'big' must remain defined after display failure: stdout={stdout}"
    );

    // Misplaced `"""` inside multiline string must be diagnosed immediately without swallowing later lines
    let misplaced = "\"\"\"\nab\"\"\"\n(+ 1 2)\n(+ 3 4)\n:quit\n";
    let out = f.run_with_stdin(&["repl"], misplaced.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3\n7\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("src.string"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Unterminated normal string inside multiline template `${...}` must be diagnosed immediately
    let inner_err = "\"\"\"\n${(+ 1\n\"a\n(+ 40 2)\n:quit\n";
    let out = f.run_with_stdin(&["repl"], inner_err.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("src.string"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Trailing backslash at end of line inside multiline string waits for closing `"""`,
    // reports `[src.escape]`, and evaluates subsequent lines
    let trailing_bs = "\"\"\"\n\\\n\"\"\"\n(+ 40 2)\n:quit\n";
    let out = f.run_with_stdin(&["repl"], trailing_bs.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("src.escape"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Many escaped `\"""` lines inside a multiline string stay linear time
    let mut escaped_ml = String::from("(fn () \"\"\"\n");
    for _ in 0..5000 {
        escaped_ml.push_str("  a\\\"\"\"\n");
    }
    escaped_ml.push_str("  \"\"\")\n:quit\n");
    let out = f.run_with_stdin(&["repl"], escaped_ml.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "<fn>\n");

    // Large multiline input (5000 lines) completes quickly in linear time via IncompleteScanner
    let mut many_lines = String::from("(len [\n");
    for _ in 0..5000 {
        many_lines.push_str("  1\n");
    }
    many_lines.push_str("])\n:quit\n");
    let out = f.run_with_stdin(&["repl"], many_lines.as_bytes());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "5000\n");
}

#[test]
fn replay_cli_matched_mismatched_unreplayable_and_options() {
    let f = Fixture::new();

    // --help は終了コード 0
    let help = f.run(&["replay", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: rin replay"));

    // 記録を生成（rin:io 出力とモジュール読み込みを含む）
    let mut rec = rin::record::RingRecorder::with_defaults();
    {
        let mut alloc = rin::HeapAllocator;
        let cfg = rin::Config {
            permissions: rin::Permissions::none().enable(rin::Permission::Io),
            ..rin::Config::default()
        };
        let mut b = rin::Builder::new(cfg, &mut alloc);
        b.set_recorder(Some(&mut rec)).unwrap();
        b.load_module(
            "app/util",
            "(defn inc ((x i64)) -> i64 (+ x 1)) (export inc)",
        )
        .unwrap();
        b.eval("(import rin:io) (import app/util)").unwrap();
        let mut m = b.freeze().unwrap();
        let _ = m
            .eval("(io.println \"SECRET_RAW_STDOUT\") (util.inc 41)")
            .unwrap();
        let _ = m.take_output();
        let _ = m.eval("(/ 1 0)");
        // 3 件目は非所有経路（Unreplayable）
        let _ = m.eval_ref("123").unwrap();
    }
    let dump_src = rec.to_source();
    f.write("ok.rinrec", &dump_src);

    // 1. --only 1: 全一致（exit 0）、かつ生出力が CLI stdout へ漏れない
    let out1 = f.run(&["replay", "--only", "1", "ok.rinrec"]);
    assert_eq!(out1.status.code(), Some(0), "{out1:?}");
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(stdout1.contains("#1 eval: MATCHED"), "{stdout1}");
    assert!(!stdout1.contains("SECRET_RAW_STDOUT"), "{stdout1}");

    // 2. --only 2: 期待エラーの完全再現は MATCHED（exit 0）
    let out2 = f.run(&["replay", "--only", "2", "ok.rinrec"]);
    assert_eq!(out2.status.code(), Some(0), "{out2:?}");
    assert!(String::from_utf8_lossy(&out2.stdout).contains("#2 eval: MATCHED"));

    // 3. 全件再生: #3 が UNREPLAYABLE のため exit 1
    let out_all = f.run(&["replay", "ok.rinrec"]);
    assert_eq!(out_all.status.code(), Some(1), "{out_all:?}");
    let stdout_all = String::from_utf8_lossy(&out_all.stdout);
    assert!(stdout_all.contains("#3 eval: UNREPLAYABLE"), "{stdout_all}");

    // 4. 期待値改ざん -> MISMATCHED（exit 1）
    let tampered_val = dump_src.replace("(result (value 42))", "(result (value 99))");
    f.write("bad_val.rinrec", &tampered_val);
    let out_bad = f.run(&["replay", "--only", "1", "bad_val.rinrec"]);
    assert_eq!(out_bad.status.code(), Some(1), "{out_bad:?}");
    assert!(String::from_utf8_lossy(&out_bad.stdout).contains("MISMATCHED"));

    // 5. ハッシュ改ざん -> 既定は exit 2、--allow-hash-mismatch で exit 0 + 注記
    let mut parsed = rin::record::Recording::parse(&dump_src).unwrap();
    if let rin::record::SetupOp::LoadModule(ref mut m) = parsed.header.setup[0].op {
        m.sha256 = "0".repeat(64);
    }
    f.write("bad_hash.rinrec", &parsed.to_source());
    let out_hash_err = f.run(&["replay", "--only", "1", "bad_hash.rinrec"]);
    assert_eq!(out_hash_err.status.code(), Some(2), "{out_hash_err:?}");
    let out_hash_ok = f.run(&[
        "replay",
        "--only",
        "1",
        "--allow-hash-mismatch",
        "bad_hash.rinrec",
    ]);
    assert_eq!(out_hash_ok.status.code(), Some(0), "{out_hash_ok:?}");
    assert!(String::from_utf8_lossy(&out_hash_ok.stdout).contains("allow-hash-mismatch"));

    // 6. 埋め込みなしモジュール + --module-path DIR -> exit 0、未発見は UNREPLAYABLE (exit 1)
    let mut rec_ext = rin::record::RingRecorder::new(rin::record::RecordLimits {
        embed_module_sources: false,
        ..rin::record::RecordLimits::default()
    });
    {
        let mut alloc = rin::HeapAllocator;
        let mut b = rin::Builder::new(rin::Config::default(), &mut alloc);
        b.set_recorder(Some(&mut rec_ext)).unwrap();
        b.load_module("ext/mod1", "(defn v () -> i64 7) (export v)")
            .unwrap();
        let mut m = b.freeze().unwrap();
        assert_eq!(m.call_in("ext/mod1", "v", &[]).unwrap(), rin::Value::Int(7));
    }
    f.write("mods/ext/mod1.rin", "(defn v () -> i64 7) (export v)");
    f.write("ext.rinrec", &rec_ext.to_source());
    let out_ext = f.run(&["replay", "--module-path", "mods", "ext.rinrec"]);
    assert_eq!(out_ext.status.code(), Some(0), "{out_ext:?}");
    let out_ext_missing = f.run(&["replay", "ext.rinrec"]);
    assert_eq!(
        out_ext_missing.status.code(),
        Some(1),
        "{out_ext_missing:?}"
    );
    assert!(String::from_utf8_lossy(&out_ext_missing.stdout).contains("UNREPLAYABLE"));

    // 7. 未知 format-version -> UNREPLAYABLE (exit 1)
    let v2_src = dump_src.replacen("(format-version 1)", "(format-version 2)", 1);
    f.write("v2.rinrec", &v2_src);
    let out_v2 = f.run(&["replay", "v2.rinrec"]);
    assert_eq!(out_v2.status.code(), Some(1), "{out_v2:?}");
    assert!(String::from_utf8_lossy(&out_v2.stdout).contains("UNREPLAYABLE"));

    // 8. 存在しない --only 番号・不正ダンプ -> exit 2
    let out_missing = f.run(&["replay", "--only", "99", "ok.rinrec"]);
    assert_eq!(out_missing.status.code(), Some(2));
    f.write("broken.rinrec", "(not-a-recording)");
    let out_broken = f.run(&["replay", "broken.rinrec"]);
    assert_eq!(out_broken.status.code(), Some(2));
}
