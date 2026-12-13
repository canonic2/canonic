//! Lets a local build carry its own version without editing the manifest.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CANONIC_DEV_VERSION");
    if let Ok(version) = std::env::var("CANONIC_DEV_VERSION") {
        println!("cargo:rustc-env=CARGO_PKG_VERSION={version}");
    }
}
