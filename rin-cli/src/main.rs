mod arguments;
mod format;
mod help;
mod json;
mod modules;
mod repl;
mod replay;
mod run;

use arguments::{Action, Command, Format};
use json::{Json, array, object, optional, string};
use rin::test::{TestReport, TestStatus};
use rin::{Error, Limits};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

fn main() -> ExitCode {
    let options = match arguments::parse(std::env::args_os().skip(1)) {
        Ok(Action::Help(command)) => {
            println!(
                "{}",
                match command {
                    Some(Command::Run) => help::RUN_USAGE,
                    Some(Command::Repl) => help::REPL_USAGE,
                    Some(Command::Test) => help::TEST_USAGE,
                    Some(Command::Fmt) => help::FMT_USAGE,
                    Some(Command::Replay) => help::REPLAY_USAGE,
                    None => help::USAGE,
                }
            );
            return ExitCode::SUCCESS;
        }
        Ok(Action::Version) => {
            println!("rin {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(Action::Run(options)) => return run::execute(&options),
        Ok(Action::Repl(options)) => return repl::execute(&options),
        Ok(Action::Replay(options)) => return replay::execute(&options),
        Ok(Action::Execute(options)) => options,
        Ok(Action::Format(options)) => {
            return match format::run(&options) {
                Ok(true) => ExitCode::SUCCESS,
                Ok(false) => ExitCode::from(1),
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::from(2)
                }
            };
        }
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    match execute(
        &options.paths,
        &options.module_paths,
        options.filter.as_deref(),
        options.limits,
        options.permissions,
        options.format,
    ) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            match options.format {
                Format::Text => eprintln!("error: {error}"),
                Format::Json => println!(
                    "{}",
                    object([
                        ("success", Json::Bool(false)),
                        ("tests", array(std::iter::empty())),
                        (
                            "errors",
                            array(std::iter::once(object([("message", string(error))])))
                        ),
                    ])
                ),
            }
            ExitCode::from(2)
        }
    }
}

#[derive(Clone, Copy)]
enum Discovery {
    Tests,
    Modules,
    All,
}

// Canonical paths deduplicate overlapping roots. Do not follow directory symlinks.
fn discover(
    path: &Path,
    mode: Discovery,
    explicit: bool,
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if metadata.file_type().is_symlink() {
        if explicit && matches!(mode, Discovery::All) {
            return Err(format!(
                "{}: explicitly specified symlink is not supported",
                path.display()
            ));
        }
        return Ok(());
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            if matches!(entry.file_name().to_str(), Some(".git" | "target")) {
                continue;
            }
            discover(&entry.path(), mode, false, files)?;
        }
    } else if metadata.is_file() {
        let rin_source = path.extension().is_some_and(|ext| ext == "rin");
        let test_source = path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b"_test.rin"));
        let accepted = match mode {
            Discovery::Tests => (explicit && rin_source) || test_source,
            Discovery::Modules => rin_source && !test_source,
            Discovery::All => explicit || rin_source,
        };
        if accepted {
            files.insert(fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?);
        } else if explicit {
            return Err(format!("{}: expected a .rin source file", path.display()));
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn execute(
    paths: &[PathBuf],
    module_paths: &[PathBuf],
    filter: Option<&str>,
    limits: Limits,
    permissions: rin::Permissions,
    format: Format,
) -> Result<bool, String> {
    let mut test_files = BTreeSet::new();
    for path in paths {
        discover(path, Discovery::Tests, true, &mut test_files)?;
    }
    let sources: Vec<_> = test_files
        .iter()
        .map(|p| Ok((p.display().to_string(), read(p)?)))
        .collect::<Result<_, String>>()?;
    let mut module_entries: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_files = BTreeSet::new();
    for root in module_paths {
        if !root.is_dir() {
            return Err(format!(
                "{}: --module-path requires a directory",
                root.display()
            ));
        }
        let canon_root = fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let mut found = BTreeSet::new();
        discover(root, Discovery::Modules, true, &mut found)?;
        for file in found {
            if !seen_files.insert(file.clone()) {
                continue;
            }
            let rel = file
                .strip_prefix(&canon_root)
                .map_err(|_| format!("{}: invalid module path", file.display()))?;
            let rel_no_ext = rel.with_extension("");
            let mut parts = Vec::new();
            for comp in rel_no_ext.components() {
                let s = comp
                    .as_os_str()
                    .to_str()
                    .ok_or_else(|| format!("{}: invalid module name", file.display()))?;
                parts.push(s);
            }
            let name = parts.join("/");
            module_entries.push((name, file));
        }
    }
    let modules: Vec<_> = module_entries
        .iter()
        .map(|(name, p)| Ok((name.clone(), read(p)?)))
        .collect::<Result<_, String>>()?;
    let source_refs: Vec<_> = sources
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let module_refs: Vec<_> = modules
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let report = rin::test::run_with_options(
        &source_refs,
        &module_refs,
        &rin::test::TestOptions {
            limits,
            filter,
            permissions,
            stdin: "",
            args: &[],
        },
    );
    let resolve = |name: Option<&str>, source: &str| -> Option<&str> {
        let entries = if name.is_some() {
            &module_refs
        } else {
            &source_refs
        };
        let key = name.unwrap_or(source);
        entries
            .iter()
            .find(|(n, _)| *n == key)
            .map(|(_, text)| *text)
    };
    match format {
        Format::Json => println!("{}", report_json(&report)),
        Format::Text => {
            println!("running {} tests", report.tests.len());
            for test in &report.tests {
                println!("{} {} ({})", status(test.status), test.name, test.source);
                for failure in &test.failures {
                    let diagnostic = failure.to_error();
                    println!(
                        "{}",
                        diagnostic.render_with(|name| resolve(name, &test.source))
                    );
                    let actual_suffix = if failure.actual_truncated {
                        " (truncated)"
                    } else {
                        ""
                    };
                    let expected_suffix = if failure.expected_truncated {
                        " (truncated)"
                    } else {
                        ""
                    };
                    println!(
                        "  actual:   {}{}\n  expected: {}{}",
                        failure.actual, actual_suffix, failure.expected, expected_suffix
                    );
                }
                if test.omitted_failures > 0 {
                    println!(
                        "  ... and {} more failure(s) omitted",
                        test.omitted_failures
                    );
                }
                if let Some(error) = &test.error {
                    println!("{}", error.render_with(|name| resolve(name, &test.source)));
                }
                if test.status != TestStatus::Passed
                    && (!test.output.is_empty() || test.output_truncated)
                {
                    let suffix = if test.output_truncated {
                        " (truncated)"
                    } else {
                        ""
                    };
                    println!("  output{suffix}:");
                    for line in test.output.split('\n') {
                        println!("    {line}");
                    }
                }
            }
            for error in &report.errors {
                println!(
                    "ERROR {}\n{}",
                    error.source,
                    error.error.render(
                        resolve(None, &error.source)
                            .or_else(|| resolve(Some(&error.source), ""))
                            .unwrap_or("")
                    )
                );
            }
            let passed = report
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Passed)
                .count();
            let failed = report
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Failed)
                .count();
            let errors = report
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Error)
                .count()
                + report.errors.len();
            println!("{passed} passed, {failed} failed, {errors} errors");
        }
    }
    Ok(report.is_success())
}

