fn main() {
    println!("cargo:rerun-if-changed=res/slate.rc");
    println!("cargo:rerun-if-changed=res/slate.manifest");
    println!("cargo:rerun-if-changed=res/slate.ico");
    embed_resource::compile("res/slate.rc", embed_resource::NONE).manifest_required().unwrap();
}
