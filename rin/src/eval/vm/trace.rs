use super::*;
use crate::error::FrameInput;

impl Runner<'_, '_> {
    #[allow(clippy::too_many_arguments)]
    fn push_frame_into(
        modules: &crate::eval::ModuleTable,
        active_module: Option<u32>,
        err: &mut crate::error::ErrorStore,
        entry: &FrameSource<'_>,
        tail_source: Option<&FrameSource<'_>>,
        tail_calls: usize,
        origin: Option<CallOrigin>,
        caller_module_id: Option<u32>,
    ) {
        let active_mod = match tail_source.unwrap_or(entry) {
            FrameSource::Proto(tp) => tp.module,
            FrameSource::Top(_) => active_module,
        };
        err.resolve_module(active_mod.map(|id| modules.name(id)));
        let (Some(orig), FrameSource::Proto(proto)) = (origin, entry) else {
            return;
        };
        let module = proto.module.map(|id| modules.name(id));
        let caller_module = caller_module_id.map(|id| modules.name(id));
        let (tail_target_module, tail_target_name) = if tail_calls > 0
            && let Some(FrameSource::Proto(tp)) = tail_source
        {
            (
                tp.module.map(|id| modules.name(id)),
                tp.name.as_ref().map(|s| s.as_str()),
            )
        } else {
            (None, None)
        };
        let (at, from_host, via_builtin) = match orig {
            CallOrigin::Rin(s) => (s, false, None),
            CallOrigin::Host => (Span::default(), true, None),
            CallOrigin::Builtin { id, at } => (at, false, Some(id.name())),
        };
        err.push_frame(FrameInput {
            module,
            name: proto.name.as_ref().map(|s| s.as_str()),
            caller_module,
            at,
            tail_calls,
            tail_target_module,
            tail_target_name,
            repeat_count: 1,
            from_host,
            via_builtin,
        });
    }

    #[cold]
    #[inline(never)]
    pub(super) fn record_unwind_frame(
        &mut self,
        entry: &FrameSource<'_>,
        tail_source: Option<&FrameSource<'_>>,
        tail_calls: usize,
        origin: Option<CallOrigin>,
        caller_module_id: Option<u32>,
    ) {
        Self::push_frame_into(
            self.modules,
            self.active_module,
            &mut self.pool.core.error,
            entry,
            tail_source,
            tail_calls,
            origin,
            caller_module_id,
        );
    }

    #[cfg(feature = "std-value")]
    #[cold]
    #[inline(never)]
    pub(super) fn capture_test_backtrace(
        &self,
        current_frame: Option<&RinFrame<'_>>,
        frames: &[FrameEntry<'_>],
    ) -> (Option<String>, Vec<crate::StackFrame>, usize) {
        let mut err = crate::error::ErrorStore::new();
        let _ = err.begin_msg("test.assert", ErrorKind::Runtime, Span::default());
        if let Some(frame) = current_frame {
            let entry = frame.entry_source();
            let tail = frame.tail_source();
            Self::push_frame_into(
                self.modules,
                self.active_module,
                &mut err,
                &entry,
                tail.as_ref(),
                frame.tail_calls as usize,
                frame.origin(),
                frame.caller_mod(),
            );
        } else {
            err.resolve_module(self.active_module.map(|id| self.modules.name(id)));
        }
        for entry in frames.iter().rev() {
            if let FrameEntry::Rin(frame) = entry {
                let fentry = frame.entry_source();
                let tail = frame.tail_source();
                Self::push_frame_into(
                    self.modules,
                    self.active_module,
                    &mut err,
                    &fentry,
                    tail.as_ref(),
                    frame.tail_calls as usize,
                    frame.origin(),
                    frame.caller_mod(),
                );
            }
        }
        let owned = err.to_owned_error();
        (
            owned.module().map(str::to_owned),
            owned.backtrace().to_vec(),
            owned.omitted_frames(),
        )
    }
}
