//! Binds shared installation receipts to Shield's installed command.
use super::{RESIDENT, Result};
use canonic_mcp_kit::worker::installation::{self, Image};
use canonic_process_kit::endpoint::local_path;
use std::{
    io,
    path::{Path, PathBuf},
};

const STORE: &str = ".shield-mcp";
const EXECUTABLE: &str = if cfg!(windows) {
    "shield.exe"
} else {
    "shield"
};

pub(super) fn anchor() -> Result<PathBuf> {
    Ok(local_path(std::env::current_exe()?.canonicalize()?)?)
}

pub(super) fn read(anchor: &Path) -> io::Result<Option<Image>> {
    installation::read(anchor, STORE, EXECUTABLE)
}

pub(super) fn newer(anchor: &Path, build: &str) -> io::Result<Option<Image>> {
    installation::read_newer(anchor, STORE, EXECUTABLE, build)
}

pub(in crate::mcp_io) fn publish(installed: &Path) -> Result<()> {
    if !installed.is_absolute() || local_path(installed.canonicalize()?)? != anchor()? {
        return Err("publication must run the installed executable at its absolute path".into());
    }
    installation::publish(
        installed,
        STORE,
        EXECUTABLE,
        env!("CARGO_PKG_VERSION"),
        RESIDENT,
    )?;
    Ok(())
}
