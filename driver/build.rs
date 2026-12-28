#[path = "../desktop/resources.rs"]
mod resources;
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        resources::embed(&["DRIVER_DLL"]);
    }
}
