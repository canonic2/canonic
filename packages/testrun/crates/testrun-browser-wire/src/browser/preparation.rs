//! Pinned wire identity and installed-channel protocol family. No discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Chrome,
    Msedge,
}
pub const CHROME_VERSION: &str = "156.0.8078.47";
pub fn version_major(version: &str) -> Option<u32> {
    if version.len() > 64
        || version.split('.').count() != 4
        || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let mut parts = version.split('.').map(str::parse::<u32>);
    let major = parts.next()?.ok()?;
    parts.all(|part| part.is_ok()).then_some(major)
}
