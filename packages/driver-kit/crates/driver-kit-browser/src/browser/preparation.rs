//! Pinned private runtime acquisition; discovery never downloads or executes.

use super::{contract::Engine, driver::DiagnosticBundle};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

mod archive;
mod channels;
mod firefox_capture;
mod manifest;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub(super) mod windows;
pub use channels::Channel;
use manifest::{Artifact, Host};

#[cfg(target_os = "linux")]
pub(super) fn linux_bundle_host() -> bool {
    matches!(Host::current(), Some(Host::LinuxX64(_)))
}

#[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
pub(super) fn macos_bundle_host() -> bool {
    Host::current().is_some_and(Host::is_macos)
}

/// macOS or Linux: the hosts whose owned launch needs no Windows console checks.
pub(super) fn unix_bundle_host() -> bool {
    Host::current().is_some_and(unix_host)
}

fn unix_host(host: Host) -> bool {
    host.is_macos() || matches!(host, Host::LinuxX64(_))
}

pub(super) fn windows_bundle_host() -> bool {
    bundle_host().is_ok_and(Host::is_windows)
}

pub(super) fn host_prerequisite() -> Option<&'static str> {
    Host::current().and_then(Host::missing_prerequisite)
}

pub fn macos_arm64_bundle_host() -> bool {
    matches!(Host::current(), Some(Host::Macos15Arm64))
}

pub fn windows_arm64_bundle_host() -> bool {
    matches!(
        Host::current(),
        Some(Host::WindowsArm64 {
            x64_emulation: true
        })
    )
}

pub fn root() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("TESTRUN_BROWSER_ROOT") {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(Error::invalid("TESTRUN_BROWSER_ROOT must be absolute"));
        }
        return Ok(root);
    }
    let host = Host::current().unwrap_or(Host::Macos15X64);
    let root = if cfg!(windows) {
        dirs::data_local_dir().map(|path| path.join("Testrun/browser-bundles"))
    } else {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".local/share/testrun/browser-bundles"))
    };
    root.map(|root| root.join(format!("v1-{}", host.bundle_label())))
        .ok_or_else(|| Error::new("HOST_IO", "Cannot locate the private browser cache"))
}

fn supported_host(host: Option<Host>, engine: Engine) -> Option<Host> {
    host.filter(|host| engine.pinned_version().is_some() && host.missing_prerequisite().is_none())
}

pub(super) fn host_capabilities(engine: Engine) -> Value {
    capabilities_for_host(Host::current(), engine)
}

fn capabilities_for_host(host: Option<Host>, engine: Engine) -> Value {
    capabilities_for_session(host, engine, super::processes::windows_console_session)
}

