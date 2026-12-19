use std::{env, fs, path::PathBuf, process::Command};

pub fn embed(dll: bool) {
    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .join("desktop");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("product.res");
    for name in ["product.rc", "asiolink.ico", "resources.rs"] {
        println!("cargo:rerun-if-changed={}", dir.join(name).display());
    }
    println!("cargo:rerun-if-env-changed=RC");
    let rc = env::var_os("RC")
        .map(PathBuf::from)
        .or_else(|| {
            let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join(r"Windows Kits\10\bin");
            fs::read_dir(sdk)
                .ok()?
                .flatten()
                .map(|e| e.path().join(r"x64\rc.exe"))
                .filter(|p| p.is_file())
                .max()
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let mut cmd = Command::new(rc);
    cmd.current_dir(&dir).arg("/nologo");
    if dll {
        cmd.args(["/d", "DRIVER_DLL"]);
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numeric = version.replace('.', ",");
    let source = fs::read_to_string(dir.join("product.rc"))
        .unwrap()
        .replace("ASIO_VERSION_NUM", &format!("{numeric},0"))
        .replace("ASIO_VERSION_TEXT", &format!(r#""{version}\0""#));
    let input = out.with_extension("rc");
    fs::write(&input, source).unwrap();
    assert!(cmd
        .arg("/fo")
        .arg(&out)
        .arg(input)
        .status()
        .expect("Windows SDK rc.exe")
        .success());
    println!("cargo:rustc-link-arg={}", out.display());
}
