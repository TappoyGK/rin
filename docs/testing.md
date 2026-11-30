# テストツール仕様

テストの構文は言語仕様の `[test.deftest]`・`[test.assert]`・`[test.result]` に従う。実行器はRust API `rin::test::run` / `rin::test::run_filtered` / `rin::test::run_with_options` とCLI `rin test` から利用できる。

## テストファイル

```rin
;; arithmetic_test.rin
(import rin:test)
(defn double ((x i64)) -> i64 (* x 2))

(deftest "2倍にする"
  (test.assert_eq (double 3) 6)
  (test.assert (== (double 0) 0)))
```

テストごとに読み込みの段階の新しい環境（`Builder`）と `HeapAllocator` を作り、指定された `Permissions`・既定 `stdin`・既定 `args` を設定したうえで、モジュール読み込みの前からそのテスト用の失敗記録と未捕捉出力の収集を開始する（数学関数の FMA 設定は常に既定の `MathFma::Strict` を使う）。提供されたモジュールを読み込み、テストファイルの `deftest` 以外のトップレベル項目を記載順に評価してから、対象テストの本体を実行する。他のテストの定義や値は引き継がない。トップレベル項目が `deftest` の後に書かれていても、準備として本体より先に評価する（ただし `import` は元のファイル順で先頭にのみ書ける）。補助モジュールのトップレベル・テスト準備式・`deftest` 本体・補助関数・高階関数コールバックで起きた `rin:test` アサーションの失敗は、すべて実行順にそのテストへ記録する。

`rin:test` はテストファイルおよび補助モジュールから `assert`・`assert_eq` に加えて `capture_output`・`with_stdin`・`with_args` を提供する。ただし `rin:test` の提供自体は `Permission::Io` を自動付与しないため、テストから `rin:io` を利用するには CLI の `--allow io` または `TestOptions.permissions` で明示的に許可する。`test.capture_output` で捕捉されなかった標準出力は、モジュール読み込み・準備式・本体の各操作が出力をリセットする前に、実行順に各テストの `output` へ連結して収集する。収集上限は 1 テストあたり 64 KiB（65,536 バイト）とし、上限を超える場合は UTF-8 文字境界で安全に切り詰めて `output_truncated = true` とする（一度切り詰めた後は後続の短い出力も追記しない。ちょうど 64 KiB の場合は `output_truncated = false`）。エラーで途中終了した場合も、それまでに書き込まれた未捕捉出力を保持する。

ファイル内のテストは記載順に実行する。構文解析エラー、`deftest` の配置・引数の不正・名前重複、`deftest` が 1 つも無いテストファイル、`deftest` 後の `import`、または `deftest` 本体内の `import` / `export` を含むファイルは、そのファイル全体を実行せず準備段階のエラーとして報告する。他のテストファイルは続けて処理する。フィルタで除外されるテストも構文解析とテスト構文の検査は行う。一方、宣言の配置違反や容量超過などのコンパイル時の違反は、実行対象テストの評価時にそのテストのエラーとして報告し、フィルタで除外したテストでは検出しない。

`Limits` は各テストの準備式と本体を合わせた1回の評価に適用する。モジュールの読み込みはそれぞれ独立した評価として同じ上限を適用する。テストファイルの事前構文解析・ファイル読込・結果集約（`TestReport`）はテスト実行前にホスト側で行うため各テストの `memory_bytes` の対象外であり、各テスト内のコンパイル・作業領域・値およびモジュール読込時の構文解析・コンパイル・作業領域・値が `memory_bytes` の対象となる。

## モジュール

**[test.modules]** 実行器に渡すモジュール名は `[expr.module]` のパス規則に従い、重複してはならない（`rin:` 接頭辞は予約済みのため指定不可）。各モジュールの先頭の `import` 宣言列（`parse_imports` と同じ範囲・規則）を調べ、参照先を先に読み込む（依存解決済み候補が複数あるときは完全パスの ASCII 辞書順、`load_modules` と同じ規則）。テスト実行環境では組み込みモジュール `rin:test` を補助モジュールからも `import` できる。参照先の不足・未知 `rin:`・循環・名前の重複・不正パス・構文解析エラー・後置 `import` は準備段階のエラーとし、テストを実行しない。読み込み時の型エラーや評価エラーは、その環境を使うテストのエラーとして報告し、それ以前に記録された検査失敗も残す。

