//! ゲームを起動せずに、独立した環境で Rin のテストを実行する。

use crate::ast::{Expr, ExprKind, children};
use crate::parser::{OwnedAst, parse_owned, parse_tests};
use crate::pool::{Obj, Pool, RVal};
use crate::{Builder, Error, HeapAllocator, Limits, Permissions, Span, StackFrame};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// 1 テストあたり保持するアサーション失敗記録の最大件数。
pub const MAX_FAILURES_PER_TEST: usize = 64;
/// 失敗記録 1 件あたり `actual` / `expected` それぞれの表示 UTF-8 バイト上限。
pub const MAX_VALUE_DISPLAY_BYTES: usize = 4_096;
/// 失敗記録 1 件あたり `actual` / `expected` それぞれの展開ノード上限。
pub const MAX_VALUE_DISPLAY_NODES: usize = 4_096;
/// 1 テストあたり保持する捕捉されなかった出力の最大 UTF-8 バイト数（64 KiB）。
pub const MAX_TEST_OUTPUT_BYTES: usize = 64 * 1024;

/// テスト実行オプション（権限・既定の標準入力・コマンドライン引数・フィルタ・上限）。
#[derive(Debug, Clone, Default)]
pub struct TestOptions<'a> {
    pub limits: Limits,
    pub filter: Option<&'a str>,
    pub permissions: Permissions,
    pub stdin: &'a str,
    pub args: &'a [&'a str],
}

/// アサーションの種別（ソースの別名ではなく組み込み関数の同一性で決まる）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionKind {
    Assert,
    AssertEq,
}

impl AssertionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assert => "assert",
            Self::AssertEq => "assert_eq",
        }
    }
}

/// 失敗したアサーションの診断記録（所有 `Value` を保持せず上限付き表示文字列を保持する）。
#[derive(Debug)]
pub struct CheckFailure {
    pub assertion: AssertionKind,
    pub at: Span,
    pub module: Option<String>,
    pub backtrace: Vec<StackFrame>,
    pub omitted_frames: usize,
    pub actual: String,
    pub expected: String,
    pub actual_truncated: bool,
    pub expected_truncated: bool,
}

impl CheckFailure {
    /// この失敗記録をソース付き表示（`Error::render_with`）用の `Error` へ変換する。
    pub fn to_error(&self) -> Error {
        let message = match self.assertion {
            AssertionKind::Assert => "assert failed",
            AssertionKind::AssertEq => "assert_eq failed",
        };
        Error::with_trace(
            "test.assert",
            crate::ErrorKind::Runtime,
            self.at,
            message,
            self.module.clone(),
            self.backtrace.clone(),
            self.omitted_frames,
        )
    }
}

/// テスト実行中の失敗記録ログ（モジュール読み込み開始前から 1 テスト全体で共有する）。
#[derive(Debug, Default)]
pub(crate) struct TestFailureLog {
    pub(crate) failures: Vec<CheckFailure>,
    pub(crate) omitted_failures: usize,
}

impl TestFailureLog {
    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.failures.len() >= MAX_FAILURES_PER_TEST
    }

    pub(crate) fn record_omitted(&mut self) {
        self.omitted_failures = self.omitted_failures.saturating_add(1);
    }

    pub(crate) fn push(&mut self, failure: CheckFailure) {
        if self.failures.len() < MAX_FAILURES_PER_TEST {
            self.failures.push(failure);
        } else {
            self.record_omitted();
        }
    }
}

/// テストの最終結果。実行エラーは検査失敗より優先する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestStatus {
    Passed,
    Failed,
    Error,
}

/// 1つのテストの結果。エラーの前に起きた検査失敗と省略件数も保持する。
#[derive(Debug)]
pub struct TestResult {
    pub source: String,
    pub name: String,
    pub at: Span,
    pub status: TestStatus,
    pub failures: Vec<CheckFailure>,
    pub omitted_failures: usize,
    pub error: Option<Error>,
    pub output: String,
    pub output_truncated: bool,
}

/// テストを実行する前の構文・モジュール検査エラー。
#[derive(Debug)]
pub struct SourceError {
    pub source: String,
    pub error: Error,
}

/// 全テストの結果。
#[derive(Debug, Default)]
pub struct TestReport {
    pub tests: Vec<TestResult>,
    pub errors: Vec<SourceError>,
}

