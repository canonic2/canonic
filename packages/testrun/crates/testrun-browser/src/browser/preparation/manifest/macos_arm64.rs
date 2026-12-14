//! Pinned native ARM64 artifacts for macOS 15.

use super::Artifact;

pub(super) static NODE: Artifact = Artifact {
    id: "node-24.12.0-darwin-arm64",
    url: "https://nodejs.org/dist/v24.12.0/node-v24.12.0-darwin-arm64.tar.gz",
    sha256: "319f221adc5e44ff0ed57e8a441b2284f02b8dc6fc87b8eb92a6a93643fd8080",
    bytes: 51_204_299,
    directory: "node-24.12.0",
    entry: "node-v24.12.0-darwin-arm64/bin/node",
    entry_sha256: Some("90ee1d271eec831fd38d16c78c19cc36809548ac5cd034a6e0c10c4389c881ef"),
    zip: false,
    license: "node-v24.12.0-darwin-arm64/LICENSE",
};

pub(super) static FIREFOX: Artifact = Artifact {
    id: "firefox-1555-mac-arm64",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/firefox/1555/firefox-mac-arm64.zip",
    sha256: "72eb32289f368789786d16d252e8e4fef7b62ae721d57f82d3d6d9221d3fd2af",
    bytes: 110_873_383,
    directory: "browsers/firefox-1555",
    entry: "firefox/Nightly.app/Contents/MacOS/firefox",
    entry_sha256: Some("65f70a725a576763c36634d63407fad91d898d522f25a5ca9caf748b3e3be005"),
    zip: true,
    license: "about:license (inside the Firefox distribution); https://www.mozilla.org/MPL/2.0/",
};

pub(super) static WEBKIT: Artifact = Artifact {
    id: "webkit-2370-mac15-arm64",
    url: "https://cdn.playwright.dev/dbazure/download/playwright/builds/webkit/2370/webkit-mac-15-arm64.zip",
    sha256: "29be2be83e1a2d4c2ea9fad26ed57c77004991f191fa865cb7e612b097e34557",
    bytes: 82_182_599,
    directory: "browsers/webkit-2370",
    entry: "pw_run.sh",
    entry_sha256: Some("a85baad3d8c07173ac387a59b41500c382b21ed692afe0964d29aac247ccc63b"),
    zip: true,
    license: "https://webkit.org/licensing-webkit/; bundled WebInspectorUI.framework resources include third-party licenses",
};

pub(super) static CHROME: Artifact = Artifact {
    id: "chrome-156.0.8078.47-mac-arm64",
    url: "https://storage.googleapis.com/chrome-for-testing-public/156.0.8078.47/mac-arm64/chrome-mac-arm64.zip",
    sha256: "ad7f2b49a4dc679af286b1b1b386670d93ca7868079f69012d21ba0ac8293df3",
    bytes: 194_932_023,
    directory: "browsers/chrome-156.0.8078.47",
    entry: "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    entry_sha256: Some("34fbfdb52aacee492bbada9972bf323eba663f8d8a069f86e2652e5158d6c580"),
    zip: true,
    license: "https://www.google.com/intl/en/chrome/terms/; bundled chrome-mac-arm64/ABOUT",
};