CLIでは `--module-path` 内の `.rin` ファイルを再帰的に集める。`*_test.rin` はモジュールとして読み込まない。`--module-path` からの相対パスから拡張子 `.rin` を除き `/` でつないだもの（例：`modules/a/util.rin` なら `a/util`）をモジュール名とする。テストファイルからは `(import a/util)` や `(import a/util as u)` のように参照する。

## CLI

```sh
cargo run -p rin-cli -- test
cargo run -p rin-cli -- test tests --module-path modules --filter 攻撃
cargo run -p rin-cli -- test tests --format json
```

| 引数 | 動作 |
|---|---|
| `test [PATH...]` | ファイル、または再帰探索するディレクトリを指定する。省略時はカレントディレクトリ。ディレクトリ内では `*_test.rin` を探す。明示したファイルは `.rin` であれば実行する。 |
| `--module-path DIR` | モジュールの探索先。複数回指定できる。省略時はモジュールを読み込まない。 |
| `--filter PATTERN` | 大文字・小文字を区別したテスト名の部分一致。 |
| `--steps N` | ステップ上限。既定100,000。 |
| `--depth N` | 呼び出し深さ上限。既定200。 |
| `--memory N` | 評価器のメモリ上限。バイト数または `K` / `M` / `G`（1024の累乗）を付けて指定する。既定16 MiB。 |
| `--allow PERM` | テスト環境へ許可する権限付き組み込みモジュール（現在は `io` のみ）。複数回指定できる。省略時は許可なし。 |
| `--format text\|json` | 表示形式。既定text。 |

Suzと同じく、オプション値は `--名前 値` のように別の引数で渡す。`--名前=値` は受け付けない。`--module-path`・`--allow` 以外のオプションの重複と、不明なオプション・未知の権限名はエラー（終了コード 2）とする。`--` 以降は、`-` で始まる名前もパスとして扱う。パスはOS文字列のまま保持する。

`rin --help` は全体の使い方、`rin test --help` はtestの使い方、`rin --version` はバージョンを表示する。トップレベルの情報表示オプションは単独で指定する。`--steps` / `--depth` は0以上の10進整数とし、符号・小数・範囲外の数値は受け付けない。`--memory` も同様だが、大文字の `K`・`M`・`G` を末尾に付けられる。換算結果の範囲超過もエラーとする。

探索時は `.git`・`target` ディレクトリとシンボリックリンクを辿らない。重複したパスは正規化後にまとめ、パス順に処理する。探索でテストファイルが0件のときやフィルタで全件除外されたとき（テスト0件）は成功とする。

終了コードは、全件成功なら0、検査失敗・評価エラー・テスト構文エラー・モジュール依存エラーがあれば1、引数不正やファイル読み取りエラーなら2。引数不正の案内は標準エラーに出す。それ以外のテスト結果は標準出力へ出す。

text形式では、テストの名前とファイル、失敗した検査の該当行とキャレット、モジュール名と呼び出し履歴、実際の値と期待値（切り詰め時は `(truncated)` を併記）を表示する。1テストあたりの詳細記録上限（64件）を超えた場合は省略件数も表示する。評価エラーはモジュールのソースと呼び出し履歴も表示する。また、結果が `FAIL` または `ERROR` で未捕捉出力が空でない場合は、その出力内容を表示する（切り詰め時は `(truncated)` を併記する。`ok` のテストでは表示しない）。

## JSON出力

標準出力にJSONオブジェクトを1つ出す（テスト内の `rin:io` 出力は JSON 構造の `output` フィールドへ格納し、標準出力の JSON 本体を破壊しない）。

- `success`：全件成功ならtrue。
- `tests`：`source`、`name`、`line`、`column`、`status`（`ok` / `FAIL` / `ERROR`）、`failures`、`omitted_failures`、`error`、`output`、`output_truncated`。
- `failures`：位置の `line`・`column`、`module`、`assertion`（`assert` / `assert_eq`）、`actual`・`expected`、`actual_truncated`・`expected_truncated`、`backtrace`。値はRinの表示形式の文字列（各最大 4,096 UTF-8 バイト・4,096 ノード）とする。
- `error`：成功時・検査失敗のみの場合はnull。エラー時は `kind`、`rule`、`message`、`line`、`column`、`module`、`display`、`backtrace`。
- `backtrace`：各フレームの `module`、`name`、`caller_module`、`line`、`column`、`display`。省略された末尾呼び出し等の情報は `display` に含む。
- `errors`：準備段階のエラーを `source` と `error` の組で格納する。ファイル読み取りなどCLI側のエラーの場合は `message` を格納する。

行・列は1始まり、列はUTF-8のバイト位置。位置を持たない準備エラーでは0を使う。
