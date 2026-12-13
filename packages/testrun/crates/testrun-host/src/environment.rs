//! Product host locations and wall-clock timestamps.
use std::path::PathBuf;
pub fn data_root() -> crate::error::Result<PathBuf> {
    if let Some(root) = std::env::var_os("TESTRUN_DATA_ROOT").filter(|root| !root.is_empty()) {
        return Ok(PathBuf::from(root));
    }
    #[cfg(unix)]
    {
        // SAFETY: read-only query of the calling user identity.
        let uid = unsafe { libc::geteuid() };
        Ok(PathBuf::from("/tmp").join(format!("testrun-qa-{uid}")))
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir()
            .map(|path| path.join("Testrun").join("qa"))
            .ok_or_else(|| {
                crate::error::Error::new(
                    "HOST_IO",
                    "Cannot locate this user's Windows local data directory",
                )
            })
    }
}
pub fn now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
