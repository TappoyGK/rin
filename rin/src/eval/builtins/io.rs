//! `rin:io`（`[io.print]`・`[io.format]`・`[io.stdin]`・`[io.args]`・`[io.args-parse]`）の組み込み関数実装。

use std::fmt::Write as _;

use crate::bytecode::BuiltinId;
use crate::error::{ErrRecorded, Span};
use crate::mem::RawVec;
use crate::pool::{Obj, ObjId, RVal};

use super::super::Runner;

/// 固定スタックバッファ（プリミティブ値・短いトークンのゼロヒープ整形用）。
struct SmallBuf {
    buf: [u8; 64],
    len: usize,
}

impl SmallBuf {
    fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        // SAFETY: 有効な UTF-8 文字列のみを書き込む。
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

impl std::fmt::Write for SmallBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        if self.len + bytes.len() > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum PrintFrame {
    Val {
        val: RVal,
        top_level: bool,
    },
    ListTail(RVal),
    StaticText(&'static str),
    StructKey {
        desc: crate::pool::StructDescRef,
        field_idx: usize,
    },
}

impl Runner<'_, '_> {
    pub(super) fn eval_io_builtin(
        &mut self,
        b: BuiltinId,
        args: &[RVal],
        span: Span,
    ) -> Result<RVal, ErrRecorded> {
        match b {
            BuiltinId::IoPrint => self.eval_io_print(args, false, span),
            BuiltinId::IoPrintln => self.eval_io_print(args, true, span),
            BuiltinId::IoStdin => self.eval_io_stdin(args, span),
            BuiltinId::IoArgs => self.eval_io_args(args, span),
            BuiltinId::IoFlag => self.eval_io_flag(args, span),
            BuiltinId::IoOpt => self.eval_io_opt(args, span),
            BuiltinId::IoOpts => self.eval_io_opts(args, span),
            BuiltinId::IoPositional => self.eval_io_positional(args, span),
            _ => unreachable!("non-io builtin passed to eval_io_builtin"),
        }
    }

    /// 出力先へ有効な UTF-8 チャンクを書き出す前に `s.len()` ステップを計上する。
    fn emit_io_chunk(&mut self, s: &str, span: Span) -> Result<(), ErrRecorded> {
        if s.is_empty() {
            return Ok(());
        }
        if !self.try_charge(s.len()) {
            return self.step_limit_result(span);
        }
        self.io
            .write_str_with_recorder(self.pool, s, span, self.recorder.as_deref_mut())
    }

    /// 文字列を `[value.display]` 形式（引用符・エスケープ付き）でストリーミング出力する。
    fn emit_escaped_str(&mut self, s: &str, span: Span) -> Result<(), ErrRecorded> {
        self.emit_io_chunk("\"", span)?;
        let mut start = 0;
        for (i, b) in s.bytes().enumerate() {
            let esc = match b {
                b'\0' => "\\0",
                b'\n' => "\\n",
                b'\r' => "\\r",
                b'\t' => "\\t",
                b'\\' => "\\\\",
                b'"' => "\\\"",
                _ => continue,
            };
            self.emit_io_chunk(&s[start..i], span)?;
            self.emit_io_chunk(esc, span)?;
            start = i + 1;
        }
        self.emit_io_chunk(&s[start..], span)?;
        self.emit_io_chunk("\"", span)
    }

