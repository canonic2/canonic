//! Pinned artifacts for Linux x86_64. Node and Chrome are generic Linux
//! builds; Firefox and WebKit follow the Ubuntu release Playwright selects.

use super::Artifact;
use crate::browser::preparation::firefox_capture;

pub(super) static NODE: Artifact = Artifact {
    id: "node-24.12.0-linux-x64",
    url: "https://nodejs.org/dist/v24.12.0/node-v24.12.0-linux-x64.tar.gz",
    sha256: "6159227e0af7d7c3c6bb2fa900452b04a6cb8841a702a79acc613209d70b04d0",
    bytes: 56_331_493,
    directory: "node-24.12.0",
    entry: "node-v24.12.0-linux-x64/bin/node",
    entry_sha256: Some("16143bdaa79716e871d3d9b2f50ce680bca293eba7f0c3fc1d004ed2258fc839"),
    zip: false,
    license: "node-v24.12.0-linux-x64/LICENSE",
};

/// Ubuntu 24.04 and later.
pub(super) static FIREFOX: Artifact = Artifact {
    id: firefox_capture::ARTIFACT,
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/firefox/1555/firefox-ubuntu-24.04.zip",
    sha256: "564f74fa3c46cb83c6252145cf1569c95236c8c404d6a5a80cc736cf32265f0c",
    bytes: 116_377_639,
    directory: "browsers-linux-capture-v1/firefox-1555",
    entry: "firefox/firefox",
    entry_sha256: None,
    zip: true,
    license: "about:license (inside Firefox); https://www.mozilla.org/MPL/2.0/; modified capture source: chrome/juggler/content/TargetRegistry.js inside firefox/omni.ja; recipe: https://github.com/canonic2/canonic/tree/main/packages/testrun/crates/testrun-browser/src/browser/preparation",
};

/// Ubuntu 22.04 and other hosts with an older C library.
pub(super) static FIREFOX_UBUNTU22: Artifact = Artifact {
    id: firefox_capture::ARTIFACT_UBUNTU22,
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/firefox/1555/firefox-ubuntu-22.04.zip",
    sha256: "0a32f1f8d7e4170573435b4219eff8317e558750612b6355f18e9a4cb27e594b",
    bytes: 116_378_564,
    directory: "browsers-linux-capture-v1/firefox-1555",
    entry: "firefox/firefox",
    entry_sha256: None,
    zip: true,
    license: FIREFOX.license,
};

pub(super) static WEBKIT_UBUNTU22: Artifact = Artifact {
    id: "webkit-2370-ubuntu22-x64",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/webkit/2370/webkit-ubuntu-22.04.zip",
    sha256: "47c5e6ddae034a0a2d15ef8e8521008938a35925d4bd205966d3af30e0bd499f",
    bytes: 108_393_228,
    directory: "browsers/webkit-2370",
    entry: "pw_run.sh",
    entry_sha256: None,
    zip: true,
    license: "https://webkit.org/licensing-webkit/",
};

pub(super) static WEBKIT_UBUNTU24: Artifact = Artifact {
    id: "webkit-2370-ubuntu24-x64",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/webkit/2370/webkit-ubuntu-24.04.zip",
    sha256: "63b31a5d68d908d9aee2e445b88edc4c1e1d1eba488f5bd7e35668f91315b968",
    bytes: 108_122_739,
    directory: "browsers/webkit-2370",
    entry: "pw_run.sh",
    entry_sha256: None,
    zip: true,
    license: "https://webkit.org/licensing-webkit/",
};

/// Ubuntu 26.04 and later.
pub(super) static WEBKIT: Artifact = Artifact {
    id: "webkit-2370-ubuntu26-x64",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/webkit/2370/webkit-ubuntu-26.04.zip",
    sha256: "d0667d52a00058b7fd8b5e338b54520bbb2c835c999f468790bec47df4534f01",
    bytes: 100_816_904,
    directory: "browsers/webkit-2370",
    entry: "pw_run.sh",
    entry_sha256: None,
    zip: true,
    license: "https://webkit.org/licensing-webkit/",
};

pub(super) static CHROME: Artifact = Artifact {
    id: "chrome-156.0.8078.47-linux-x64",
    url: "https://storage.googleapis.com/chrome-for-testing-public/156.0.8078.47/linux64/chrome-linux64.zip",
    sha256: "e6c94490f0b6b337225aeb2d2a5034858516b7017356980ba94f5176d8774a50",
    bytes: 200_206_486,
    directory: "browsers/chrome-156.0.8078.47",
    entry: "chrome-linux64/chrome",
    entry_sha256: None,
    zip: true,
    license: "https://www.google.com/intl/en/chrome/terms/; bundled chrome-linux64/ABOUT",
};
