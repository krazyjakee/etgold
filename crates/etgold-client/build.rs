//! Embeds the ETGold icon, VERSIONINFO metadata, and Per-Monitor V2 DPI manifest into
//! `etgold.exe` on Windows builds (#139).

fn main() {
    // Emit an explicit rerun directive on all platforms so Cargo does not watch the entire
    // `crates/etgold-client/` tree on Linux/macOS and recompile the library on `main.rs` or
    // integration-test edits.
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=../../dist/icons/etgold.ico");
        println!("cargo:rerun-if-changed=../../dist/windows/etgold.manifest");

        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../dist/icons/etgold.ico");
        res.set_manifest_file("../../dist/windows/etgold.manifest");
        res.set("ProductName", "ETGold");
        res.set(
            "FileDescription",
            "ETGold — Wolfenstein: Enemy Territory Client",
        );
        res.set("OriginalFilename", "etgold.exe");
        res.set("InternalName", "etgold");
        res.set(
            "LegalCopyright",
            "Copyright (c) ETGold Contributors — Licensed under GNU GPL v3.0 or later",
        );
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resource metadata: {err}");
        }
    }
}
