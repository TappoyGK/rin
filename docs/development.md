# ソースの開発規約

インタプリタ、CLI、C FFI、スクリプトとテストの規約を定める。仕様文書の書き方は[仕様の執筆・レビュー基準](spec-writing.md)、PRの作成・レビューは[PRの作業手順](pr.md)、公開までの操作は[リリース手順](releasing.md)に従う。

Suz / Rin 共通の原則（命名・責務分離、コメントとrustdoc、ターミナル出力と診断、単体テストの配置規約、検証方針、整形・リントの方針）は [TappoyGK/suzrin の共通規約](https://github.com/TappoyGK/suzrin/blob/main/docs/development-common.md) を正本とする。以下は Rin 固有の配置・制約・検証コマンドを定める。

## 配置・命名（Rin 固有）

| 場所 | 置くもの |
|---|---|
| `rin/src/` | Rin インタプリタ・型検査器・C FFI 実装と、内部を直接検証する単体テスト |
| `rin/include/` | C FFI 公開ヘッダ（`rin.h`） |
| `rin/tests/` | 公開 API・仕様例集・メモリ・ゼロヒープ・C FFI リンクなどの統合テスト |
| `rin-cli/src/` | `rin` CLI（`rin fmt`・`rin test`） |
| `scripts/` | 決定性検証・CI 変更分類など開発・検査用スクリプト |
| `docs/spec-cases/` | 読んで理解でき、継続して評価を検証する Rin の仕様例 |

C FFI の外部シンボルには `rin_`（型は `Rin` / `RIN_`）を付ける。その他の命名・責務分離は [共通規約](https://github.com/TappoyGK/suzrin/blob/main/docs/development-common.md#命名責務) に従う。

## メモリ管理・ゼロヒープ・決定性

- コア評価器・型検査器・ゼロヒープホスト API（`--no-default-features`）および C FFI では、システムヒープを確保せずホストから渡された `Allocator` 上の 3 領域（`PermArena`・`ObjHeap`・`WorkArena`）だけで完結させる。
- 評価・型検査・解放の深さ依存パスはネイティブスタックに依存させず、反復処理または明示的スタックで実装する。
- 評価結果・エラー・表示順は Debug / Release・プラットフォーム間で一致させ、`sh scripts/check-determinism.sh` で検証する。

## コメント・診断・テスト配置

コメント・rustdoc、ターミナル出力と診断、単体テストの配置規約は [共通規約](https://github.com/TappoyGK/suzrin/blob/main/docs/development-common.md#コメントとrustdoc) に従う。Rin では設計上の理由と経緯をまとまって説明する文書は [内部構成](architecture.md) とする。なお、共通規約にある独立した「環境層」（ホスト連携は Rust API / C FFI で担う）および「関連診断」の仕組みは Rin には設けていない。

## C FFI テストの C コンパイラ

`rin/tests/c_ffi_link.rs` は環境変数 `CC` が設定されていれば（空文字列を除く）その C コンパイラを使い、未設定または空文字列の場合は `PATH` 上の `cc` を使う。`CC` には C コンパイラの実行ファイルのパスか名前を 1 つだけ指定し、空白区切りで引数を付けることはできない。macOS では `xcrun --sdk macosx --show-sdk-path` で取得した SDK を `-isysroot` でコンパイルとリンクに渡す。

Suz の生成 C から Rin を利用する環境と検証条件を揃えるため、CI の macOS ジョブ（`work`・`release`）では `DEVELOPER_DIR` で Xcode 26.5（`/Applications/Xcode_26.5.app/Contents/Developer`）の SDK を固定し、Homebrew の `llvm@23` の `clang` を `CC` に指定して検証する。ローカルでは `xcode-select`（または `DEVELOPER_DIR`）で選んだ SDK が使われる。CI と同じ `llvm@23` の Clang で確認する場合は次を実行する（SDK も CI と揃える場合は、手元の Xcode 26.5 の `Developer` ディレクトリを `DEVELOPER_DIR` に指定する）。

```sh
brew install llvm@23
CC="$(brew --prefix llvm@23)/bin/clang" cargo test -p rin --locked --test c_ffi_link
```

`llvm@N` のメジャーバージョン更新は `rustc` が使用する LLVM バージョンと合わせて行う。更新方針と手順は [TappoyGK/suz#306](https://github.com/TappoyGK/suz/issues/306) を参照する。

## 整形・リント・確認

```sh
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo clippy -p rin --no-default-features --locked --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --locked --no-deps
cargo test --workspace --locked
cargo test -p rin --no-default-features --locked --all-targets
sh scripts/check-determinism.sh
python3 scripts/test-ci-changes.py
git diff --check
```

作業中は変更に関係するテストで確認し、PR の CI では `work checks` を実行する。リリース時は[リリース手順](releasing.md)に従って全検査を行う。
