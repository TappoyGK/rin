# 内部構成

Rin インタプリタ（`rin` クレート）の評価環境・コンパイラ・VM の内部構成をまとめる。仕様の正本は [言語仕様](spec.md) および [API 仕様](api.md) を参照すること。

## 1. 読み込み段階と実行段階の分離

評価環境は、公開 API を `Builder` と `Machine` の 2 つの型に分け、どちらも同じ内部構造体 `EnvState` を包む構成にしている（型定義は `rin/src/eval/mod.rs`、メソッド実装は `rin/src/eval/machine.rs`）。

- **`EnvState`**（内部状態）: `Pool`（3 領域メモリ管理・値プール・ゼロヒープ `ErrorStore`）、`SymTable`（シンボル番号表）、`TypeEnv`（`PermArena` 上の永続型環境・`defschema` 定義・`defn` シグネチャ）、`globals`（大域スロット `EnvSlots`）、`modules`（モジュール表 `ModuleTable`）、`last_result` のほか、`limits`・`permissions`・`math_fma` を保持する。
- **静的型検査パイプライン（`rin/src/typecheck/`）**: 構文解析の直後・バイトコードコンパイルの前に双方向型検査器 `TypeChecker` を実行し、`defschema` 解決・`defn` 型注釈必須検証・`datum` 昇格・`match` 網羅性／到達不能性検査を `WorkArena` 上でゼロヒープに行う。型検査が成功した場合のみ `PermArena` の `TypeEnv` へ確定し、失敗時はスナップショット（`TypeEnvSnapshot`）で追加確保なしに巻き戻す。ホスト境界（`bind` / `eval_with` / `call` / `call_in`）では `typecheck/boundary.rs` が反復スタックで実行時型照合（`[type.boundary]`）を行う。
- **`Builder`**（読み込み段階）: `Builder::new(config, alloc)` で生成し、`bind` / `bind_val`・`load_module` / `load_module_ref`・`eval` / `eval_ref` で大域環境とモジュールを構築する。`into_machine(self)`（または `std-value` 有効時の `freeze(self)`）で永続領域（`PermArena`）を凍結し、`EnvState` の所有権ごと `Machine` へ移行する。
- **`Machine`**（実行段階・凍結）: `eval` / `eval_ref`・`eval_with` / `eval_with_vals`・`call` / `call_ref`・`call_in` / `call_in_ref`（および `val_*`・`permissions`・`set_math_fma`・`math_fma`・`live_bytes`）を提供する。大域環境とモジュールを変更する操作を持たないことを型で保証する。
- **C FFI（`Rin`）**（`rin/src/ffi/mod.rs`）: `Rin` 本体・`ValueHandles` プール・インライン NUL 終端 `StoredError` をすべて `RinAllocator` 上に直接配置するゼロヒープ C ABI ラッパー。ポインタ型 `Rin*` を維持したまま `rin_freeze()` で不可逆に凍結する。`rin_new(config, alloc)` で実行上限・3 領域のブロック設定・権限許可ビット集合（`RinConfig`）を一括指定できる。

## 1.5 3 領域メモリ管理（`rin/src/mem/`）

`Builder` / `Machine` の内部確保はすべて呼び出し元から渡された単一の `Allocator`（`ArenaAllocator` を含む）上で行い、システムヒープを使用しない。確保の寿命に応じて 3 つの領域に分離しており、各領域のブロック拡張設定は `MemoryConfig`（`RegionConfig`）で調整できる。

1. **永続領域（`PermArena`）**: `Chunk`・`FnProto`・`NameTable`・`SymTable`・`EnvSlots`・`ModuleTable`・インターン済み `StructDesc` 等を配置する。読み込み段階のみ追記でき、`Builder::into_machine()` / `freeze()` 以降は読み取り専用になる。
2. **オブジェクト領域（`ObjHeap` + `Pool`）**: 評価中に生成される `Obj` スロットと可変長ペイロード（文字列・配列・タプル・構造体値・クロージャ捕捉等）を管理する。解放時は追加確保なし・非再帰で反復解放し、解放の起点になったオブジェクト（種類を問わない）と `Obj::Cons` の鎖の続きは直接 `Slot::Free` へ戻し、それ以外の子のうち参照が 0 になったものは侵入型 `Slot::Dying` キューへ積む 2 経路を用いる。サイズ別フリーリストにより `dealloc` が何もしない `ArenaAllocator` 上でも解放済みブロックを即座に再利用し、反復評価時の使用量を一定に保つ。
3. **作業領域（`WorkArena`）**: ストリーミング字句解析・AST・コンパイラ一時構造・VM 値スタック（`RawVec<RVal>`）・呼び出しフレームスタック（非再帰 VM `drive_frames` と高階組み込み状態機械）・ソート一時バッファ等を配置する。評価終了時（成功・エラー問わず）に `WorkMark` へ一括巻き戻し、チャンクをそのまま再利用する。

エラー情報と最大 64 段の呼び出し履歴は `AllocCore` にインライン埋め込みされた `ErrorStore` へ直接書き込むため、OOM や Arena 枯渇時を含めエラー生成・`Display` でシステムヒープを一切確保しない。

```mermaid
flowchart TD
    F["C FFI: Rin（ラッパー）"] -->|"Building"| B["Builder（読み込み）"]
    F -->|"Frozen"| M["Machine（凍結）"]
    B -->|"freeze()"| M
    B --> E["EnvState（内部状態）"]
    M --> E
```

## 2. 宣言の位置制限と凍結検査（1 パス）

