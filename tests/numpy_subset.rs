//! The NumPy subset (stdlib/ndarray.py, imported as `numpy`) against real
//! NumPy. Every tests/numpy/NAME.py must print exactly NAME.out, which
//! tools/check_numpy.py writes by running the program under CPython with
//! real NumPy. Checked here in the browser build (WASM-GC under wasmtime)
//! and the Stepper's Vm; tools/native_run.sh checks the native build.

mod common;

use std::path::PathBuf;

fn corpus() -> Vec<(String, String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/numpy");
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
    assert!(!cases.is_empty(), "no programs in tests/numpy");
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
