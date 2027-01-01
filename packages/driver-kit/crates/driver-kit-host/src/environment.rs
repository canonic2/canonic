//! Process defaults for native workers shared by a host application.
use crate::error::{Error, Result};
use std::{path::PathBuf, sync::OnceLock};

/// Install once at executable startup, before constructing any drivers.
/// Driver Kit uses its own identity and private directories when omitted.
pub struct Settings {
    pub client_name: String,
    pub client_version: String,
    pub data_root: fn() -> Result<PathBuf>,
    /// Explicit directory containing this host's selected browser bundle.
    pub browser_root: Option<PathBuf>,
    /// Directory under which the platform-specific bundle is selected.
    pub browser_cache: Option<PathBuf>,
    pub runner_cache: Option<PathBuf>,
    pub emulator: Option<PathBuf>,
    pub adb: PathBuf,
    pub xcrun: PathBuf,
    pub simulator_device_set: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            client_name: "canonic-driver-kit".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            data_root: default_root,
            browser_root: None,
            browser_cache: None,
            runner_cache: None,
            emulator: None,
            adb: "adb".into(),
            xcrun: "/usr/bin/xcrun".into(),
            simulator_device_set: None,
        }
    }
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

pub fn configure(settings: Settings) -> Result<()> {
    SETTINGS
        .set(settings)
        .map_err(|_| Error::new("ALREADY_CONFIGURED", "Driver settings are already in use"))
}

pub fn settings() -> &'static Settings {
    SETTINGS.get_or_init(Settings::default)
}

pub fn data_root() -> Result<PathBuf> {
    (settings().data_root)()
}

fn default_root() -> Result<PathBuf> {
    #[cfg(unix)]
    {
        // SAFETY: read-only query of the calling user identity.
        let uid = unsafe { libc::geteuid() };
        Ok(PathBuf::from("/tmp").join(format!("canonic-driver-kit-{uid}")))
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir()
            .map(|path| path.join("CanonicDriverKit").join("qa"))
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
