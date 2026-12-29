//! Bind retained network policy and dependencies to the actual fixture/product image.
use sha2::{Digest, Sha256};
use std::{fmt::Write, fs, path::Path};

pub(crate) fn fingerprint() -> Result<(), Box<dyn std::error::Error>> {
    fn add(path: &Path, hash: &mut Sha256) -> std::io::Result<()> {
        println!("cargo:rerun-if-changed={}", path.display());
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::other("Auth resident source is a symlink"));
        }
        if meta.is_dir() {
            let mut files = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
            files.sort_by_key(std::fs::DirEntry::file_name);
            for file in files {
                if file.file_name() != "tests" && file.file_name() != "tests.rs" {
                    add(&file.path(), hash)?;
                }
            }
        } else {
            hash.update(path.to_string_lossy().as_bytes());
            hash.update(fs::read(path)?);
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    for path in [
        "src/integrations/mcp_auth/transport.rs",
        "src/integrations/mcp_auth/passthrough.rs",
        "src/integrations/mcp_auth/passthrough",
        "src/integrations/mcp_auth/http.rs",
        "src/integrations/mcp_auth/access.rs",
        "src/integrations/mcp_auth/private_wire.rs",
        "src/integrations/mcp_auth/private_state.rs",
        "src/integrations/mcp_auth/home.rs",
        "src/integrations/mcp_auth/handover.rs",
        "src/integrations/mcp_auth/key.rs",
        "src/integrations/mcp_auth/protocol.rs",
        "../../../supervisor-kit/src",
        // Account wire types and challenge parsing are part of the resident contract.
        "../../../connection-kit/crates/connection-kit-oauth/src",
        "../../../connection-kit/crates/connection-kit-oauth/Cargo.toml",
        "../../../connection-kit/crates/connection-kit-store/src",
        "../../../connection-kit/crates/connection-kit-store/Cargo.toml",
        "../../../connection-kit/Cargo.toml",
        "build_auth.rs",
        // Workspace dependency declarations; the crate manifest follows.
        "../../Cargo.toml",
    ] {
        add(Path::new(path), &mut hash)?;
    }
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let version = std::env::var("CARGO_PKG_VERSION")?;
    hash.update(
        fs::read_to_string("Cargo.toml")?
            .replacen(
                &format!("version = \"{version}\""),
                "version = \"<product>\"",
                1,
            )
            .as_bytes(),
    );
    hash.update(std::env::var("TARGET")?.as_bytes());
    // A fixture's semantic product version is not resident-policy compatibility.
    // Dependency changes remain conservatively incompatible with old transport.
    for package in fs::read_to_string("../../Cargo.lock")?.split("[[package]]") {
        if !package.trim_start().starts_with("name = \"canonic-hub\"") {
            hash.update(package.as_bytes());
        }
    }
    let digest = hash.finalize().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    println!("cargo:rustc-env=HUB_AUTH_TRANSPORT_FINGERPRINT={digest}");
    Ok(())
}
