# 実行記録・再生仕様（`Recorder`・`rin replay`）

本書は、Rin の実行記録（ダンプ）の記録モデル・再現境界・専用 S 式データ形式・3 つの独立上限・再生検証規則の正本である。Rust API / C FFI API のシグネチャは [API 仕様](api.md)、`rin replay` の CLI 規則は [CLI 仕様](cli.md) を参照する。

## 1. 記録モデルと再現境界

### 1.1 凍結ヘッダと評価レコード

実行記録は、**凍結ヘッダ**（`env`）と**凍結後の評価レコード列**（`records`）の 2 部で構成する。

- **凍結ヘッダ（`env`）**
  - `format-version`（現行 `1`）と記録時の `rin-version`。
  - 初期 `Config`（`Limits`・`MemoryConfig`・`Permissions`）。
  - 環境生成から凍結（`freeze` / `into_machine`）までの全準備操作（`bind`・`load_module`・`load_modules`・`eval`・`freeze`）を **API 呼び出し単位・呼び出し順**で記録する。
  - **失敗した準備操作も含めて**記録する（失敗操作でも `PermArena` や出力状態へ影響し得るため）。`load_modules` は個別の `load_module` に分解せず 1 操作として記録する。
  - モジュール読み込みは完全パス・UTF-8 厳密バイト列の SHA-256（小文字 16 進 64 文字）・任意の埋め込みソース本文を記録する。
  - `bind` は名前・宣言型式（`TypeHandle` 指定時は型式文字列へ復元）・値を記録する。
- **凍結後の評価レコード（`records`）**
  - 凍結後の `eval`・`eval_with`・`call`・`call_in` を 1 件ずつ独立に再生可能なレコードとして記録する。
  - 各レコードは 1 始まりの連番、操作種別・入力（関数引数 `args`・一時束縛 `bindings`・ソース）、共通メタ情報、結果（`(value ...)` または `(error ...)`）、出力を保持する。
  - 失敗した評価の `(error ...)` は `[eval.determinism]` の全フィールド（`kind`・`line`・`col`・`rule`・`message`・`module`・`backtrace`・`omitted-frames`）を保持する。

### 1.2 共通メタ情報と `start_live_bytes`

すべての準備操作・評価レコードは共通メタ情報として `math-fma`・`stdin`・`io-args`（`(io.args)` 用）・`output-mode`（`buffer` / `sink`）・`start-live-bytes`・`resource-replay` を持つ。

- **`start_live_bytes`**：各 API 呼び出しの**最先頭**（引数の取り込み・前回結果の解放・出力バッファのリセットより前）に `live_bytes()` を取得して記録する。再生時も同じ時点で `live_bytes()` を取得して比較し、不一致なら原因を推測せず `Unreplayable`（`start_live_bytes mismatch`）とする。
- **シンク方式の出力**：`output-mode` が `sink` のとき、評価器はバッファ方式へ切り替えず、出力チャンクをフック（`on_output_chunk`）へ同期通知する。再生時も同じ `output-mode` で実行し、プログラムの生出力は CLI の標準出力へ漏らさず内部で回収して比較する。

### 1.3 `resource_replay` の保守的判定（3 条件）

評価器は、資源状態（`steps`・`depth`・`memory_bytes`）をこの記録から完全再生できるかを保守的に判定し、`verified` または `(unverified <reason>)` を記録する。`verified` となるのは**次の 3 条件をすべて満たす場合のみ**である。

1. **準備経路の完全性**：環境生成から凍結までのすべての準備操作が保証対象の所有 `Value` 経路で完結している（凍結前に 1 度でも `bind_val`・`*_ref`・`resolve_type` / `TypeHandle`・`into_machine`・C FFI・または `live_host_handles > 0` の操作が行われた環境では、以後その環境では永久に `setup_not_verified` となる）。
2. **ホスト保持ハンドル不在**：操作開始時点でホストが保持している `Val` / C 所有値ハンドル数が `0` である（`live_host_handles == 0`。1 個以上ある場合は `live_host_handles`）。
3. **操作自体の所有経路**：操作自体が所有 `Value` 経路（`Builder::bind`(&str)・`load_module`・`load_modules`・`eval`・`freeze`、`Machine::eval`・`eval_with`(&str)・`call`・`call_in`）で呼び出されている（それ以外は `non_owned_path`）。

### 1.4 評価器への非干渉

