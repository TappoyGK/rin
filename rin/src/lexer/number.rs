//! 整数リテラル（`[src.int]`：10・2・8・16 進）および浮動小数点リテラル（`[src.float]`）の共通字句解析。

use crate::error::Span;
use crate::mem::{AllocCore, RawVec, WorkArena};

use super::{Lexer, is_ident_continue};

pub(super) enum NumToken {
    Int(i64),
    Float(f64),
}

pub(super) enum NumLexErr {
    Int(&'static str),
    Float(&'static str),
    Oom,
}

enum FloatSpill {
    Stack {
        buf: [u8; 128],
        len: usize,
    },
    Work(RawVec<u8>),
    #[cfg(feature = "std-value")]
    Std(Vec<u8>),
}

impl FloatSpill {
    fn new() -> Self {
        Self::Stack {
            buf: [0; 128],
            len: 0,
        }
    }

    fn push(
        &mut self,
        b: u8,
        work_ctx: &mut Option<(&mut WorkArena, &mut AllocCore<'_>)>,
    ) -> Result<(), NumLexErr> {
        match self {
            Self::Stack { buf, len } => {
                if *len < buf.len() {
                    buf[*len] = b;
                    *len += 1;
                    return Ok(());
                }
                if let Some((work, core)) = work_ctx.as_mut() {
                    let mut rv = RawVec::new();
                    if rv
                        .extend_from_slice_work(work, core, &buf[..*len])
                        .is_none()
                        || rv.push_work(work, core, b).is_none()
                    {
                        return Err(NumLexErr::Oom);
                    }
                    *self = Self::Work(rv);
                    Ok(())
                } else {
                    #[cfg(feature = "std-value")]
                    {
                        let mut v = Vec::with_capacity(256);
                        v.extend_from_slice(&buf[..*len]);
                        v.push(b);
                        *self = Self::Std(v);
                        Ok(())
                    }
                    #[cfg(not(feature = "std-value"))]
                    {
                        Err(NumLexErr::Oom)
                    }
                }
            }
            Self::Work(rv) => {
                let Some((work, core)) = work_ctx.as_mut() else {
                    unreachable!();
                };
                if rv.push_work(work, core, b).is_none() {
                    return Err(NumLexErr::Oom);
                }
                Ok(())
            }
            #[cfg(feature = "std-value")]
            Self::Std(v) => {
                v.push(b);
                Ok(())
            }
        }
    }

    fn as_str(&self) -> &str {
        let bytes = match self {
            Self::Stack { buf, len } => &buf[..*len],
            Self::Work(rv) => rv.as_slice(),
            #[cfg(feature = "std-value")]
            Self::Std(v) => v.as_slice(),
        };
        // SAFETY: ASCII の数値リテラル文字のみを格納する。
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }
}

#[inline]
fn radix_digit_val(b: u8, radix: u64) -> Option<u64> {
    let v = match b {
        b'0'..=b'9' => (b - b'0') as u64,
        b'a'..=b'f' => (b - b'a' + 10) as u64,
        b'A'..=b'F' => (b - b'A' + 10) as u64,
        _ => return None,
    };
    if v < radix { Some(v) } else { None }
}

impl Lexer<'_> {
    pub(super) fn lex_number_common(
        &mut self,
        _span: Span,
        neg: bool,
        mut work_ctx: Option<(&mut WorkArena, &mut AllocCore<'_>)>,
    ) -> Result<NumToken, NumLexErr> {
        // 2進 (0b) / 8進 (0o) / 16進 (0x) 整数リテラル（小文字接頭辞のみ、先頭 `-` 可）
        if self.peek() == Some(b'0')
            && let Some(prefix) = self.peek_at(1)
            && matches!(prefix, b'b' | b'o' | b'x')
        {
            let radix = match prefix {
                b'b' => 2u64,
                b'o' => 8u64,
                b'x' => 16u64,
                _ => unreachable!(),
            };
            self.bump(); // '0'
            self.bump(); // 'b' | 'o' | 'x'
            return self.lex_radix_int(neg, radix);
        }

        // 10進整数部を読み取りつつ、`_` の正当性と `u64` 値・float 用バッファの両方を更新する
        let mut fbuf = FloatSpill::new();
        if neg {
            fbuf.push(b'-', &mut work_ctx)?;
        }
        let mut val: u64 = 0;
        let mut int_overflow = false;
        let mut int_bad_underscore = false;
        let mut prev_underscore = false;

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                prev_underscore = false;
                let d = (b - b'0') as u64;
                if let Some(next) = val.checked_mul(10).and_then(|v| v.checked_add(d)) {
                    val = next;
                } else {
                    int_overflow = true;
                }
                fbuf.push(b, &mut work_ctx)?;
                self.bump();
            } else if b == b'_' {
                if prev_underscore {
                    int_bad_underscore = true;
                }
                prev_underscore = true;
                self.bump();
            } else {
                break;
            }
        }

        // 小数点 `.` が続く場合は浮動小数点リテラル（`[src.float]`）
        if self.peek() == Some(b'.') {
            if int_bad_underscore || prev_underscore {
                return Err(NumLexErr::Float("invalid '_' in float literal"));
            }
            self.bump(); // '.'
            fbuf.push(b'.', &mut work_ctx)?;

            // 小数点直後は 1 桁以上の 10 進数字が必須（`1.`・`1._5`・`1.e3` 等はエラー）
            match self.peek() {
                Some(b) if b.is_ascii_digit() => {}
                Some(b'_') => {
                    return Err(NumLexErr::Float("invalid '_' after '.' in float literal"));
                }
                _ => {
                    return Err(NumLexErr::Float("float literal must have digits after '.'"));
                }
            }
            prev_underscore = false;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    prev_underscore = false;
                    fbuf.push(b, &mut work_ctx)?;
                    self.bump();
                } else if b == b'_' {
                    if prev_underscore {
                        return Err(NumLexErr::Float("consecutive '_' in float literal"));
                    }
                    prev_underscore = true;
                    self.bump();
                } else {
                    break;
                }
            }
            if prev_underscore {
                return Err(NumLexErr::Float("trailing '_' in float literal"));
            }

            // 指数部（小文字 `e` のみ）
            if self.peek() == Some(b'e') {
                self.bump(); // 'e'
                fbuf.push(b'e', &mut work_ctx)?;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    fbuf.push(self.bump().unwrap(), &mut work_ctx)?;
                }
                match self.peek() {
                    Some(b) if b.is_ascii_digit() => {}
                    Some(b'_') => {
                        return Err(NumLexErr::Float("invalid '_' in float exponent"));
                    }
                    _ => {
                        return Err(NumLexErr::Float("invalid float exponent"));
                    }
                }
                prev_underscore = false;
                while let Some(b) = self.peek() {
                    if b.is_ascii_digit() {
                        prev_underscore = false;
                        fbuf.push(b, &mut work_ctx)?;
                        self.bump();
                    } else if b == b'_' {
                        if prev_underscore {
                            return Err(NumLexErr::Float("consecutive '_' in float exponent"));
                        }
                        prev_underscore = true;
                        self.bump();
                    } else {
                        break;
                    }
                }
                if prev_underscore {
                    return Err(NumLexErr::Float("trailing '_' in float exponent"));
                }
            }

