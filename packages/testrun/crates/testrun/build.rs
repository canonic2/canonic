//! Package product assets and identify the compiled runtime dependency graph.
mod build_skills;
use build_support::{dependency_inputs, fingerprint, inputs, local_dependencies};
use canonic_testrun_build as build_support;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(testrun_packaged)");
    // A local build can carry its own version without editing the manifest.
    println!("cargo:rerun-if-env-changed=CANONIC_DEV_VERSION");
    if let Ok(version) = std::env::var("CANONIC_DEV_VERSION") {
        println!("cargo:rustc-env=CARGO_PKG_VERSION={version}");
    }
    let guides = canonic_mcp_kit::docs::build::embed_into(
        Path::new("../../docs"),
        &PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory")),
    )
    .expect("Embed Testrun documentation");
    build_skills::embed().expect("Embed Testrun MCP skills");
    // Relative names keep the identity independent of the checkout location.
    runtime_identity(guides.iter().map(|guide| guide.file.clone()).collect());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Intel framework overlays use @rpath for the system Swift runtime.
        println!("cargo:rustc-link-arg-bin=testrun=-Wl,-rpath,/usr/lib/swift");
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Unoptimized CLI requests exceed the default Windows main-thread stack.
        println!("cargo:rustc-link-arg-bin=testrun=/STACK:16777216");
        if std::env::var("DEBUG").as_deref() == Ok("false") {
            // Honor the profile's symbol setting when linking native objects.
            println!("cargo:rustc-link-arg=/DEBUG:NONE");
        }
    }
}

fn tool_version(program: &std::ffi::OsStr, argument: &str) -> String {
    let output = std::process::Command::new(program)
        .arg(argument)
        .output()
        .expect("Read build tool version");
    assert!(output.status.success(), "Read build tool version");
    format!("{:?}{:?}", output.stdout, output.stderr)
}

/// Identify compiled inputs without depending on a Git checkout or build time.
/// `files` starts with the published guides, exactly as the bundle selected them.
fn runtime_identity(mut files: Vec<PathBuf>) {
    files.extend(build_skills::sources(Path::new("../../skills")));
    for (path, extensions) in [
        ("src", &["rs", "hex", "json", "js"][..]),
        ("../../probes", &["js", "dart"][..]),
        ("../../native", &["m", "h", "c", "cpp"][..]),
        ("../../helper/android", &["java"][..]),
        (
            "../../runner/ios",
            &["swift", "m", "h", "pbxproj", "xcscheme"][..],
        ),
    ] {
        // Directory watches also detect added/deleted inputs. Stray files may
        // rerun this cheap fingerprint, but never change identity or compile helpers.
        println!("cargo:rerun-if-changed={path}");
        files.extend(inputs(Path::new(path), extensions));
    }
    for path in [
        "Cargo.toml",
        "../../Cargo.lock",
        "../../Cargo.toml",
        "build.rs",
        "build_skills.rs",
    ] {
        println!("cargo:rerun-if-changed={path}");
        files.push(path.into());
    }
    // Shared path dependencies are compiled in without a lockfile checksum.
    for dependency in local_dependencies(Path::new("")) {
        // A missing watched path would rerun this script on every build.
        for watched in ["Cargo.toml", "build.rs", "src"].map(|name| dependency.join(name)) {
            if watched.exists() {
                println!("cargo:rerun-if-changed={}", watched.display());
            }
        }
        files.extend(dependency_inputs(&dependency));
    }
    files.sort();
    let mut configuration = Vec::new();
    for key in [
        "TARGET",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTC",
        "CANONIC_DEV_VERSION",
    ] {
        configuration.push(format!("{key}={}", std::env::var(key).unwrap_or_default()));
    }
    let mut features: Vec<_> = std::env::vars()
        .filter(|(name, _)| name.starts_with("CARGO_FEATURE_"))
        .collect();
    features.sort();
    for (name, value) in features {
        configuration.push(format!("{name}={value}"));
    }
    configuration.push(tool_version(
        &std::env::var_os("RUSTC").expect("Rust compiler"),
        "--version",
    ));
    println!(
        "cargo:rustc-env=TESTRUN_BUILD_ID={}",
        fingerprint(&files, &configuration)
    );
}