fn capabilities_for_session(
    host: Option<Host>,
    engine: Engine,
    in_windows_console: impl FnOnce() -> bool,
) -> Value {
    let windows_arm64 = match host {
        Some(Host::WindowsArm64 { x64_emulation }) => Some(x64_emulation),
        _ => None,
    };
    let host = supported_host(host, engine);
    let mut capabilities = super::contract::capabilities(engine, host.is_some_and(unix_host));
    capabilities["host"] = json!(host.map(Host::label));
    if let Some(available) = windows_arm64 {
        capabilities["bundle"] =
            json!({"architecture":"x64","execution":"emulated","available":available});
    }
    if matches!(host, Some(Host::Macos15Arm64)) {
        capabilities["lifecycle"]["acceptance"] = json!("pending-native-arm64");
        capabilities["preview"]["acceptance"] = json!("pending-native-arm64");
    }
    if matches!(host, Some(Host::LinuxX64(_))) {
        capabilities["lifecycle"]["acceptance"] = json!("pending-installed-linux");
        capabilities["lifecycle"]["headedPrerequisite"] = json!(if engine == Engine::Firefox {
            "manager-x11-graphical-session"
        } else {
            "manager-graphical-session"
        });
        capabilities["lifecycle"]["processContainment"] =
            json!(super::processes::linux_containment());
        capabilities["preview"]["acceptance"] = json!("pending-installed-linux");
        #[cfg(target_os = "linux")]
        {
            let available = super::recording::available();
            capabilities["recording"] = json!(available);
            capabilities["recordingScope"]["available"] = json!(available);
            capabilities["recordingScope"]["backend"] = json!("linux-gstreamer");
            capabilities["recordingScope"]["prerequisite"] = json!(
                "GStreamer base, good, bad, ugly and libav plugins (x264enc, h264parse, mp4mux, qtdemux, avdec_h264)"
            );
        }
    }
    if host.is_some_and(Host::is_windows) {
        let mut modes = vec!["headless"];
        if in_windows_console() {
            modes.push("headed");
        }
        let acceptance = if windows_arm64.is_some() {
            "pending-native-arm64"
        } else {
            "fixture-only"
        };
        capabilities["lifecycle"] = json!({
            "available": true,
            "scope": "owned-launch",
            "modes": modes,
            "modesScope": "inspecting-process",
            "headedPrerequisite": "manager-active-windows-console-session",
            "acceptance": acceptance
        });
        capabilities["connectionModes"]["profiles"]
            .as_array_mut()
            .expect("Browser profile capability list")
            .insert(0, json!("isolated"));
        capabilities["persistent"] = json!(true);
        capabilities["remoteAttachment"] = json!(true);
        capabilities["pageInteraction"] = json!(true);
        capabilities["streaming"] = json!(true);
        capabilities["preview"]["available"] = json!(true);
        capabilities["preview"]["acceptance"] = json!("pending-installed-windows");
        capabilities["inputScope"]["viewerControl"] = json!(true);
        capabilities["sharedApi"]["viewerControl"] = json!(true);
        #[cfg(windows)]
        {
            let available = super::recording::available();
            capabilities["recording"] = json!(available);
            capabilities["recordingScope"]["available"] = json!(available);
            capabilities["recordingScope"]["backend"] = json!("windows-media-foundation");
            capabilities["recordingScope"]["acceptance"] = json!("pending-installed-windows");
        }
        if engine == Engine::Chrome {
            capabilities["pageReading"]["available"] = json!(true);
            capabilities["navigation"]["available"] = json!(true);
        }
    }
    capabilities
}

pub fn doctor(engine: Engine, include_details: bool) -> Result<Value> {
    doctor_at(Host::current(), &root()?, engine, include_details)
}

fn doctor_at(
    host: Option<Host>,
    root: &Path,
    engine: Engine,
    include_details: bool,
) -> Result<Value> {
    let supported = supported_host(host, engine).is_some();
    let artifacts = manifest::selected(host.unwrap_or(Host::Macos15X64), engine)?;
    let mut missing = Vec::new();
    let mut cache_mismatches = Vec::new();
    let prerequisite = host.and_then(Host::missing_prerequisite);
    if host.is_some() && prerequisite.is_none() {
        for artifact in artifacts {
            let receipt = root.join(artifact.directory).join("verified.json");
            if !receipt.is_file() {
                missing.push(artifact);
                continue;
            }
            let matches = crate::artifacts::read_private_file(&receipt, 4096)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .is_some_and(|record| archive::matches_receipt(&record, artifact));
            if !matches {
                cache_mismatches.push(artifact.id);
            }
        }
    }
    let state = if !supported {
        "unsupported_host"
    } else if !cache_mismatches.is_empty() {
        "cache_mismatch"
    } else if missing.is_empty() {
        "prepared_unchecked"
    } else {
        "not_prepared"
    };
    let mut result = json!({"engine":engine,"backend":engine.backend(),"hostSupported":supported,
        "state":state,
        "missing":missing.iter().map(|a|json!({"id":a.id,"bytes":a.bytes,"url":a.url})).collect::<Vec<_>>(),
        "downloadBytes":missing.iter().map(|a|a.bytes).sum::<u64>()});
    if let Some(prerequisite) = prerequisite {
        result["hostPrerequisite"] = json!(prerequisite);
    }
    if !cache_mismatches.is_empty() {
        result["cacheMismatches"] = json!(cache_mismatches);
    }
    if include_details {
        result["capabilities"] = capabilities_for_host(host, engine);
    }
    if engine == Engine::Chrome {
        result["installedChannels"] = json!(Channel::ALL.map(|channel| channel.status(supported)));
    }
    Ok(result)
}