impl TestReport {
    pub fn is_success(&self) -> bool {
        self.errors.is_empty() && self.tests.iter().all(|t| t.status == TestStatus::Passed)
    }
}

/// `RVal` を完全な所有 `Value` へ変換せず、最大 4,096 UTF-8 バイト・最大 4,096 ノードで直接書式化する。
/// 省略が起きた場合は末尾に `...` を含めて 4,096 バイト以内の UTF-8 境界に収め、`truncated = true` を返す。
pub(crate) fn format_rval_bounded(val: RVal, pool: &Pool<'_>) -> (String, bool) {
    struct BoundedBuf {
        out: String,
        truncated: bool,
    }
    impl BoundedBuf {
        fn new() -> Self {
            Self {
                out: String::new(),
                truncated: false,
            }
        }
        fn push_str(&mut self, s: &str) -> bool {
            if self.truncated {
                return false;
            }
            if self.out.len() + s.len() <= MAX_VALUE_DISPLAY_BYTES {
                self.out.push_str(s);
                true
            } else {
                self.mark_truncated_with_prefix(s);
                false
            }
        }
        fn push_char(&mut self, c: char) -> bool {
            let mut tmp = [0u8; 4];
            self.push_str(c.encode_utf8(&mut tmp))
        }
        fn mark_truncated(&mut self) {
            if self.truncated {
                return;
            }
            self.truncated = true;
            self.finalize_ellipsis();
        }
        fn mark_truncated_with_prefix(&mut self, extra: &str) {
            if self.truncated {
                return;
            }
            self.truncated = true;
            let limit = MAX_VALUE_DISPLAY_BYTES.saturating_sub(3);
            if self.out.len() < limit {
                let avail = limit - self.out.len();
                let mut take = 0;
                for ch in extra.chars() {
                    let len = ch.len_utf8();
                    if take + len > avail {
                        break;
                    }
                    take += len;
                }
                self.out.push_str(&extra[..take]);
            }
            self.finalize_ellipsis();
        }
        fn finalize_ellipsis(&mut self) {
            let limit = MAX_VALUE_DISPLAY_BYTES.saturating_sub(3);
            if self.out.len() > limit {
                let mut cut = limit;
                while cut > 0 && !self.out.is_char_boundary(cut) {
                    cut -= 1;
                }
                self.out.truncate(cut);
            }
            self.out.push_str("...");
        }
    }

    enum Task {
        Val(RVal),
        Literal(&'static str),
        FieldKey(crate::pool::StructDescRef, usize),
        ListTail(RVal),
    }

    let mut buf = BoundedBuf::new();
    let mut nodes: usize = 0;
    let mut stack = vec![Task::Val(val)];

    while let Some(task) = stack.pop() {
        if buf.truncated {
            break;
        }
        match task {
            Task::Literal(s) => {
                buf.push_str(s);
            }
            Task::FieldKey(desc, idx) => {
                buf.push_str(pool.struct_desc_field_name(desc, idx));
                buf.push_str(": ");
            }
            Task::ListTail(tail_val) => {
                if let RVal::Obj(oid) = tail_val
                    && let Obj::Cons { head, tail, .. } = *pool.get(oid)
                {
                    if !buf.push_str(" ") {
                        break;
                    }
                    if matches!(tail, RVal::Obj(_)) {
                        stack.push(Task::ListTail(tail));
                    }
                    stack.push(Task::Val(head));
                }
            }
            Task::Val(v) => {
                nodes += 1;
                if nodes > MAX_VALUE_DISPLAY_NODES {
                    buf.mark_truncated();
                    break;
                }
                match v {
                    RVal::Void => {
                        buf.push_str("void");
                    }
                    RVal::Int(n) => {
                        let mut tmp = String::new();
                        let _ = write!(tmp, "{n}");
                        buf.push_str(&tmp);
                    }
                    RVal::Float(x) => {
                        struct FloatDisp(f64);
                        impl std::fmt::Display for FloatDisp {
                            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                                crate::lexer::write_rin_float(f, self.0)
                            }
                        }
                        let mut tmp = String::new();
                        let _ = write!(tmp, "{}", FloatDisp(x));
                        buf.push_str(&tmp);
                    }
                    RVal::Bool(b) => {
                        buf.push_str(if b { "true" } else { "false" });
                    }
                    RVal::Char(c) => {
                        buf.push_char('\'');
                        write_escaped_char_bounded(&mut buf, c, '\'');
                        buf.push_char('\'');
                    }
                    RVal::None => {
                        buf.push_str("none");
                    }
                    RVal::EmptyList => {
                        buf.push_str("[]");
                    }
                    RVal::Builtin(b) => {
                        buf.push_str("<builtin ");
                        buf.push_str(b.name());
                        buf.push_char('>');
                    }
                    RVal::Obj(id) => match *pool.get(id) {
                        Obj::Str(s) => {
                            buf.push_char('"');
                            for c in s.as_str().chars() {
                                if !write_escaped_char_bounded(&mut buf, c, '"') {
                                    break;
                                }
                            }
                            buf.push_char('"');
                        }
                        Obj::Ident(s) => {
                            buf.push_char('\'');
                            buf.push_str(s.as_str());
                        }
                        Obj::Cons { head, tail, .. } => {
                            buf.push_char('[');
                            stack.push(Task::Literal("]"));
                            if matches!(tail, RVal::Obj(_)) {
                                stack.push(Task::ListTail(tail));
                            }
                            stack.push(Task::Val(head));
                        }
                        Obj::Array(slice) => {
                            buf.push_str("(list->array [");
                            stack.push(Task::Literal("])"));
                            let items = slice.as_slice();
                            for (i, &item) in items.iter().enumerate().rev() {
                                stack.push(Task::Val(item));
                                if i > 0 {
                                    stack.push(Task::Literal(" "));
                                }
                            }
                        }
                        Obj::Tuple(slice) => {
                            buf.push_str("(tuple");
                            stack.push(Task::Literal(")"));
                            let items = slice.as_slice();
                            for &item in items.iter().rev() {
                                stack.push(Task::Val(item));
                                stack.push(Task::Literal(" "));
                            }
                        }
                        Obj::Struct { desc, values } => {
                            buf.push_str(pool.struct_desc_name(desc));
                            let vs = values.as_slice();
                            if vs.is_empty() {
                                buf.push_str(" {}");
                            } else {
                                buf.push_str(" { ");
                                stack.push(Task::Literal(" }"));
                                for (i, &val) in vs.iter().enumerate().rev() {
                                    stack.push(Task::Val(val));
                                    stack.push(Task::FieldKey(desc, i));
                                    if i > 0 {
                                        stack.push(Task::Literal(" "));
                                    }
                                }
                            }
                        }
                        Obj::StructDesc { .. } => {
                            buf.push_str("<struct_desc>");
                        }
                        Obj::Variant {
                            type_name,
                            variant,
                            data,
                        } => {
                            buf.push_str(type_name.as_str());
                            buf.push_char('.');
                            buf.push_str(variant.as_str());
                            if let Some(d) = data {
                                buf.push_char('(');
                                stack.push(Task::Literal(")"));
                                stack.push(Task::Val(d));
                            }
                        }
                        Obj::Some(inner) => {
                            buf.push_str("some(");
                            stack.push(Task::Literal(")"));
                            stack.push(Task::Val(inner));
                        }
                        Obj::Ok(inner) => {
                            buf.push_str("ok(");
                            stack.push(Task::Literal(")"));
                            stack.push(Task::Val(inner));
                        }
                        Obj::Err(inner) => {
                            buf.push_str("err(");
                            stack.push(Task::Literal(")"));
                            stack.push(Task::Val(inner));
                        }
                        Obj::Closure { proto, .. } => {
                            if let Some(n) = proto.as_ref().name {
                                buf.push_str("<fn ");
                                buf.push_str(n.as_str());
                                buf.push_char('>');
                            } else {
                                buf.push_str("<fn>");
                            }
                        }
                        Obj::Module { name, .. } => {
                            buf.push_str("<module ");
                            buf.push_str(name.as_str());
                            buf.push_char('>');
                        }
                    },
                }
            }
        }
    }

    fn write_escaped_char_bounded(buf: &mut impl PushBounded, c: char, quote: char) -> bool {
        match c {
            '\\' => buf.push_s("\\\\"),
            '\n' => buf.push_s("\\n"),
            '\r' => buf.push_s("\\r"),
            '\t' => buf.push_s("\\t"),
            '\0' => buf.push_s("\\0"),
            '$' if quote == '"' => buf.push_s("\\$"),
            c if c == quote => {
                if !buf.push_c('\\') {
                    return false;
                }
                buf.push_c(quote)
            }
            c => buf.push_c(c),
        }
    }

    trait PushBounded {
        fn push_s(&mut self, s: &str) -> bool;
        fn push_c(&mut self, c: char) -> bool;
    }
    impl PushBounded for BoundedBuf {
        fn push_s(&mut self, s: &str) -> bool {
            self.push_str(s)
        }
        fn push_c(&mut self, c: char) -> bool {
            self.push_char(c)
        }
    }

    (buf.out, buf.truncated)
}

