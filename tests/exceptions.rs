//! What `try` / `except` must do, as programs (docs/EXCEPTIONS.md). The native
//! backend runs them too (tools/native_run.sh). This records which ones the
//! browser gets right, and fails when that changes. Missing: those with a
//! `with`, and `missing_file`, as the host here has no files.
//!
//! - `tests/exceptions/*.py` print exactly NAME.out, which
//!   tools/check_exceptions.py writes by running them under CPython.
//! - `missing_errors/` is the same, for errors CPython raises where p2w
//!   carries on with a value or stops without a class.
//! - `errors/` end in an uncaught error: NAME.out is what they print, then a
//!   blank line and the last line of CPython's traceback.
//! - `refused/` are valid Python that p2w must refuse. The first line of
//!   each, `# refuses: ...`, is part of the message it must give.
//!
//! When it is built everywhere, every program must match, here, in the Stepper
//! and in tools/native_run.sh, and `MATCHES_TODAY` goes away.

mod common;

use common::{Outcome, probe};
use std::path::{Path, PathBuf};

/// Programs the browser already runs as the corpus says, as `folder/name`.
const MATCHES_TODAY: &[&str] = &[
    "./a_list_rewritten_in_place",
    "./a_loop_inside_finally",
    "./a_new_error_replaces_the_old",
    "./a_variable_the_body_never_set",
    "./an_error_mid_expression",
    "./ask_until_it_is_a_number",
    "./clauses_guard_only_the_body",
    "./containers_after_a_failure",
    "./each_class_the_runtime_raises",
    "./else_runs_when_the_body_ends",
    "./errors_from_special_methods",
    "./finally_and_the_return_value",
    "./finally_nested",
    "./finally_on_every_way_out",
    "./first_matching_clause",
    "./nothing_is_undone",
    "./one_error_name_many_clauses",
    "./out_of_deep_recursion",
    "./printing_stops_partway",
    "./raise_alone_repeats_the_error",
    "./the_text_of_an_error",
    "./travels_out_through_calls",
    "./try_again_a_few_times",
    "missing_errors/exp_too_large",
    "missing_errors/input_at_the_end",
    "missing_errors/int_of_infinity_and_nan",
    "missing_errors/join_numbers",
    "missing_errors/list_as_a_dict_key",
    "missing_errors/log_of_zero",
    "missing_errors/negative_shift",
    "missing_errors/power_too_large",
    "missing_errors/split_on_nothing",
    "missing_errors/square_root_of_a_negative",
    "missing_errors/zero_to_a_negative_power",
    "errors/finally_then_the_message",
    "errors/raise_exception_is_not_caught",
    "errors/raised_again",
];

fn programs(folder: &str) -> Vec<(String, PathBuf, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/exceptions")
        .join(folder);
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("corpus folder") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "py") {
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            let src = std::fs::read_to_string(&path).expect("program");
            cases.push((format!("{folder}/{stem}"), path, src));
        }
    }
    assert!(!cases.is_empty(), "no programs in {folder}");
    cases.sort();
    cases
}

/// What CPython printed for this program.
fn expected(path: &Path) -> String {
    std::fs::read_to_string(path.with_extension("out"))
        .unwrap_or_else(|_| {
            panic!(
                "{}: no .out; run tools/check_exceptions.py --bless",
                path.display()
            )
        })
        .replace("\r\n", "\n")
}

#[test]
fn programs_p2w_matches_are_the_ones_listed() {
    let mut matching = Vec::new();
    for folder in [".", "missing_errors"] {
        for (name, path, src) in programs(folder) {
            let want = expected(&path);
            if matches!(probe(&src), Outcome::Value(got) if got == want.trim_end_matches('\n')) {
                matching.push(name);
            }
        }
    }
    for (name, path, src) in programs("errors") {
        let want = expected(&path);
        if matches!(probe(&src), Outcome::Trap(got) if got.trim() == want.trim()) {
            matching.push(name);
        }
    }
    assert_eq!(
        matching, MATCHES_TODAY,
        "left: what matches now; right: MATCHES_TODAY"
    );
}

/// The parser refuses these, so every surface does.
#[test]
fn what_is_refused_says_what_to_do() {
    for (name, _, src) in programs("refused") {
        let says = src
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("# refuses: "))
            .unwrap_or_else(|| panic!("{name}: the first line must be `# refuses: ...`"));
        match probe(&src) {
            Outcome::CompileError(e) if e.contains(says) => {}
            _ => panic!("{name}: should be refused with \"{says}\""),
        }
    }
}

/// The step debugger, stepped to the end: what it printed, and the message it
/// stopped with.
fn stepped(src: &str) -> (String, Option<String>) {
    let mut vm = rust_p2w::Vm::new(src).expect("compiles");
    let mut steps = 0;
    while vm.is_paused() && steps < 100_000 {
        vm.step();
        steps += 1;
    }
    let stopped = match vm.status() {
        rust_p2w::Status::Error { message, .. } => Some(message.clone()),
        _ => None,
    };
    (vm.output().to_string(), stopped)
}

#[test]
fn the_step_debugger_runs_them_too() {
    let mut wrong = Vec::new();
    for folder in [".", "missing_errors", "errors"] {
        for (name, path, src) in programs(folder) {
            let (out, stopped) = stepped(&src);
            let got = match stopped {
                Some(m) => format!("{out}\n{m}"),
                None => out,
            };
            if got.trim() != expected(&path).trim() {
                wrong.push(format!("{name}: {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}
