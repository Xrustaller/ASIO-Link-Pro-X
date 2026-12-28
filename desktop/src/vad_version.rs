//! File on disk only. Do not query or open the running kernel device.
use super::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Legacy,
    Fixed,
    Other,
}

impl Version {
    pub fn label(self) -> &'static str {
        match self {
            Self::Legacy => "2.4.3.1",
            Self::Fixed => "2.4.4.2",
            Self::Other => "—",
        }
    }
}

fn identify(bytes: &[u8]) -> Version {
    use windows::Win32::Security::Cryptography::CryptHashCertificate2;
    // Only the two packaged binaries have known labels. File size alone is ambiguous.
    const SHA256_BYTES: usize = 256 / u8::BITS as usize;
    let mut digest = [0u8; SHA256_BYTES];
    let mut digest_len = digest.len() as u32;
    if unsafe {
        CryptHashCertificate2(
            w!("SHA256"),
            0,
            None,
            Some(bytes),
            Some(digest.as_mut_ptr()),
            &mut digest_len,
        )
    }
    .is_err()
    {
        return Version::Other;
    }
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    match hex.as_str() {
        "622517c9811f514ac12462d568ae21dcb3233bd62b0a0d48f74e47df8732c503" => Version::Legacy,
        "ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27" => Version::Fixed,
        _ => Version::Other,
    }
}

pub fn installed() -> Version {
    let mut dir = [0u16; 512];
    let length =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) }
            as usize;
    if length == 0 || length >= dir.len() {
        return Version::Other;
    }
    let file = PathBuf::from(OsString::from_wide(&dir[..length])).join(r"drivers\asiovadpro.sys");
    std::fs::read(file).map_or(Version::Other, |bytes| identify(&bytes))
}

#[test]
fn known_packages_only() {
    assert_eq!(identify(&[0; 42984]), Version::Other);
    if let Some(expected) = std::env::var_os("ASIO_TEST_SYS") {
        assert_eq!(installed().label(), expected.to_string_lossy());
    }
}
