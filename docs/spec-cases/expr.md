# 式と構文の仕様例

### expr-001 defn による再帰定義と match 照合

主根拠：`[expr.defn]`

**入力：**

```rin
(defn fact ((n i64)) -> i64
  (if (<= n 1) 1 (* n (fact (- n 1)))))
(fact 5)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `120` |

### expr-002 無名関数のレキシカル環境捕捉

主根拠：`[expr.fn]`

**入力：**

```rin
(let (base 10)
  (let (add_base (fn (x) (+ x base)))
    (add_base 5)))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `15` |

### expr-003 if は第3引数が必須（省略すると構文エラー）

主根拠：`[expr.if]`

期待規則：`[expr.if]`

**入力：**

```rin
(if true 1)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-004 構造体の構築・フィールド参照・with による不変更新

主根拠：`[expr.with]`

**入力：**

```rin
(defschema Card (struct Card (id text) (cost i64)))
(let (c1 Card { id: "strike" cost: 1 })
  (let (c2 (with c1 { cost: 0 }))
    (+ c1.cost c2.cost)))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `1` |

### expr-005 バリアント構築と match のペイロード束縛

主根拠：`[expr.variant]`

**入力：**

```rin
(defschema Effect (variant Effect (Gain i64) (Pass)))
(match Effect.Gain(7)
  (Effect.Gain(n) (+ n 3))
  (_ 0))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `10` |

### expr-006 タプルリテラルの構築

主根拠：`[expr.tuple]`

**入力：**

```rin
(tuple 1 "ok" true)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(tuple 1 "ok" true)` |

### expr-007 通常の評価ではdeftestを拒否する

主根拠：`[test.deftest]`

期待規則：`[test.deftest]`

**入力：**

```rin
(deftest "example" true)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-008 通常の評価ではrin:testのimportを拒否する

主根拠：`[test.assert]`

期待規則：`[test.assert]`

**入力：**

```rin
(import rin:test)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-009 通常の評価ではcheckとcheck_eqをユーザー関数として定義・呼び出しできる

主根拠：`[test.assert]`

**入力：**

```rin
(defn check ((x i64)) -> i64 (+ x 1))
(defn check_eq ((a i64) (b i64)) -> bool (== a b))
(if (check_eq (check 1) 2) 1 0)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `1` |

### expr-010 構造体リテラルと with の重複フィールド名は最後の値が有効

主根拠：`[expr.struct]`

**入力：**

```rin
(defschema P (struct P (x i64)))
(tuple P { x: 1 x: 2 }.x (with P { x: 1 } { x: 2 x: 3 }).x)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(tuple 2 3)` |

### expr-011 quote と糖衣正規化

主根拠：`[expr.quote]`

**入力：**

```rin
'(+ 1 [a b] Point { x: 2 } p.x xs[0])
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `'(+ 1 (list a b) (struct Point (x 2)) (field p x) (index xs 0))` |

### expr-012 quasiquote の unquote と unquote-splicing

主根拠：`[expr.quasiquote]`

**入力：**

```rin
(let (x 10 xs [20 30])
  `(head ,x ,@xs tail))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `'(head 10 20 30 tail)` |

### expr-013 テンプレート文字列の埋め込み評価

主根拠：`[expr.template]`

**入力：**

```rin
(let (x 1 y 2.0)
  "a${x}b${y}${'id}")
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `"a1b2.0id"` |

### expr-014 テンプレート文字列に埋め込めない型は型エラー

主根拠：`[expr.template]`

期待規則：`[expr.template]`

**入力：**

```rin
"${[1]}"
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-015 text の添字参照と slice

主根拠：`[expr.index]`

**入力：**

```rin
(tuple "日本"[1] (slice "日本語" 1 3))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(tuple \本 "本語")` |

### expr-016 複数行文字列の埋め込み式内の改行

主根拠：`[src.string]`

**入力：**

```rin
"""
  a${(+ 1
2)}b
  """
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `"a3b"` |

### expr-017 複数行文字列の埋め込み結果は加工しない

主根拠：`[expr.template]`

**入力：**

```rin
"""
  ${"x\n  y"}
  """
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `"x\n  y"` |


### expr-018 パス付きモジュールの末尾名と別名 import

主根拠：`[expr.module]`

**モジュール `a/util`：**

```rin
(def v 10)
```

**モジュール `b/util`：**

```rin
(def v 20)
```

**入力：**

