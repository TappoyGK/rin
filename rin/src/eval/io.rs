//! `rin:io` の入出力状態（`stdin`・`args`・出力バッファ・`OutputSink`）を管理する。

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::error::{ErrRecorded, Span};
use crate::mem::ObjBlock;
use crate::pool::{Obj, ObjId, Pool, RVal};

/// `rin:io` の出力先シンク（ゼロヒープ・同期コールバック）。
///
/// 渡されるバイト列は有効な UTF-8 であり、コールバック実行中のみ有効である。
/// コールバック内から同じ評価器への再入や設定変更を行ってはならない。
pub trait OutputSink {
    /// 出力された UTF-8 バイト列を受け取る。
    fn write_output(&mut self, bytes: &[u8]);
}

/// 出力先シンクの内部表現（Rust トレイトまたは C FFI コールバック）。
pub(crate) enum OutputTarget<'a> {
    Rust(&'a mut dyn OutputSink),
    C {
        write: unsafe extern "C" fn(*mut c_void, *const u8, usize),
        user_data: *mut c_void,
    },
}

impl OutputTarget<'_> {
    #[inline]
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self {
            Self::Rust(sink) => sink.write_output(bytes),
            Self::C { write, user_data } => {
                // SAFETY: ホストが登録した有効な C コールバック関数と `user_data`。
                unsafe { write(*user_data, bytes.as_ptr(), bytes.len()) };
            }
        }
    }
}

/// 評価器の `ObjHeap` 上に確保する出力バッファ（`memory_bytes` に計上・ゼロシステムヒープ）。
pub(crate) struct IoBuffer {
    block: ObjBlock,
    len: usize,
}

impl IoBuffer {
    pub(crate) const fn new() -> Self {
        Self {
            block: ObjBlock {
                ptr: NonNull::dangling(),
                actual_size: 0,
            },
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn is_allocated(&self) -> bool {
        self.block.actual_size > 0
    }

    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: `self.len <= self.block.actual_size` かつ有効な初期化済み UTF-8。
            unsafe { std::slice::from_raw_parts(self.block.ptr.as_ptr(), self.len) }
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        // SAFETY: `append_bytes` には有効な UTF-8 文字列のみ書き込む。
        unsafe { std::str::from_utf8_unchecked(self.as_bytes()) }
    }

    pub(crate) fn clear_and_free(&mut self, pool: &mut Pool<'_>) {
        if self.block.actual_size > 0 {
            let block = self.block;
            self.block = ObjBlock {
                ptr: NonNull::dangling(),
                actual_size: 0,
            };
            self.len = 0;
            // SAFETY: `block` はこの `pool.obj_heap` から確保した未解放ブロック。
            unsafe { pool.obj_heap.free(&mut pool.core, block) };
        } else {
            self.len = 0;
        }
    }

    /// 有効な UTF-8 バイト列を追記する。上限超過時は追記前の有効な UTF-8 状態を保つ。
    pub(crate) fn append_str(
        &mut self,
        pool: &mut Pool<'_>,
        s: &str,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(new_len) = self.len.checked_add(bytes.len()) else {
            return Err(pool.core.err_oom(span));
        };
        if new_len > self.block.actual_size {
            let new_cap = new_len
                .max(self.block.actual_size.saturating_mul(2))
                .max(64);
            let Some(new_block) = pool.obj_heap.alloc(&mut pool.core, new_cap, 1) else {
                return Err(pool.core.err_oom(span));
            };
            if self.len > 0 {
                // SAFETY: `new_block` は新しく確保した非重複領域。
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.block.ptr.as_ptr(),
                        new_block.ptr.as_ptr(),
                        self.len,
                    );
                }
            }
            let old = self.block;
            self.block = new_block;
            if old.actual_size > 0 {
                // SAFETY: `old` はこの `pool.obj_heap` から確保した未解放ブロック。
                unsafe { pool.obj_heap.free(&mut pool.core, old) };
            }
        }
        // SAFETY: `self.len + bytes.len() <= self.block.actual_size`。
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.block.ptr.as_ptr().add(self.len),
                bytes.len(),
            );
        }
        self.len = new_len;
        Ok(())
    }
}

/// 評価環境ごとの `rin:io` 状態（`Builder` / `Machine` が保持）。
pub(crate) struct IoState<'a> {
    /// 現在の `io.stdin` 値（`None` は空文字列 `""`）。
    pub(crate) stdin: Option<ObjId>,
    /// 現在の `io.args` 値（`(list text)`、既定は `RVal::EmptyList`）。
    pub(crate) args: RVal,
    /// 最外側評価の出力バッファ（または `test.capture_output` 実行中の内側捕捉バッファ）。
    pub(crate) output: IoBuffer,
    /// ホスト設定の出力先シンク（`None` ならバッファ方式）。
    pub(crate) sink: Option<OutputTarget<'a>>,
    /// `test.capture_output` の入れ子深さ（0 より大きい間は `sink` ではなく `output` へ書く）。
    pub(crate) capture_depth: usize,
}