    /// 1 個の `RVal` を反復走査しながらストリーミング出力する。
    /// `top_level == true` のときは `[io.format]`、`false` のときは `[value.display]` を用いる。
    pub(in crate::eval) fn stream_format_rval_mode(
        &mut self,
        root: RVal,
        span: Span,
        top_level: bool,
    ) -> Result<(), ErrRecorded> {
        let mark = self.pool.work.mark(&self.pool.core);
        let mut stack: RawVec<PrintFrame> = RawVec::new();
        if stack
            .push_work(
                &mut self.pool.work,
                &mut self.pool.core,
                PrintFrame::Val {
                    val: root,
                    top_level,
                },
            )
            .is_none()
        {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return Err(self.pool.core.err_oom(span));
        }

        let res = (|| -> Result<(), ErrRecorded> {
            while let Some(frame) = stack.pop() {
                match frame {
                    PrintFrame::StaticText(t) => {
                        self.emit_io_chunk(t, span)?;
                    }
                    PrintFrame::StructKey { desc, field_idx } => {
                        let k = self.pool.struct_desc_field_name(desc, field_idx);
                        // `k` は `PermArena` 上のスライスで `self.pool` の借用を避けるため長さとポインタを一時コピーせず処理する。
                        // SAFETY: `desc` のフィールド名は `PermArena` 上で不変かつ評価終了まで有効。
                        let k_static: &str =
                            unsafe { std::mem::transmute::<&str, &'static str>(k) };
                        self.emit_io_chunk(k_static, span)?;
                        self.emit_io_chunk(": ", span)?;
                    }
                    PrintFrame::ListTail(tail) => {
                        if let RVal::Obj(id) = tail
                            && let Obj::Cons {
                                head, tail: next, ..
                            } = *self.pool.get(id)
                        {
                            self.emit_io_chunk(" ", span)?;
                            if stack
                                .push_work(
                                    &mut self.pool.work,
                                    &mut self.pool.core,
                                    PrintFrame::ListTail(next),
                                )
                                .is_none()
                                || stack
                                    .push_work(
                                        &mut self.pool.work,
                                        &mut self.pool.core,
                                        PrintFrame::Val {
                                            val: head,
                                            top_level: false,
                                        },
                                    )
                                    .is_none()
                            {
                                return Err(self.pool.core.err_oom(span));
                            }
                        }
                    }
                    PrintFrame::Val { val, top_level } => {
                        // 値ノードごとに 1 ステップを計上する（共有値の展開も無制限にしない）
                        if !self.try_charge(1) {
                            return self.step_limit_result(span);
                        }
                        match val {
                            RVal::Void => self.emit_io_chunk("void", span)?,
                            RVal::Int(n) => {
                                let mut sb = SmallBuf::new();
                                let _ = write!(&mut sb, "{n}");
                                self.emit_io_chunk(sb.as_str(), span)?;
                            }
                            RVal::Float(x) => {
                                struct FloatFmt(f64);
                                impl std::fmt::Display for FloatFmt {
                                    fn fmt(
                                        &self,
                                        f: &mut std::fmt::Formatter<'_>,
                                    ) -> std::fmt::Result {
                                        crate::lexer::write_rin_float(f, self.0)
                                    }
                                }
                                let mut sb = SmallBuf::new();
                                let _ = write!(&mut sb, "{}", FloatFmt(x));
                                self.emit_io_chunk(sb.as_str(), span)?;
                            }
                            RVal::Bool(b) => {
                                self.emit_io_chunk(if b { "true" } else { "false" }, span)?;
                            }
                            RVal::Char(c) => {
                                if top_level {
                                    let mut tmp = [0u8; 4];
                                    let enc = c.encode_utf8(&mut tmp);
                                    self.emit_io_chunk(enc, span)?;
                                } else {
                                    struct CharFmt(char);
                                    impl std::fmt::Display for CharFmt {
                                        fn fmt(
                                            &self,
                                            f: &mut std::fmt::Formatter<'_>,
                                        ) -> std::fmt::Result
                                        {
                                            crate::lexer::write_rin_char(f, self.0)
                                        }
                                    }
                                    let mut sb = SmallBuf::new();
                                    let _ = write!(&mut sb, "{}", CharFmt(c));
                                    self.emit_io_chunk(sb.as_str(), span)?;
                                }
                            }
                            RVal::None => self.emit_io_chunk("none", span)?,
                            RVal::EmptyList => self.emit_io_chunk("[]", span)?,
                            RVal::Builtin(b) => {
                                self.emit_io_chunk("<builtin ", span)?;
                                self.emit_io_chunk(b.name(), span)?;
                                self.emit_io_chunk(">", span)?;
                            }
                            RVal::Obj(id) => {
                                // SAFETY: `stream_format_rval` は `Pool` スロットテーブルへ新規 `Obj` を確保せず、
                                // `id` は引数から到達可能で出力完了まで解放されない。
                                let obj_ptr: *const Obj = self.pool.get(id);
                                match unsafe { &*obj_ptr } {
                                    Obj::Str(os) => {
                                        // SAFETY: `id` は引数または構造から到達可能で出力完了まで生存する。
                                        let s: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(os.as_str())
                                        };
                                        if top_level {
                                            self.emit_io_chunk(s, span)?;
                                        } else {
                                            self.emit_escaped_str(s, span)?;
                                        }
                                    }
                                    Obj::Ident(os) => {
                                        let s: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(os.as_str())
                                        };
                                        if !top_level {
                                            self.emit_io_chunk("'", span)?;
                                        }
                                        self.emit_io_chunk(s, span)?;
                                    }
                                    Obj::Cons { head, tail, .. } => {
                                        let (head, tail) = (*head, *tail);
                                        self.emit_io_chunk("[", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText("]"),
                                            )
                                            .is_none()
                                            || stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::ListTail(tail),
                                                )
                                                .is_none()
                                            || stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: head,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                    }
                                    Obj::Array(xs) => {
                                        self.emit_io_chunk("#[", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText("]"),
                                            )
                                            .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                        let items = xs.as_slice();
                                        for (i, &item) in items.iter().enumerate().rev() {
                                            if stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: item,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                            if i > 0
                                                && stack
                                                    .push_work(
                                                        &mut self.pool.work,
                                                        &mut self.pool.core,
                                                        PrintFrame::StaticText(" "),
                                                    )
                                                    .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                        }
                                    }
                                    Obj::Tuple(xs) => {
                                        let items = xs.as_slice();
                                        self.emit_io_chunk(
                                            if items.is_empty() {
                                                "(tuple"
                                            } else {
                                                "(tuple "
                                            },
                                            span,
                                        )?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText(")"),
                                            )
                                            .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                        for (i, &item) in items.iter().enumerate().rev() {
                                            if stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: item,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                            if i > 0
                                                && stack
                                                    .push_work(
                                                        &mut self.pool.work,
                                                        &mut self.pool.core,
                                                        PrintFrame::StaticText(" "),
                                                    )
                                                    .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                        }
                                    }
                                    Obj::Struct { desc, values } => {
                                        let desc = *desc;
                                        let name = self.pool.struct_desc_name(desc);
                                        let name_s: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(name)
                                        };
                                        self.emit_io_chunk(name_s, span)?;
                                        self.emit_io_chunk(" {", span)?;
                                        if values.is_empty() {
                                            self.emit_io_chunk("}", span)?;
                                            continue;
                                        }
                                        self.emit_io_chunk(" ", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText(" }"),
                                            )
                                            .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                        let vals = values.as_slice();
                                        for i in (0..vals.len()).rev() {
                                            if stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: vals[i],
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                                || stack
                                                    .push_work(
                                                        &mut self.pool.work,
                                                        &mut self.pool.core,
                                                        PrintFrame::StructKey {
                                                            desc,
                                                            field_idx: i,
                                                        },
                                                    )
                                                    .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                            if i > 0
                                                && stack
                                                    .push_work(
                                                        &mut self.pool.work,
                                                        &mut self.pool.core,
                                                        PrintFrame::StaticText(" "),
                                                    )
                                                    .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                        }
                                    }
                                    Obj::Variant {
                                        type_name,
                                        variant,
                                        data,
                                    } => {
                                        let tn: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(
                                                type_name.as_str(),
                                            )
                                        };
                                        let vn: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(
                                                variant.as_str(),
                                            )
                                        };
                                        self.emit_io_chunk(tn, span)?;
                                        self.emit_io_chunk(".", span)?;
                                        self.emit_io_chunk(vn, span)?;
                                        if let Some(d) = *data {
                                            self.emit_io_chunk("(", span)?;
                                            if stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::StaticText(")"),
                                                )
                                                .is_none()
                                                || stack
                                                    .push_work(
                                                        &mut self.pool.work,
                                                        &mut self.pool.core,
                                                        PrintFrame::Val {
                                                            val: d,
                                                            top_level: false,
                                                        },
                                                    )
                                                    .is_none()
                                            {
                                                return Err(self.pool.core.err_oom(span));
                                            }
                                        }
                                    }
                                    Obj::Some(v) => {
                                        let v = *v;
                                        self.emit_io_chunk("some(", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText(")"),
                                            )
                                            .is_none()
                                            || stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: v,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                    }
                                    Obj::Ok(v) => {
                                        let v = *v;
                                        self.emit_io_chunk("ok(", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText(")"),
                                            )
                                            .is_none()
                                            || stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: v,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                    }
                                    Obj::Err(v) => {
                                        let v = *v;
                                        self.emit_io_chunk("err(", span)?;
                                        if stack
                                            .push_work(
                                                &mut self.pool.work,
                                                &mut self.pool.core,
                                                PrintFrame::StaticText(")"),
                                            )
                                            .is_none()
                                            || stack
                                                .push_work(
                                                    &mut self.pool.work,
                                                    &mut self.pool.core,
                                                    PrintFrame::Val {
                                                        val: v,
                                                        top_level: false,
                                                    },
                                                )
                                                .is_none()
                                        {
                                            return Err(self.pool.core.err_oom(span));
                                        }
                                    }
                                    Obj::Closure { proto, .. } => match proto.name {
                                        Some(name) => {
                                            let ns: &str = unsafe {
                                                std::mem::transmute::<&str, &'static str>(
                                                    name.as_str(),
                                                )
                                            };
                                            self.emit_io_chunk("<fn ", span)?;
                                            self.emit_io_chunk(ns, span)?;
                                            self.emit_io_chunk(">", span)?;
                                        }
                                        None => self.emit_io_chunk("<fn>", span)?,
                                    },
                                    Obj::Module { name, .. } => {
                                        let ns: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(name.as_str())
                                        };
                                        self.emit_io_chunk("<module ", span)?;
                                        self.emit_io_chunk(ns, span)?;
                                        self.emit_io_chunk(">", span)?;
                                    }
                                    Obj::StructDesc { name, .. } => {
                                        let ns: &str = unsafe {
                                            std::mem::transmute::<&str, &'static str>(name.as_str())
                                        };
                                        self.emit_io_chunk("<struct_desc ", span)?;
                                        self.emit_io_chunk(ns, span)?;
                                        self.emit_io_chunk(">", span)?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();

        self.pool.work.rewind(&mut self.pool.core, mark);
        res
    }

