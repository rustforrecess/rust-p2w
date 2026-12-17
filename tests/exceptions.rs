//! What `try` / `except` must do, as programs (docs/EXCEPTIONS.md): here in
//! the browser's engine and the step debugger, and on native in
//! tools/native_run.sh.
//!
//! - `tests/exceptions/*.py` print exactly NAME.out, which
//!   tools/check_exceptions.py writes by running them under CPython.
//! - `missing_errors/` is the same, for errors CPython raises where p2w
//!   carries on with a value or stops without a class.
//! - `errors/` end in an uncaught error: NAME.out is what they print, then a
//!   blank line and the last line of CPython's traceback.
//! - `refused/` are valid Python that p2w must refuse. The first line of
//!   each, `# refuses: ...`, is part of the message it must give.

mod common;

use common::{Outcome, probe};
use std::path::{Path, PathBuf};

/// Not in the browser test: its host has no files.
const NEEDS_FILES: &[&str] = &["./missing_file"];

/// What the step debugger can't run yet: `sorted(key=...)`, which it says, and
/// `==` of a class inside `list.index`, which it gets wrong.
const DEBUGGER_GAPS: &[&str] = &[
    "./containers_after_a_failure",
    "./errors_from_special_methods",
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
fn the_browser_engine_does_what_cpython_does() {
    let mut wrong = Vec::new();
    for folder in [".", "missing_errors", "errors"] {
        for (name, path, src) in programs(folder) {
            let got = match probe(&src) {
                Outcome::Value(got) if folder != "errors" => got,
                Outcome::Trap(got) if folder == "errors" => got,
                Outcome::Value(got) => format!("didn't stop: {got}"),
                Outcome::Trap(got) => format!("stopped: {got}"),
                Outcome::CompileError(e) => format!("refused: {e}"),
            };
            if got.trim() != expected(&path).trim() && !NEEDS_FILES.contains(&name.as_str()) {
                wrong.push(format!("{name}: {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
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
            let right = got.trim() == expected(&path).trim();
            let gap = DEBUGGER_GAPS.contains(&name.as_str());
            if right && gap {
                wrong.push(format!("{name}: right now, so no longer a gap"));
            } else if !right && !gap {
                wrong.push(format!("{name}: {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}
