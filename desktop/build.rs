mod resources;
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        resources::embed(false);
        println!("cargo:rerun-if-changed=desktop.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}/desktop.manifest",
            env!("CARGO_MANIFEST_DIR")
        );
    }
}