    /// 1 個の `RVal` を `[io.format]` に従って反復走査しながらストリーミング出力する。
    fn stream_format_rval(&mut self, root: RVal, span: Span) -> Result<(), ErrRecorded> {
        self.stream_format_rval_mode(root, span, true)
    }

    fn eval_io_print(
        &mut self,
        args: &[RVal],
        newline: bool,
        span: Span,
    ) -> Result<RVal, ErrRecorded> {
        for &arg in args {
            self.stream_format_rval(arg, span)?;
        }
        if newline {
            self.emit_io_chunk("\n", span)?;
        }
        Ok(RVal::Void)
    }

    fn eval_io_stdin(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        if !args.is_empty() {
            return Err(self.err_runtime("io.stdin", span, "'stdin' takes 0 arguments"));
        }
        match self.io.stdin {
            Some(id) => {
                self.pool.retain_val(RVal::Obj(id));
                Ok(RVal::Obj(id))
            }
            None => {
                let id = self.pool.alloc_str("", span)?;
                Ok(RVal::Obj(id))
            }
        }
    }

    fn eval_io_args(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        if !args.is_empty() {
            return Err(self.err_runtime("io.args", span, "'args' takes 0 arguments"));
        }
        let val = self.io.args;
        self.pool.retain_val(val);
        Ok(val)
    }

