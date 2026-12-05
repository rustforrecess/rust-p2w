//! Link the compiled p2w program into the image.
//!
//! tools/esp32s3_build.sh compiles a program's LLVM IR with Espressif's
//! clang to an Xtensa object, renames its `main` to `p2w_program_main` (the
//! board layer has the real entry point), and points P2W_PROGRAM_OBJ at it.

fn main() {
    println!("cargo:rerun-if-env-changed=P2W_PROGRAM_OBJ");
    let obj = std::env::var("P2W_PROGRAM_OBJ").expect(
        "P2W_PROGRAM_OBJ must name the compiled program's object file \
         (build with tools/esp32s3_build.sh)",
    );
    println!("cargo:rerun-if-changed={obj}");
    println!("cargo:rustc-link-arg={obj}");
}
