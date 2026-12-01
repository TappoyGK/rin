//! `rin repl` サブコマンドの実装。
use crate::arguments::ReplOptions;
use crate::modules::{LoadOutcome, canonicalize_module_roots, load_reachable_dependencies};
use crate::run::{StdoutStreamSink, WriteSink, finish_stdout_stream};
use rin::{Builder, Config, HeapAllocator, IncompleteScanner, Limits, Permission, Permissions};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

const REPL_META_HELP: &str = "\
Meta-commands (recognized only at the start of a new input):
  :load \"FILE\"          Load and evaluate a Rin file as one input
  :reset                Discard current environment, bindings, modules, stdin, and args
  :stdin \"FILE\"         Set (io.stdin) from a UTF-8 file
  :args [\"a\" \"b\"]       Set (io.args) from a Rin string list
  :help                 Show this help
  :quit                 Exit the REPL

Note: rin:io is enabled by default; you still need (import rin:io) to call io.*.";

pub fn execute(options: &ReplOptions) -> ExitCode {
    let roots = match canonicalize_module_roots(&options.module_paths) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let interactive = io::stdin().is_terminal();
    let stdin = io::stdin();
    let mut reader = stdin.lock();

    // `:reset` 時に Builder を作り直すため、外側ループで環境ライフタイムを管理する。
    let mut pending_exit: Option<ExitCode> = None;
    while pending_exit.is_none() {
        let mut alloc = HeapAllocator;
        let (mut stdout_sink, stdout_err) = StdoutStreamSink::new();
        let mut builder = new_repl_builder(options.limits, &mut alloc);
        builder.set_output_sink(Some(&mut stdout_sink));
        let mut source_map: BTreeMap<String, String> = BTreeMap::new();
        let mut buffer = String::new();
        let mut scanner = IncompleteScanner::new();
        let mut line = String::new();

        loop {
            if interactive {
                let prompt = if buffer.is_empty() { "rin> " } else { "...> " };
                let mut stderr = io::stderr().lock();
                if stderr.write_all(prompt.as_bytes()).is_err() || stderr.flush().is_err() {
                    pending_exit = Some(ExitCode::from(1));
                    break;
                }
            }

            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    // EOF
                    if !buffer.trim().is_empty()
                        && let Err(code) = eval_repl_unit(
                            &mut builder,
                            &buffer,
                            &roots,
                            &mut source_map,
                            &stdout_err,
                        )
                    {
                        pending_exit = Some(code);
                        break;
                    }
                    pending_exit = Some(ExitCode::SUCCESS);
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!("error: failed to read stdin: {e}");
                    pending_exit = Some(ExitCode::from(1));
                    break;
                }
            }

            if buffer.is_empty() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.starts_with(':') {
                    match handle_meta_command(
                        trimmed,
                        &mut builder,
                        &roots,
                        &mut source_map,
                        &stdout_err,
                    ) {
                        MetaAction::Continue => continue,
                        MetaAction::Reset => break, // 外側ループで環境を作り直す
                        MetaAction::Quit => {
                            pending_exit = Some(ExitCode::SUCCESS);
                            break;
                        }
                        MetaAction::Fatal(code) => {
                            pending_exit = Some(code);
                            break;
                        }
                    }
                }
            }

            buffer.push_str(&line);
            if !buffer.ends_with('\n') {
                buffer.push('\n');
            }
            if scanner.feed(&buffer) {
                continue;
            }

            let unit = std::mem::take(&mut buffer);
            scanner.reset();
            if let Err(code) =
                eval_repl_unit(&mut builder, &unit, &roots, &mut source_map, &stdout_err)
            {
                pending_exit = Some(code);
                break;
            }
        }
    }

    pending_exit.unwrap_or(ExitCode::SUCCESS)
}

fn new_repl_builder<'a>(limits: Limits, alloc: &'a mut HeapAllocator) -> Builder<'a> {
    Builder::new(
        Config {
            limits,
            permissions: Permissions::none().enable(Permission::Io),
            ..Config::default()
        },
        alloc,
    )
}

enum MetaAction {
    Continue,
    Reset,
    Quit,
    Fatal(ExitCode),
}

