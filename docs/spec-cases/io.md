# 標準入出力・引数（`rin:io`）の仕様例

### io-001 未許可環境での `rin:io` 取り込み拒否

主根拠：`[env.permission-denied]`
期待規則：`[env.permission-denied]`

**入力：**

```rin
(import rin:io)
(io.print "hi")
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | — |

### io-002 `print` と `println` の 0 引数および連結出力

主根拠：`[io.print]`
権限：`io`
期待出力：`"ab\n\n"`

**入力：**

```rin
(import rin:io)
(io.print)
(io.print "a" "b")
(io.println)
(io.println)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(when false 0)` |

### io-003 `print` は引数を左からすべて評価してから出力する

主根拠：`[io.print]`
権限：`io`
期待出力：`"innerouter7"`

**入力：**

```rin
(import rin:io)
(io.print "outer" (let (_ (io.print "inner")) 7))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(when false 0)` |

### io-004 引数評価途中のエラー時は自身の出力を行わず先行出力のみ残る

主根拠：`[io.print]`
期待規則：`[op.arith]`
権限：`io`
期待出力：`"inner"`

**入力：**

```rin
(import rin:io)
(io.print "outer" (let (_ (io.print "inner")) (/ 1 0)))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | — |

### io-005 トップレベル基本 6 型とネストした複合値の書式差

主根拠：`[io.format]`
権限：`io`
期待出力：`"42 3.5 true a hi\nthere foo|['foo] [\"a\\nb\"] some(\"x\") none"`

**入力：**

```rin
(import rin:io)
(io.print 42 " " 3.5 " " true " " \a " " "hi\nthere" " " 'foo "|" ['foo] " " ["a\nb"] " " (some "x") " " none)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(when false 0)` |

### io-006 実行時エラーの前に書き込まれた出力は保持される

主根拠：`[io.buffer]`
期待規則：`[op.arith]`
権限：`io`
期待出力：`"before"`

**入力：**

```rin
(import rin:io)
(io.print "before")
(/ 1 0)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 実行時エラー | — |

### io-007 評価前の型エラーでは前回の出力がリセットされ空になる

主根拠：`[io.buffer]`
期待規則：`[op.arith]`
権限：`io`
期待出力：`""`

**読み込み：**

```rin
(import rin:io)
(io.print "prev")
```

**入力：**

```rin
(+ 1 "bad")
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 型エラー | — |

### io-008 `stdin` は環境に設定された標準入力テキストを返す

主根拠：`[io.stdin]`
権限：`io`
標準入力：`"line1\nline2"`

**入力：**

```rin
(import rin:io)
(io.stdin)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `"line1\nline2"` |

### io-009 `args` は環境に設定された引数リストを返す

主根拠：`[io.args]`
権限：`io`
引数：`["--verbose" "file.txt"]`

**入力：**

```rin
(import rin:io)
(io.args)
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `["--verbose" "file.txt"]` |

### io-010 引数解析の 4 分類（`--`・`--k=v`・`--=x`・`--f`・位置引数）

主根拠：`[io.args-parse]`
権限：`io`
引数：`["--verbose" "--out=a" "--out=b=c" "--=emptykey" "-v" "-" "pos1" "--" "--after" "--out=ignored" "--"]`

**入力：**

```rin
(import rin:io)
(tuple
  (io.flag "verbose")
  (io.flag "after")
  (io.opt "out")
  (io.opts "out")
  (io.opt "")
  (io.opts "")
  (io.positional))
```

**期待結果：**

| 上限 | 結果 | 値 |
|---|---|---|
| 既定 | 値 | `(tuple true false some("b=c") ["a" "b=c"] some("emptykey") ["emptykey"] ["-v" "-" "pos1" "--after" "--out=ignored" "--"])` |