/// テストランナー側の捕捉されなかった出力を最大 64 KiB の有効 UTF-8 接頭部分として集約する。
#[derive(Default)]
struct BoundedOutput {
    buf: String,
    truncated: bool,
}

impl BoundedOutput {
    fn push_str(&mut self, s: &str) {
        if s.is_empty() || self.truncated {
            return;
        }
        let remaining = MAX_TEST_OUTPUT_BYTES.saturating_sub(self.buf.len());
        if s.len() <= remaining {
            self.buf.push_str(s);
            return;
        }
        let mut cut = remaining;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        self.buf.push_str(&s[..cut]);
        self.truncated = true;
    }
}

/// `(名前, ソース)` の列からテストを実行する。モジュールは import の依存順に読み込む。
/// テストファイルごとの定義・import は各テストの直前に新しい環境で評価する。
pub fn run(sources: &[(&str, &str)], modules: &[(&str, &str)], limits: Limits) -> TestReport {
    run_filtered(sources, modules, limits, None)
}

/// 名前に `filter` を含むテストのみ実行する。ソースの構文検査は全件に行う。
pub fn run_filtered(
    sources: &[(&str, &str)],
    modules: &[(&str, &str)],
    limits: Limits,
    filter: Option<&str>,
) -> TestReport {
    run_with_options(
        sources,
        modules,
        &TestOptions {
            limits,
            filter,
            ..TestOptions::default()
        },
    )
}

