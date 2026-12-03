# 実行記録・再生仕様（`Recorder`・`rin replay`）

本書は、Rin の実行記録（ダンプ）の記録モデル・再現境界・専用 S 式データ形式・3 つの独立上限・再生検証規則の正本である。Rust API / C FFI API のシグネチャおよびレコーダの設定可能時点は [API 仕様 §1.7](api.md#17-実行記録再生-apirinrecord)、`rin replay` の CLI 規則は [CLI 仕様 §5](cli.md#5-rin-replay) を参照する。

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

すべての準備操作・評価レコードは共通メタ情報として `math-fma`・`stdin`・`io-args`（`(io.args)` 用）・`output-mode`（`buffer` / `sink`）・`prev-output-buffered`（操作開始時に出力バッファが確保されていたか）・`start-live-bytes`・`resource-replay` を持つ。

- **`start_live_bytes`**：各 API 呼び出しの**最先頭**（引数の取り込み・前回結果の解放・出力バッファのリセットより前）に `live_bytes()` を取得して記録する。再生時も同じ時点で `live_bytes()` を取得して比較し、不一致なら原因を推測せず `Unreplayable`（`start_live_bytes mismatch`）とする。
- **シンク方式・バッファ方式の出力**：`output-mode` が `sink` のとき、評価器はバッファ方式へ切り替えず、出力チャンクをフック（`on_output_chunk`）へ同期通知する。再生時も同じ `output-mode` で実行し、プログラムの生出力は CLI の標準出力へ漏らさず内部で回収して比較する。バッファ方式では `prev-output-buffered` に従い、直前の出力がホストにより消費されていた（`false`）場合は再生時も操作前にバッファを解放し、未消費だった（`true`）場合は保持することで、`take_output()` 呼び出しの有無によらず `start_live_bytes` を一致させる。

### 1.3 `resource_replay` の保守的判定（3 条件）

評価器は、資源状態（`steps`・`depth`・`memory_bytes`）をこの記録から完全再生できるかを保守的に判定し、`verified` または `(unverified <reason>)` を記録する。`verified` となるのは**次の 3 条件をすべて満たす場合のみ**である。

1. **準備経路の完全性**：環境生成から凍結までのすべての準備操作が保証対象の所有 `Value` 経路で完結している（凍結前に 1 度でも `bind_val`・`*_ref`・`resolve_type` / `TypeHandle`・C FFI・または `live_host_handles > 0` の操作が行われた環境では、以後その環境では永久に `setup_not_verified` となる）。なお `Builder::into_machine` は `Builder::freeze` と同一の凍結処理であるため、準備操作が所有 `Value` 経路のみで完結していれば `verified` とする。
2. **ホスト保持ハンドル不在**：操作開始時点でホストが保持している `Val` / C 所有値ハンドル数が `0` である（`live_host_handles == 0`。1 個以上ある場合は `live_host_handles`）。
3. **操作自体の所有経路**：操作自体が所有 `Value` 経路（`Builder::bind`(&str)・`load_module`・`load_modules`・`eval`・`freeze` / `into_machine`、`Machine::eval`・`eval_with`(&str)・`call`・`call_in`）で呼び出されている（それ以外は `non_owned_path`）。

### 1.4 評価器への非干渉

- レコーダ未設定時（`None`）の追加コストは単一の `Option` 分岐のみである。
- レコーダを設定できる時点と引き継ぎ規則は [API 仕様 §1.7](api.md#17-実行記録再生-apirinrecord) に従う。
- レコーダの処理は評価器の `steps` 消費量および `memory_bytes` 論理使用量を一切変化させない。

## 2. 3 つの独立上限（`RecordLimits`）

`RingRecorder`・`ErrorRecorder` は、次の 3 つの独立した上限でホスト側のメモリ消費を有界に保つ（既定値は [API 仕様 §1.7](api.md#17-実行記録再生-apirinrecord) を参照）。

| 上限 | フィールド | 役割 |
|---|---|---|
| 上限 1（1 件あたり） | `max_record_bytes`・`max_value_nodes` | 1 値の直列化と 1 レコードの最大サイズ。共有 DAG 値の展開爆発を防ぐため、`Value` の完全複製を行わずプールまたは所有値を反復走査し、上限超過時点で即座に打ち切って `(omitted max_value_nodes)` / `(omitted max_record_bytes)` を記録する。 |
| 上限 2（凍結ヘッダ） | `max_header_bytes` | 凍結ヘッダ全体の最大サイズ。超過時は `(header-truncated max_header_bytes)` を記録し、以後の準備操作を省略する。 |
| 上限 3（保持全体） | `max_records`・`max_total_bytes` | 凍結後評価レコードの最大件数および合計バイト数。超過時は古いレコードから順に押し出し、`omitted-records` を加算する。 |

直列化できない値（関数・組み込み関数等）は `(omitted non_serializable)` とする。

## 3. 専用 S 式データ形式

記録のテキスト表現は **`[value.display]` に基づく専用 S 式データ形式**であり、**Rin のソースコードとして評価しない**（関数呼び出し・テンプレート埋め込み・任意の式評価は一切行わない）。

### 3.1 命名規則と共通記法

- **タグ名・欄名**は小文字ハイフン区切り（kebab-case）とする（例：`format-version`・`start-live-bytes`・`resource-replay`・`load-module`・`eval-with`・`omitted-frames`）。
- **理由識別子**（`unverified`・`omitted`・`header-truncated` の理由アトム）は小文字下線区切り（snake_case）とする（例：`setup_not_verified`・`live_host_handles`・`non_owned_path`・`max_value_nodes`・`max_record_bytes`・`max_header_bytes`・`non_serializable`）。
- 文字列は `[value.display]` の Rin 文字列リテラル形式（`"..."`）、省略可能な文字列は `"..."` または `none`、省略され得るフィールド（`str-field` / `val-field`）は通常の値または `(omitted <reason>)` とする。
- `;` から行末まではコメントとして読み飛ばす。

### 3.2 トップレベル構造と `env` / `config`

```text
(rin-recording
  (format-version <u32>)
  (rin-version "<version>")
  (env
    (config
      (limits (steps <usize>) (depth <usize>) (memory-bytes <usize>))
      (memory
        (perm (initial-block <usize>) (max-block <usize>))
        (obj (initial-block <usize>) (max-block <usize>))
        (work (initial-block <usize>) (max-block <usize>)))
      (permissions (<perm>...)))          ; 現在は空または io
    [(header-truncated <reason>)]         ; 上限 2 超過時のみ出現
    (setup <setup-entry>...))
  [(omitted-records <usize>)]             ; 1 件以上の省略・押し出し時のみ出現
  (records <eval-record>...))
```

### 3.3 準備操作（`setup-entry`）とモジュール（`module`）

各 `<setup-entry>` は操作固有欄に続けて共通メタ情報 `<meta>`・`<result>`・`(output <str-field>)` を持つ。

- `(op bind (name "<name>") (type "<type-expr>") (value <val-field>) <meta> <result> (output <str-field>))`
- `(op load-module <module> <meta> <result> (output <str-field>))`
- `(op load-modules (modules <module>...) <meta> <result> (output <str-field>))`
- `(op eval (source <str-field>) <meta> <result> (output <str-field>))`
- `(op freeze <meta> <result> (output <str-field>))`

`<module>` の形式：

```text
(module (name "<full-module-path>") (sha256 "<64-lower-hex>") [(source <str-field>)])
```

- `embed_module_sources == false` の場合、`(source ...)` は省略する。

### 3.4 共通メタ情報（`<meta>`）

```text
(math-fma strict | fused)
(stdin <str-field>)
(io-args ("<arg>"...) | (omitted <reason>))
(output-mode buffer | sink)
(prev-output-buffered true | false)
(start-live-bytes <usize>)
(resource-replay verified | (unverified setup_not_verified | live_host_handles | non_owned_path))
```

### 3.5 凍結後の評価レコード（`<eval-record>`）

```text
(record <1-based-index>
  <eval-op>
  <meta>
  <result>
  (output <str-field>))
```

`<eval-op>` は次の 4 種とする：

- `(op eval (source <str-field>))`
- `(op eval-with (source <str-field>) (bindings (binding (name "<name>") (type "<type-expr>") (value <val-field>))...))`
- `(op call (func "<fn-name>") (args (<val-field>...)))`
- `(op call-in (module "<full-module-path>") (func "<fn-name>") (args (<val-field>...)))`

### 3.6 結果（`<result>`）・エラー（`error`）・バックトレース（`frame`）

```text
(result (value <val-field>))

(result (error
  (kind lex | parse | type | runtime | too-many-steps | too-deep | too-much-memory)
  (line <usize>)
  (col <usize>)
  (rule "<rule-id>")
  (message "<message>")
  (module "<mod>" | none)
  (backtrace
    (frame
      (module "<mod>" | none)
      (name "<fn>" | none)
      (caller-module "<mod>" | none)
      (line <usize>)
      (col <usize>)
      (tail-calls <usize>)
      (tail-target-module "<mod>" | none)
      (tail-target-name "<fn>" | none)
      (repeat-count <usize>)
      (from-host true | false)
      (via-builtin "<builtin>" | none))...)
  (omitted-frames <usize>)))
```

### 3.7 値リテラル（`<val-field>`）

`<val-field>` は `(omitted <reason>)` または `[value.display]` 形式の単一データ値であり、パーサが直接ホストの `Value` へ復元する：

- `void`・`true`・`false`・`none`・`some(v)`・`ok(v)`・`err(v)`
- 整数（`i64`）、浮動小数（`f64`：`-0.0`・`0.0`・`inf`・`-inf`・`nan` を含む）
- 文字（`\a`・`\newline`・`\nul`・`\tab`・`\return`・`\space`・`\u{...}`）、文字列（`"..."`）、識別子（`'name`）
- リスト（`[v1 v2 ...]`）、配列（`#[v1 v2 ...]`）、タプル（`(tuple v1 v2 ...)`）
- 構造体（`Name { k1: v1 k2: v2 }`、空は `Name {}`、モジュール修飾名 `std:gui/window.Rect` 等を含む）
- バリアント（`Type.Variant` / `Type.Variant(v)`、モジュール修飾名を含む）

### 3.8 完全な例

```lisp
(rin-recording
  (format-version 1)
  (rin-version "0.3.1")
  (env
    (config
      (limits (steps 100000) (depth 200) (memory-bytes 16777216))
      (memory
        (perm (initial-block 4096) (max-block 65536))
        (obj (initial-block 4096) (max-block 65536))
        (work (initial-block 4096) (max-block 65536)))
      (permissions (io)))
    (setup
      (op load-module
        (module
          (name "app/math")
          (sha256 "c8f13c788cac689457699545625a3b6ea6877380948e7220e8153374884fde58")
          (source "(defn inc ((x i64)) -> i64 (+ x 1)) (export inc)"))
        (math-fma strict)
        (stdin "")
        (io-args ())
        (output-mode buffer)
        (prev-output-buffered false)
        (start-live-bytes 0)
        (resource-replay verified)
        (result (value void))
        (output ""))
      (op freeze
        (math-fma strict)
        (stdin "")
        (io-args ())
        (output-mode buffer)
        (prev-output-buffered false)
        (start-live-bytes 256)
        (resource-replay verified)
        (result (value void))
        (output ""))
    ))
  (records
    (record 1
      (op call-in
        (module "app/math")
        (func "inc")
        (args (41)))
      (math-fma strict)
      (stdin "")
      (io-args ())
      (output-mode buffer)
      (prev-output-buffered false)
      (start-live-bytes 256)
      (resource-replay verified)
      (result (value 42))
      (output ""))
  ))
```

## 4. 再生と検証の規則

1. **形式バージョン確認**：`format-version` が対応外（現行は `1` のみ）の場合、全対象レコードを理由付きで `Unreplayable` とする（CLI 終了コード `1`）。
2. **実行前モジュール解決・SHA-256 照合**：凍結ヘッダ内の全モジュールについてソースを解決（埋め込みソース優先、なければ `--module-path` 探索）する。
   - 埋め込みソースがなく `--module-path` でも見つからないモジュールがある場合、全対象レコードを理由付きで `Unreplayable` とする（CLI 終了コード `1`）。
   - 解決できたモジュールは**埋め込みソースを含め** UTF-8 厳密バイト列の SHA-256 を照合する。既定では不一致時に実行せず中断する（CLI 終了コード `2`）。`--allow-hash-mismatch` 指定時のみ続行し、レポートへ注記する。
3. **バージョン差の注記**：記録時の `rin-version` と現在のバージョンが異なる場合、再生自体は試みるが、レポートへ明示的に注記して元の完全再現と区別する。
4. **凍結ヘッダ復元**：ヘッダに省略や不整合がある場合は対象レコードを `Unreplayable` とする。
5. **個別評価の判定**：各対象レコードについて以下を検証し、`Matched`・`Mismatched`・`Unreplayable` のいずれかを返す。
   - `resource-replay` が `verified` 以外、必要フィールドに `(omitted ...)` がある、または `start_live_bytes` が一致しない場合は `Unreplayable`。
   - 値の比較では `-0.0` と `+0.0` をビットレベルで区別し、`NaN == NaN` を一致とみなす。
   - エラーの比較では `[eval.determinism]` の全フィールド（`kind`・`line`・`col`・`rule`・`message`・`module`・`backtrace`・`omitted-frames`）を比較する。記録された期待エラーが完全一致で再現した場合は `Matched` とする。
   - プログラム出力も記録と同じ `output-mode` で回収して比較する。
