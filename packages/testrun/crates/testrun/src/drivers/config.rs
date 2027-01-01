//! Product configuration for native workers and outbound MCP clients.
use canonic_driver_kit_host::environment::{Settings, configure};
use std::path::PathBuf;

pub fn configure_drivers() -> crate::error::Result<()> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    configure(Settings {
        client_name: "testrun".into(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        data_root,
        browser_root: std::env::var_os("TESTRUN_BROWSER_ROOT").map(PathBuf::from),
        browser_cache: if cfg!(windows) {
            dirs::data_local_dir().map(|root| root.join("Testrun/browser-bundles"))
        } else {
            home.as_ref()
                .map(|root| root.join(".local/share/testrun/browser-bundles"))
        },
        runner_cache: home.map(|root| root.join(".local/share/testrun/signed-runners")),
        emulator: std::env::var_os("TESTRUN_EMULATOR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        adb: std::env::var_os("TESTRUN_ADB").map_or_else(|| "adb".into(), PathBuf::from),
        xcrun: std::env::var_os("TESTRUN_XCRUN")
            .map_or_else(|| "/usr/bin/xcrun".into(), PathBuf::from),
        simulator_device_set: std::env::var_os("TESTRUN_SIMULATOR_DEVICE_SET").map(PathBuf::from),
    })
}

pub(crate) fn data_root() -> crate::error::Result<PathBuf> {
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
