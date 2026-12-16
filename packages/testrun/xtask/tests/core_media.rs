//! Detect a misbound Intel `CoreMedia` import before building Testrun.
#![cfg(target_os = "macos")]

use std::process::Command;

#[test]
fn device_media_format_extension_loads_from_core_media() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let binary = dir.path().join("core-media");
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "arm64"
    };
    let linked = Command::new("xcrun")
        .args(["clang", "-arch", arch, "-framework", "CoreMedia"])
        .args(["tests/core_media.m", "-o"])
        .arg(&binary)
        .status()?;
    assert!(linked.success());
    let started = Command::new(binary).env_clear().status()?;
    assert!(started.success(), "CoreMedia probe exited with {started}");
    Ok(())
}
