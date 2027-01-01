fn main() {
    println!("cargo:rerun-if-changed=res/slate.rc");
    println!("cargo:rerun-if-changed=res/slate.manifest");
    println!("cargo:rerun-if-changed=res/slate.ico");
    println!("cargo:rerun-if-changed=res/file.ico");
    println!("cargo:rerun-if-changed=res/file-dark.ico");
    // The exe's version information, from Cargo.toml, so it's only ever written in one place.
    let version = env!("CARGO_PKG_VERSION");
    let numbers: Vec<&str> = version.split(['.', '-']).take(3).collect();
    let macros = [format!("SLATE_VERSION=\"{version}\""), format!("SLATE_VERSION_NUMBERS={},0", numbers.join(","))];
    // The DLLs Slate is linked to come from Windows' own folder, never from beside a copy of
    // Slate someone runs from their downloads.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    embed_resource::compile("res/slate.rc", &macros).manifest_required().unwrap();
}
