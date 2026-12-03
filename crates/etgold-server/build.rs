//! Compiles the true C variadic `qagame` syscall trampoline and guarded `vmMain` `setjmp`/`longjmp`
//! wrapper (`src/qagame_trampoline.c`) for `NativeGameHost` (#59).

fn main() {
    println!("cargo:rerun-if-changed=src/qagame_trampoline.c");

    cc::Build::new()
        .file("src/qagame_trampoline.c")
        .warnings(true)
        .compile("etgold_qagame_trampoline");
}