impl<'a> IoState<'a> {
    pub(crate) const fn new() -> Self {
        Self {
            stdin: None,
            args: RVal::EmptyList,
            output: IoBuffer::new(),
            sink: None,
            capture_depth: 0,
        }
    }

    /// 最外側の評価・呼び出し・モジュール読み込みの開始時に出力バッファを空にする。
    #[inline]
    pub(crate) fn reset_output(&mut self, pool: &mut Pool<'_>) {
        self.output.clear_and_free(pool);
    }

    /// 出力バッファが現在 `ObjHeap` 上に確保されているかを返す。
    #[inline]
    pub(crate) fn has_output_buffer(&self) -> bool {
        self.output.is_allocated()
    }

    /// シンク方式時の記録フック通知付きで有効な UTF-8 文字列を書き出す。
    pub(crate) fn write_str_with_recorder(
        &mut self,
        pool: &mut Pool<'_>,
        s: &str,
        span: Span,
        recorder: Option<&mut crate::record::RecordTarget<'_>>,
    ) -> Result<(), ErrRecorded> {
        if s.is_empty() {
            return Ok(());
        }
        if self.capture_depth > 0 {
            return self.output.append_str(pool, s, span);
        }
        if let Some(sink) = self.sink.as_mut() {
            sink.write(s.as_bytes());
            if let Some(rec) = recorder {
                rec.on_output_chunk(s.as_bytes());
            }
            return Ok(());
        }
        self.output.append_str(pool, s, span)
    }

    /// ホストから `stdin` を設定する。確保失敗時は元の設定を維持する。
    pub(crate) fn set_stdin(
        &mut self,
        pool: &mut Pool<'_>,
        s: &str,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let new_id = if s.is_empty() {
            None
        } else {
            Some(pool.alloc_str(s, span)?)
        };
        if let Some(old) = self.stdin.replace_or_clear(new_id) {
            pool.release(old);
        }
        Ok(())
    }

    /// ホストから `args` を設定する。確保失敗時は元の設定を維持する。
    pub(crate) fn set_args(
        &mut self,
        pool: &mut Pool<'_>,
        args: &[&str],
        span: Span,
    ) -> Result<(), ErrRecorded> {
        self.set_args_rev_iter(pool, args.iter().copied().rev(), span)
    }

    /// 逆順イテレータから `args` をゼロヒープで設定する。確保失敗時は元の設定を維持する。
    pub(crate) fn set_args_rev_iter<'s>(
        &mut self,
        pool: &mut Pool<'_>,
        rev_args: impl Iterator<Item = &'s str>,
        span: Span,
    ) -> Result<(), ErrRecorded> {
        let mut list = RVal::EmptyList;
        for (i, arg) in rev_args.enumerate() {
            let sid = match pool.alloc_str(arg, span) {
                Ok(id) => id,
                Err(e) => {
                    pool.release_val(list);
                    return Err(e);
                }
            };
            match pool.alloc_obj(
                Obj::Cons {
                    head: RVal::Obj(sid),
                    tail: list,
                    len: i + 1,
                },
                span,
            ) {
                Ok(cid) => list = RVal::Obj(cid),
                Err(e) => {
                    pool.release_val(RVal::Obj(sid));
                    pool.release_val(list);
                    return Err(e);
                }
            }
        }
        let old = std::mem::replace(&mut self.args, list);
        pool.release_val(old);
        Ok(())
    }

    /// 出力バッファの借用ビューを返す（`Permission::Io` 無効時やシンク設定時は空）。
    #[inline]
    pub(crate) fn output_str(&self, io_enabled: bool) -> &str {
        if !io_enabled || self.sink.is_some() {
            ""
        } else {
            self.output.as_str()
        }
    }

    /// `EnvState` 破棄時に保持している `Pool` リソースをすべて解放する。
    pub(crate) fn drop_resources(&mut self, pool: &mut Pool<'_>) {
        if let Some(id) = self.stdin.take() {
            pool.release(id);
        }
        let old_args = std::mem::replace(&mut self.args, RVal::EmptyList);
        pool.release_val(old_args);
        self.output.clear_and_free(pool);
    }
}

trait OptionSwapExt<T> {
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> OptionSwapExt<T> for Option<T> {
    #[inline]
    fn replace_or_clear(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}
