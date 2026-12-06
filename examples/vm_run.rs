//! Run a program from stdin in the Stepper's Vm and print its output, so the
//! third surface can be compared with CPython the way `p2w run` (WASM) and
//! `emit_ll` (native) are.
//!
//! `cargo run --example vm_run < program.py`

use std::io::Read;

fn main() {
    let mut src = String::new();
    std::io::stdin()
        .read_to_string(&mut src)
        .expect("read stdin");
    let mut vm = match rust_p2w::Vm::new(&src) {
        Ok(vm) => vm,
        Err(e) => {
            println!("compile error: {e}");
            std::process::exit(1);
        }
    };
    while vm.is_paused() {
        vm.step();
    }
    print!("{}", vm.output());
    if *vm.status() != rust_p2w::Status::Finished {
        println!("[{:?}]", vm.status());
    }
}
