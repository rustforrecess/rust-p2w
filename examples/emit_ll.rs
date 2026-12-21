//! Read Python source on stdin, print the native-backend LLVM IR on stdout.
//! Used by tools/native_run.sh to drive the host run-oracle. With P2W_UNWIND=1,
//! every function checks for an error and can pass it on (src/unwind.rs); with
//! P2W_INJECT=1, the test host can also make any call fail.
use std::io::Read;

fn main() {
    let mut src = String::new();
    std::io::stdin()
        .read_to_string(&mut src)
        .expect("read stdin");
    let set = |name| std::env::var_os(name).is_some();
    let ir = if set("P2W_UNWIND") || set("P2W_INJECT") {
        rust_p2w::compile_to_llvm_ir_unwinding(&src, set("P2W_INJECT"))
    } else {
        rust_p2w::compile_to_llvm_ir(&src)
    };
    match ir {
        Ok(ir) => print!("{ir}"),
        Err(e) => {
            eprintln!("compile error: {e}");
            std::process::exit(1);
        }
    }
}
