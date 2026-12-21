mod catalogs;
fn main() {
    catalogs::generate();
    println!("cargo:rerun-if-changed=vendor/r8brain");
    println!("cargo:rerun-if-changed=src/media/resample.cpp");
    cc::Build::new()
        .cpp(true)
        .include("vendor/r8brain")
        .flag_if_supported("/EHsc")
        .file("vendor/r8brain/r8bbase.cpp")
        .file("src/media/resample.cpp")
        .compile("network_src");
}
