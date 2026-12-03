use std::path::Path;
use std::process::Command;

#[test]
fn c_program_links_librin_and_runs_e2e() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap();
    let target_dir = workspace_root.join("target/c_ffi_link_build");

    // Cargo のロックファイル競合を避けるため、独立した target-dir で staticlib をビルドする。
    let status = Command::new(env!("CARGO"))
        .args(["build", "--manifest-path"])
        .arg(manifest_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .status()
        .expect("failed to invoke cargo build");
    assert!(status.success(), "cargo build for staticlib failed");

    let lib_dir = target_dir.join("debug");
    let include_dir = manifest_dir.join("include");
    let c_src = target_dir.join("host_test.c");
    let exe = target_dir.join("host_test");

    std::fs::write(
        &c_src,
        r#"
#include <assert.h>
#include <stdint.h>
#include <string.h>
#include "rin.h"

typedef struct {
    uint8_t buf[65536];
    size_t offset;
} Bump;

static uint8_t *bump_alloc(void *ctx, size_t size, size_t align) {
    Bump *b = (Bump *)ctx;
    if (size == 0) return b->buf;
    size_t aligned = (b->offset + align - 1) & ~(align - 1);
    if (aligned + size > sizeof(b->buf)) return NULL;
    b->offset = aligned + size;
    return b->buf + aligned;
}

int main(void) {
    Bump bump;
    bump.offset = 0;
    RinAllocator alloc = { &bump, bump_alloc, NULL };
    Rin *m = rin_new(rin_config_default(), alloc);
    assert(m != NULL);

    RinEvalResult lr = rin_load(m, "base", "(defschema Card (struct Card (id text) (cost i64))) (defn make_card ((c i64)) -> Card Card { id: \"ember\" cost: (- c 1) })");
    assert(lr.ok && lr.value == NULL);
    assert(rin_last_error(m) == NULL);

    RinValue *arg = rin_int(m, 4);
    const RinValue *args[1] = { arg };
    RinEvalResult cr = rin_call_in(m, "base", "make_card", args, 1);
    rin_drop(m, arg);
    assert(cr.ok);
    assert(rin_check_str(m, cr.value, "(struct Card (id text) (cost i64))"));

    RinValue *cost_v = rin_field(m, cr.value, "cost");
    int64_t cost = 0;
    assert(rin_as_int(m, cost_v, &cost));
    assert(cost == 3);
    rin_drop(m, cost_v);

    RinEvalResult failed = rin_load(m, "broken", "(defn fail () -> i64 (/ 1 0)) (fail)");
    assert(!failed.ok && failed.value == NULL);
    const RinError *error = rin_last_error(m);
    assert(error != NULL && error->kind == RIN_ERR_RUNTIME);
    assert(strcmp(error->module, "broken") == 0);
    assert(strcmp(error->rule, "op.arith") == 0 && error->line == 1 && error->col > 0);
    assert(strstr(error->message, "division by zero") != NULL);
    assert(error->backtrace != NULL && strstr(error->backtrace, "fail") != NULL);
    assert(strstr(error->text, "broken") != NULL);
    assert(strstr(error->text, "[op.arith]\n") != NULL);
    assert(rin_last_error(m) == error);
    assert(strstr(error->text, "division by zero") != NULL);

    assert(rin_freeze(m));
    failed = rin_eval(m, NULL);
    assert(!failed.ok);
    error = rin_last_error(m);
    assert(error->kind == RIN_ERR_HOST);
    assert(error->module == NULL && strcmp(error->rule, "host.argument") == 0 && error->backtrace == NULL);
    assert(error->line == 0 && error->col == 0);
    assert(error->message != NULL && error->text != NULL);
    RinEvalResult success = rin_eval(m, "42");
    assert(success.ok && success.value != NULL && rin_last_error(m) == NULL);
    RinValue *bx = rin_int(m, 10);
    RinValue *by = rin_int(m, 32);
    RinBinding binds[2] = { { "x", "i64", bx }, { "y", "i64", by } };
    RinEvalResult with_res = rin_eval_with(m, "(+ x y)", binds, 2);
    rin_drop(m, bx);
    rin_drop(m, by);
    assert(with_res.ok && with_res.value != NULL && rin_last_error(m) == NULL);
    int64_t sum = 0;
    assert(rin_as_int(m, with_res.value, &sum) && sum == 42);
    assert(rin_last_error(NULL) == NULL);
    rin_free(m);
    assert(bump.offset > 0);
    return 0;
}
"#,
    )
    .expect("failed to write C test source");

    let cc_bin = std::env::var_os("CC")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("cc"));
    let mut cc = Command::new(&cc_bin);
    cc.arg(&c_src)
        .arg("-I")
        .arg(&include_dir)
        .arg(lib_dir.join("librin.a"))
        .arg("-o")
        .arg(&exe);
    if cfg!(target_os = "macos") {
        let sdk_output = Command::new("xcrun")
            .args(["--sdk", "macosx", "--show-sdk-path"])
            .output()
            .expect("failed to invoke xcrun to locate macOS SDK");
        assert!(
            sdk_output.status.success(),
            "xcrun --sdk macosx --show-sdk-path failed: {}",
            String::from_utf8_lossy(&sdk_output.stderr)
        );
        let sdk_path = String::from_utf8(sdk_output.stdout)
            .expect("macOS SDK path is not valid UTF-8")
            .trim()
            .to_owned();
        assert!(!sdk_path.is_empty(), "macOS SDK path is empty");
        cc.args(["-isysroot", &sdk_path, "-framework", "Security", "-liconv"]);
    } else {
        cc.args(["-lpthread", "-ldl", "-lm"]);
    }
    let cc_status = cc
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler {:?}: {e}", cc_bin));
    assert!(cc_status.success(), "C link failed");

    let run_status = Command::new(&exe)
        .status()
        .expect("failed to run linked C test binary");
    assert!(run_status.success(), "linked C test binary failed");
}
