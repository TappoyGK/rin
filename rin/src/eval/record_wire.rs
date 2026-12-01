//! `EnvState` と記録フック（`RecordHook` / C FFI）の接続ヘルパー。

use super::*;
use crate::record::{
    EvalEventRef, EvalOpKindRef, OutputMode, RecordHook, RecordMetaRef, RecordTarget,
    RecordValueRef, ResourceReplay, RinRecorderCallbacks, SetupEventRef, SetupOpKindRef,
    UnverifiedReason,
};

impl<'a> Builder<'a> {
    /// 実行記録フックを設定する（`None` で解除）。
    ///
    /// 最初の操作（`bind`・`load_module`・`load_modules`・`eval`・`resolve_type` 等）より前に
    /// 呼び出す必要がある。設定したフックは [`Self::freeze`] / [`Self::into_machine`] で [`Machine`] へ引き継がれる。
    pub fn set_recorder(
        &mut self,
        hook: Option<&'a mut dyn RecordHook>,
    ) -> Result<(), ErrorRef<'_>> {
        if self.inner.has_started {
            self.inner.pool.core.err_str(
                "host.value",
                ErrorKind::Runtime,
                Span::default(),
                "recorder must be set before the first operation",
            );
            return Err(self.inner.pool.core.error.as_ref());
        }
        self.inner.recorder = hook.map(RecordTarget::Rust);
        if let Some(mut rec) = self.inner.recorder.take() {
            rec.on_env_init(&self.inner.config, env!("CARGO_PKG_VERSION"));
            self.inner.recorder = Some(rec);
        }
        Ok(())
    }

    /// C FFI 用の記録フックを設定する（`None` で解除）。
    pub(crate) fn set_c_recorder(
        &mut self,
        callbacks: Option<RinRecorderCallbacks>,
    ) -> Result<(), ErrorRef<'_>> {
        if self.inner.has_started {
            self.inner.pool.core.err_str(
                "host.value",
                ErrorKind::Runtime,
                Span::default(),
                "recorder must be set before the first operation",
            );
            return Err(self.inner.pool.core.error.as_ref());
        }
        self.inner.recorder = callbacks.map(RecordTarget::C);
        if let Some(mut rec) = self.inner.recorder.take() {
            rec.on_env_init(&self.inner.config, env!("CARGO_PKG_VERSION"));
            self.inner.recorder = Some(rec);
        }
        Ok(())
    }
}

impl<'a> EnvState<'a> {
    #[inline]
    pub(super) fn output_mode(&self) -> OutputMode {
        if self.io.sink.is_some() {
            OutputMode::Sink
        } else {
            OutputMode::Buffer
        }
    }

    #[inline]
    pub(super) fn eval_resource_replay(&self, is_owned_path: bool) -> ResourceReplay {
        if !self.setup_resource_verified {
            ResourceReplay::Unverified(UnverifiedReason::SetupNotVerified)
        } else if self.live_host_handles > 0 {
            ResourceReplay::Unverified(UnverifiedReason::LiveHostHandles)
        } else if !is_owned_path {
            ResourceReplay::Unverified(UnverifiedReason::NonOwnedPath)
        } else {
            ResourceReplay::Verified
        }
    }

    /// 凍結前の準備操作の開始時に呼び、`start_live_bytes` と `resource_replay` を確定する。
    #[inline]
    pub(super) fn begin_setup_op(&mut self, is_owned_path: bool) -> (usize, ResourceReplay) {
        self.has_started = true;
        self.last_op_prev_output_buffered = self.io.has_output_buffer();
        let start_live_bytes = self.pool.live_bytes();
        let replay = self.eval_resource_replay(is_owned_path);
        if replay != ResourceReplay::Verified {
            self.setup_resource_verified = false;
        }
        if let Some(rec) = self.recorder.as_mut() {
            rec.on_op_start(false);
        }
        (start_live_bytes, replay)
    }

    /// 凍結後の評価操作の開始時に呼び、`start_live_bytes` と `resource_replay` を確定する。
    #[inline]
    pub(super) fn begin_frozen_op(&mut self, is_owned_path: bool) -> (usize, ResourceReplay) {
        self.last_op_prev_output_buffered = self.io.has_output_buffer();
        let start_live_bytes = self.pool.live_bytes();
        let replay = self.eval_resource_replay(is_owned_path);
        if let Some(rec) = self.recorder.as_mut() {
            rec.on_op_start(true);
        }
        (start_live_bytes, replay)
    }

    pub(super) fn current_stdin_str(&self) -> &str {
        match self.io.stdin {
            None => "",
            Some(id) => match self.pool.get(id) {
                Obj::Str(os) => os.as_str(),
                _ => "",
            },
        }
    }

    pub(super) fn current_buffer_output(&self) -> &str {
        self.io
            .output_str(self.permissions.is_enabled(Permission::Io))
    }

    /// 準備操作の完了イベントを記録フックへ通知する（`&self` で呼べるためプール借用と衝突しない）。
    pub(super) fn notify_setup_op<'b>(
        &'b self,
        rec: &mut RecordTarget<'_>,
        start_live_bytes: usize,
        resource_replay: ResourceReplay,
        kind: SetupOpKindRef<'b>,
        result: Result<RecordValueRef<'b>, ErrorRef<'b>>,
        include_output: bool,
    ) {
        let meta = RecordMetaRef {
            math_fma: self.math_fma,
            stdin: self.current_stdin_str(),
            io_args: ValueRef::new(self.io.args, &self.pool),
            output_mode: self.output_mode(),
            prev_output_buffered: self.last_op_prev_output_buffered,
            start_live_bytes,
            resource_replay,
        };
        let output = if include_output {
            self.current_buffer_output()
        } else {
            ""
        };
        let event = SetupEventRef {
            kind,
            meta,
            result,
            output,
        };
        rec.on_setup_op(&event);
    }

    /// 凍結後の評価完了イベントを記録フックへ通知する（`&self` で呼べるためプール借用と衝突しない）。
    pub(super) fn notify_eval_record<'b>(
        &'b self,
        rec: &mut RecordTarget<'_>,
        start_live_bytes: usize,
        resource_replay: ResourceReplay,
        kind: EvalOpKindRef<'b>,
        result: Result<RecordValueRef<'b>, ErrorRef<'b>>,
    ) {
        let meta = RecordMetaRef {
            math_fma: self.math_fma,
            stdin: self.current_stdin_str(),
            io_args: ValueRef::new(self.io.args, &self.pool),
            output_mode: self.output_mode(),
            prev_output_buffered: self.last_op_prev_output_buffered,
            start_live_bytes,
            resource_replay,
        };
        let output = self.current_buffer_output();
        let event = EvalEventRef {
            kind,
            meta,
            result,
            output,
        };
        rec.on_eval_record(&event);
    }

    pub(super) fn record_type_for_handle(
        &self,
        ty: crate::TypeHandle,
    ) -> crate::record::RecordTypeRef<'_> {
        if self.type_env.is_valid_handle(ty) {
            crate::record::RecordTypeRef::Resolved(crate::TypeRef::new(&self.type_env, ty.id))
        } else {
            crate::record::RecordTypeRef::InvalidHandle
        }
    }
}
