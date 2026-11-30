//! `rin run` サブコマンドの実装。
use crate::arguments::RunOptions;
use crate::modules::{LoadOutcome, canonicalize_module_roots, load_reachable_dependencies};
use rin::{Builder, Config, HeapAllocator, OutputSink, Permission, Permissions};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::rc::Rc;

/// `OutputSink` の標準出力・標準エラー向けラッパー。書き込み失敗を記録する。
pub struct WriteSink<W: Write> {
    writer: W,
    error: Option<io::Error>,
}

impl<W: Write> WriteSink<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            error: None,
        }
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_output(s.as_bytes());
    }

    pub fn finish(&mut self) -> Result<(), io::Error> {
        if let Some(err) = self.error.take() {
            return Err(err);
        }
        self.writer.flush()
    }

    pub fn take_error(&mut self) -> Option<io::Error> {
        self.error.take()
    }
}

impl<W: Write> OutputSink for WriteSink<W> {
    fn write_output(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        if let Err(e) = self.writer.write_all(bytes) {
            self.error = Some(e);
        }
    }
}

/// `Builder<'a>` のライフタイム中ずっと登録しておける標準出力シンク。
pub struct StdoutStreamSink {
    error: Rc<RefCell<Option<io::Error>>>,
}

impl StdoutStreamSink {
    pub fn new() -> (Self, Rc<RefCell<Option<io::Error>>>) {
        let error = Rc::new(RefCell::new(None));
        (
            Self {
                error: Rc::clone(&error),
            },
            error,
        )
    }
}

impl OutputSink for StdoutStreamSink {
    fn write_output(&mut self, bytes: &[u8]) {
        let mut slot = self.error.borrow_mut();
        if slot.is_some() {
            return;
        }
        if let Err(e) = io::stdout().write_all(bytes) {
            *slot = Some(e);
        }
    }
}

pub fn finish_stdout_stream(error: &Rc<RefCell<Option<io::Error>>>) -> Result<(), io::Error> {
    if let Some(err) = error.borrow_mut().take() {
        return Err(err);
    }
    io::stdout().flush()
}

pub fn execute(options: &RunOptions) -> ExitCode {
    let roots = match canonicalize_module_roots(&options.module_paths) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let script_bytes = match fs::read(&options.script) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {}: {e}", options.script.display());
            return ExitCode::from(2);
        }
    };
    let script_source = match String::from_utf8(script_bytes) {
        Ok(s) => s,
        Err(_) => {
            eprintln!(
                "error: {}: file is not valid UTF-8",
                options.script.display()
            );
            return ExitCode::from(2);
        }
    };

    let stdin_text = if io::stdin().is_terminal() {
        String::new()
    } else {
        let mut buf = Vec::new();
        if let Err(e) = io::stdin().read_to_end(&mut buf) {
            eprintln!("error: failed to read stdin: {e}");
            return ExitCode::from(2);
        }
        match String::from_utf8(buf) {
            Ok(s) => s,
            Err(_) => {
                eprintln!("error: stdin is not valid UTF-8");
                return ExitCode::from(2);
            }
        }
    };

    let mut alloc = HeapAllocator;
    let (mut stdout_sink, stdout_err) = StdoutStreamSink::new();
    let mut source_map: BTreeMap<String, String> = BTreeMap::new();

    let mut builder = Builder::new(
        Config {
            limits: options.limits,
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        },
        &mut alloc,
    );

    if let Err(err) = builder.set_stdin(&stdin_text) {
        eprintln!("{err}");
        return ExitCode::from(1);
    }
    let arg_refs: Vec<&str> = options.script_args.iter().map(String::as_str).collect();
    if let Err(err) = builder.set_args(&arg_refs) {
        eprintln!("{err}");
        return ExitCode::from(1);
    }

    builder.set_output_sink(Some(&mut stdout_sink));

    match load_reachable_dependencies(&mut builder, &script_source, &roots, &mut source_map) {
        LoadOutcome::Ok => {}
        LoadOutcome::ResolveError(msg) => {
            let _ = finish_stdout_stream(&stdout_err);
            eprintln!("error: {msg}");
            return ExitCode::from(1);
        }
        LoadOutcome::IoError(msg) => {
            let _ = finish_stdout_stream(&stdout_err);
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
        LoadOutcome::EvalError(err) => {
            let _ = finish_stdout_stream(&stdout_err);
            eprintln!(
                "{}",
                err.render_with(|mod_name| match mod_name {
                    Some(name) => source_map.get(name).map(String::as_str),
                    None => Some(script_source.as_str()),
                })
            );
            return ExitCode::from(1);
        }
    }

    let eval_res = match builder.eval_ref(&script_source) {
        Ok(val) => Ok(val.is_void()),
        Err(err) => Err(err.to_error()),
    };

    let is_void = match eval_res {
        Ok(v) => v,
        Err(err) => {
            let _ = finish_stdout_stream(&stdout_err);
            eprintln!(
                "{}",
                err.render_with(|mod_name| match mod_name {
                    Some(name) => source_map.get(name).map(String::as_str),
                    None => Some(script_source.as_str()),
                })
            );
            return ExitCode::from(1);
        }
    };

    if let Err(e) = finish_stdout_stream(&stdout_err) {
        eprintln!("error: failed to write stdout: {e}");
        return ExitCode::from(1);
    }

    // 最外側の最終値が err(v) の場合、v を [io.format]+改行で標準エラーへ出力し終了コード 1。
    let mut stderr_sink = WriteSink::new(io::stderr().lock());
    match builder.format_last_err(&mut stderr_sink) {
        Ok(true) => {
            stderr_sink.write_str("\n");
            if let Err(e) = stderr_sink.finish() {
                drop(stderr_sink);
                eprintln!("error: failed to write stderr: {e}");
            }
            return ExitCode::from(1);
        }
        Ok(false) => {
            drop(stderr_sink);
        }
        Err(err) => {
            let err_owned = err.to_error();
            let _ = stderr_sink.finish();
            drop(stderr_sink);
            eprintln!("error: failed to format error result: {err_owned}");
            return ExitCode::from(1);
        }
    }

    if options.print_result && !is_void {
        let mut res_sink = WriteSink::new(io::stdout().lock());
        match builder.format_last_result(&mut res_sink) {
            Ok(()) => {
                res_sink.write_str("\n");
                if let Err(e) = res_sink.finish() {
                    eprintln!("error: failed to write stdout: {e}");
                    return ExitCode::from(1);
                }
            }
            Err(err) => {
                let err_owned = err.to_error();
                let _ = res_sink.finish();
                eprintln!("error: failed to format result: {err_owned}");
                return ExitCode::from(1);
            }
        }
    }

    ExitCode::SUCCESS
}
