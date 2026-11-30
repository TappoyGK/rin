//! `rin run`・`rin repl` 向けの依存モジュール探索と読み込み。
use rin::{Builder, Error, parse_imports};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

/// `--module-path` で指定された探索ルートを正規化し、重複をまとめる。
pub fn canonicalize_module_roots(module_paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::new();
    let mut seen = BTreeSet::new();
    for root in module_paths {
        if !root.is_dir() {
            return Err(format!(
                "{}: --module-path requires a directory",
                root.display()
            ));
        }
        let canon = fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
        if seen.insert(canon.clone()) {
            roots.push(canon);
        }
    }
    Ok(roots)
}

/// 依存読み込みの結果。
pub enum LoadOutcome {
    /// 依存読み込み完了（不足なしまたは全読み込み成功）。
    Ok,
    /// Rin 評価器側の読み込み・型・実行エラー（`rin run` 終了コード 1）。
    EvalError(Error),
    /// モジュール解決エラー：候補の重複・未対応の接頭辞（`rin run` 終了コード 1）。
    ResolveError(String),
    /// ファイル読み取り失敗・不正 UTF-8（`rin run` 終了コード 2）。
    IoError(String),
}

/// `root_source` から `parse_imports` で辿れる未読み込みの依存モジュールだけを探索し、
/// `builder.load_modules` で一括読み込みする。
///
/// 読み込んだモジュールのソースは `source_map` へ記録し、エラーのスニペット表示に使う。
pub fn load_reachable_dependencies(
    builder: &mut Builder<'_>,
    root_source: &str,
    roots: &[PathBuf],
    source_map: &mut BTreeMap<String, String>,
) -> LoadOutcome {
    let Ok(root_imports) = parse_imports(root_source) else {
        // 先頭 import の構文エラーは本体評価側でスニペット付きに報告する。
        return LoadOutcome::Ok;
    };

    let mut queue: VecDeque<String> = VecDeque::new();
    for imp in root_imports {
        queue.push_back(imp.path);
    }

    let mut discovered: BTreeMap<String, String> = BTreeMap::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();

    while let Some(path) = queue.pop_front() {
        if !visited.insert(path.clone()) {
            continue;
        }
        if path.starts_with("rin:") {
            continue;
        }
        if path.contains(':') {
            return LoadOutcome::ResolveError(format!(
                "unsupported module prefix in '{path}' (only 'rin:' is supported by CLI)"
            ));
        }
        if builder.has_loaded_module(&path) {
            continue;
        }

        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut seen_canon: BTreeSet<PathBuf> = BTreeSet::new();
        for root in roots {
            let candidate = module_file_path(root, &path);
            if candidate.is_file() {
                let canon = match fs::canonicalize(&candidate) {
                    Ok(c) => c,
                    Err(e) => {
                        return LoadOutcome::IoError(format!("{}: {e}", candidate.display()));
                    }
                };
                if seen_canon.insert(canon.clone()) {
                    candidates.push(canon);
                }
            }
        }

        if candidates.len() > 1 {
            let list: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
            return LoadOutcome::ResolveError(format!(
                "ambiguous module '{path}': multiple candidates found ({})",
                list.join(", ")
            ));
        }

        let Some(file) = candidates.into_iter().next() else {
            // 見つからない依存はそのまま評価器へ渡し、位置付き [expr.module] で報告する。
            continue;
        };

        let src = match fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) => return LoadOutcome::IoError(format!("{}: {e}", file.display())),
        };
        if let Ok(sub_imports) = parse_imports(&src) {
            for imp in sub_imports {
                if !visited.contains(&imp.path) {
                    queue.push_back(imp.path);
                }
            }
        }
        discovered.insert(path, src);
    }

    if discovered.is_empty() {
        return LoadOutcome::Ok;
    }

    // 読み込み失敗時にもスニペット表示できるよう一時マップへ展開する。
    let mut temp_sources = source_map.clone();
    for (k, v) in &discovered {
        temp_sources.insert(k.clone(), v.clone());
    }
    let module_refs: Vec<(&str, &str)> = discovered
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match builder.load_modules(&module_refs) {
        Ok(()) => {
            for (k, v) in discovered {
                source_map.insert(k, v);
            }
            LoadOutcome::Ok
        }
        Err(err) => {
            // 読み込み失敗したモジュールのソースも直後のエラー表示で参照できるよう source_map へ残す。
            // （builder 側ではロールバック済みなので再読み込みは阻害しない）
            for (k, v) in discovered {
                source_map.entry(k).or_insert(v);
            }
            LoadOutcome::EvalError(err)
        }
    }
}

fn module_file_path(root: &Path, mod_path: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    let mut segs = mod_path.split('/').peekable();
    while let Some(seg) = segs.next() {
        if segs.peek().is_none() {
            p.push(format!("{seg}.rin"));
        } else {
            p.push(seg);
        }
    }
    p
}