fn handle_meta_command(
    trimmed: &str,
    builder: &mut Builder<'_>,
    roots: &[PathBuf],
    source_map: &mut BTreeMap<String, String>,
    stdout_err: &Rc<RefCell<Option<io::Error>>>,
) -> MetaAction {
    let (cmd, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };

    match cmd {
        ":quit" => {
            if !rest.is_empty() {
                eprintln!("error: :quit takes no arguments");
                return MetaAction::Continue;
            }
            MetaAction::Quit
        }
        ":reset" => {
            if !rest.is_empty() {
                eprintln!("error: :reset takes no arguments");
                return MetaAction::Continue;
            }
            MetaAction::Reset
        }
        ":help" => {
            if !rest.is_empty() {
                eprintln!("error: :help takes no arguments");
                return MetaAction::Continue;
            }
            let mut stdout = io::stdout().lock();
            if writeln!(stdout, "{REPL_META_HELP}").is_err() || stdout.flush().is_err() {
                eprintln!("error: failed to write stdout");
                return MetaAction::Fatal(ExitCode::from(1));
            }
            MetaAction::Continue
        }
        ":load" => {
            let path = match parse_single_string_arg(rest) {
                Ok(s) => s,
                Err(msg) => {
                    eprintln!("error: :load: {msg}");
                    return MetaAction::Continue;
                }
            };
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("error: :load: {path}: {e}");
                    return MetaAction::Continue;
                }
            };
            let src = match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(_) => {
                    eprintln!("error: :load: {path}: file is not valid UTF-8");
                    return MetaAction::Continue;
                }
            };
            if let Err(code) = eval_repl_unit(builder, &src, roots, source_map, stdout_err) {
                return MetaAction::Fatal(code);
            }
            MetaAction::Continue
        }
        ":stdin" => {
            let path = match parse_single_string_arg(rest) {
                Ok(s) => s,
                Err(msg) => {
                    eprintln!("error: :stdin: {msg}");
                    return MetaAction::Continue;
                }
            };
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("error: :stdin: {path}: {e}");
                    return MetaAction::Continue;
                }
            };
            let text = match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(_) => {
                    eprintln!("error: :stdin: {path}: file is not valid UTF-8");
                    return MetaAction::Continue;
                }
            };
            if let Err(err) = builder.set_stdin(&text) {
                eprintln!("error: :stdin: {err}");
            }
            MetaAction::Continue
        }
        ":args" => {
            let items = match parse_string_list_arg(rest) {
                Ok(v) => v,
                Err(msg) => {
                    eprintln!("error: :args: {msg}");
                    return MetaAction::Continue;
                }
            };
            let refs: Vec<&str> = items.iter().map(String::as_str).collect();
            if let Err(err) = builder.set_args(&refs) {
                eprintln!("error: :args: {err}");
            }
            MetaAction::Continue
        }
        _ => {
            eprintln!("error: unknown meta-command '{cmd}' (type :help for available commands)");
            MetaAction::Continue
        }
    }
}

/// 1 単位の REPL 入力（または `:load` ファイル）を依存解決＋評価＋結果表示する。
/// 継続不能な標準出力 I/O エラーのみ `Err(ExitCode)` を返す。
fn eval_repl_unit(
    builder: &mut Builder<'_>,
    source: &str,
    roots: &[PathBuf],
    source_map: &mut BTreeMap<String, String>,
    stdout_err: &Rc<RefCell<Option<io::Error>>>,
) -> Result<(), ExitCode> {
    match load_reachable_dependencies(builder, source, roots, source_map) {
        LoadOutcome::Ok => {}
        LoadOutcome::ResolveError(msg) | LoadOutcome::IoError(msg) => {
            let _ = finish_stdout_stream(stdout_err);
            eprintln!("error: {msg}");
            return Ok(());
        }
        LoadOutcome::EvalError(err) => {
            let _ = finish_stdout_stream(stdout_err);
            eprintln!(
                "{}",
                err.render_with(|mod_name| match mod_name {
                    Some(name) => source_map.get(name).map(String::as_str),
                    None => Some(source),
                })
            );
            return Ok(());
        }
    }

    let eval_res = match builder.eval_ref(source) {
        Ok(val) => Ok(val.is_void()),
        Err(err) => Err(err.to_error()),
    };

    let is_void = match eval_res {
        Ok(v) => v,
        Err(err) => {
            let _ = finish_stdout_stream(stdout_err);
            eprintln!(
                "{}",
                err.render_with(|mod_name| match mod_name {
                    Some(name) => source_map.get(name).map(String::as_str),
                    None => Some(source),
                })
            );
            return Ok(());
        }
    };

    if let Err(e) = finish_stdout_stream(stdout_err) {
        eprintln!("error: failed to write stdout: {e}");
        return Err(ExitCode::from(1));
    }

    if !is_void {
        let mut res_sink = WriteSink::new(io::stdout().lock());
        match builder.format_last_result(&mut res_sink) {
            Ok(()) => {
                res_sink.write_str("\n");
                if let Err(e) = res_sink.finish() {
                    eprintln!("error: evaluation succeeded, but failed to display result: {e}");
                    return Err(ExitCode::from(1));
                }
            }
            Err(err) => {
                let err_owned = err.to_error();
                if let Some(io_err) = res_sink.take_error() {
                    eprintln!(
                        "error: evaluation succeeded, but failed to display result: {io_err}"
                    );
                    return Err(ExitCode::from(1));
                }
                let _ = res_sink.finish();
                eprintln!("error: evaluation succeeded, but failed to display result: {err_owned}");
            }
        }
    }

    Ok(())
}