/// 権限・既定入力（`stdin`・`args`）・フィルタ・上限を指定してテストを実行する。
pub fn run_with_options(
    sources: &[(&str, &str)],
    modules: &[(&str, &str)],
    options: &TestOptions<'_>,
) -> TestReport {
    let mut report = TestReport::default();
    if let Err(error) = validate_modules(modules, options.permissions) {
        report.errors.push(*error);
        return report;
    }
    for &(source_name, source) in sources {
        let program = match parse_tests(source).and_then(split_tests) {
            Ok(program) => program,
            Err(error) => {
                report.errors.push(SourceError {
                    source: source_name.into(),
                    error,
                });
                continue;
            }
        };
        for test in &program.tests {
            if options
                .filter
                .is_some_and(|pattern| !test.name.contains(pattern))
            {
                continue;
            }
            let mut alloc = HeapAllocator;
            let mut machine = Builder::new_for_test(
                crate::Config {
                    limits: options.limits,
                    permissions: options.permissions,
                    ..crate::Config::default()
                },
                &mut alloc,
            );
            let mut out_acc = BoundedOutput::default();
            let mut error = if !options.stdin.is_empty() {
                machine.set_stdin(options.stdin).err()
            } else {
                None
            };
            if error.is_none() && !options.args.is_empty() {
                error = machine.set_args(options.args).err();
            }
            if error.is_none() {
                error = machine.load_modules(modules).err();
                out_acc.push_str(machine.output());
            }
            if error.is_none() {
                error = machine.run_test(&program.setup, &test.body).err();
                out_acc.push_str(machine.output());
            }
            let (failures, omitted_failures) = machine.take_test_failures();
            let status = if error.is_some() {
                TestStatus::Error
            } else if failures.is_empty() && omitted_failures == 0 {
                TestStatus::Passed
            } else {
                TestStatus::Failed
            };
            report.tests.push(TestResult {
                source: source_name.into(),
                name: test.name.clone(),
                at: test.at,
                status,
                failures,
                omitted_failures,
                error,
                output: out_acc.buf,
                output_truncated: out_acc.truncated,
            });
        }
    }
    report
}