            // 浮動小数点リテラル直後に識別子構成文字や `.` が続く場合は分割せず字句エラー
            if self
                .peek()
                .is_some_and(|b| is_ident_continue(b) || b == b'.')
            {
                return Err(NumLexErr::Float("invalid character after float literal"));
            }

            let Ok(x) = fbuf.as_str().parse::<f64>() else {
                return Err(NumLexErr::Float("invalid float literal"));
            };
            if !x.is_finite() {
                return Err(NumLexErr::Float("float literal out of f64 range"));
            }
            return Ok(NumToken::Float(x));
        }

        // 整数リテラル（`.` なし）
        if int_bad_underscore || prev_underscore {
            return Err(NumLexErr::Int("invalid '_' in integer literal"));
        }

        // 小数点なしで指数記号 `e` / `E` が続く場合は `[src.float]`、その他識別子文字は `[src.int]`
        if let Some(next) = self.peek()
            && is_ident_continue(next)
        {
            if next == b'e'
                || (next == b'E'
                    && self
                        .peek_at(1)
                        .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-')))
            {
                return Err(NumLexErr::Float(
                    "floating-point exponent requires a decimal point",
                ));
            }
            return Err(NumLexErr::Int("invalid character after integer literal"));
        }

        finish_i64(val, int_overflow, neg).map(NumToken::Int)
    }

    fn lex_radix_int(&mut self, neg: bool, radix: u64) -> Result<NumToken, NumLexErr> {
        // 接頭辞直後はその基数の数字 1 桁以上が必須（`0x`・`0x_1`・`0b2` 等はエラー）
        let Some(first) = self.peek() else {
            return Err(NumLexErr::Int("invalid integer literal"));
        };
        if first == b'_' {
            return Err(NumLexErr::Int(
                "invalid '_' after radix prefix in integer literal",
            ));
        }
        if radix_digit_val(first, radix).is_none() {
            return Err(NumLexErr::Int("invalid digit in integer literal"));
        }

        let mut val: u64 = 0;
        let mut overflow = false;
        let mut prev_underscore = false;

        while let Some(b) = self.peek() {
            if let Some(d) = radix_digit_val(b, radix) {
                prev_underscore = false;
                if let Some(next) = val.checked_mul(radix).and_then(|v| v.checked_add(d)) {
                    val = next;
                } else {
                    overflow = true;
                }
                self.bump();
            } else if b == b'_' {
                if prev_underscore {
                    return Err(NumLexErr::Int("consecutive '_' in integer literal"));
                }
                prev_underscore = true;
                self.bump();
            } else if is_ident_continue(b) || b == b'.' {
                return Err(NumLexErr::Int("invalid character after integer literal"));
            } else {
                break;
            }
        }

        if prev_underscore {
            return Err(NumLexErr::Int("trailing '_' in integer literal"));
        }

        finish_i64(val, overflow, neg).map(NumToken::Int)
    }
}

#[inline]
fn finish_i64(val: u64, overflow: bool, neg: bool) -> Result<i64, NumLexErr> {
    if overflow {
        return Err(NumLexErr::Int("integer literal out of i64 range"));
    }
    if neg {
        if val <= i64::MIN.unsigned_abs() {
            Ok(val.wrapping_neg() as i64)
        } else {
            Err(NumLexErr::Int("integer literal out of i64 range"))
        }
    } else if val <= i64::MAX as u64 {
        Ok(val as i64)
    } else {
        Err(NumLexErr::Int("integer literal out of i64 range"))
    }
}
