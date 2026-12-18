//! Release-selected source identities; no runtime latest/version resolution.
use super::*;

mod linux;
mod macos_arm64;
mod windows;

/// A detected host, named for the pinned bundle it selects. Detection admits
/// every Linux x86_64 distribution and release, mapping it to the nearest
/// Playwright build; it never refuses a release only because nobody verified it.
#[derive(Clone, Copy)]
pub(super) enum Host {
    Macos15Arm64,
    Macos15X64,
    LinuxX64(Linux),
    WindowsX64,
    #[cfg_attr(
        not(any(windows, test)),
        expect(dead_code, reason = "Detected only on Windows")
    )]
    WindowsArm64 {
        x64_emulation: bool,
    },
}

/// The Ubuntu release whose Playwright Firefox and WebKit builds a Linux host
/// uses, chosen the way the pinned Playwright maps distributions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Linux {
    Ubuntu22,
    Ubuntu24,
    Ubuntu26,
}

impl Linux {
    /// Ubuntu derivatives map by release, older Debian and Mint to the 22.04
    /// builds, and every other distribution to 24.04, as Playwright does.
    pub(super) fn from_os_release(release: &str) -> Self {
        let id = os_release_field(release, "ID=").unwrap_or_default();
        let major = os_release_field(release, "VERSION_ID=")
            .and_then(|version| version.split('.').next()?.parse::<u32>().ok());
        match (id, major) {
            ("ubuntu" | "pop" | "neon" | "tuxedo", Some(..24)) => Self::Ubuntu22,
            ("ubuntu" | "pop" | "neon" | "tuxedo", Some(24..26)) => Self::Ubuntu24,
            ("ubuntu" | "pop" | "neon" | "tuxedo", Some(_)) => Self::Ubuntu26,
            ("linuxmint", Some(..22)) | ("debian" | "raspbian", Some(..13)) => Self::Ubuntu22,
            _ => Self::Ubuntu24,
        }
    }
}