/// メタコマンド用の厳密な Rin 文字列リテラル 1 個のパーサ（テンプレート埋め込み不可）。
fn parse_single_string_arg(input: &str) -> Result<String, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("expected a Rin string literal (e.g. \"file.rin\")".into());
    }
    let (val, rest) = parse_rin_string_literal(s)?;
    if !rest.trim().is_empty() {
        return Err(format!("unexpected trailing input: {}", rest.trim()));
    }
    Ok(val)
}

/// メタコマンド用の厳密な Rin 文字列リテラルリスト `[ "a" "b" ]` パーサ。
fn parse_string_list_arg(input: &str) -> Result<Vec<String>, String> {
    let mut s = input.trim();
    if !s.starts_with('[') {
        return Err("expected a Rin string list (e.g. [\"--flag\" \"value\"])".into());
    }
    s = s[1..].trim_start();
    let mut out = Vec::new();
    while !s.starts_with(']') {
        if s.is_empty() {
            return Err("unterminated string list (missing ']')".into());
        }
        let (val, rest) = parse_rin_string_literal(s)?;
        out.push(val);
        s = rest.trim_start();
    }
    let trailing = s[1..].trim();
    if !trailing.is_empty() {
        return Err(format!("unexpected trailing input: {trailing}"));
    }
    Ok(out)
}

fn parse_rin_string_literal(input: &str) -> Result<(String, &str), String> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'"') {
        return Err("expected a double-quoted Rin string literal".into());
    }
    if input.starts_with("\"\"\"") {
        return Err("multiline string literals are not allowed in meta-commands".into());
    }
    let mut out = String::new();
    let mut i = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Ok((out, &input[i + 1..])),
            b'\n' | b'\r' => return Err("raw newline in string literal".into()),
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                return Err("template interpolation is not allowed in meta-commands".into());
            }
            b'\\' => {
                i += 1;
                let Some(&esc) = bytes.get(i) else {
                    return Err("unterminated escape sequence".into());
                };
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'0' => out.push('\0'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'$' => out.push('$'),
                    b'u' => {
                        if bytes.get(i + 1) != Some(&b'{') {
                            return Err("expected '{' after \\u".into());
                        }
                        let start = i + 2;
                        let Some(rel_end) = bytes[start..].iter().position(|&b| b == b'}') else {
                            return Err("unterminated \\u{...} escape".into());
                        };
                        let hex = &input[start..start + rel_end];
                        if hex.is_empty() || hex.len() > 6 {
                            return Err(format!("invalid \\u{{{hex}}} escape"));
                        }
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| format!("invalid hex in \\u{{{hex}}}"))?;
                        let ch = char::from_u32(code)
                            .ok_or_else(|| format!("invalid Unicode scalar \\u{{{hex}}}"))?;
                        out.push(ch);
                        i = start + rel_end;
                    }
                    other => {
                        return Err(format!("unknown escape sequence '\\{}'", other as char));
                    }
                }
                i += 1;
            }
            _ => {
                let ch = input[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Err("unterminated string literal".into())
}
