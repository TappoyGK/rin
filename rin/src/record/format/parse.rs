//! 専用 S 式データ形式の `Recording` 構造パーサ（Rin 評価なし）。

use crate::error::Limits;
use crate::math::MathFma;
use crate::mem::{MemoryConfig, RegionConfig};
use crate::permissions::{Config, Permission, Permissions};

use super::parse_error_kind;
use super::value_parse::Parser;
use crate::record::hook::{OutputMode, ResourceReplay, UnverifiedReason};
use crate::record::types::{
    EnvHeader, EvalOp, EvalRecord, RecordMeta, RecordParseError, RecordedError, RecordedField,
    RecordedFrame, RecordedModule, RecordedOutcome, Recording, SetupEntry, SetupOp,
};

impl<'a> Parser<'a> {
    fn parse_recording(&mut self) -> Result<Recording, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("rin-recording")?;

        self.expect_byte(b'(')?;
        self.expect_atom("format-version")?;
        let format_version = self.read_u32()?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("rin-version")?;
        let rin_version = self.read_string()?;
        self.expect_byte(b')')?;

        let (config, setup, header_truncated) = self.parse_env()?;

        let mut omitted_records = 0usize;
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            let tag = self.read_atom()?;
            if tag == "omitted-records" {
                omitted_records = self.read_usize()?;
                self.expect_byte(b')')?;
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
            }
        }

        self.expect_byte(b'(')?;
        self.expect_atom("records")?;
        let mut records = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            records.push(self.parse_eval_record()?);
        }

        self.expect_byte(b')')?;
        self.skip_ws();
        if self.peek().is_some() {
            return Err(self.err("unexpected trailing tokens after recording"));
        }

        Ok(Recording {
            header: EnvHeader {
                format_version,
                rin_version,
                config,
                setup,
                header_truncated,
            },
            records,
            omitted_records,
        })
    }

    fn parse_env(&mut self) -> Result<(Config, Vec<SetupEntry>, Option<String>), RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("env")?;
        let config = self.parse_config()?;
        let mut header_truncated = None;
        self.skip_ws();
        if self.peek() == Some(b'(') {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            let tag = self.read_atom()?;
            if tag == "header-truncated" {
                header_truncated = Some(self.read_atom()?.to_owned());
                self.expect_byte(b')')?;
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
            }
        }
        self.expect_byte(b'(')?;
        self.expect_atom("setup")?;
        let mut setup = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            setup.push(self.parse_setup_entry()?);
        }
        self.expect_byte(b')')?;
        Ok((config, setup, header_truncated))
    }

    fn parse_config(&mut self) -> Result<Config, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("config")?;

        self.expect_byte(b'(')?;
        self.expect_atom("limits")?;
        let steps = self.parse_named_usize("steps")?;
        let depth = self.parse_named_usize("depth")?;
        let memory_bytes = self.parse_named_usize("memory-bytes")?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("memory")?;
        let perm = self.parse_region("perm")?;
        let obj = self.parse_region("obj")?;
        let work = self.parse_region("work")?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("permissions")?;
        self.expect_byte(b'(')?;
        let mut permissions = Permissions::none();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            let p = self.read_atom()?;
            match p {
                "io" => permissions = permissions.enable(Permission::Io),
                other => return Err(self.err(format!("unknown permission '{other}'"))),
            }
        }
        self.expect_byte(b')')?;
        self.expect_byte(b')')?;

        Ok(Config {
            limits: Limits {
                steps,
                depth,
                memory_bytes,
            },
            memory: MemoryConfig { perm, obj, work },
            permissions,
        })
    }

    fn parse_named_usize(&mut self, name: &str) -> Result<usize, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let v = self.read_usize()?;
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_named_opt_str(&mut self, name: &str) -> Result<Option<String>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        self.skip_ws();
        let v = if self.peek() == Some(b'"') {
            Some(self.read_string()?)
        } else {
            self.expect_atom("none")?;
            None
        };
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_named_bool(&mut self, name: &str) -> Result<bool, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let v = match self.read_atom()? {
            "true" => true,
            "false" => false,
            other => return Err(self.err(format!("invalid bool '{other}'"))),
        };
        self.expect_byte(b')')?;
        Ok(v)
    }

    fn parse_region(&mut self, name: &str) -> Result<RegionConfig, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom(name)?;
        let initial_block = self.parse_named_usize("initial-block")?;
        let max_block = self.parse_named_usize("max-block")?;
        self.expect_byte(b')')?;
        Ok(RegionConfig {
            initial_block,
            max_block,
        })
    }

    fn parse_module(&mut self) -> Result<RecordedModule, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("module")?;
        self.expect_byte(b'(')?;
        self.expect_atom("name")?;
        let name = self.read_string()?;
        self.expect_byte(b')')?;
        self.expect_byte(b'(')?;
        self.expect_atom("sha256")?;
        let sha256 = self.read_string()?;
        self.expect_byte(b')')?;
        self.skip_ws();
        let source = if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("source")?;
            let f = self.read_str_field()?;
            self.expect_byte(b')')?;
            Some(f)
        } else {
            None
        };
        self.expect_byte(b')')?;
        Ok(RecordedModule {
            name,
            sha256,
            source,
        })
    }

    fn parse_meta(&mut self) -> Result<RecordMeta, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("math-fma")?;
        let math_fma = match self.read_atom()? {
            "strict" => MathFma::Strict,
            "fused" => MathFma::Fused,
            other => return Err(self.err(format!("invalid math-fma '{other}'"))),
        };
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("stdin")?;
        let stdin = self.read_str_field()?;
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("io-args")?;
        self.expect_byte(b'(')?;
        self.skip_ws();
        let io_args = if self.peek() == Some(b')') {
            self.bump();
            RecordedField::Present(Vec::new())
        } else {
            let saved = (self.pos, self.line, self.col);
            if self.src[self.pos..].starts_with("omitted")
                && matches!(self.bytes.get(self.pos + 7), Some(b) if b.is_ascii_whitespace())
            {
                let _ = self.read_atom()?;
                let reason = self.read_atom()?.to_owned();
                self.expect_byte(b')')?;
                RecordedField::Omitted(reason)
            } else {
                self.pos = saved.0;
                self.line = saved.1;
                self.col = saved.2;
                let mut args = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    args.push(self.read_string()?);
                }
                RecordedField::Present(args)
            }
        };
        self.expect_byte(b')')?;

        self.expect_byte(b'(')?;
        self.expect_atom("output-mode")?;
        let output_mode = match self.read_atom()? {
            "buffer" => OutputMode::Buffer,
            "sink" => OutputMode::Sink,
            other => return Err(self.err(format!("invalid output-mode '{other}'"))),
        };
        self.expect_byte(b')')?;

        let prev_output_buffered = self.parse_named_bool("prev-output-buffered")?;

        let start_live_bytes = self.parse_named_usize("start-live-bytes")?;

        self.expect_byte(b'(')?;
        self.expect_atom("resource-replay")?;
        self.skip_ws();
        let resource_replay = if self.peek() == Some(b'(') {
            self.bump();
            self.expect_atom("unverified")?;
            let reason = match self.read_atom()? {
                "setup_not_verified" => UnverifiedReason::SetupNotVerified,
                "live_host_handles" => UnverifiedReason::LiveHostHandles,
                "non_owned_path" => UnverifiedReason::NonOwnedPath,
                other => return Err(self.err(format!("invalid unverified reason '{other}'"))),
            };
            self.expect_byte(b')')?;
            ResourceReplay::Unverified(reason)
        } else {
            self.expect_atom("verified")?;
            ResourceReplay::Verified
        };
        self.expect_byte(b')')?;

        Ok(RecordMeta {
            math_fma,
            stdin,
            io_args,
            output_mode,
            prev_output_buffered,
            start_live_bytes,
            resource_replay,
        })
    }

    fn parse_outcome(&mut self) -> Result<RecordedOutcome, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("result")?;
        self.expect_byte(b'(')?;
        let tag = self.read_atom()?;
        let outcome = match tag {
            "value" => {
                let v = self.read_val_field()?;
                self.expect_byte(b')')?;
                RecordedOutcome::Value(v)
            }
            "error" => {
                self.expect_byte(b'(')?;
                self.expect_atom("kind")?;
                let k_str = self.read_atom()?;
                let kind = parse_error_kind(k_str)
                    .ok_or_else(|| self.err(format!("invalid error kind '{k_str}'")))?;
                self.expect_byte(b')')?;

                let line = self.parse_named_usize("line")?;
                let col = self.parse_named_usize("col")?;

                self.expect_byte(b'(')?;
                self.expect_atom("rule")?;
                let rule = self.read_string()?;
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("message")?;
                let message = self.read_string()?;
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("module")?;
                self.skip_ws();
                let module = if self.peek() == Some(b'"') {
                    Some(self.read_string()?)
                } else {
                    self.expect_atom("none")?;
                    None
                };
                self.expect_byte(b')')?;

                self.expect_byte(b'(')?;
                self.expect_atom("backtrace")?;
                let mut backtrace = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    self.expect_byte(b'(')?;
                    self.expect_atom("frame")?;
                    let module = self.parse_named_opt_str("module")?;
                    let name = self.parse_named_opt_str("name")?;
                    let caller_module = self.parse_named_opt_str("caller-module")?;
                    let fline = self.parse_named_usize("line")?;
                    let fcol = self.parse_named_usize("col")?;
                    let tail_calls = self.parse_named_usize("tail-calls")?;
                    let tail_target_module = self.parse_named_opt_str("tail-target-module")?;
                    let tail_target_name = self.parse_named_opt_str("tail-target-name")?;
                    let repeat_count = self.parse_named_usize("repeat-count")?;
                    let from_host = self.parse_named_bool("from-host")?;
                    let via_builtin = self.parse_named_opt_str("via-builtin")?;
                    self.expect_byte(b')')?;
                    backtrace.push(RecordedFrame {
                        module,
                        name,
                        caller_module,
                        at: crate::Span {
                            line: fline,
                            col: fcol,
                        },
                        tail_calls,
                        tail_target_module,
                        tail_target_name,
                        repeat_count,
                        from_host,
                        via_builtin,
                    });
                }

                let omitted_frames = self.parse_named_usize("omitted-frames")?;
                self.expect_byte(b')')?;
                RecordedOutcome::Error(RecordedError {
                    kind,
                    line,
                    col,
                    rule,
                    message,
                    module,
                    backtrace,
                    omitted_frames,
                })
            }
            other => return Err(self.err(format!("expected 'value' or 'error', found '{other}'"))),
        };
        self.expect_byte(b')')?;
        Ok(outcome)
    }

    fn parse_output_field(&mut self) -> Result<RecordedField<String>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("output")?;
        let f = self.read_str_field()?;
        self.expect_byte(b')')?;
        Ok(f)
    }

    fn parse_setup_entry(&mut self) -> Result<SetupEntry, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("op")?;
        let kind = self.read_atom()?;
        let op = match kind {
            "bind" => {
                self.expect_byte(b'(')?;
                self.expect_atom("name")?;
                let name = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("type")?;
                let type_expr = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("value")?;
                let value = self.read_val_field()?;
                self.expect_byte(b')')?;
                SetupOp::Bind {
                    name,
                    type_expr,
                    value,
                }
            }
            "load-module" => SetupOp::LoadModule(self.parse_module()?),
            "load-modules" => {
                self.expect_byte(b'(')?;
                self.expect_atom("modules")?;
                let mut ms = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    ms.push(self.parse_module()?);
                }
                SetupOp::LoadModules(ms)
            }
            "eval" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                SetupOp::Eval { source }
            }
            "freeze" => SetupOp::Freeze,
            other => return Err(self.err(format!("unknown setup op '{other}'"))),
        };
        let meta = self.parse_meta()?;
        let outcome = self.parse_outcome()?;
        let output = self.parse_output_field()?;
        self.expect_byte(b')')?;
        Ok(SetupEntry {
            op,
            meta,
            outcome,
            output,
        })
    }

    fn parse_eval_record(&mut self) -> Result<EvalRecord, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("record")?;
        let index = self.read_usize()?;

        self.expect_byte(b'(')?;
        self.expect_atom("op")?;
        let kind = self.read_atom()?;
        let op = match kind {
            "eval" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                EvalOp::Eval { source }
            }
            "eval-with" => {
                self.expect_byte(b'(')?;
                self.expect_atom("source")?;
                let source = self.read_str_field()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("bindings")?;
                let mut bindings = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b')') {
                        self.bump();
                        break;
                    }
                    self.expect_byte(b'(')?;
                    self.expect_atom("binding")?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("name")?;
                    let bname = self.read_string()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("type")?;
                    let bty = self.read_string()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b'(')?;
                    self.expect_atom("value")?;
                    let bval = self.read_val_field()?;
                    self.expect_byte(b')')?;
                    self.expect_byte(b')')?;
                    bindings.push((bname, bty, bval));
                }
                EvalOp::EvalWith { source, bindings }
            }
            "call" => {
                self.expect_byte(b'(')?;
                self.expect_atom("func")?;
                let func = self.read_string()?;
                self.expect_byte(b')')?;
                let args = self.parse_args_list()?;
                EvalOp::Call { func, args }
            }
            "call-in" => {
                self.expect_byte(b'(')?;
                self.expect_atom("module")?;
                let module = self.read_string()?;
                self.expect_byte(b')')?;
                self.expect_byte(b'(')?;
                self.expect_atom("func")?;
                let func = self.read_string()?;
                self.expect_byte(b')')?;
                let args = self.parse_args_list()?;
                EvalOp::CallIn { module, func, args }
            }
            other => return Err(self.err(format!("unknown eval op '{other}'"))),
        };
        self.expect_byte(b')')?;

        let meta = self.parse_meta()?;
        let outcome = self.parse_outcome()?;
        let output = self.parse_output_field()?;
        self.expect_byte(b')')?;
        Ok(EvalRecord {
            index,
            op,
            meta,
            outcome,
            output,
        })
    }

    fn parse_args_list(&mut self) -> Result<Vec<RecordedField<String>>, RecordParseError> {
        self.expect_byte(b'(')?;
        self.expect_atom("args")?;
        self.expect_byte(b'(')?;
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b')') {
                self.bump();
                break;
            }
            args.push(self.read_val_field()?);
        }
        self.expect_byte(b')')?;
        Ok(args)
    }
}

pub(crate) fn parse_recording(source: &str) -> Result<Recording, RecordParseError> {
    let mut parser = Parser::new(source);
    parser.parse_recording()
}