宣言 4 形式（`def`・`defn`・`import`・`export`）はトップレベル（プログラム・モジュール・`deftest` 本体の最外側）のみに制限している（`rin/src/compiler/shallow.rs`、`rin/src/compiler/lower.rs`）。

コンパイラ `compile_program` は `frozen: bool` を受け取り、AST 走査の 1 パスで以下を検査する。

- **読み込み段階（`frozen = false`）**: トップレベルにある宣言のみバイトコードへ落とす。関数本体や式の中の入れ子宣言は構文エラー（`[expr.def]`・`[expr.defn]`・`[expr.module]`）として拒否する。これにより、凍結前に定義した関数を凍結後に呼び出して大域環境やモジュールを書き換える経路を根本から塞いでいる。
- **実行段階（`frozen = true`）**: トップレベル・入れ子を問わず宣言 4 形式をすべて `[env.frozen]` の構文エラーとし、評価を始める前に拒否する。
- **VM の防御ガード**（`rin/src/eval/vm/execute.rs`、`rin/src/eval/vm/ops_exec.rs`）: 実行時の多重防御として `Op::DefGlobal`・`Op::DefFn`・`Op::Import`・`Op::Export` にも `if self.frozen` の実行時エラーを残している。

## 3. 評価単位 `Runner` と `eval_with` の初期レキシカル束縛

1 回の評価（`eval`・`eval_with`・`call`・`call_in`）ごとに `EnvState::runner` で一時的な `Runner` を生成し、ステップ残量・呼び出し深さ・評価スタックを独立に管理する。読み込み段階の評価（`Builder::eval` / `rin_build`）では、追加した大域束縛・`import` のシンボル ID を `Runner.added_globals` に記録し、途中でエラーになった場合は `EnvSlots::unset_no_alloc` で追加のメモリ確保なしに取り消す。

`Machine::eval_with` / `eval_with_vals` / `rin_eval_with` の初期束縛は大域環境 `globals` へ書き込まず、コンパイル時に評価対象ソースの最外側の局所スロット（`scopes[0]`）として割り当て、実行時に `Runner::run_top_chunk_with_locals` でトップレベルフレームのローカルスロットへ配置する（`rin/src/compiler.rs`、`rin/src/eval/machine.rs`、`rin/src/eval/host_api.rs`）。

- **レキシカルスコープ**: 初期束縛は評価するソース内では `Op::GetLocal`、そのソース内で生成されたクロージャからは `Op::GetCapture` で参照される。凍結済みの既存関数やそのクロージャからは参照されない（`[env.isolation]`）。
- **スロット割り当て（O(N + M)）**: 初期束縛が 1〜8 個のときは AST の事前走査を行わず、名前解決（`resolve_var` / `resolve_capture`）時に後ろから直接照合し、参照された束縛だけを `0..N` のローカルスロットへ割り当てる（`let` / `match` のスロットは `N` 以降から確保して衝突を避け、未参照束縛のスロットは確保しない）。9 個以上のときは AST に現れる識別子を `RawMap` へ集めてから初期束縛を後ろから走査し、参照された束縛だけを後ろ勝ちでスロットへ割り当てる。未定義名エラー時の候補名ヒント（`[eval.hints]`）が必要なときだけ、全初期束縛名を `NameTable` へ記録する。
- **値検証と解放**: `Machine::eval_with` ではソース中で参照されない束縛も `Pool::import` による検証・メモリ上限検査を行い、評価終了時（エラー時・上限超過時を含む）に解放する。同名キーが重複した場合は後ろの束縛が有効になる。

## 4. 大域名の解決順（`Runner::lookup_global`）

VM の `Op::GetGlobal(id)` は `Runner::lookup_global`（`rin/src/eval/runner.rs`）で次の順に名前を解決する（`eval_with` の初期束縛はコンパイル時に `Op::GetLocal` / `Op::GetCapture` へ解決済みのため、この経路には現れない）。

1. **モジュール環境**: モジュール関数内（`active_module = Some(mod_id)`）なら、そのモジュールの環境 `modules.env(mod_id)`（`ModuleTable` 内）を参照する（ここでは未 `import` の他モジュールは参照しない：`[env.modules]`）。
2. **大域環境**: `globals`（`EnvSlots`：読み込み段階で定義した変数と関数・読み込み段階で大域に `import` したモジュール別名および非修飾取り込み名、および未隠蔽時の暗黙の `core` 組み込み）を参照する。読み込み段階での同名再定義は禁止されているが、暗黙の `core` 名は予約語 `and`・`or` を除き明示的な束縛で隠蔽でき、未隠蔽時にコンパイルされた既存クロージャは `Op::Builtin` として元の組み込み参照を維持する。なお、読み込んだだけで大域に `import` していないモジュールは凍結後も自動公開しない（`[env.modules]`）。
3. **未定義エラー**: どれにも無ければ `unknown_name`（`[expr.name]`）を返し、その時点で可視な名前だけを候補として提示する。

```mermaid
flowchart TD
    A["GetGlobal"] --> B{"モジュール内?"}
    B -->|"Yes"| C["1. modules.env(mod_id)"]
    B -->|"No"| E["2. globals"]
    C --> E
    E -->|"未定義"| H["3. unknown_name"]
```

### 補足: `lookup_global` のインライン展開について

`lookup_global` は `exec_rin_frame` のホットパスから呼ばれるため、`#[inline(never)]` で切り離すと大域参照ごとの呼び出し費用が `fib`・`tail`・`recur` に直接表れる。そのため `#[inline(always)]` を維持し、`unknown_name` のエラー構築だけを `#[cold]` で分離している。
