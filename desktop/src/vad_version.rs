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
    let mut sha = [0u8; 32];
    let mut len = 32;
    if unsafe {
        CryptHashCertificate2(
            w!("SHA256"),
            0,
            None,
            Some(bytes),
            Some(sha.as_mut_ptr()),
            &mut len,
        )
    }
    .is_err()
    {
        return Version::Other;
    }
    let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    match hex.as_str() {
        "622517c9811f514ac12462d568ae21dcb3233bd62b0a0d48f74e47df8732c503" => Version::Legacy,
        "ea438781557df6f74d12a7db1d53108d9631995cdda0c669c40e8051ced1dd27" => Version::Fixed,
        _ => Version::Other,
    }
}
pub fn installed() -> Version {
    let mut dir = [0u16; 512];
    let n =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) }
            as usize;
    if n == 0 || n >= dir.len() {
        return Version::Other;
    }
    let file = PathBuf::from(OsString::from_wide(&dir[..n])).join(r"drivers\asiovadpro.sys");
    std::fs::read(file).map_or(Version::Other, |b| identify(&b))
}
#[test]
fn known_packages_only() {
    assert_eq!(identify(&[0; 42984]), Version::Other);
    if let Some(expected) = std::env::var_os("ASIO_TEST_SYS") {
        assert_eq!(installed().label(), expected.to_string_lossy());
    }
}
