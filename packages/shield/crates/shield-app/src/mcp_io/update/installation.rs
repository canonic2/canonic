//! Binds shared installation receipts to Shield's installed command.
use super::{BUDGET, RESIDENT, Result};
use canonic_mcp_kit::worker::installation::{self, Image};
use canonic_supervisor_kit::endpoint::local_path;
use std::{
    io,
    path::{Path, PathBuf},
    time::Instant,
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

pub(super) fn checked_receipt(anchor: &Path) -> std::result::Result<Option<Image>, &'static str> {
    let Some(image) = installation::read(anchor, STORE, EXECUTABLE).map_err(
        |_| "The Shield MCP installation receipt is invalid, incompatible or unreadable.",
    )?
    else {
        return Ok(None);
    };
    let digest = installation::digest(anchor, Instant::now() + BUDGET).map_err(
        |_| "Shield could not verify the executable named by its MCP installation receipt.",
    )?;
    if image.build != env!("CARGO_PKG_VERSION") || image.digest != digest {
        return Err("The Shield MCP installation receipt differs from the running Shield build.");
    }
    if image.resident != RESIDENT {
        return Err("The Shield MCP installation receipt has a different resident contract.");
    }
    Ok(Some(image))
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

/// Write `anchor` and the receipt an installer would publish for it.
#[cfg(test)]
pub(crate) fn install_fixture(anchor: &Path, build: &str, resident: Option<&str>) -> Image {
    std::fs::write(anchor, build).unwrap();
    let digest = installation::digest(anchor, Instant::now() + BUDGET).unwrap();
    let receipt = Image {
        format: 1,
        anchor: anchor.into(),
        image: anchor
            .with_file_name(STORE)
            .join(&digest)
            .join(anchor.file_name().unwrap()),
        digest,
        build: build.into(),
        resident: resident.unwrap_or(RESIDENT).into(),
        wire: super::WIRE,
    };
    std::fs::write(
        installation::receipt_path(anchor),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn mcp_installation_receipt_reports_running_binary_mismatch() {
        let directory = tempfile::tempdir().unwrap();
        let directory = local_path(directory.path().canonicalize().unwrap()).unwrap();
        let anchor = directory.join(EXECUTABLE);
        fs::write(&anchor, b"shield build").unwrap();
        assert!(checked_receipt(&anchor).unwrap().is_none());

        let receipt = install_fixture(&anchor, env!("CARGO_PKG_VERSION"), None);
        assert_eq!(checked_receipt(&anchor), Ok(Some(receipt)));
        fs::write(&anchor, b"changed shield build").unwrap();
        assert_eq!(
            checked_receipt(&anchor),
            Err("The Shield MCP installation receipt differs from the running Shield build.")
        );
    }
}
