//! `core` の `to_text`（`[fn.convert]`）および `rin:text`（`[fn.text]`）の組み込み関数実装。

use std::fmt::Write as _;

use crate::bytecode::BuiltinId;
use crate::error::{ErrRecorded, Span};
use crate::mem::RawVec;
use crate::pool::{Obj, RVal};

use super::super::Runner;

/// `[src.whitespace]` の 5 文字（`U+0020`, `U+0009`, `U+000A`, `U+000C`, `U+000D`）。
#[inline]
fn is_rin_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r')
}

/// 固定スタックバッファ用フォーマッタ（`i64` / `f64` の `to_text` ゼロヒープ整形用）。
struct StackBuf {
    buf: [u8; 64],
    len: usize,
}

impl StackBuf {
    fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        // SAFETY: UTF-8 文字列のみ書き込む。
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

impl std::fmt::Write for StackBuf {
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

/// Crochemore–Perrin Two-Way 部分文字列検索器（O(1) 作業メモリ・最悪 O(n + m) 時間）。
struct TwoWaySearcher<'a> {
    needle: &'a [u8],
    crit_pos: usize,
    period: usize,
    is_periodic: bool,
}

fn maximal_suffix(pat: &[u8], rev: bool) -> (usize, usize) {
    let mut ms: isize = -1;
    let mut j: usize = 0;
    let mut k: usize = 1;
    let mut p: usize = 1;
    let m = pat.len();
    while j + k < m {
        let a = pat[j + k];
        let b = pat[(ms + k as isize) as usize];
        let lt = if rev { a > b } else { a < b };
        if lt {
            j += k;
            k = 1;
            p = (j as isize - ms) as usize;
        } else if a == b {
            if k != p {
                k += 1;
            } else {
                j += p;
                k = 1;
            }
        } else {
            ms = j as isize;
            j = (ms + 1) as usize;
            k = 1;
            p = 1;
        }
    }
    ((ms + 1) as usize, p)
}

impl<'a> TwoWaySearcher<'a> {
    fn new(needle: &'a [u8]) -> Self {
        if needle.is_empty() {
            return Self {
                needle,
                crit_pos: 0,
                period: 1,
                is_periodic: true,
            };
        }
        let (ms1, p1) = maximal_suffix(needle, false);
        let (ms2, p2) = maximal_suffix(needle, true);
        let (crit_pos, period) = if ms1 >= ms2 { (ms1, p1) } else { (ms2, p2) };
        let is_periodic = needle[..crit_pos] == needle[period..period + crit_pos];
        let period = if is_periodic {
            period
        } else {
            crit_pos.max(needle.len() - crit_pos) + 1
        };
        Self {
            needle,
            crit_pos,
            period,
            is_periodic,
        }
    }

    fn find(&self, haystack: &[u8]) -> Option<usize> {
        let m = self.needle.len();
        let n = haystack.len();
        if m == 0 {
            return Some(0);
        }
        if m > n {
            return None;
        }
        let mut pos = 0usize;
        let mut memory = 0usize;
        while pos + m <= n {
            let mut i = self.crit_pos.max(memory);
            while i < m && self.needle[i] == haystack[pos + i] {
                i += 1;
            }
            if i < m {
                pos += i - self.crit_pos + 1;
                memory = 0;
            } else {
                let mut j = self.crit_pos;
                while j > memory && self.needle[j - 1] == haystack[pos + j - 1] {
                    j -= 1;
                }
                if j <= memory {
                    return Some(pos);
                }
                pos += self.period;
                memory = if self.is_periodic { m - self.period } else { 0 };
            }
        }
        None
    }
}

/// 10 進数字列（数字間に `_` を 1 個まで許容）を読み進め、終了位置を返す。
/// 1 桁以上の数字が無いか、`_` の位置が不正なら `None`。
fn scan_dec_digits_with_underscores(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    let first = *bytes.get(start)?;
    if !first.is_ascii_digit() {
        return None;
    }
    let mut i = start + 1;
    let mut prev_underscore = false;
    let mut has_underscore = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            prev_underscore = false;
            i += 1;
        } else if b == b'_' {
            if prev_underscore {
                return None;
            }
            prev_underscore = true;
            has_underscore = true;
            i += 1;
        } else {
            break;
        }
    }
    if prev_underscore {
        return None;
    }
    Some((i, has_underscore))
}

