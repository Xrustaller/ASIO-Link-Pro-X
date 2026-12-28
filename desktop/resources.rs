use std::{env, fs, path::PathBuf, process::Command};

// The driver DLL and the standalone executable use the same product resources.
fn resource_compiler() -> PathBuf {
    env::var_os("RC")
        .map(PathBuf::from)
        .or_else(|| {
            let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join(r"Windows Kits\10\bin");
            fs::read_dir(sdk)
                .ok()?
                .flatten()
                .map(|entry| entry.path().join(r"x64\rc.exe"))
                .filter(|candidate| candidate.is_file())
                .max()
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"))
}

// This is specific to the two 4-bit DIBs in asiolink.ico. Keep the pixel
// indices and transparency masks intact by changing just the palette entries.
fn running_icon(mut icon: Vec<u8>) -> Vec<u8> {
    const ICONDIR_BYTES: usize = 6;
    const IMAGE_COUNT_OFFSET: usize = 4;
    const DIRECTORY_ENTRY_BYTES: usize = 16;
    const IMAGE_OFFSET_FIELD: usize = 12;
    const DIB_HEADER_BYTES: usize = 40;
    const BIT_DEPTH_OFFSET: usize = 14;
    const BITS_PER_PIXEL: u8 = 4;
    const PALETTE_ENTRIES: usize = 1 << BITS_PER_PIXEL;
    // Each RGBQUAD is blue, green, red and a reserved byte.
    const MAGENTA: [u8; 4] = [255, 0, 255, 0];
    const GREEN: [u8; 4] = [0, 255, 0, 0];

    let image_count =
        u16::from_le_bytes(icon[IMAGE_COUNT_OFFSET..ICONDIR_BYTES].try_into().unwrap());
    for index in 0..usize::from(image_count) {
        let entry = ICONDIR_BYTES + DIRECTORY_ENTRY_BYTES * index;
        let offset = entry + IMAGE_OFFSET_FIELD;
        let dib = u32::from_le_bytes(icon[offset..offset + size_of::<u32>()].try_into().unwrap())
            as usize;
        assert_eq!(icon[dib + BIT_DEPTH_OFFSET], BITS_PER_PIXEL);
        let palette_start = dib + DIB_HEADER_BYTES;
        let palette_end = palette_start + PALETTE_ENTRIES * MAGENTA.len();
        for color in icon[palette_start..palette_end].as_chunks_mut::<4>().0 {
            if *color == MAGENTA {
                *color = GREEN;
            }
        }
    }
    icon
}

pub fn embed(defines: &[&str]) {
    let resource_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .join("desktop");
    let compiled_resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("product.res");
    for name in ["product.rc", "asiolink.ico", "resources.rs"] {
        println!(
            "cargo:rerun-if-changed={}",
            resource_dir.join(name).display()
        );
    }
    println!("cargo:rerun-if-env-changed=RC");
    let mut compiler = Command::new(resource_compiler());
    compiler.current_dir(&resource_dir).arg("/nologo");
    for &define in defines {
        compiler.args(["/d", define]);
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    // VERSIONINFO expects four comma-separated words. The package version supplies three.
    let numeric_version = version.replace('.', ",");
    let mut source = fs::read_to_string(resource_dir.join("product.rc"))
        .unwrap()
        .replace("ASIO_VERSION_NUM", &format!("{numeric_version},0"))
        .replace("ASIO_VERSION_TEXT", &format!(r#""{version}\0""#));
    let active_icon = running_icon(fs::read(resource_dir.join("asiolink.ico")).unwrap());
    fs::write(compiled_resource.with_file_name("running.ico"), active_icon).unwrap();
    // product.rc defines idle icon 101. The tray switches to 102 on ASIO start.
    source.push_str("\n102 ICON \"running.ico\"\n");
    compiler.arg("/i").arg(compiled_resource.parent().unwrap());
    let generated_script = compiled_resource.with_extension("rc");
    fs::write(&generated_script, source).unwrap();
    assert!(compiler
        .arg("/fo")
        .arg(&compiled_resource)
        .arg(generated_script)
        .status()
        .expect("Windows SDK rc.exe")
        .success());
    println!("cargo:rustc-link-arg={}", compiled_resource.display());
}