struct Test {
    name: String,
    at: Span,
    body: Vec<Expr>,
}
struct Program {
    _ast: OwnedAst,
    setup: Vec<Expr>,
    tests: Vec<Test>,
}

fn split_tests(ast: OwnedAst) -> Result<Program, Error> {
    let mut setup = Vec::new();
    let mut tests = Vec::new();
    let mut names = BTreeSet::new();
    let exprs = ast.exprs();
    let mut seen_non_import = false;
    for &expr in exprs {
        if let ExprKind::Import(_) = &expr.kind {
            if seen_non_import {
                return Err(Error::parse(
                    "expr.module",
                    expr.span,
                    "import declarations must appear at the top of the file",
                ));
            }
            setup.push(expr);
            continue;
        }
        seen_non_import = true;
        if let ExprKind::Call { callee, args } = &expr.kind
            && matches!(&callee.kind, ExprKind::Ident(name) if name.as_str() == "deftest")
        {
            let args = args.as_slice();
            let Some(Expr {
                kind: ExprKind::Str(name),
                ..
            }) = args.first()
            else {
                return Err(Error::parse(
                    "test.deftest",
                    expr.span,
                    "deftest requires a text name",
                ));
            };
            let name_str = name.as_str().to_owned();
            if !names.insert(name_str.clone()) {
                return Err(Error::parse(
                    "test.deftest",
                    expr.span,
                    "duplicate test name",
                ));
            }
            for body in &args[1..] {
                validate(body, true)?;
            }
            tests.push(Test {
                name: name_str,
                at: expr.span,
                body: args[1..].to_vec(),
            });
        } else {
            validate(&expr, false)?;
            setup.push(expr);
        }
    }
    if tests.is_empty() {
        return Err(Error::parse(
            "test.deftest",
            Span::default(),
            "test file must contain at least one deftest",
        ));
    }
    Ok(Program {
        _ast: ast,
        setup,
        tests,
    })
}

fn validate(root: &Expr, in_test: bool) -> Result<(), Error> {
    let mut work = vec![root];
    while let Some(expr) = work.pop() {
        if in_test {
            match &expr.kind {
                ExprKind::Import(_) => {
                    return Err(Error::parse(
                        "test.deftest",
                        expr.span,
                        "import is not allowed inside deftest",
                    ));
                }
                ExprKind::Export { .. } => {
                    return Err(Error::parse(
                        "test.deftest",
                        expr.span,
                        "export is not allowed inside deftest",
                    ));
                }
                _ => {}
            }
        }
        if let ExprKind::Call { callee, .. } = &expr.kind
            && let ExprKind::Ident(name) = &callee.kind
            && name.as_str() == "deftest"
        {
            return Err(Error::parse(
                "test.deftest",
                expr.span,
                "deftest is only allowed at the top level",
            ));
        }
        if matches!(&expr.kind, ExprKind::Ident(name) if name.as_str() == "deftest") {
            return Err(Error::parse(
                "test.deftest",
                expr.span,
                "deftest cannot be used as a value",
            ));
        }
        children(expr, &mut work);
    }
    Ok(())
}