/// `rin:text` の `parse_i64` 用厳密パーサ。
fn parse_i64_strict(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (neg, start) = if bytes[0] == b'-' {
        (true, 1)
    } else {
        (false, 0)
    };
    let (end, _) = scan_dec_digits_with_underscores(bytes, start)?;
    if end != bytes.len() {
        return None;
    }
    let mut val: u64 = 0;
    for &b in &bytes[start..end] {
        if b == b'_' {
            continue;
        }
        let d = (b - b'0') as u64;
        val = val.checked_mul(10)?.checked_add(d)?;
    }
    if neg {
        const MIN_MAG: u64 = (i64::MAX as u64) + 1;
        if val > MIN_MAG {
            None
        } else if val == MIN_MAG {
            Some(i64::MIN)
        } else {
            Some(-(val as i64))
        }
    } else if val > i64::MAX as u64 {
        None
    } else {
        Some(val as i64)
    }
}

/// `rin:text` の `parse_f64` 用の文法検証。
/// 受理なら `Some(has_underscore)` を返す（特殊値 `"inf"` / `"-inf"` / `"nan"` / `"-nan"` は呼び出し側で先に処理する）。
fn validate_f64_syntax(bytes: &[u8]) -> Option<bool> {
    if bytes.is_empty() {
        return None;
    }
    let start = usize::from(bytes[0] == b'-');
    let (mut pos, mut has_u) = scan_dec_digits_with_underscores(bytes, start)?;
    if pos == bytes.len() {
        return Some(has_u);
    }
    // 小数部（指数部は小数部があるときのみ許可）
    if bytes[pos] != b'.' {
        return None;
    }
    pos += 1;
    let (frac_end, u2) = scan_dec_digits_with_underscores(bytes, pos)?;
    has_u |= u2;
    pos = frac_end;
    if pos == bytes.len() {
        return Some(has_u);
    }
    // 指数部（小文字 `e` のみ）
    if bytes[pos] != b'e' {
        return None;
    }
    pos += 1;
    if matches!(bytes.get(pos), Some(b'+' | b'-')) {
        pos += 1;
    }
    let (exp_end, u3) = scan_dec_digits_with_underscores(bytes, pos)?;
    has_u |= u3;
    if exp_end != bytes.len() {
        return None;
    }
    Some(has_u)
}

impl Runner<'_, '_> {
    fn expect_text_str(
        &mut self,
        v: RVal,
        rule: &'static str,
        fn_name: &'static str,
        span: Span,
    ) -> Result<crate::pool::ObjStr, ErrRecorded> {
        if let RVal::Obj(id) = v
            && let Obj::Str(os) = *self.pool.get(id)
        {
            return Ok(os);
        }
        let tname = v.type_name(self.pool);
        Err(self.err_runtime_fmt(
            rule,
            span,
            format_args!("'{fn_name}' expects text, got {tname}"),
        ))
    }

