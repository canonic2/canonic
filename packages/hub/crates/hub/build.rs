//! Bundles guides and skills, and configures the native executable.

mod build_auth;
mod build_mcp;
mod build_skills;

use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rustc-check-cfg=cfg(hub_managed_proxy_tests)");
    println!("cargo:rerun-if-env-changed=HUB_TEST_MANAGED_PROXY");
    if std::env::var("HUB_TEST_MANAGED_PROXY").as_deref() == Ok("1") {
        println!("cargo:rustc-cfg=hub_managed_proxy_tests");
    }
    // A local build can carry its own version without editing the manifest.
    println!("cargo:rerun-if-env-changed=CANONIC_DEV_VERSION");
    if let Ok(version) = std::env::var("CANONIC_DEV_VERSION") {
        println!("cargo:rustc-env=CARGO_PKG_VERSION={version}");
    }
    // Clap's full command tree exceeds MSVC's default 1 MiB main stack in
    // debug builds. Match Rust's 2 MiB worker-stack reservation; committed
    // pages still grow on demand. Only the executable needs this setting.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=hub=/STACK:2097152");
    }
    // Cargo runs this script from the crate. Guides and skills stay at the workspace root.
    let root = Path::new("../..");
    let out = std::env::var_os("OUT_DIR").ok_or("missing build output")?;
    let out = Path::new(&out);
    canonic_mcp_kit::docs::build::embed_into(&root.join("docs"), out)?;
    let skills = root.join("skills");
    println!("cargo:rerun-if-changed={}", skills.display());
    build_skills::generate(&skills, out)?;
    build_mcp::fingerprint()?;
    build_auth::fingerprint()?;
    Ok(())
}