- レコーダ未設定時（`None`）の追加コストは単一の `Option` 分岐のみである。
- レコーダは `Builder::set_recorder` / `rin_set_recorder` により**最初の操作より前**にのみ設定でき、`freeze` / `into_machine` で `Machine` へ引き継がれる。
- レコーダの処理は評価器の `steps` 消費量および `memory_bytes` 論理使用量を一切変化させない。

## 2. 3 つの独立上限（`RecordLimits`）

`RingRecorder`・`ErrorRecorder` は、次の 3 つの独立した上限でホスト側のメモリ消費を有界に保つ。

| 上限 | フィールド | 役割 |
|---|---|---|
| 上限 1（1 件あたり） | `max_record_bytes`・`max_value_nodes` | 1 値の直列化と 1 レコードの最大サイズ。共有 DAG 値の展開爆発を防ぐため、`Value` の完全複製を行わずプールまたは所有値を反復走査し、上限超過時点で即座に打ち切って `(omitted max_value_nodes)` / `(omitted max_record_bytes)` を記録する。 |
| 上限 2（凍結ヘッダ） | `max_header_bytes` | 凍結ヘッダ全体の最大サイズ。超過時は `(header-truncated max_header_bytes)` を記録し、以後の準備操作を省略する。 |
| 上限 3（保持全体） | `max_records`・`max_total_bytes` | 凍結後評価レコードの最大件数および合計バイト数。超過時は古いレコードから順に押し出し、`omitted-records` を加算する。 |

直列化できない値（関数・組み込み関数等）は `(omitted non_serializable)` とする。

## 3. 専用 S 式データ形式

記録のテキスト表現は **`[value.display]` に基づく専用 S 式データ形式**であり、**Rin のソースコードとして評価しない**（関数呼び出し・テンプレート埋め込み・任意の式評価は一切行わない）。

- トップレベルは `(rin-recording (format-version 1) (rin-version "...") (env ...) [(omitted-records N)] (records ...))`。
- 値リテラルは `[value.display]` 形式で直接ホスト `Value` へ復元する：
  - `void`・`true`・`false`・`none`・`some(v)`・`ok(v)`・`err(v)`
  - 整数（`i64`）、浮動小数（`f64`：`-0.0`・`0.0`・`inf`・`-inf`・`nan` を含む）
  - 文字（`\a`・`\newline`・`\u{...}`）、文字列（`"..."`）、識別子（`'name`）
  - リスト（`[v1 v2 ...]`）、配列（`#[v1 v2 ...]`）、タプル（`(tuple v1 v2 ...)`）
  - 構造体（`Name { k1: v1 k2: v2 }`、モジュール修飾名 `std:gui/window.Rect` 等を含む）
  - バリアント（`Type.Variant` / `Type.Variant(v)`、モジュール修飾名を含む）
- 欠落・省略されたフィールドは `(omitted <reason>)` で明示する。
- `(io.args)` は `(io-args (...))`、関数引数は `(args (...))`、結果は `(result (value ...))` / `(result (error ...))` で区別する。

## 4. 再生と検証の規則

1. **実行前検証**：`format-version` の対応確認後、凍結ヘッダ内の全モジュールについてソースを解決（埋め込みソース優先、なければ `--module-path` 探索）し、**埋め込みソースを含め** UTF-8 厳密バイト列の SHA-256 を照合する。既定では不一致時に実行せず中断する（`--allow-hash-mismatch` 指定時のみ続行し、レポートへ注記する）。
2. **バージョン差の注記**：記録時の `rin-version` と現在のバージョンが異なる場合、再生自体は試みるが、レポートへ明示的に注記して元の完全再現と区別する。
3. **凍結ヘッダ復元**：ヘッダに省略や不整合がある場合は対象レコードを `Unreplayable` とする。
4. **個別評価の判定**：各対象レコードについて以下を検証し、`Matched`・`Mismatched`・`Unreplayable` のいずれかを返す。
   - `resource-replay` が `verified` 以外、必要フィールドに `(omitted ...)` がある、または `start_live_bytes` が一致しない場合は `Unreplayable`。
   - 値の比較では `-0.0` と `+0.0` をビットレベルで区別し、`NaN == NaN` を一致とみなす。
   - エラーの比較では `[eval.determinism]` の全フィールド（`kind`・`line`・`col`・`rule`・`message`・`module`・`backtrace`・`omitted-frames`）を比較する。記録された期待エラーが完全一致で再現した場合は `Matched` とする。
   - プログラム出力も記録と同じ `output-mode` で回収して比較する。