    pub(super) fn eval_text_builtin(
        &mut self,
        b: BuiltinId,
        args: &[RVal],
        span: Span,
    ) -> Result<RVal, ErrRecorded> {
        match b {
            BuiltinId::ToText => self.eval_to_text(args, span),
            BuiltinId::TextConcat => self.eval_text_concat(args, span),
            BuiltinId::TextJoin => self.eval_text_join(args, span),
            BuiltinId::TextSplit => self.eval_text_split(args, span),
            BuiltinId::TextTrim => self.eval_text_trim(args, span, true, true, "trim"),
            BuiltinId::TextTrimStart => self.eval_text_trim(args, span, true, false, "trim_start"),
            BuiltinId::TextTrimEnd => self.eval_text_trim(args, span, false, true, "trim_end"),
            BuiltinId::TextIncludes => self.eval_text_includes(args, span),
            BuiltinId::TextStartsWith => self.eval_text_starts_ends(args, span, true),
            BuiltinId::TextEndsWith => self.eval_text_starts_ends(args, span, false),
            BuiltinId::TextAsciiUpper => self.eval_text_ascii_case(args, span, true),
            BuiltinId::TextAsciiLower => self.eval_text_ascii_case(args, span, false),
            BuiltinId::TextParseI64 => self.eval_text_parse_i64(args, span),
            BuiltinId::TextParseF64 => self.eval_text_parse_f64(args, span),
            _ => unreachable!("non-text builtin passed to eval_text_builtin"),
        }
    }

