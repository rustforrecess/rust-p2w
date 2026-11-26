//! A long expression must compile in a small stack, on both backends.
//!
//! An unoptimized build once overflowed a 1 MB stack on a 9-term `+` chain
//! (WASM codegen's `value_expr` reserved 133 KB per call); Cargo.toml now
//! builds this crate at opt-level 1 in debug. These tests run the whole
//! pipeline on a 1 MB thread, the size of a Windows main thread, so a
//! regression shows up as an overflow here instead of in a student's IDE.
#![cfg(test)]

fn chain(n: usize) -> String {
    let mut e = String::from("\"a\"");
    for _ in 0..n {
        e.push_str(" + str(x)");
    }
    format!("x = 1\nprint({e})\n")
}

fn on_one_mb(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_long_plus_chain_compiles_for_the_browser_in_a_small_stack() {
    on_one_mb(|| {
        crate::compile_to_wat(&chain(60)).expect("wasm");
    });
}

#[test]
fn a_long_plus_chain_compiles_natively_in_a_small_stack() {
    on_one_mb(|| {
        crate::compile_to_llvm_ir(&chain(60)).expect("native");
    });
}

#[test]
fn a_long_plus_chain_steps_in_a_small_stack() {
    on_one_mb(|| {
        crate::debug::Vm::new(&chain(60)).expect("stepper");
    });
}
