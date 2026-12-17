//! Read Python source on stdin, print the native-backend LLVM IR on stdout.
//! Used by tools/native_run.sh to drive the host run-oracle. With P2W_UNWIND=1,
//! every function checks for an error and can pass it on (src/unwind.rs).
use std::io::Read;

fn main() {
    let mut src = String::new();
    std::io::stdin()
        .read_to_string(&mut src)
        .expect("read stdin");
    let compile = if std::env::var_os("P2W_UNWIND").is_some() {
        rust_p2w::compile_to_llvm_ir_unwinding
    } else {
        rust_p2w::compile_to_llvm_ir
    };
    match compile(&src) {
        Ok(ir) => print!("{ir}"),
        Err(e) => {
            eprintln!("compile error: {e}");
            std::process::exit(1);
        }
    }
}
