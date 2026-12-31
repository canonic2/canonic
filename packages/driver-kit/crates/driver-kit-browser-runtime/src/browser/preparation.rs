//! Pinned private runtime acquisition; discovery never downloads or executes.

use super::{contract::Engine, driver::DiagnosticBundle};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

#[cfg(test)]
use canonic_driver_kit_browser_preparation::bundle_host_for;
use canonic_driver_kit_browser_preparation::{acquire, bundle_host, manifest, matches_receipt};
mod channels;
#[cfg(test)]
mod tests;
pub use canonic_driver_kit_browser_preparation::private_tree;
#[cfg(windows)]
pub use canonic_driver_kit_browser_preparation::windows;
pub use channels::Channel;
use manifest::Host;

#[cfg(target_os = "linux")]
pub fn linux_bundle_host() -> bool {
    matches!(Host::current(), Some(Host::LinuxX64(_)))
}

#[cfg(feature = "acceptance-browser-lifecycle")]
pub fn macos_bundle_host() -> bool {
    Host::current().is_some_and(Host::is_macos)
}

/// macOS or Linux: the hosts whose owned launch needs no Windows console checks.
pub fn unix_bundle_host() -> bool {
    Host::current().is_some_and(unix_host)
}

fn unix_host(host: Host) -> bool {
    host.is_macos() || matches!(host, Host::LinuxX64(_))
}

pub fn windows_bundle_host() -> bool {
    bundle_host().is_ok_and(Host::is_windows)
}

pub fn host_prerequisite() -> Option<&'static str> {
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
    let settings = canonic_driver_kit_host::environment::settings();
    // Standalone acceptance fixtures have no application startup to configure the driver.
    #[cfg(any(
        feature = "acceptance-browser-lifecycle",
        feature = "acceptance-browser-public"
    ))]
    let fixture = std::env::var_os("TESTRUN_BROWSER_ROOT").map(PathBuf::from);
    #[cfg(not(any(
        feature = "acceptance-browser-lifecycle",
        feature = "acceptance-browser-public"
    )))]
    let fixture = None;
    cache_root(settings, fixture)
}

fn cache_root(
    settings: &canonic_driver_kit_host::environment::Settings,
    fixture: Option<PathBuf>,
) -> Result<PathBuf> {
    if let Some(root) = settings.browser_root.as_ref().or(fixture.as_ref()) {
        if !root.is_absolute() {
            return Err(Error::invalid("Browser root must be absolute"));
        }
        return Ok(root.clone());
    }
    let host = Host::current().unwrap_or(Host::Macos15X64);
    let root = settings.browser_cache.clone().or_else(|| {
        if cfg!(windows) {
            dirs::data_local_dir().map(|path| path.join("CanonicDriverKit/browser-bundles"))
        } else {
            std::env::var_os("HOME").map(|home| {
                PathBuf::from(home).join(".local/share/canonic-driver-kit/browser-bundles")
            })
        }
    });
    root.map(|root| root.join(format!("v1-{}", host.bundle_label())))
        .ok_or_else(|| Error::new("HOST_IO", "Cannot locate the private browser cache"))
}

fn supported_host(host: Option<Host>, engine: Engine) -> Option<Host> {
    host.filter(|host| engine.pinned_version().is_some() && host.missing_prerequisite().is_none())
}

pub fn host_capabilities(engine: Engine) -> Value {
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
                .is_some_and(|record| matches_receipt(&record, artifact));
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

pub fn matches_node_identity(bundle: &DiagnosticBundle) -> bool {
    bundle_host().is_ok_and(|host| bundle.identity().node_sha256 == host.node_executable_sha256())
}

/// A verified private Chrome executable. Construction is restricted to the
/// acquisition owner so ambient installed browsers cannot become launch input.
#[derive(Clone)]
pub struct ChromeBundle {
    executable: PathBuf,
    installed: Option<channels::Installed>,
}

impl ChromeBundle {
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn installed(&self) -> Option<&channels::Installed> {
        self.installed.as_ref()
    }

    #[cfg(feature = "test-support")]
    pub fn fixture() -> Self {
        Self {
            executable: "/nonexistent/acme-chrome".into(),
            installed: None,
        }
    }
}

pub use canonic_driver_kit_browser_preparation::CHROME_VERSION;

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

pub async fn chrome_for_connection(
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

pub async fn prepare_in(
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

#[test]
fn acceptance_cache_is_explicit_and_never_falls_back_for_a_relative_path() {
    let settings = canonic_driver_kit_host::environment::Settings::default();
    let cache = std::env::temp_dir().join("owned-browser-fixture");
    assert_eq!(cache_root(&settings, Some(cache.clone())).unwrap(), cache);
    assert!(cache_root(&settings, Some("relative".into())).is_err());
}