impl Host {
    pub(super) fn browsers_directory(self, engine: Engine) -> &'static str {
        if matches!(self, Self::LinuxX64(_)) && engine == Engine::Firefox {
            "browsers-linux-capture-v1"
        } else {
            "browsers"
        }
    }

    /// The supported bundle host, detected once per process.
    pub(super) fn current() -> Option<Self> {
        static HOST: std::sync::OnceLock<Option<Host>> = std::sync::OnceLock::new();
        *HOST.get_or_init(Self::detect)
    }

    fn detect() -> Option<Self> {
        if let Some(host) = super::super::processes::macos_kernel_major()
            .and_then(|major| Self::macos(std::env::consts::ARCH, major))
        {
            return Some(host);
        }
        #[cfg(windows)]
        if let Some(host) = super::windows::detect_host() {
            return Some(host);
        }
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            let release = std::fs::read_to_string("/etc/os-release")
                .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
                .unwrap_or_default();
            return Some(Self::LinuxX64(Linux::from_os_release(&release)));
        }
        None
    }

    pub(super) const fn is_macos(self) -> bool {
        matches!(self, Self::Macos15Arm64 | Self::Macos15X64)
    }

    /// The Linux platform Playwright must resolve its browser builds for, so
    /// a distribution or release it does not recognize uses these pinned
    /// builds. macOS and Windows hosts already resolve to them.
    pub(super) const fn playwright_platform(self) -> Option<&'static str> {
        match self {
            Self::LinuxX64(Linux::Ubuntu22) => Some("ubuntu22.04-x64"),
            Self::LinuxX64(Linux::Ubuntu24) => Some("ubuntu24.04-x64"),
            Self::LinuxX64(Linux::Ubuntu26) => Some("ubuntu26.04-x64"),
            _ => None,
        }
    }

    pub(super) const fn is_windows(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::WindowsArm64 { .. })
    }

    pub(super) const fn missing_prerequisite(self) -> Option<&'static str> {
        match self {
            Self::WindowsArm64 {
                x64_emulation: false,
            } => Some(
                "Managed browsers on Windows ARM64 require Windows 11 with x64 user-mode emulation available",
            ),
            _ => None,
        }
    }

    pub(super) fn macos(arch: &str, kernel_major: u32) -> Option<Self> {
        // Darwin 24 is the macOS 15 baseline of these pinned bundles.
        // A newer host can use the same architecture-specific distribution.
        match (arch, kernel_major) {
            ("aarch64", 24..) => Some(Self::Macos15Arm64),
            ("x86_64", 24..) => Some(Self::Macos15X64),
            _ => None,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Macos15Arm64 => "darwin-arm64-macos15",
            Self::Macos15X64 => "darwin-x64-macos15",
            Self::LinuxX64(Linux::Ubuntu22) => "linux-x64-ubuntu22.04",
            Self::LinuxX64(Linux::Ubuntu24) => "linux-x64-ubuntu24.04",
            Self::LinuxX64(Linux::Ubuntu26) => "linux-x64-ubuntu26.04",
            Self::WindowsX64 => "win32-x64",
            Self::WindowsArm64 { .. } => "win32-arm64",
        }
    }

    pub(super) const fn bundle_label(self) -> &'static str {
        match self {
            Self::WindowsArm64 { .. } => Self::WindowsX64.label(),
            _ => self.label(),
        }
    }

    pub(super) const fn node(self) -> &'static Artifact {
        match self {
            Self::Macos15Arm64 => &macos_arm64::NODE,
            Self::Macos15X64 => &NODE,
            Self::LinuxX64(_) => &linux::NODE,
            Self::WindowsX64 | Self::WindowsArm64 { .. } => &windows::NODE,
        }
    }

    pub(super) const fn node_executable_sha256(self) -> &'static str {
        self.node()
            .entry_sha256
            .expect("Pinned Node executable digest")
    }

    pub(super) const fn chrome(self) -> &'static Artifact {
        match self {
            Self::Macos15Arm64 => &macos_arm64::CHROME,
            Self::Macos15X64 => &CHROME,
            Self::LinuxX64(_) => &linux::CHROME,
            Self::WindowsX64 | Self::WindowsArm64 { .. } => &windows::CHROME,
        }
    }

    fn firefox(self) -> &'static Artifact {
        match self {
            Self::Macos15Arm64 => &macos_arm64::FIREFOX,
            Self::Macos15X64 => &FIREFOX,
            Self::LinuxX64(Linux::Ubuntu22) => &linux::FIREFOX_UBUNTU22,
            Self::LinuxX64(Linux::Ubuntu24 | Linux::Ubuntu26) => &linux::FIREFOX,
            Self::WindowsX64 | Self::WindowsArm64 { .. } => &windows::FIREFOX,
        }
    }

    fn webkit(self) -> &'static Artifact {
        match self {
            Self::Macos15Arm64 => &macos_arm64::WEBKIT,
            Self::Macos15X64 => &WEBKIT,
            Self::LinuxX64(Linux::Ubuntu22) => &linux::WEBKIT_UBUNTU22,
            Self::LinuxX64(Linux::Ubuntu24) => &linux::WEBKIT_UBUNTU24,
            Self::LinuxX64(Linux::Ubuntu26) => &linux::WEBKIT,
            Self::WindowsX64 | Self::WindowsArm64 { .. } => &windows::WEBKIT,
        }
    }
}

fn os_release_field<'a>(release: &'a str, key: &str) -> Option<&'a str> {
    release
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .map(|value| value.trim_matches('"'))
}

