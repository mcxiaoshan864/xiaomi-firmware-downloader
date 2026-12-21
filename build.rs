fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.ico");
    let version = [
        concat!("KS_MAJOR=", env!("CARGO_PKG_VERSION_MAJOR")),
        concat!("KS_MINOR=", env!("CARGO_PKG_VERSION_MINOR")),
        concat!("KS_PATCH=", env!("CARGO_PKG_VERSION_PATCH")),
    ];
    embed_resource::compile("app.rc", version)
        .manifest_optional()
        .expect("failed to compile KiteSift Windows resources");
}