```rin
(import a/util)
(import b/util as b)
(+ util.v b.v)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `30` |

### expr-019 非修飾 import（列挙・as *）と修飾 import の併用

主根拠：`[expr.module]`

**モジュール `game/core`：**

```rin
(defschema Stat (struct Stat (hp i64)))
(defn bonus ((s Stat)) -> i64 (+ s.hp 5))
(def base 10)
```

**入力：**

```rin
(import game/core as g)
(import game/core (Stat bonus))
(import game/core as *)
(+ (bonus Stat { hp: base }) g.base)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `25` |

### expr-020 同一対象の重複 import は無操作

主根拠：`[expr.module]`

**モジュール `a/lib`：**

```rin
(def x 7)
```

**入力：**

```rin
(import a/lib (x x))
(import a/lib as *)
x
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `7` |

### expr-021 異なるモジュールからの同名非修飾 import は衝突エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**モジュール `a/m`：**

```rin
(def v 1)
```

**モジュール `b/m`：**

```rin
(def v 1)
```

**入力：**

```rin
(import a/m (v))
(import b/m (v))
v
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | `—` |

### expr-022 非修飾 import 後の同名 def は expr.def エラー

主根拠：`[expr.def]`

期待規則：`[expr.def]`

**モジュール `a/m`：**

```rin
(def v 1)
```

**入力：**

```rin
(import a/m (v))
(def v 2)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | `—` |

### expr-023 先頭以外に書いた import は構文エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**モジュール `a/m`：**

```rin
(def v 1)
```

**入力：**

```rin
(def x 1)
(import a/m)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-024 パス位置での予約語許容と別名指定

主根拠：`[expr.module]`

**モジュール `game/match`：**

```rin
(def score 42)
```

**入力：**

```rin
(import game/match as m)
m.score
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `42` |

### expr-025 空の列挙 import は構文エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**入力：**

```rin
(import a/m ())
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-026 非修飾 import したシンボルは再公開されない

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**モジュール `a/base`：**

```rin
(def x 1)
```

**モジュール `a/wrap`：**

```rin
(import a/base (x))
(def y (+ x 1))
```

**入力：**

```rin
(import a/wrap)
wrap.x
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-027 大域で import した名前は凍結後も使える

主根拠：`[env.modules]`

**モジュール `game/math`：**

```rin
(defn double ((x i64)) -> i64 (* x 2))
```

**読み込み：**

```rin
(import game/math as m)
(import game/math (double))
```

初期束縛：`n i64 = 5`

**入力：**

```rin
(+ (m.double n) (double 3))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `16` |

### expr-028 読み込んだだけで import していないモジュールは凍結後に参照できない

主根拠：`[env.modules]`

期待規則：`[expr.name]`

**モジュール `game/math`：**

```rin
(def base 10)
```

初期束縛：`n i64 = 1`

**入力：**

```rin
(+ math.base n)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-029 未知の rin: 組み込みモジュールの import は実行時エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**入力：**

```rin
(import rin:unknown)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | `—` |

### expr-030 大文字を含むモジュールパスは構文エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**入力：**

```rin
(import Bad/Path)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-031 コロンの前後に空白があるモジュールパスは構文エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**入力：**

```rin
(import std: io)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 構文エラー | `—` |

### expr-032 非修飾 import 後の同名 defn は expr.defn エラー

主根拠：`[expr.defn]`

期待規則：`[expr.defn]`

**モジュール `a/m`：**

```rin
(def v 1)
```

**入力：**

```rin
(import a/m (v))
(defn v () -> i64 2)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | `—` |

### expr-033 非修飾 import 後の同名 defschema は type.defschema エラー

主根拠：`[type.defschema]`

期待規則：`[type.defschema]`

**モジュール `a/m`：**

```rin
(defschema T (struct T (x i64)))
```

**入力：**

```rin
(import a/m (T))
(defschema T (struct T (y i64)))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-034 公開していない名前の列挙 import は型エラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**モジュール `a/m`：**

```rin
(def pub_v 1)
(def hidden_v 2)
(export pub_v)
```

**入力：**

```rin
(import a/m (hidden_v))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |

### expr-035 非修飾 import したシンボルの明示 export はエラー

主根拠：`[expr.module]`

期待規則：`[expr.module]`

**モジュール `a/base`：**

```rin
(def x 1)
```

**入力モジュール `a/reexp`：**

```rin
(import a/base (x))
(export x)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | `—` |