fn validate_modules(
    modules: &[(&str, &str)],
    permissions: Permissions,
) -> Result<(), Box<SourceError>> {
    let mut names = BTreeMap::new();
    let mut dependencies = Vec::new();
    for (i, &(name, source)) in modules.iter().enumerate() {
        if !crate::lexer::is_valid_module_path(name) {
            return Err(Box::new(SourceError {
                source: name.into(),
                error: Error::parse(
                    "test.modules",
                    Span::default(),
                    format!("invalid module path '{name}'"),
                ),
            }));
        }
        if crate::lexer::is_builtin_module_path(name) {
            return Err(Box::new(SourceError {
                source: name.into(),
                error: Error::parse(
                    "test.modules",
                    Span::default(),
                    format!("cannot load module with reserved 'rin:' prefix '{name}'"),
                ),
            }));
        }
        if names.insert(name, i).is_some() {
            return Err(Box::new(SourceError {
                source: name.into(),
                error: Error::parse("test.modules", Span::default(), "duplicate module name"),
            }));
        }
        let ast = parse_owned(source, false).map_err(|error| {
            Box::new(SourceError {
                source: name.into(),
                error,
            })
        })?;
        let mut imports = Vec::new();
        let mut seen_non_import = false;
        for expr in ast.exprs() {
            if let ExprKind::Import(imp) = &expr.kind {
                if seen_non_import {
                    return Err(Box::new(SourceError {
                        source: name.into(),
                        error: Error::parse(
                            "expr.module",
                            expr.span,
                            "import declarations must appear at the top of the file",
                        ),
                    }));
                }
                imports.push((
                    imp.as_ref().path.as_str().to_owned(),
                    imp.as_ref().path_span,
                ));
            } else {
                seen_non_import = true;
            }
        }
        dependencies.push(imports);
    }
    let mut sorted_indices: Vec<usize> = (0..modules.len()).collect();
    sorted_indices.sort_unstable_by(|&a, &b| modules[a].0.as_bytes().cmp(modules[b].0.as_bytes()));

    for &i in &sorted_indices {
        for (dep, at) in &dependencies[i] {
            if crate::lexer::is_builtin_module_path(dep) {
                if crate::permissions::is_pure_builtin_module(dep)
                    || crate::permissions::is_test_builtin_module(dep)
                {
                    continue;
                }
                if let Some(perm) = crate::permissions::builtin_module_permission(dep) {
                    if permissions.is_enabled(perm) {
                        continue;
                    }
                    return Err(Box::new(SourceError {
                        source: modules[i].0.into(),
                        error: Error::new(
                            "env.permission-denied",
                            crate::error::ErrorKind::Type,
                            *at,
                            format!("module `{dep}` is not enabled in this environment"),
                        ),
                    }));
                }
                return Err(Box::new(SourceError {
                    source: modules[i].0.into(),
                    error: Error::parse(
                        "test.modules",
                        *at,
                        format!("unknown builtin module '{dep}'"),
                    ),
                }));
            }
            if !names.contains_key(dep.as_str()) {
                return Err(Box::new(SourceError {
                    source: modules[i].0.into(),
                    error: Error::parse("test.modules", *at, format!("missing module '{dep}'")),
                }));
            }
        }
    }

    let mut done = BTreeSet::new();
    for _ in 0..modules.len() {
        let picked = sorted_indices.iter().copied().find(|&i| {
            !done.contains(&i)
                && dependencies[i].iter().all(|(dep, _)| {
                    crate::permissions::is_pure_builtin_module(dep)
                        || crate::permissions::is_test_builtin_module(dep)
                        || crate::permissions::builtin_module_permission(dep)
                            .is_some_and(|p| permissions.is_enabled(p))
                        || done.contains(&names[dep.as_str()])
                })
        });
        if let Some(i) = picked {
            done.insert(i);
        } else {
            let mut cur = sorted_indices
                .iter()
                .copied()
                .find(|i| !done.contains(i))
                .unwrap();
            let mut trail: Vec<(usize, Span)> = Vec::new();
            let cycle_start = loop {
                if let Some(pos) = trail.iter().position(|&(node, _)| node == cur) {
                    break pos;
                }
                let (dep, span) = dependencies[cur]
                    .iter()
                    .find(|(dep, _)| {
                        !crate::permissions::is_pure_builtin_module(dep)
                            && !crate::permissions::is_test_builtin_module(dep)
                            && !crate::permissions::builtin_module_permission(dep)
                                .is_some_and(|p| permissions.is_enabled(p))
                            && !done.contains(&names[dep.as_str()])
                    })
                    .unwrap();
                trail.push((cur, *span));
                cur = names[dep.as_str()];
            };
            let (cyc_mod, cyc_span) = trail[cycle_start];
            let mut path_str = String::from("cyclic module imports: ");
            for &(node, _) in &trail[cycle_start..] {
                path_str.push_str(modules[node].0);
                path_str.push_str(" -> ");
            }
            path_str.push_str(modules[cyc_mod].0);
            return Err(Box::new(SourceError {
                source: modules[cyc_mod].0.into(),
                error: Error::parse("test.modules", cyc_span, path_str),
            }));
        }
    }
    Ok(())
}

pub(crate) fn validate_source(source: &str) -> Result<(), Error> {
    split_tests(parse_tests(source)?).map(|_| ())
}
