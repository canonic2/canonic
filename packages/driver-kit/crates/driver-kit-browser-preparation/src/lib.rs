//! Select pinned browser artifacts and publish verified installations in a private cache.
pub use archive::matches_receipt;
#[cfg(unix)]
use canonic_driver_kit_host::lease;
use canonic_driver_kit_host::{artifacts, error, hex, process};
use error::{Error, Result};
use manifest::{Artifact, Host};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

mod archive;
mod firefox_capture;
pub mod manifest;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod windows;

pub use canonic_driver_kit_browser_wire::browser::preparation::CHROME_VERSION;
pub const NODE_VERSION: &str = "24.12.0";
pub const NODE_SHA256: &str = "cdd4fee89f17b91fb473a03d50ebbdef4f955740a79f8a9d8382db432198b0b7";
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    ChromeCdp,
    Playwright,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Chrome,
    Chromium,
    Firefox,
    Webkit,
}

impl Engine {
    pub fn backend(self) -> Backend {
        match self {
            Self::Chrome | Self::Chromium => Backend::ChromeCdp,
            _ => Backend::Playwright,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
            Self::Webkit => "webkit",
        }
    }
    pub fn revision(self) -> Option<&'static str> {
        match self {
            Self::Firefox => Some("1555"),
            Self::Webkit => Some("2370"),
            _ => None,
        }
    }
    pub fn pinned_version(self) -> Option<&'static str> {
        match self {
            Self::Chrome => Some(CHROME_VERSION),
            Self::Firefox => Some("157.0"),
            Self::Webkit => Some("27.2"),
            Self::Chromium => None,
        }
    }
}

