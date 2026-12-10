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

/// A `+` chain is one flat node (`ExprKind::Chain`), so its length no
/// longer costs stack: 10,000 terms through every surface in 1 MB. Before
/// the flat node, both compilers overflowed between 100 and 200 terms. A
/// new pass that recurses once per term fails here, not in an IDE.
#[test]
fn a_ten_thousand_term_chain_fits_every_surface() {
    on_one_mb(|| {
        let src = chain(10_000);
        crate::compile_to_wat(&src).expect("wasm");
        crate::compile_to_llvm_ir(&src).expect("native");
        let mut vm = crate::debug::Vm::new(&src).expect("stepper");
        while vm.is_paused() {
            vm.step();
        }
        crate::blockly::to_blockly_json(&src).expect("blocks");
        crate::evidence::concept_evidence(&src);
        crate::roles::variable_roles(&src);
    });
}

#[test]
fn a_long_plus_chain_steps_in_a_small_stack() {
    on_one_mb(|| {
        crate::debug::Vm::new(&chain(60)).expect("stepper");
    });
}