    fn eval_to_text(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [v] = args else {
            return Err(self.err_runtime("fn.convert", span, "'to_text' takes 1 argument"));
        };
        match *v {
            RVal::Int(n) => {
                let mut sb = StackBuf::new();
                let _ = write!(&mut sb, "{n}");
                let s = sb.as_str();
                if !self.try_charge(s.len()) {
                    return self.step_limit_result(span);
                }
                let id = self.pool.alloc_str(s, span)?;
                Ok(RVal::Obj(id))
            }
            RVal::Float(x) => {
                struct FloatFmt(f64);
                impl std::fmt::Display for FloatFmt {
                    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        crate::lexer::write_rin_float(f, self.0)
                    }
                }
                let mut sb = StackBuf::new();
                let _ = write!(&mut sb, "{}", FloatFmt(x));
                let s = sb.as_str();
                if !self.try_charge(s.len()) {
                    return self.step_limit_result(span);
                }
                let id = self.pool.alloc_str(s, span)?;
                Ok(RVal::Obj(id))
            }
            RVal::Bool(b) => {
                let s = if b { "true" } else { "false" };
                if !self.try_charge(s.len()) {
                    return self.step_limit_result(span);
                }
                let id = self.pool.alloc_str(s, span)?;
                Ok(RVal::Obj(id))
            }
            RVal::Char(c) => {
                let mut tmp = [0u8; 4];
                let s = c.encode_utf8(&mut tmp);
                if !self.try_charge(s.len()) {
                    return self.step_limit_result(span);
                }
                let id = self.pool.alloc_str(s, span)?;
                Ok(RVal::Obj(id))
            }
            RVal::Obj(id) => match *self.pool.get(id) {
                Obj::Str(os) => {
                    if !self.try_charge(os.len()) {
                        return self.step_limit_result(span);
                    }
                    self.pool.retain_val(RVal::Obj(id));
                    Ok(RVal::Obj(id))
                }
                Obj::Ident(os) => {
                    if !self.try_charge(os.len()) {
                        return self.step_limit_result(span);
                    }
                    let str_id = self.pool.alloc_str_from_obj_str(os, span)?;
                    Ok(RVal::Obj(str_id))
                }
                _ => {
                    let tname = v.type_name(self.pool);
                    Err(self.err_runtime_fmt(
                        "fn.convert",
                        span,
                        format_args!(
                            "'to_text' expects i64, f64, bool, char, text, or ident, got {tname}"
                        ),
                    ))
                }
            },
            other => {
                let tname = other.type_name(self.pool);
                Err(self.err_runtime_fmt(
                    "fn.convert",
                    span,
                    format_args!(
                        "'to_text' expects i64, f64, bool, char, text, or ident, got {tname}"
                    ),
                ))
            }
        }
    }

    fn eval_text_concat(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let mut total_bytes = 0usize;
        for &arg in args {
            let os = self.expect_text_str(arg, "fn.text", "concat", span)?;
            let Some(next) = total_bytes.checked_add(os.len()) else {
                return Err(self.pool.core.err_oom(span));
            };
            if next > u32::MAX as usize {
                return Err(self.pool.core.err_oom(span));
            }
            total_bytes = next;
        }
        let Some(cost) = args.len().checked_add(total_bytes) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        if total_bytes == 0 {
            let id = self.pool.alloc_str("", span)?;
            return Ok(RVal::Obj(id));
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut buf: RawVec<u8> = RawVec::new();
        for &arg in args {
            let RVal::Obj(id) = arg else { unreachable!() };
            let Obj::Str(os) = *self.pool.get(id) else {
                unreachable!()
            };
            if buf
                .extend_from_slice_work(
                    &mut self.pool.work,
                    &mut self.pool.core,
                    os.as_str().as_bytes(),
                )
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(span));
            }
        }
        // SAFETY: 各入力 `Obj::Str` は有効な UTF-8。
        let res = {
            let s = unsafe { std::str::from_utf8_unchecked(buf.as_slice()) };
            self.pool.alloc_str(s, span)
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(RVal::Obj(res?))
    }

    fn eval_text_join(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [list_val, sep_val] = args else {
            return Err(self.err_runtime("fn.text", span, "'join' takes 2 arguments"));
        };
        let sep = self.expect_text_str(*sep_val, "fn.text", "join", span)?;
        let sep_len = sep.len();

        let mut elem_count = 0usize;
        let mut elem_bytes = 0usize;
        let mut cur = *list_val;
        loop {
            match cur {
                RVal::EmptyList => break,
                RVal::Obj(id) => match *self.pool.get(id) {
                    Obj::Cons { head, tail, .. } => {
                        let os = self.expect_text_str(head, "fn.text", "join", span)?;
                        elem_count += 1;
                        let Some(next) = elem_bytes.checked_add(os.len()) else {
                            return Err(self.pool.core.err_oom(span));
                        };
                        if next > u32::MAX as usize {
                            return Err(self.pool.core.err_oom(span));
                        }
                        elem_bytes = next;
                        cur = tail;
                    }
                    _ => {
                        let tname = list_val.type_name(self.pool);
                        return Err(self.err_runtime_fmt(
                            "fn.text",
                            span,
                            format_args!("'join' expects list of text, got {tname}"),
                        ));
                    }
                },
                _ => {
                    let tname = list_val.type_name(self.pool);
                    return Err(self.err_runtime_fmt(
                        "fn.text",
                        span,
                        format_args!("'join' expects list of text, got {tname}"),
                    ));
                }
            }
        }

        let total_bytes = if elem_count <= 1 {
            elem_bytes
        } else {
            let Some(sep_total) = (elem_count - 1).checked_mul(sep_len) else {
                return Err(self.pool.core.err_oom(span));
            };
            let Some(total) = elem_bytes.checked_add(sep_total) else {
                return Err(self.pool.core.err_oom(span));
            };
            if total > u32::MAX as usize {
                return Err(self.pool.core.err_oom(span));
            }
            total
        };

        let Some(cost) = elem_count.checked_add(total_bytes) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        if total_bytes == 0 {
            let id = self.pool.alloc_str("", span)?;
            return Ok(RVal::Obj(id));
        }

        let mark = self.pool.work.mark(&self.pool.core);
        let mut buf: RawVec<u8> = RawVec::new();
        let sep_bytes = sep.as_str().as_bytes();
        let mut first = true;
        let mut cur = *list_val;
        while let RVal::Obj(id) = cur {
            let Obj::Cons { head, tail, .. } = *self.pool.get(id) else {
                unreachable!()
            };
            if !first
                && !sep_bytes.is_empty()
                && buf
                    .extend_from_slice_work(&mut self.pool.work, &mut self.pool.core, sep_bytes)
                    .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(span));
            }
            first = false;
            let RVal::Obj(hid) = head else { unreachable!() };
            let Obj::Str(os) = *self.pool.get(hid) else {
                unreachable!()
            };
            if buf
                .extend_from_slice_work(
                    &mut self.pool.work,
                    &mut self.pool.core,
                    os.as_str().as_bytes(),
                )
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(span));
            }
            cur = tail;
        }
        // SAFETY: 各入力 `Obj::Str` は有効な UTF-8。
        let res = {
            let s = unsafe { std::str::from_utf8_unchecked(buf.as_slice()) };
            self.pool.alloc_str(s, span)
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(RVal::Obj(res?))
    }

    fn eval_text_split(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [s_val, sep_val] = args else {
            return Err(self.err_runtime("fn.text", span, "'split' takes 2 arguments"));
        };
        let s_os = self.expect_text_str(*s_val, "fn.text", "split", span)?;
        let sep_os = self.expect_text_str(*sep_val, "fn.text", "split", span)?;
        let s_bytes = s_os.as_str().as_bytes();
        let sep_bytes = sep_os.as_str().as_bytes();

        if sep_bytes.is_empty() {
            return Err(self.err_runtime("fn.text", span, "'split' separator must not be empty"));
        }

        // 既知の費用 `n + m` を検索前に計上
        let Some(pre_cost) = s_bytes.len().checked_add(sep_bytes.len()) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(pre_cost) {
            return self.step_limit_result(span);
        }

        let mark = self.pool.work.mark(&self.pool.core);
        let mut ranges: RawVec<(usize, usize)> = RawVec::new();
        let searcher = TwoWaySearcher::new(sep_bytes);
        let mut pos = 0usize;
        let mut out_bytes = 0usize;
        while let Some(rel) = searcher.find(&s_bytes[pos..]) {
            let match_start = pos + rel;
            out_bytes += rel;
            if ranges
                .push_work(&mut self.pool.work, &mut self.pool.core, (pos, match_start))
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(span));
            }
            pos = match_start + sep_bytes.len();
        }
        out_bytes += s_bytes.len() - pos;
        if ranges
            .push_work(
                &mut self.pool.work,
                &mut self.pool.core,
                (pos, s_bytes.len()),
            )
            .is_none()
        {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return Err(self.pool.core.err_oom(span));
        }

        let k = ranges.len();
        // 走査で確定した出力分の費用 `出力全体のバイト数 + k` を確保・生成前に計上
        let Some(post_cost) = out_bytes.checked_add(k) else {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return self.step_limit_result(span);
        };
        if !self.try_charge(post_cost) {
            self.pool.work.rewind(&mut self.pool.core, mark);
            return self.step_limit_result(span);
        }

        // 末尾から連結リストを構築（途中 OOM 時は構築済み部分を確実に解放）
        let s_str = s_os.as_str();
        let mut list = RVal::EmptyList;
        for (i, &(start, end)) in ranges.as_slice().iter().rev().enumerate() {
            let part = &s_str[start..end];
            let part_id = match self.pool.alloc_str(part, span) {
                Ok(id) => id,
                Err(e) => {
                    self.pool.release_val(list);
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(e);
                }
            };
            match self.pool.alloc_obj(
                Obj::Cons {
                    head: RVal::Obj(part_id),
                    tail: list,
                    len: i + 1,
                },
                span,
            ) {
                Ok(cid) => list = RVal::Obj(cid),
                Err(e) => {
                    self.pool.release_val(RVal::Obj(part_id));
                    self.pool.release_val(list);
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    return Err(e);
                }
            }
        }
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(list)
    }

    fn eval_text_trim(
        &mut self,
        args: &[RVal],
        span: Span,
        trim_start: bool,
        trim_end: bool,
        fn_name: &'static str,
    ) -> Result<RVal, ErrRecorded> {
        let [s_val] = args else {
            return Err(self.err_runtime_fmt(
                "fn.text",
                span,
                format_args!("'{fn_name}' takes 1 argument"),
            ));
        };
        let os = self.expect_text_str(*s_val, "fn.text", fn_name, span)?;
        let bytes = os.as_str().as_bytes();
        let mut start = 0usize;
        let mut end = bytes.len();
        if trim_start {
            while start < end && is_rin_whitespace(bytes[start]) {
                start += 1;
            }
        }
        if trim_end {
            while end > start && is_rin_whitespace(bytes[end - 1]) {
                end -= 1;
            }
        }
        let out_len = end - start;
        let Some(cost) = bytes.len().checked_add(out_len) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        let trimmed = &os.as_str()[start..end];
        let id = self.pool.alloc_str(trimmed, span)?;
        Ok(RVal::Obj(id))
    }

    fn eval_text_includes(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [s_val, needle_val] = args else {
            return Err(self.err_runtime("fn.text", span, "'includes' takes 2 arguments"));
        };
        let s_os = self.expect_text_str(*s_val, "fn.text", "includes", span)?;
        let needle_os = self.expect_text_str(*needle_val, "fn.text", "includes", span)?;
        let s_bytes = s_os.as_str().as_bytes();
        let needle_bytes = needle_os.as_str().as_bytes();
        let Some(cost) = s_bytes.len().checked_add(needle_bytes.len()) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        if needle_bytes.is_empty() {
            return Ok(RVal::Bool(true));
        }
        let found = TwoWaySearcher::new(needle_bytes).find(s_bytes).is_some();
        Ok(RVal::Bool(found))
    }

    fn eval_text_starts_ends(
        &mut self,
        args: &[RVal],
        span: Span,
        starts: bool,
    ) -> Result<RVal, ErrRecorded> {
        let fn_name = if starts { "starts_with" } else { "ends_with" };
        let [s_val, pat_val] = args else {
            return Err(self.err_runtime_fmt(
                "fn.text",
                span,
                format_args!("'{fn_name}' takes 2 arguments"),
            ));
        };
        let s_os = self.expect_text_str(*s_val, "fn.text", fn_name, span)?;
        let pat_os = self.expect_text_str(*pat_val, "fn.text", fn_name, span)?;
        let cost = s_os.len().min(pat_os.len());
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        let matched = if starts {
            s_os.as_str().starts_with(pat_os.as_str())
        } else {
            s_os.as_str().ends_with(pat_os.as_str())
        };
        Ok(RVal::Bool(matched))
    }

    fn eval_text_ascii_case(
        &mut self,
        args: &[RVal],
        span: Span,
        upper: bool,
    ) -> Result<RVal, ErrRecorded> {
        let fn_name = if upper { "ascii_upper" } else { "ascii_lower" };
        let [s_val] = args else {
            return Err(self.err_runtime_fmt(
                "fn.text",
                span,
                format_args!("'{fn_name}' takes 1 argument"),
            ));
        };
        let os = self.expect_text_str(*s_val, "fn.text", fn_name, span)?;
        let bytes = os.as_str().as_bytes();
        let Some(cost) = bytes.len().checked_add(bytes.len()) else {
            return self.step_limit_result(span);
        };
        if !self.try_charge(cost) {
            return self.step_limit_result(span);
        }
        if bytes.is_empty() {
            let id = self.pool.alloc_str("", span)?;
            return Ok(RVal::Obj(id));
        }
        let mark = self.pool.work.mark(&self.pool.core);
        let mut buf: RawVec<u8> = RawVec::new();
        for &b in bytes {
            let mapped = if upper {
                b.to_ascii_uppercase()
            } else {
                b.to_ascii_lowercase()
            };
            if buf
                .push_work(&mut self.pool.work, &mut self.pool.core, mapped)
                .is_none()
            {
                self.pool.work.rewind(&mut self.pool.core, mark);
                return Err(self.pool.core.err_oom(span));
            }
        }
        // SAFETY: ASCII 英字の大小文字変換のみを行っており UTF-8 妥当性を保つ。
        let res = {
            let s = unsafe { std::str::from_utf8_unchecked(buf.as_slice()) };
            self.pool.alloc_str(s, span)
        };
        self.pool.work.rewind(&mut self.pool.core, mark);
        Ok(RVal::Obj(res?))
    }

    fn eval_text_parse_i64(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [s_val] = args else {
            return Err(self.err_runtime("fn.text", span, "'parse_i64' takes 1 argument"));
        };
        let os = self.expect_text_str(*s_val, "fn.text", "parse_i64", span)?;
        if !self.try_charge(os.len()) {
            return self.step_limit_result(span);
        }
        let Some(n) = parse_i64_strict(os.as_str()) else {
            return Ok(RVal::None);
        };
        let some_id = self.pool.alloc_obj(Obj::Some(RVal::Int(n)), span)?;
        Ok(RVal::Obj(some_id))
    }

    fn eval_text_parse_f64(&mut self, args: &[RVal], span: Span) -> Result<RVal, ErrRecorded> {
        let [s_val] = args else {
            return Err(self.err_runtime("fn.text", span, "'parse_f64' takes 1 argument"));
        };
        let os = self.expect_text_str(*s_val, "fn.text", "parse_f64", span)?;
        let s = os.as_str();
        if !self.try_charge(s.len()) {
            return self.step_limit_result(span);
        }
        let parsed = match s {
            "inf" => Some(f64::INFINITY),
            "-inf" => Some(f64::NEG_INFINITY),
            "nan" | "-nan" => Some(f64::NAN),
            _ => {
                let Some(has_underscore) = validate_f64_syntax(s.as_bytes()) else {
                    return Ok(RVal::None);
                };
                let x = if !has_underscore {
                    match s.parse::<f64>() {
                        Ok(v) if v.is_finite() => v,
                        _ => return Ok(RVal::None),
                    }
                } else {
                    let mark = self.pool.work.mark(&self.pool.core);
                    let mut buf: RawVec<u8> = RawVec::new();
                    for &b in s.as_bytes() {
                        if b != b'_'
                            && buf
                                .push_work(&mut self.pool.work, &mut self.pool.core, b)
                                .is_none()
                        {
                            self.pool.work.rewind(&mut self.pool.core, mark);
                            return Err(self.pool.core.err_oom(span));
                        }
                    }
                    // SAFETY: ASCII 数値文字のみを格納。
                    let clean = unsafe { std::str::from_utf8_unchecked(buf.as_slice()) };
                    let val = clean.parse::<f64>();
                    self.pool.work.rewind(&mut self.pool.core, mark);
                    match val {
                        Ok(v) if v.is_finite() => v,
                        _ => return Ok(RVal::None),
                    }
                };
                Some(x)
            }
        };
        let Some(x) = parsed else {
            return Ok(RVal::None);
        };
        let some_id = self.pool.alloc_obj(Obj::Some(RVal::Float(x)), span)?;
        Ok(RVal::Obj(some_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_way_searcher_matches_std_find_on_tricky_patterns() {
        let haystacks = [
            "",
            "a",
            "aa",
            "aaa",
            "aaaa",
            "ababa",
            "abababa",
            "aabaaabaaab",
            "mississippi",
            "abc\0def\0abc",
            "あいうえおあいう",
            "aaaaaaaaaab",
        ];
        let needles = [
            "", "a", "aa", "aaa", "ab", "aba", "ababa", "aabaaab", "issi", "issip", "\0def",
            "いう", "aaaaab", "xyz",
        ];
        for h in haystacks {
            for n in needles {
                let s = TwoWaySearcher::new(n.as_bytes());
                assert_eq!(s.find(h.as_bytes()), h.find(n), "h={h:?}, n={n:?}");
            }
        }
    }
}
