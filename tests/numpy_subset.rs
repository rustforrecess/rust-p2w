//! The NumPy subset (stdlib/ndarray.py, imported as `numpy`) against real
//! NumPy. Every tests/numpy/NAME.py must print exactly NAME.out, which
//! tools/check_numpy.py writes by running the program under CPython with
//! real NumPy. Checked here in the browser build (WASM-GC under wasmtime)
//! and the Stepper's Vm; tools/native_run.sh checks the native build.
//! tests/numpy/errors/NAME.py end in an uncaught error: NAME.out is what
//! they print, then a blank line and the last line of NumPy's traceback.

mod common;

use std::path::PathBuf;

fn corpus() -> Vec<(String, String, String)> {
    programs_in("tests/numpy")
}

fn error_corpus() -> Vec<(String, String, String)> {
    programs_in("tests/numpy/errors")
}

fn programs_in(folder: &str) -> Vec<(String, String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(folder);
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("tests/numpy") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "py") {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let src = std::fs::read_to_string(&path).expect("program");
            let want = std::fs::read_to_string(path.with_extension("out"))
                .unwrap_or_else(|_| panic!("{name}.out missing: run tools/check_numpy.py --bless"))
                .replace("\r\n", "\n");
            cases.push((name, src, want));
        }
    }
    assert!(!cases.is_empty(), "no programs in {folder}");
    cases.sort();
    cases
}

#[test]
fn numpy_programs_print_what_numpy_prints_in_the_browser_build() {
    for (name, src, want) in corpus() {
        match common::probe(&src) {
            // probe() drops the final newline.
            common::Outcome::Value(got) => {
                assert_eq!(got, want.trim_end_matches('\n'), "{name}")
            }
            common::Outcome::CompileError(e) => panic!("{name}: compile error: {e}"),
            common::Outcome::Trap(t) => panic!("{name}: trapped after printing:\n{t}"),
        }
    }
}

#[test]
fn numpy_programs_print_what_numpy_prints_in_the_stepper() {
    for (name, src, want) in corpus() {
        let mut vm = rust_p2w::Vm::new(&src).unwrap_or_else(|e| panic!("{name}: {e}"));
        while vm.is_paused() {
            vm.step();
        }
        assert_eq!(
            *vm.status(),
            rust_p2w::Status::Finished,
            "{name}: {:?}",
            vm.status()
        );
        assert_eq!(vm.output(), want, "{name}");
    }
}

#[test]
fn numpy_errors_stop_with_numpys_words_in_the_browser_build() {
    for (name, src, want) in error_corpus() {
        match common::probe(&src) {
            // probe() trims the output, so a trailing space (NumPy's shape
            // message ends in one) is checked exactly by the Stepper test
            // below and by tools/native_run.sh, not here.
            common::Outcome::Trap(got) => assert_eq!(got, want.trim(), "{name}"),
            common::Outcome::Value(out) => panic!("{name}: ran to the end, printing:\n{out}"),
            common::Outcome::CompileError(e) => panic!("{name}: compile error: {e}"),
        }
    }
}

#[test]
fn numpy_errors_stop_with_numpys_words_in_the_stepper() {
    for (name, src, want) in error_corpus() {
        let mut vm = rust_p2w::Vm::new(&src).unwrap_or_else(|e| panic!("{name}: {e}"));
        while vm.is_paused() {
            vm.step();
        }
        let rust_p2w::Status::Error { message, .. } = vm.status() else {
            panic!("{name}: should stop with an error, got {:?}", vm.status());
        };
        assert_eq!(format!("{}\n{message}\n", vm.output()), want, "{name}");
    }
}

/// Shapes NumPy would combine by broadcasting (a row against a matrix) but
/// this subset doesn't yet: an honest "not supported here yet", never
/// NumPy's "could not be broadcast", which would be false.
#[test]
fn shapes_numpy_could_broadcast_say_not_supported_yet() {
    let src = "import numpy as np\nm = np.array([[1, 2], [3, 4]])\nprint(m + np.array([10, 20]))\n";
    let want = "NotImplementedError: combining shapes (2,2) and (2,) (broadcasting) isn't supported here yet";
    match common::probe(src) {
        common::Outcome::Trap(got) => assert_eq!(got.trim(), want),
        common::Outcome::Value(out) => panic!("ran to the end, printing:\n{out}"),
        common::Outcome::CompileError(e) => panic!("compile error: {e}"),
    }
    let mut vm = rust_p2w::Vm::new(src).expect("compiles");
    while vm.is_paused() {
        vm.step();
    }
    let rust_p2w::Status::Error { message, .. } = vm.status() else {
        panic!("should stop with an error, got {:?}", vm.status());
    };
    assert_eq!(message, want);
}
