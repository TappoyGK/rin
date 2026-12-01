#!/usr/bin/env python3
"""指定されたリリース実行ファイルを、ビルドや置き換えをせずに検証する。

追加する検査は、配布物の欠落・開発環境への依存・設置場所への依存を検出するものに限る。
言語仕様、診断、実行時の振る舞いなど、通常のテストで確認できる検査は追加しない。
新機能の追加を理由に検査を増やさない。入力プログラムは配布経路を動かす最小限にする。
検査を追加する際は、配布固有のどの不具合を検出するのかをコメントに明記する。
その理由を示せない検査は追加せず、既存の検査であれば削除する。
"""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib


def run(args, cwd, env, code=0):
    result = subprocess.run(
        list(map(str, args)), cwd=cwd, env=env, capture_output=True, timeout=60
    )
    if result.returncode != code:
        raise AssertionError(
            f"{args}: expected exit {code}, got {result.returncode}\n"
            + result.stderr.decode(errors="replace")
        )
    return result


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def verify(binary, version, directory):
    # 検査対象を再ビルドせず、リポジトリ外の一時ディレクトリへコピーした完成済みバイナリを使う。
    copied = directory / "rin"
    shutil.copy2(binary, copied)
    empty = directory / "empty"
    empty.mkdir()
    without_tools = dict(os.environ, PATH=str(empty))

    # 外部ツールを検索できない環境で、配布された版番号と内蔵ヘルプを確認する。
    # ソース上の定数が正しくても、配布バイナリが古い場合はここで検出できる。
    result = run([copied, "--version"], directory, without_tools)
    require(
        result.stdout == f"rin {version}\n".encode(),
        f"incorrect version: {result.stdout!r}",
    )
    result = run([copied, "--help"], directory, without_tools)
    require(bool(result.stdout.strip()), "empty --help output")

    # 配布バイナリ単体で主要サブコマンド（run / test / fmt / replay）が外部ツール不要で動くことを確認する。
    script = directory / "main.rin"
    script.write_text('(import rin:io)\n(io.println "distribution check")\n')
    result = run([copied, "run", script], directory, without_tools)
    require(
        result.stdout == b"distribution check\n" and not result.stderr,
        f"incorrect run output: stdout={result.stdout!r} stderr={result.stderr!r}",
    )

    test_file = directory / "sample_test.rin"
    test_file.write_text('(import rin:test)\n(deftest "ok" (test.assert_eq (+ 1 1) 2))\n')
    result = run([copied, "test", test_file], directory, without_tools)
    require(
        b"1 passed" in result.stdout and b"0 failed" in result.stdout,
        f"incorrect test output: stdout={result.stdout!r}",
    )

    # 未整形ファイルで --check が終了コード 1 を返し、整形後に期待結果へ揃うことを確認する。
    unformatted = directory / "unformatted.rin"
    unformatted.write_text("( +   1   2 )\n")
    run([copied, "fmt", "--check", unformatted], directory, without_tools, code=1)
    run([copied, "fmt", unformatted], directory, without_tools)
    require(
        unformatted.read_text() == "(+ 1 2)\n",
        f"incorrect fmt output: {unformatted.read_text()!r}",
    )
    run([copied, "fmt", "--check", unformatted], directory, without_tools)

    # 最小の実行記録ダンプを replay して MATCHED になることを確認する。
    dump_file = directory / "minimal.rinrec"
    dump_file.write_text(
        f"""(rin-recording
  (format-version 1)
  (rin-version "{version}")
  (env
    (config
      (limits (steps 100000) (depth 200) (memory-bytes 16777216))
      (memory
        (perm (initial-block 4096) (max-block 65536))
        (obj (initial-block 4096) (max-block 65536))
        (work (initial-block 4096) (max-block 65536)))
      (permissions ()))
    (setup
      (op freeze
        (math-fma strict)
        (stdin "")
        (io-args ())
        (output-mode buffer)
        (prev-output-buffered false)
        (start-live-bytes 0)
        (resource-replay verified)
        (result (value void))
        (output ""))
    ))
  (records
    (record 1
      (op eval
        (source "(+ 1 2)"))
      (math-fma strict)
      (stdin "")
      (io-args ())
      (output-mode buffer)
      (prev-output-buffered false)
      (start-live-bytes 0)
      (resource-replay verified)
      (result (value 3))
      (output ""))
  ))
"""
    )
    result = run([copied, "replay", dump_file], directory, without_tools)
    require(
        b"#1 eval: MATCHED" in result.stdout and not result.stderr,
        f"incorrect replay output: stdout={result.stdout!r} stderr={result.stderr!r}",
    )

    # 一度動かしたバイナリを別ディレクトリへ移動して再実行し、元の設置場所に依存しないことを確認する。
    # 同じ場所で動かし続ける通常のテストでは、絶対パスへの依存を見逃し得る。
    relocated = directory / "relocated"
    relocated.mkdir()
    moved = relocated / "rin"
    copied.rename(moved)
    result = run([moved, "run", script], relocated, without_tools)
    require(
        result.stdout == b"distribution check\n" and not result.stderr,
        f"incorrect relocated run output: stdout={result.stdout!r} stderr={result.stderr!r}",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument(
        "--version", help="expected version (default: rin-cli/Cargo.toml)"
    )
    args = parser.parse_args()
    # 期待する版番号の取得だけにマニフェストを使う。検査対象のバイナリは作り直さない。
    # リポジトリ外で実行する場合は --version で期待値を渡せる。
    if args.version is None:
        manifest = Path(__file__).resolve().parent.parent / "rin-cli/Cargo.toml"
        with manifest.open("rb") as source:
            args.version = tomllib.load(source)["package"]["version"]
    try:
        binary = args.binary.resolve(strict=True)
        with tempfile.TemporaryDirectory(prefix="rin-distribution-") as temporary:
            verify(binary, args.version, Path(temporary))
    except (AssertionError, OSError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"Distribution verification failed: {error}\n")
    print(f"Distribution verification passed: {binary.name}")
    # 検証した実物を識別するための値。ハッシュの表示自体は正しさの検査ではない。
    print(f"SHA-256: {hashlib.sha256(binary.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
