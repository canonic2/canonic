//! Checks the bundled skills' sources and embeds the Markdown guides through
//! canonic-mcp-kit's documentation bundle.
use std::{env, fs, io, path::Path};

fn main() -> io::Result<()> {
    let root = env::var_os("CARGO_MANIFEST_DIR")
        .ok_or_else(|| io::Error::other("missing package root"))?;
    // Each skill folder holds one SKILL.md. Fail rather than silently omitting
    // new support files or embedding a link outside the bundle.
    println!("cargo:rerun-if-changed=skills");
    let skills = Path::new(&root).join("skills");
    if skills.exists() {
        check_skills(&skills)?;
    }
    // Declares docs/ for rebuilds and writes the bundle to OUT_DIR.
    canonic_mcp_kit::docs::build::embed().map_err(io::Error::other)?;
    let resident = fingerprint()?;
    println!("cargo:rustc-env=SHIELD_MCP_RESIDENT={resident}");
    Ok(())
}

fn fingerprint() -> io::Result<String> {
    // Track additions to src while excluding the child-only worker entry point
    // and its execution loop from the retained frontend's identity.
    println!("cargo:rerun-if-changed=src");
    let mut inputs = fs::read_dir("src")?
        .map(|entry| {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("non-UTF-8 Shield source path"))?;
            Ok(format!("src/{name}"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    inputs.retain(|path| {
        !matches!(
            path.as_str(),
            "src/mcp_io" | "src/test_support" | "src/test_support.rs"
        )
    });
    inputs.sort();
    let mut paths = inputs.iter().map(String::as_str).collect::<Vec<_>>();
    paths.extend([
        "src/mcp_io/update.rs",
        "src/mcp_io/update/installation.rs",
        "skills",
        "../mcp-kit/Cargo.toml",
        "../mcp-kit/src",
        "../process-kit/Cargo.toml",
        "../process-kit/src",
        "../registry-kit/Cargo.toml",
        "../registry-kit/src",
        "../tui-kit/Cargo.toml",
        "../tui-kit/src",
        "crates/shield-shell-syntax/Cargo.toml",
        "crates/shield-shell-syntax/src",
        ".cargo/config.toml",
        "rust-toolchain.toml",
        "build.rs",
    ]);
    let sources = canonic_mcp_kit::build::resident_fingerprint(&paths)?;
    let mut hash = blake3::Hasher::new();
    hash.update(sources.as_bytes());
    for name in ["PROFILE", "DEBUG", "OPT_LEVEL", "TARGET"] {
        hash.update(env::var(name).map_err(io::Error::other)?.as_bytes());
        hash.update(b"\n");
    }
    let mut features: Vec<_> = env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| key.starts_with("CARGO_FEATURE_"))
        .collect();
    features.sort_unstable();
    for feature in features {
        hash.update(feature.as_bytes());
        hash.update(b"\n");
    }
    // The release may advance Shield's own version. Compiler features and
    // dependency resolution still have to agree before sharing pack semantics.
    for (path, section) in [("Cargo.toml", "[package]"), ("Cargo.lock", "[[package]]")] {
        println!("cargo:rerun-if-changed={path}");
        let input = fs::read_to_string(path)?;
        for block in input.split_inclusive(section) {
            let own_package = block
                .lines()
                .any(|line| line == "name = \"canonic-shield\"");
            for line in block.lines() {
                if !own_package || !line.starts_with("version = ") {
                    hash.update(line.as_bytes());
                    hash.update(b"\n");
                }
            }
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

fn check_skills(skills: &Path) -> io::Result<()> {
    if fs::symlink_metadata(skills)?.file_type().is_symlink() {
        return Err(io::Error::other("bundled skills must not contain symlinks"));
    }
    for skill in fs::read_dir(skills)? {
        let skill = skill?;
        if !skill.file_type()?.is_dir() {
            return Err(io::Error::other("bundled skills must be folders"));
        }
        for entry in fs::read_dir(skill.path())? {
            let entry = entry?;
            if entry.file_name() != "SKILL.md" || !entry.file_type()?.is_file() {
                return Err(io::Error::other("unselected file in a bundled skill"));
            }
        }
    }
    Ok(())
}