pub(super) struct Artifact {
    pub id: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
    pub directory: &'static str,
    pub entry: &'static str,
    pub entry_sha256: Option<&'static str>,
    pub zip: bool,
    pub license: &'static str,
}
pub(super) static NODE: Artifact = Artifact {
    id: "node-24.12.0-darwin-x64",
    url: "https://nodejs.org/dist/v24.12.0/node-v24.12.0-darwin-x64.tar.gz",
    sha256: "b82ea4c62fd08e250cab59d625e75d77cc5b0a3d60c6698ebee4545c88a169c5",
    bytes: 52376978,
    directory: "node-24.12.0",
    entry: "node-v24.12.0-darwin-x64/bin/node",
    entry_sha256: Some(super::super::contract::NODE_SHA256),
    zip: false,
    license: "node-v24.12.0-darwin-x64/LICENSE",
};
pub(super) static CORE: Artifact = Artifact {
    id: "playwright-core-1.64.1",
    url: "https://registry.npmjs.org/playwright-core/-/playwright-core-1.64.1.tgz",
    sha256: "3af03703c967c95037454f2283f709d53ce804a4776d4219d319f5bbcc2a0185",
    bytes: 3172161,
    directory: "playwright-core-1.64.1",
    entry: "package/cli.js",
    entry_sha256: None,
    zip: false,
    license: "package/LICENSE",
};
static FIREFOX: Artifact = Artifact {
    id: "firefox-1555-mac",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/firefox/1555/firefox-mac.zip",
    sha256: "ae2c6e477d4c5f59e76be39ca0db6c003e9bcf9bb9b3c4e13cf545275d6be388",
    bytes: 118829566,
    directory: "browsers/firefox-1555",
    entry: "firefox/Nightly.app/Contents/MacOS/firefox",
    entry_sha256: None,
    zip: true,
    license: "about:license (inside the Firefox distribution); https://www.mozilla.org/MPL/2.0/",
};
static WEBKIT: Artifact = Artifact {
    id: "webkit-2370-mac15",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/webkit/2370/webkit-mac-15.zip",
    sha256: "2b43c865db2c3a408736ff4a822f060570a6e3e52df7ed25d2ed5bc231be7e41",
    bytes: 88587279,
    directory: "browsers/webkit-2370",
    entry: "pw_run.sh",
    entry_sha256: None,
    zip: true,
    license: "https://webkit.org/licensing-webkit/; bundled WebInspectorUI.framework resources include third-party licenses",
};
pub(super) static CHROME: Artifact = Artifact {
    id: "chrome-156.0.8078.47-mac-x64",
    url: "https://storage.googleapis.com/chrome-for-testing-public/156.0.8078.47/mac-x64/chrome-mac-x64.zip",
    sha256: "5a38b8e3d621514fff0775dcae678a152ce378890188c88eef79fc97aa59fccd",
    bytes: 205405847,
    directory: "browsers/chrome-156.0.8078.47",
    entry: "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    entry_sha256: None,
    zip: true,
    license: "https://www.google.com/intl/en/chrome/terms/; bundled chrome-mac-x64/ABOUT",
};
pub(super) fn selected(host: Host, engine: Engine) -> Result<Vec<&'static Artifact>> {
    let browser = match engine {
        Engine::Firefox => host.firefox(),
        Engine::Webkit => host.webkit(),
        Engine::Chrome => return Ok(vec![host.chrome()]),
        Engine::Chromium => {
            return Err(Error::new(
                "BACKEND_UNAVAILABLE",
                "Select chrome for the pinned Chrome for Testing build",
            ));
        }
    };
    let mut artifacts = vec![host.node(), &CORE, browser];
    if host.is_windows() {
        artifacts.push(&windows::WINLDD);
    }
    Ok(artifacts)
}

pub(super) fn has_dependency_marker(artifact: &Artifact) -> bool {
    [
        FIREFOX.id,
        WEBKIT.id,
        macos_arm64::FIREFOX.id,
        macos_arm64::WEBKIT.id,
        linux::FIREFOX.id,
        linux::FIREFOX_UBUNTU22.id,
        linux::WEBKIT.id,
        linux::WEBKIT_UBUNTU22.id,
        linux::WEBKIT_UBUNTU24.id,
        windows::FIREFOX.id,
        windows::WEBKIT.id,
    ]
    .contains(&artifact.id)
}

pub(super) fn external_extensions_directory(artifact: &Artifact) -> Option<&'static str> {
    (artifact.id == linux::CHROME.id).then_some("chrome-linux64/extensions")
}
