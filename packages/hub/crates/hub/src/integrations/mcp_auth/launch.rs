//! How the headers helper or a command starts the manager: a detached process with a
//! minimal environment. Nothing registers the manager to start at login.

use super::home::{Home, Overrides};
use anyhow::{Context, Result};
use canonic_supervisor_kit::launch::Spawn;
use std::{ffi::OsString, fs};

/// Variables a detached manager keeps. A project manager started for an
/// on-call workspace launch inherits this per-user manager's search path.
#[cfg(unix)]
const KEPT: &[&str] = &["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR", "PATH"];
#[cfg(not(unix))]
const KEPT: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERDOMAIN",
];

/// A detached manager process with credential-store session variables,
/// optional Hub tracing and debug-build test overrides.
pub(crate) fn spawn(home: &Home, overrides: &Overrides) -> Result<Spawn> {
    home.private_dir(home.log().parent().context("Log has no parent")?)?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.log())
        .context("Open the manager log")?;
    let mut environment: Vec<(OsString, OsString)> = overrides.environment();
    if cfg!(debug_assertions)
        && let Some(value) = std::env::var_os(super::manager::TEST_EMPTY_GRACE)
    {
        environment.push((super::manager::TEST_EMPTY_GRACE.into(), value));
    }
    #[cfg(target_os = "macos")]
    if let Some(value) = crate::execution::process::ownership::inherited() {
        environment.push((crate::execution::process::ownership::VARIABLE.into(), value));
    }
    if let Some(value) = std::env::var_os(crate::interface::trace::VARIABLE) {
        environment.push((crate::interface::trace::VARIABLE.into(), value));
    }
    for &name in KEPT {
        if let Some(value) = std::env::var_os(name) {
            environment.push((name.into(), value));
        }
    }
    Ok(Spawn {
        args: vec![
            "mcp".into(),
            "auth".into(),
            "manager".into(),
            "serve".into(),
        ],
        environment,
        log,
        directory: home.dir().to_path_buf(),
    })
}
