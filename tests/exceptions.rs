//! What `try` / `except` must do, as programs (docs/EXCEPTIONS.md). The native
//! backend runs them (tools/native_run.sh). The browser refuses `try` so far,
//! so this records that it runs none of them, and fails when that changes.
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
const MATCHES_TODAY: &[&str] = &[];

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
