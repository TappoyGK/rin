//! `rin replay` サブコマンドの実行とレポート出力。

use std::fs;
use std::process::ExitCode;

use rin::record::{Recording, ReplayOptions, ReplayStatus, replay};

use crate::arguments::CliReplayOptions;

pub fn execute(options: &CliReplayOptions) -> ExitCode {
    let source = match fs::read_to_string(&options.dump) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}: {e}", options.dump.display());
            return ExitCode::from(2);
        }
    };
    let recording = match Recording::parse(&source) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {}: parse failed: {e}", options.dump.display());
            return ExitCode::from(2);
        }
    };
    let replay_opts = ReplayOptions {
        module_paths: options.module_paths.clone(),
        only: options.only,
        allow_hash_mismatch: options.allow_hash_mismatch,
    };
    let report = match replay(&recording, &replay_opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    if report.version_mismatch {
        println!(
            "note: rin version mismatch (recorded {}, current {}) — not an exact original reproduction",
            report.recorded_rin_version, report.current_rin_version
        );
    }
    if !report.hash_mismatches.is_empty() {
        println!(
            "note: module SHA-256 mismatch allowed via --allow-hash-mismatch ({})",
            report.hash_mismatches.join(", ")
        );
    }

    let mut matched = 0usize;
    let mut mismatched = 0usize;
    let mut unreplayable = 0usize;
    for entry in &report.entries {
        match &entry.status {
            ReplayStatus::Matched => {
                matched += 1;
                println!("#{} {}: MATCHED", entry.index, entry.op_label);
            }
            ReplayStatus::Mismatched { reason } => {
                mismatched += 1;
                println!("#{} {}: MISMATCHED ({reason})", entry.index, entry.op_label);
            }
            ReplayStatus::Unreplayable { reason } => {
                unreplayable += 1;
                println!(
                    "#{} {}: UNREPLAYABLE ({reason})",
                    entry.index, entry.op_label
                );
            }
        }
    }
    println!("replay: {matched} matched, {mismatched} mismatched, {unreplayable} unreplayable");

    ExitCode::from(report.exit_code())
}