fn macos_kernel_major() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let mut name = std::mem::MaybeUninit::<libc::utsname>::zeroed();
        // SAFETY: uname fills this correctly sized writable native structure.
        if unsafe { libc::uname(name.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: uname initialized the complete NUL-terminated release field.
        let name = unsafe { name.assume_init() };
        // SAFETY: the verified release field contains its terminating NUL.
        unsafe { std::ffi::CStr::from_ptr(name.release.as_ptr()) }
            .to_str()
            .ok()?
            .split_once('.')?
            .0
            .parse()
            .ok()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub fn bundle_host() -> Result<Host> {
    bundle_host_for(Host::current())
}

pub fn bundle_host_for(host: Option<Host>) -> Result<Host> {
    let host = host.ok_or_else(|| {
        Error::new(
            "HOST_UNAVAILABLE",
            "No pinned browser distribution for this host",
        )
    })?;
    if let Some(prerequisite) = host.missing_prerequisite() {
        return Err(Error::new("HOST_UNAVAILABLE", prerequisite));
    }
    Ok(host)
}

#[cfg(windows)]
pub fn private_tree(path: &Path) -> Result<()> {
    canonic_supervisor_kit::endpoint::prepare_directory(path)
        .map(drop)
        .map_err(|_| Error::new("BUNDLE_IO", "Browser cache must be private to this user"))
}

#[cfg(unix)]
pub fn private_tree(path: &Path) -> Result<()> {
    if path.exists() {
        return crate::artifacts::check_private_directory(path);
    }
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        private_tree(parent)?;
    }
    match crate::artifacts::directory(path) {
        Ok(()) => Ok(()),
        Err(_) if path.exists() => crate::artifacts::check_private_directory(path),
        Err(error) => Err(error),
    }
}

pub async fn acquire(
    root: &Path,
    artifact: &'static Artifact,
    download_runtime: bool,
) -> Result<()> {
    // Even if a cache disappears after the host preflight, do not start a
    // transfer without the request's download choice. The lock covers this check.
    install_with(root, artifact, |path, artifact| async move {
        if !download_runtime {
            return Err(Error::new("BROWSER_DOWNLOAD_REQUIRED", "Browser cache changed. Check the runtime size with browser_doctor before reconnecting.")
                .details(json!({"artifact":artifact.id,"downloadBytes":artifact.bytes})));
        }
        download(path, artifact).await
    }).await
}

async fn download(path: PathBuf, artifact: &'static Artifact) -> Result<()> {
    let path = path
        .to_str()
        .ok_or_else(|| Error::invalid("Private cache path is not UTF-8"))?;
    #[cfg(unix)]
    let curl = Path::new("/usr/bin/curl");
    #[cfg(windows)]
    let curl = windows::system_directory()?.join("curl.exe");
    let arguments = [
        #[cfg(windows)]
        "--disable",
        "--fail",
        "--location",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "240",
        "--max-filesize",
        &artifact.bytes.to_string(),
        "--output",
        path,
        artifact.url,
    ];
    crate::process::run(curl,&arguments,Duration::from_secs(245),8192).await
        .map(|_| ())
        .map_err(|cause|Error::new("BROWSER_DOWNLOAD_FAILED","Cannot download the pinned browser dependency; inspect the host network, proxy and disk space").details(json!({"artifact":artifact.id,"cause":cause})))
}

/// Tests replace only the byte-acquisition boundary; locking, checksum,
/// extraction, publication and offline verification remain the production path.
async fn install_with<F, Fut>(root: &Path, artifact: &'static Artifact, download: F) -> Result<()>
where
    F: FnOnce(PathBuf, &'static Artifact) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let deadline = Instant::now() + Duration::from_secs(600);
    let _lock = loop {
        #[cfg(unix)]
        let locked = crate::lease::ControlLease::acquire(&format!(
            "browser-install:{}:{}",
            root.display(),
            artifact.id
        ));
        #[cfg(windows)]
        let locked = windows::lock(root, artifact.id);
        match locked {
            Ok(lock) => break lock,
            Err(error) if error.code == "TARGET_BUSY" && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(error) => return Err(error),
        }
    };
    let destination = root.join(artifact.directory);
    if destination.exists() {
        let path = destination.clone();
        return tokio::task::spawn_blocking(move || archive::verify_install(&path, artifact))
            .await
            .map_err(|_| Error::new("BUNDLE_INVALID", "Private browser validation stopped"))?;
    }
    let staging = root.join(format!(".{}-{}.partial", artifact.id, uuid::Uuid::new_v4()));
    private_tree(&staging)?;
    let guard = Staging(staging);
    let downloaded = guard.0.join("archive");
    download(downloaded.clone(), artifact).await?;
    // The blocking worker owns staging and the installation lock across caller
    // cancellation; a second extractor cannot publish over unfinished work.
    tokio::task::spawn_blocking(move || {
        let _lock = _lock;
        let guard = guard;
        archive::verify_download(&downloaded, artifact)?;
        let extracted = guard.0.join("contents");
        private_tree(&extracted)?;
        archive::extract(&downloaded, &extracted, artifact.zip)?;
        firefox_capture::apply(&extracted, artifact)?;
        archive::seal(&extracted, artifact)?;
        let parent = destination
            .parent()
            .ok_or_else(|| Error::invalid("Missing cache parent"))?;
        private_tree(parent)?;
        #[cfg(windows)]
        crate::artifacts::windows::publish(&extracted, &destination, false)
            .map_err(|error| Error::new("BUNDLE_PUBLISH_FAILED", error.to_string()))?;
        #[cfg(unix)]
        {
            fs::rename(&extracted, &destination)
                .map_err(|error| Error::new("BUNDLE_PUBLISH_FAILED", error.to_string()))?;
            crate::artifacts::sync(&fs::File::open(parent).map_err(archive::io)?)
                .map_err(archive::io)?;
            crate::artifacts::sync(
                &fs::File::open(guard.0.parent().expect("Browser cache parent"))
                    .map_err(archive::io)?,
            )
            .map_err(archive::io)?;
        }
        Ok(())
    })
    .await
    .map_err(|_| {
        Error::new(
            "BUNDLE_PUBLISH_FAILED",
            "Private browser publication stopped",
        )
    })?
}

struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
