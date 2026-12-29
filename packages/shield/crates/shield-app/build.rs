//! Checks the bundled skills' sources and embeds the Markdown guides through
//! canonic-mcp-kit's documentation bundle.
use std::{env, fs, io, path::Path};

fn main() -> io::Result<()> {
    // A local build can carry its own version without editing the manifest.
    println!("cargo:rerun-if-env-changed=CANONIC_DEV_VERSION");
    if let Ok(version) = env::var("CANONIC_DEV_VERSION") {
        println!("cargo:rustc-env=CARGO_PKG_VERSION={version}");
    }
    let root = Path::new("../..");
    // Each skill folder holds one SKILL.md. Fail rather than silently omitting
    // new support files or embedding a link outside the bundle.
    let skills = root.join("skills");
    println!("cargo:rerun-if-changed={}", skills.display());
    if skills.exists() {
        check_skills(&skills)?;
    }
    // Declares docs/ for rebuilds and writes the bundle to OUT_DIR.
    let out = env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("missing build output"))?;
    canonic_mcp_kit::docs::build::embed_into(&root.join("docs"), Path::new(&out))
        .map_err(io::Error::other)?;
    let resident = fingerprint()?;
    println!("cargo:rustc-env=SHIELD_MCP_RESIDENT={resident}");
    let test_resident = blake3::hash(format!("{resident}\0test-support").as_bytes());
    println!("cargo:rustc-env=SHIELD_MCP_TEST_RESIDENT={test_resident}");
    // The build status reports also covers the MCP sources the resident
    // identity leaves out, so two builds of one version can be told apart.
    let mcp = canonic_mcp_kit::build::resident_fingerprint(&["src/mcp_io"])?;
    let build = blake3::hash(format!("{resident}\0{mcp}").as_bytes()).to_hex();
    println!("cargo:rustc-env=SHIELD_BUILD={}", &build[..12]);
    Ok(())
}

fn fingerprint() -> io::Result<String> {
    // Track additions to src while excluding the child-only worker entry point
    // and its execution loop from the retained frontend's identity.
    println!("cargo:rerun-if-changed=src");
    let mut inputs = Vec::new();
    for entry in fs::read_dir("src")? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("non-UTF-8 Shield source path"))?;
        if !matches!(name.as_str(), "mcp_io" | "test_support" | "test_support.rs") {
            inputs.push(format!("src/{name}"));
        }
    }
    inputs.sort_unstable();
    let mut paths = inputs.iter().map(String::as_str).collect::<Vec<_>>();
    paths.extend([
        "src/mcp_io/update.rs",
        "src/mcp_io/update/installation.rs",
        "../../skills",
        "../shield/Cargo.toml",
        "../shield/src",
        "../../../mcp-kit/Cargo.toml",
        "../../../mcp-kit/src",
        "../../../supervisor-kit/Cargo.toml",
        "../../../supervisor-kit/src",
        "../../../registry-kit/Cargo.toml",
        "../../../registry-kit/src",
        "../../../tui-kit/Cargo.toml",
        "../../../tui-kit/src",
        "../shield-shell-syntax/Cargo.toml",
        "../shield-shell-syntax/src",
        "../shield-json/Cargo.toml",
        "../shield-json/src",
        "../shield-native/Cargo.toml",
        "../shield-native/src",
        "../shield-policy/Cargo.toml",
        "../shield-policy/src",
        "../shield-trace/Cargo.toml",
        "../shield-trace/src",
        "../../.cargo/config.toml",
        "../../rust-toolchain.toml",
        "Cargo.toml",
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
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    let manifest = fs::read_to_string("../../Cargo.toml")?;
    let mut product_metadata = false;
    for line in manifest.lines() {
        let text = line.trim();
        if text.starts_with('[') {
            product_metadata = text == "[workspace.package]";
        }
        if !product_metadata || !text.starts_with("version = ") {
            hash.update(line.as_bytes());
            hash.update(b"\n");
        }
    }
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    let lock = fs::read_to_string("../../Cargo.lock")?;
    for block in lock.split_inclusive("[[package]]") {
        let own_package = block.lines().any(|line| {
            matches!(
                line,
                "name = \"canonic-shield\"" | "name = \"shield-app\"" | "name = \"shield-policy\""
            )
        });
        for line in block.lines() {
            if !own_package || !line.starts_with("version = ") {
                hash.update(line.as_bytes());
                hash.update(b"\n");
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
