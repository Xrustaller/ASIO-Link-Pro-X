mod resources;
fn main() {
    // Only the standalone EXE embeds the desktop manifest. The DLL inherits its host context.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        resources::embed(&[]);
        println!("cargo:rerun-if-changed=desktop.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}/desktop.manifest",
            env!("CARGO_MANIFEST_DIR")
        );
    }
}