    /// `(io.args)` の要素数と合計バイト数を数える。
    fn measure_io_args(&self) -> (usize, usize) {
        let mut count = 0usize;
        let mut bytes = 0usize;
        let mut cur = self.io.args;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                break;
            };
            count += 1;
            if let RVal::Obj(hid) = head
                && let Obj::Str(os) = *self.pool.get(hid)
            {
                bytes = bytes.saturating_add(os.len());
            }
            cur = tail;
        }
        (count, bytes)
    }

    fn eval_io_flag(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [name_val] = args else {
            return Err(self.err_runtime("io.args-parse", span, "'flag' takes 1 argument"));
        };
        let RVal::Obj(nid) = *name_val else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'flag' expects text, got {tname}"),
            ));
        };
        let Obj::Str(name_os) = *self.pool.get(nid) else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'flag' expects text, got {tname}"),
            ));
        };
        let (n, total_bytes) = self.measure_io_args();
        let Some(cost) = n.checked_add(total_bytes) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        let target = name_os.as_str();
        if target.is_empty() || target.contains('=') {
            return Ok(RVal::Bool(false));
        }
        let mut cur = self.io.args;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                break;
            };
            if let RVal::Obj(hid) = head
                && let Obj::Str(os) = *self.pool.get(hid)
            {
                let s = os.as_str();
                if s == "--" {
                    break;
                }
                if let Some(rest) = s.strip_prefix("--")
                    && !rest.contains('=')
                    && rest == target
                {
                    return Ok(RVal::Bool(true));
                }
            }
            cur = tail;
        }
        Ok(RVal::Bool(false))
    }

    fn eval_io_opt(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [name_val] = args else {
            return Err(self.err_runtime("io.args-parse", span, "'opt' takes 1 argument"));
        };
        let RVal::Obj(nid) = *name_val else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'opt' expects text, got {tname}"),
            ));
        };
        let Obj::Str(name_os) = *self.pool.get(nid) else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'opt' expects text, got {tname}"),
            ));
        };
        let (n, total_bytes) = self.measure_io_args();
        let Some(cost) = n.checked_add(total_bytes) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        let target = name_os.as_str();
        if target.contains('=') {
            return Ok(RVal::None);
        }
        let mut last_match: Option<(ObjId, usize)> = None;
        let mut cur = self.io.args;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                break;
            };
            if let RVal::Obj(hid) = head
                && let Obj::Str(os) = *self.pool.get(hid)
            {
                let s = os.as_str();
                if s == "--" {
                    break;
                }
                if let Some(rest) = s.strip_prefix("--")
                    && let Some((k, _)) = rest.split_once('=')
                    && k == target
                {
                    last_match = Some((hid, 2 + k.len() + 1));
                }
            }
            cur = tail;
        }
        let Some((hid, val_offset)) = last_match else {
            return Ok(RVal::None);
        };
        let Obj::Str(os) = *self.pool.get(hid) else {
            unreachable!()
        };
        let val_str: &str =
            unsafe { std::mem::transmute::<&str, &'static str>(&os.as_str()[val_offset..]) };
        if !self.try_charge(val_str.len()) {
            return self.step_limit_result(span);
        }
        let str_id = self.pool.alloc_str(val_str, span)?;
        let some_id = self.pool.alloc_obj(Obj::Some(RVal::Obj(str_id)), span)?;
        Ok(RVal::Obj(some_id))
    }

    fn eval_io_opts(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [name_val] = args else {
            return Err(self.err_runtime("io.args-parse", span, "'opts' takes 1 argument"));
        };
        let RVal::Obj(nid) = *name_val else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'opts' expects text, got {tname}"),
            ));
        };
        let Obj::Str(name_os) = *self.pool.get(nid) else {
            let tname = name_val.type_name(self.pool);
            return Err(self.err_runtime_fmt(
                "io.args-parse",
                span,
                format_args!("'opts' expects text, got {tname}"),
            ));
        };
        let (n, total_bytes) = self.measure_io_args();
        let Some(pre_cost) = n.checked_add(total_bytes) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(pre_cost) {
            return self.step_limit_result(span);
        }
        let target: &str = unsafe { std::mem::transmute::<&str, &'static str>(name_os.as_str()) };
        if target.contains('=') {
            return Ok(RVal::EmptyList);
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut matches: RawVec<(ObjId, usize)> = RawVec::new();
        let mut out_bytes = 0usize;
        let mut cur = self.io.args;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                break;
            };
            if let RVal::Obj(hid) = head
                && let Obj::Str(os) = *self.pool.get(hid)
            {
                let s = os.as_str();
                if s == "--" {
                    break;
                }
                if let Some(rest) = s.strip_prefix("--")
                    && let Some((k, v)) = rest.split_once('=')
                    && k == target
                {
                    out_bytes = out_bytes.saturating_add(v.len());
                    if matches
                        .push_work(
                            &mut self.pool.work,
                            &mut self.pool.core,
                            (hid, 2 + k.len() + 1),
                        )
                        .is_none()
                    {
                        self.pool.work.rewind(&mut self.pool.core, mark);
                        return Err(self.pool.core.err_oom(span));
                    }
                }
            }
            cur = tail;
        }
        let k = matches.len();
        let Some(post_cost) = out_bytes.checked_add(k) else {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return self.step_limit_result(span);
        };
        if !self.try_charge(post_cost) {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return self.step_limit_result(span);
        }
        let mut list = RVal::EmptyList;
        for (i, &(hid, offset)) in matches.as_slice().iter().rev().enumerate() {
            let Obj::Str(os) = *self.pool.get(hid) else {
                unreachable!()
            };
            let val_str: &str =
                unsafe { std::mem::transmute::<&str, &'static str>(&os.as_str()[offset..]) };
            let str_id = match self.pool.alloc_str(val_str, span) {
                Ok(id) => id,
                Err(e) => {
                    self.pool.release_val(list);
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(e);
                }
            };
            match self.pool.alloc_obj(
                Obj::Cons {
                    head: RVal::Obj(str_id),
                    tail: list,
                    len: i + 1,
                },
                span,
            ) {
                Ok(cid) => list = RVal::Obj(cid),
                Err(e) => {
                    self.pool.release_val(RVal::Obj(str_id));
                    self.pool.release_val(list);
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(e);
                }
            }
        }
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(list)
    }

    fn eval_io_positional(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        if !args.is_empty() {
            return Err(self.err_runtime("io.args-parse", span, "'positional' takes 0 arguments"));
        }
        let (n, _) = self.measure_io_args();
        if !self.try_charge(n) {
            return self.step_limit_result(span);
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut pos_ids: RawVec<ObjId> = RawVec::new();
        let mut after_sep = false;
        let mut cur = self.io.args;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                break;
            };
            if let RVal::Obj(hid) = head
                && let Obj::Str(os) = *self.pool.get(hid)
            {
                let s = os.as_str();
                if !after_sep && s == "--" {
                    after_sep = true;
                } else if (after_sep || !s.starts_with("--"))
                    && pos_ids
                        .push_work(&mut self.pool.work, &mut self.pool.core, hid)
                        .is_none()
                {
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(self.pool.core.err_oom(span));
                }
            }
            cur = tail;
        }
        let k = pos_ids.len();
        if !self.try_charge(k) {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return self.step_limit_result(span);
        }
        let mut list = RVal::EmptyList;
        for (i, &hid) in pos_ids.as_slice().iter().rev().enumerate() {
            self.pool.retain_val(RVal::Obj(hid));
            match self.pool.alloc_obj(
                Obj::Cons {
                    head: RVal::Obj(hid),
                    tail: list,
                    len: i + 1,
                },
                span,
            ) {
                Ok(cid) => list = RVal::Obj(cid),
                Err(e) => {
                    self.pool.release_val(RVal::Obj(hid));
                    self.pool.release_val(list);
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(e);
                }
            }
        }
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(list)
    }
}
