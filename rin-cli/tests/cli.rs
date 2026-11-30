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