fn status(status: TestStatus) -> &'static str {
    match status {
        TestStatus::Passed => "ok",
        TestStatus::Failed => "FAIL",
        TestStatus::Error => "ERROR",
    }
}

fn backtrace_json(frames: &[rin::StackFrame]) -> Json {
    array(frames.iter().map(|frame| {
        object([
            ("module", optional(frame.module.as_deref())),
            ("name", optional(frame.name.as_deref())),
            ("caller_module", optional(frame.caller_module.as_deref())),
            ("line", Json::Number(frame.at.line)),
            ("column", Json::Number(frame.at.col)),
            ("display", string(frame)),
        ])
    }))
}

fn error_json(error: &Error) -> Json {
    object([
        ("kind", string(format!("{:?}", error.kind))),
        ("rule", string(error.rule())),
        ("message", string(&error.message)),
        ("line", Json::Number(error.at.line)),
        ("column", Json::Number(error.at.col)),
        ("module", optional(error.module())),
        ("display", string(error)),
        ("backtrace", backtrace_json(error.backtrace())),
    ])
}

fn report_json(report: &TestReport) -> Json {
    object([
        ("success", Json::Bool(report.is_success())),
        (
            "tests",
            array(report.tests.iter().map(|test| {
                object([
                    ("source", string(&test.source)),
                    ("name", string(&test.name)),
                    ("line", Json::Number(test.at.line)),
                    ("column", Json::Number(test.at.col)),
                    ("status", string(status(test.status))),
                    (
                        "failures",
                        array(test.failures.iter().map(|f| {
                            object([
                                ("assertion", string(f.assertion.as_str())),
                                ("line", Json::Number(f.at.line)),
                                ("column", Json::Number(f.at.col)),
                                ("module", optional(f.module.as_deref())),
                                ("backtrace", backtrace_json(&f.backtrace)),
                                ("actual", string(&f.actual)),
                                ("expected", string(&f.expected)),
                                ("actual_truncated", Json::Bool(f.actual_truncated)),
                                ("expected_truncated", Json::Bool(f.expected_truncated)),
                            ])
                        })),
                    ),
                    ("omitted_failures", Json::Number(test.omitted_failures)),
                    ("output", string(&test.output)),
                    ("output_truncated", Json::Bool(test.output_truncated)),
                    (
                        "error",
                        test.error.as_ref().map(error_json).unwrap_or(Json::Null),
                    ),
                ])
            })),
        ),
        (
            "errors",
            array(report.errors.iter().map(|e| {
                object([
                    ("source", string(&e.source)),
                    ("error", error_json(&e.error)),
                ])
            })),
        ),
    ])
}