pub async fn prepare(engine: Engine, progress: impl Fn(&str)) -> Result<DiagnosticBundle> {
    prepare_in(&root()?, engine, progress, true).await
}

pub(super) fn matches_node_identity(bundle: &DiagnosticBundle) -> bool {
    bundle_host().is_ok_and(|host| bundle.identity().node_sha256 == host.node_executable_sha256())
}

/// A verified private Chrome executable. Construction is restricted to the
/// acquisition owner so ambient installed browsers cannot become launch input.
#[derive(Clone)]
pub struct ChromeBundle {
    pub(super) executable: PathBuf,
    pub(super) installed: Option<channels::Installed>,
}

pub use canonic_driver_kit_browser_wire::browser::preparation::CHROME_VERSION;

#[cfg(feature = "acceptance-browser-public")]
#[doc(hidden)]
pub fn checkpoint_artifacts(root: &Path) -> [PathBuf; 3] {
    let host = bundle_host().expect("Checkpoint runs on a pinned browser bundle host");
    let node = host.node();
    let chrome = host.chrome();
    [
        root.join(node.directory).join(node.entry),
        root.join(manifest::CORE.directory).join("package"),
        root.join(chrome.directory).join(chrome.entry),
    ]
}

pub fn chrome_identity() -> Value {
    let Ok(host) = bundle_host() else {
        return Value::Null;
    };
    let chrome = host.chrome();
    json!({"version":CHROME_VERSION,"archiveSha256":chrome.sha256,"archiveBytes":chrome.bytes,
        "source":chrome.url,"host":host.label(),"artifact":chrome.id})
}

pub async fn prepare_chrome(progress: impl Fn(&str)) -> Result<ChromeBundle> {
    chrome_for_connection(progress, true).await
}

pub(super) async fn chrome_for_connection(
    progress: impl Fn(&str),
    download_runtime: bool,
) -> Result<ChromeBundle> {
    let host = bundle_host()?;
    let chrome = host.chrome();
    let root = root()?;
    private_tree(&root)?;
    progress(chrome.id);
    acquire(&root, chrome, download_runtime).await?;
    Ok(ChromeBundle {
        executable: root.join(chrome.directory).join(chrome.entry),
        installed: None,
    })
}

pub(super) async fn prepare_in(
    root: &Path,
    engine: Engine,
    progress: impl Fn(&str),
    download_runtime: bool,
) -> Result<DiagnosticBundle> {
    if engine.backend() != super::contract::Backend::Playwright {
        return Err(Error::new(
            "BACKEND_UNAVAILABLE",
            "Select native Chrome preparation for this engine",
        ));
    }
    let host = bundle_host()?;
    let node = host.node();
    let artifacts = manifest::selected(host, engine)?;
    private_tree(root)?;
    for artifact in artifacts {
        progress(artifact.id);
        acquire(root, artifact, download_runtime).await?;
    }
    let mut bundle = DiagnosticBundle::inspect(
        &root.join(node.directory).join(node.entry),
        &root.join(manifest::CORE.directory).join("package"),
        &root.join(host.browsers_directory(engine)),
        Instant::now() + Duration::from_secs(30),
    )
    .await
    .map_err(|error| {
        Error::new(
            "BUNDLE_INVALID",
            "The prepared driver does not match its pinned identity",
        )
        .details(json!({"cause":error.to_string()}))
    })?;
    if matches!(host, Host::LinuxX64(_)) && engine == Engine::Firefox {
        bundle.verify_linux_firefox_capture();
    }
    if let Some(platform) = host.playwright_platform() {
        bundle.select_platform(platform);
    }
    Ok(bundle)
}

fn bundle_host() -> Result<Host> {
    bundle_host_for(Host::current())
}

fn bundle_host_for(host: Option<Host>) -> Result<Host> {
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
pub(super) fn private_tree(path: &Path) -> Result<()> {
    canonic_supervisor_kit::endpoint::prepare_directory(path)
        .map(drop)
        .map_err(|_| Error::new("BUNDLE_IO", "Browser cache must be private to this user"))
}

#[cfg(unix)]
pub(super) fn private_tree(path: &Path) -> Result<()> {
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

async fn acquire(root: &Path, artifact: &'static Artifact, download_runtime: bool) -> Result<()> {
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
