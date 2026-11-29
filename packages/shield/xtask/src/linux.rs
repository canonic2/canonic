//! `cargo xtask linux-release`: build, package and check Shield's GNU/Linux
//! archive in the pinned builder and verifier containers.
//!
//! The release runs on the host and starts both containers. Inside the
//! builder, `_build` and `_package` compile and archive Shield, and the same
//! build compiles this xtask for the target so the verifier can run
//! `_verify` without a toolchain: it checks the archive's ELF files against
//! the glibc 2.35 ceiling and smoke-tests the extracted executable.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::archive::{self, digest, files_below, hex, lower_hex, slash_path};
use crate::process::{Server, output, run, run_with_input};
use crate::release::{
    check_remapped, initialize_request, initialized, merge, publisher_mappings, remap_flags,
    write_json,
};
use crate::{Result, notices, package_root, signing, workspace_root};

pub const BASE_IMAGE: &str = "docker.io/library/ubuntu@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb";
const GLIBC_LIMIT: [u64; 2] = [2, 35];
const SYSTEM_LIBRARIES: &[&str] = &[
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "librt.so.1",
    "libresolv.so.2",
    "libutil.so.1",
    "libgcc_s.so.1",
    "libstdc++.so.6",
    "libatomic.so.1",
];
/// The packages Shield builds from, copied into the builder's source snapshot.
const SOURCES: &[&str] = &[
    "shield",
    "mcp-kit",
    "registry-kit",
    "tui-kit",
    "process-kit",
];
const SOURCE_NAMES: &[&str] = &[
    ".cargo",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "build.rs",
    "build_skills.rs",
    "build_support.rs",
    "LICENSE",
    "README.md",
    "src",
    "docs",
    "skills",
    "third-party",
    "fixtures",
    "adapters",
    "native",
    "runner",
    "helper",
    "probes",
    "xtask",
    "scripts",
    "examples",
];
const IGNORED: &[&str] = &[
    "target",
    "node_modules",
    "__pycache__",
    ".DS_Store",
    "labs",
    "sdk-tests",
];

/// One supported architecture: Docker platform, ELF machine and loader.
#[derive(Clone, Copy)]
pub struct Target {
    pub name: &'static str,
    docker: &'static str,
    machine: u16,
    interpreter: &'static str,
    triple: &'static str,
}

const TARGETS: [Target; 2] = [
    Target {
        name: "x64",
        docker: "amd64",
        machine: 62,
        interpreter: "/lib64/ld-linux-x86-64.so.2",
        triple: "x86_64-unknown-linux-gnu",
    },
    Target {
        name: "arm64",
        docker: "arm64",
        machine: 183,
        interpreter: "/lib/ld-linux-aarch64.so.1",
        triple: "aarch64-unknown-linux-gnu",
    },
];

pub fn target(name: &str) -> Result<Target> {
    TARGETS
        .into_iter()
        .find(|target| target.name == name)
        .ok_or_else(|| format!("unsupported Linux architecture {name}; expected x64 or arm64"))
}

fn host() -> Result<Target> {
    match std::env::consts::ARCH {
        "x86_64" => target("x64"),
        "aarch64" => target("arm64"),
        other => Err(format!("Unsupported release architecture {other}")),
    }
}

fn image_id(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|digest| lower_hex(digest, 64))
}

fn symbol_version(value: &str) -> Result<Vec<u64>> {
    value
        .split('.')
        .map(|part| {
            part.parse()
                .map_err(|_| format!("Unsupported glibc version {value}"))
        })
        .collect()
}

pub fn require_glibc(version: &str) -> Result<()> {
    if symbol_version(version)?[..] > GLIBC_LIMIT[..] {
        return Err(format!("glibc {version} exceeds the release ceiling 2.35"));
    }
    Ok(())
}

/// Whether `bytes` start with a little-endian ELF64 header for `machine`.
fn elf64_for(bytes: &[u8], machine: u16) -> bool {
    bytes.len() >= 64
        && bytes[..6] == *b"\x7fELF\x02\x01"
        && u16::from_le_bytes([bytes[18], bytes[19]]) == machine
}

/// The ELF type (2 executable, 3 shared object), or `None` for other files.
fn elf_kind(path: &Path, machine: u16) -> Result<Option<u16>> {
    let mut bytes = Vec::with_capacity(64);
    fs::File::open(path)
        .and_then(|file| file.take(64).read_to_end(&mut bytes))
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if !bytes.starts_with(b"\x7fELF") {
        return Ok(None);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !elf64_for(&bytes, machine) {
        return Err(format!("{name}: wrong ELF architecture or header"));
    }
    let kind = u16::from_le_bytes([bytes[16], bytes[17]]);
    if kind != 2 && kind != 3 {
        return Err(format!(
            "{name}: expected an ELF executable or shared library"
        ));
    }
    Ok(Some(kind))
}

fn check_image(path: &Path, machine: u16) -> Result<()> {
    match elf_kind(path, machine) {
        Ok(Some(_)) => Ok(()),
        _ => Err("Executable does not match the requested Linux architecture".into()),
    }
}

/// The loader, libraries, search paths and glibc versions a `readelf
/// --wide --program-headers --dynamic --version-info` report requires.
pub fn elf_requirements(report: &str, interpreter: &str) -> Result<Value> {
    let pattern = |text: &str| Regex::new(text).expect("valid readelf pattern");
    let loader = pattern(r"Requesting program interpreter:\s*([^\]]+)\]")
        .captures(report)
        .map(|captures| captures[1].to_owned());
    if let Some(loader) = &loader
        && loader != interpreter
    {
        return Err(format!("Unexpected ELF interpreter {loader}"));
    }
    let needed: BTreeSet<String> = pattern(r"\(NEEDED\).*?\[([^\]]+)\]")
        .captures_iter(report)
        .map(|c| c[1].to_owned())
        .collect();
    let soname = pattern(r"\(SONAME\).*?\[([^\]]+)\]")
        .captures(report)
        .map(|c| c[1].to_owned());
    let origin = pattern(r"^\$(?:ORIGIN|\{ORIGIN\})(?:/[A-Za-z0-9_.+-]+)*$");
    for search in pattern(r"\((?:RUNPATH|RPATH)\).*?\[([^\]]*)\]").captures_iter(report) {
        for entry in search[1].split(':') {
            if !origin.is_match(entry) {
                return Err(format!("Unsupported library search path {entry:?}"));
            }
        }
    }
    let (mut versions, mut weak) = (BTreeSet::new(), BTreeSet::new());
    if let Some(found) = pattern(r"(?m)^Version needs section ").find(report) {
        let rest = &report[found.end()..];
        let section = rest.split("\n\n").next().unwrap_or_default();
        let glibc = pattern(r"^GLIBC_(\d+(?:\.\d+)+)$");
        for entry in pattern(r"\bName:\s+(\S+)\s+Flags:\s+(.+?)\s+Version:").captures_iter(section)
        {
            let name = entry[1].to_owned();
            if name.starts_with("GLIBC_") {
                let version = glibc
                    .captures(&name)
                    .ok_or_else(|| format!("Unsupported glibc ABI requirement {name}"))?;
                require_glibc(&version[1])?;
            }
            if entry[2].to_lowercase().contains("weak") {
                weak.insert(name.clone());
            }
            versions.insert(name);
        }
    }
    Ok(
        json!({"interpreter": loader, "needed": needed, "symbol_versions": versions,
        "weak_symbol_versions": weak, "soname": soname}),
    )
}

/// Every ELF file below `root` with its requirements, refusing a wrong
/// architecture, a glibc above the ceiling or an undeclared library.
pub fn audit_tree(
    root: &Path,
    target: Target,
    readelf: &dyn Fn(&Path) -> Result<String>,
) -> Result<BTreeMap<String, Value>> {
    let mut found = BTreeMap::new();
    for path in files_below(root)? {
        let name = slash_path(path.strip_prefix(root).unwrap_or(&path));
        if elf_kind(&path, target.machine)
            .map_err(|error| format!("{name}: {error}"))?
            .is_none()
        {
            continue;
        }
        let mut record = readelf(&path)
            .and_then(|report| elf_requirements(&report, target.interpreter))
            .map_err(|error| format!("{name}: {error}"))?;
        record["sha256"] = json!(digest(&path)?);
        found.insert(name, record);
    }
    if found.is_empty() {
        return Err("Package contains no Linux ELF executable".into());
    }
    let mut providers: BTreeSet<String> = SYSTEM_LIBRARIES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    providers.insert(
        Path::new(target.interpreter)
            .file_name()
            .expect("loader name")
            .to_string_lossy()
            .into_owned(),
    );
    for (name, row) in &found {
        let own = row["soname"].as_str().map_or_else(
            || {
                Path::new(name)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            str::to_owned,
        );
        providers.insert(own);
    }
    for (name, row) in &found {
        let missing: Vec<&str> = row["needed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|library| !providers.contains(*library))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "{name}: undeclared runtime libraries {}",
                missing.join(", ")
            ));
        }
    }
    Ok(found)
}

fn readelf(path: &Path) -> Result<String> {
    output(
        Command::new("readelf")
            .args(["--wide", "--program-headers", "--dynamic", "--version-info"])
            .arg(path)
            .env("LC_ALL", "C"),
    )
}

fn image_tag(stage: &str, target: Target) -> Result<String> {
    let recipe = digest(&package_root().join("scripts/linux-release.Dockerfile"))?;
    let key = hex(&Sha256::digest(format!("{BASE_IMAGE}:{recipe}").as_bytes()));
    Ok(format!(
        "canonic-linux-{stage}:{}-{}",
        target.name,
        &key[..20]
    ))
}

/// The immutable ID of the locally built `stage` image for `target`.
pub fn image(stage: &str, target: Target) -> Result<String> {
    let identifier = output(
        Command::new("docker")
            .args(["image", "inspect", "--format", "{{.Id}}"])
            .arg(image_tag(stage, target)?),
    )?;
    if !image_id(&identifier) {
        return Err(format!("Docker did not resolve a pinned {stage} image"));
    }
    Ok(identifier)
}

fn stage(name: &str) -> Result<&str> {
    match name {
        "builder" | "verifier" => Ok(name),
        other => Err(format!(
            "unknown stage {other}; expected builder or verifier"
        )),
    }
}

/// Builds the pinned `stage` image for `architecture`.
pub fn setup(stage_name: &str, architecture: &str) -> Result<()> {
    let (stage_name, target) = (stage(stage_name)?, target(architecture)?);
    let scripts = package_root().join("scripts");
    run(Command::new("docker")
        .args([
            "build",
            "--platform",
            &format!("linux/{}", target.docker),
            "--target",
            stage_name,
        ])
        .args(["--build-arg", &format!("BASE_IMAGE={BASE_IMAGE}")])
        .args(["--build-arg", &format!("TARGETARCH={}", target.docker)])
        .args(["--tag", &image_tag(stage_name, target)?, "--file"])
        .arg(scripts.join("linux-release.Dockerfile"))
        .arg(&scripts))?;
    image(stage_name, target).map(drop)
}

fn mount(source: &Path, destination: &str, read_only: bool) -> Result<[String; 2]> {
    let source = source
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", source.display()))?;
    let source = source.to_string_lossy();
    if source.contains(',') {
        return Err("Docker mount paths cannot contain commas".into());
    }
    let suffix = if read_only { ",readonly" } else { "" };
    Ok([
        "--mount".into(),
        format!("type=bind,src={source},dst={destination}{suffix}"),
    ])
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "other hosts have no numeric Docker user"
)]
fn user() -> Result<String> {
    Ok(format!(
        "{}:{}",
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw()
    ))
}

#[cfg(not(unix))]
fn user() -> Result<String> {
    Err("Linux release containers need a Unix host".into())
}

fn verify_arguments(
    target: Target,
    artifact: &Path,
    verifier: &Path,
    verifier_image: &str,
    builder: &str,
    user: &str,
) -> Result<Vec<String>> {
    let mut arguments: Vec<String> = [
        "run",
        "--rm",
        "--platform",
        &format!("linux/{}", target.docker),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    arguments.extend(
        [
            "--network",
            "none",
            "--read-only",
            "--tmpfs",
            "/tmp:exec",
            "--user",
            user,
        ]
        .map(str::to_owned),
    );
    arguments.extend(mount(artifact, "/artifact", true)?);
    arguments.extend(mount(verifier, "/verifier", true)?);
    arguments.extend(
        [
            verifier_image,
            "/verifier",
            "linux-release",
            "_verify",
            target.name,
            "/artifact",
            builder,
        ]
        .map(str::to_owned),
    );
    Ok(arguments)
}

/// Checks `artifact` in the verifier container with the xtask built for it.
fn verify(target: Target, artifact: &Path, builder: &str, verifier: &Path) -> Result<Value> {
    if !image_id(builder) {
        return Err("Expected the builder's immutable Docker image ID".into());
    }
    let verifier_image = image("verifier", target)?;
    let arguments = verify_arguments(
        target,
        artifact,
        verifier,
        &verifier_image,
        builder,
        &user()?,
    )?;
    let mut result: Value = serde_json::from_str(&output(Command::new("docker").args(arguments))?)
        .map_err(|error| format!("the verifier printed invalid JSON: {error}"))?;
    result["verifier_image"] = json!(verifier_image);
    Ok(result)
}

/// The startup checks of the extracted archive below `root`.
fn smoke(root: &Path) -> Result<Vec<&'static str>> {
    let project = root
        .parent()
        .ok_or("the package needs a parent folder")?
        .join("empty-project");
    fs::create_dir(&project)
        .map_err(|error| format!("cannot create {}: {error}", project.display()))?;
    let mut binaries = Vec::new();
    for entry in
        fs::read_dir(root).map_err(|error| format!("cannot list {}: {error}", root.display()))?
    {
        let path = entry
            .map_err(|error| format!("cannot list {}: {error}", root.display()))?
            .path()
            .join("shield");
        if path.is_file() {
            binaries.push(path);
        }
    }
    let [binary] = &binaries[..] else {
        return Err("Expected one packaged shield executable".into());
    };
    run_with_input(
        Command::new(binary).arg("--version").current_dir(&project),
        "",
        Duration::from_secs(15),
    )?;
    let mut server = Server::start(binary, &["mcp", "serve", "--skills-only"], &project)?;
    server.send(&initialize_request())?;
    let reply = server.receive(|message| message["id"] == 1)?;
    if !initialized(&reply) {
        return Err("shield did not initialize its MCP server".into());
    }
    Ok(vec![
        "shield --version",
        "shield skills-only MCP initialize",
    ])
}

/// `_verify`, inside the verifier: audit and smoke-test the archive.
fn verify_inside(target: Target, artifact: &Path, builder: &str) -> Result<Value> {
    if host()?.name != target.name
        || output(Command::new("getconf").arg("GNU_LIBC_VERSION"))? != "glibc 2.35"
    {
        return Err("Packaged checks require the target architecture and glibc 2.35".into());
    }
    let checksum = digest(artifact)?;
    let work = tempfile::Builder::new()
        .prefix("canonic-package-")
        .tempdir()
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let root = work.path().join("package");
    archive::unpack(artifact, &root, false)?;
    let files = audit_tree(&root, target, &readelf)?;
    for (name, record) in &files {
        if record["needed"]
            .as_array()
            .is_some_and(|needed| !needed.is_empty())
        {
            output(
                Command::new(target.interpreter)
                    .arg("--list")
                    .arg(root.join(name)),
            )?;
        }
    }
    let checks = smoke(&root)?;
    if digest(artifact)? != checksum {
        return Err("Linux package changed during verification".into());
    }
    Ok(
        json!({"product": "shield", "architecture": target.name, "base_image": BASE_IMAGE,
        "builder_image": builder, "glibc_ceiling": "2.35", "artifact_sha256": checksum,
        "elf": files, "startup_checks": checks}),
    )
}

fn compiler_environment(target: Target) -> Vec<(String, String)> {
    let compiler = target.triple.replace("-unknown", "");
    let key = target.triple.replace('-', "_");
    vec![
        (
            format!("CARGO_TARGET_{}_LINKER", key.to_uppercase()),
            format!("{compiler}-gcc"),
        ),
        (format!("CC_{key}"), format!("{compiler}-gcc")),
        (format!("CXX_{key}"), format!("{compiler}-g++")),
        (format!("PKG_CONFIG_ALLOW_CROSS_{key}"), "1".into()),
        (
            format!("PKG_CONFIG_LIBDIR_{key}"),
            format!("/usr/{compiler}/lib/pkgconfig:/usr/lib/{compiler}/pkgconfig"),
        ),
    ]
}

fn create_arguments(
    identifier: &str,
    user: &str,
    target: Target,
    mounts: Vec<[String; 2]>,
    command: &[String],
) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "create",
        "--user",
        user,
        "--workdir",
        "/canonic",
        "-e",
        "HOME=/cache/home",
    ]
    .map(str::to_owned)
    .into();
    arguments.extend([
        "-e".to_owned(),
        format!("CANONIC_LINUX_BUILDER_IMAGE={identifier}"),
    ]);
    for (name, value) in compiler_environment(target) {
        arguments.extend(["-e".to_owned(), format!("{name}={value}")]);
    }
    arguments.extend(mounts.into_iter().flatten());
    arguments.extend([
        identifier.to_owned(),
        "bash".into(),
        "-euc".into(),
        r#"if ! command -v rustup >/dev/null; then rustup-init -y --profile minimal --default-toolchain none --no-modify-path; fi; exec "$@""#.into(),
        "canonic-linux-build".into(),
    ]);
    arguments.extend(command.iter().cloned());
    arguments
}

/// Runs the host architecture's builder from a snapshot of `workspace`,
/// with outputs under `job` and a cache keyed by the builder image.
fn build_run(
    workspace: &Path,
    job: &Path,
    cache: &Path,
    target: Target,
    package_archive: bool,
) -> Result<(String, PathBuf)> {
    let source = job.join("source");
    let out = job.join("out");
    fs::create_dir(&out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    snapshot(workspace, &source)?;
    let identifier = image("builder", host()?)?;
    let cache = cache.join(&identifier["sha256:".len()..]);
    for folder in ["home", "cargo", "rustup", "target"] {
        fs::create_dir_all(cache.join(folder))
            .map_err(|error| format!("cannot create the build cache: {error}"))?;
    }
    let mounts = vec![
        mount(&source, "/canonic", false)?,
        mount(&out, "/out", false)?,
        mount(&cache, "/cache", false)?,
    ];
    let container = output(Command::new("docker").args(create_arguments(
        &identifier,
        &user()?,
        target,
        mounts,
        &builder_command(target, package_archive),
    )))?;
    // Builder output is progress, never a result: send it to standard error
    // so `verify` keeps standard output to its single JSON record.
    let started = run(Command::new("docker")
        .args(["start", "--attach", &container])
        .stdout(Stdio::from(std::io::stderr())));
    // A failed or interrupted Docker client can leave the build running in the daemon.
    let removed = run(Command::new("docker")
        .args(["rm", "--force", "--volumes", &container])
        .stdout(Stdio::null()));
    started.and(removed).map(|()| (identifier, out))
}

fn ignored(name: &str) -> bool {
    IGNORED.contains(&name) || name.starts_with(".git")
}

/// Copies the entries of `source` whose names `keep` accepts into
/// `destination`, and every folder below them except ignored names.
fn copy_tree(source: &Path, destination: &Path, keep: &dyn Fn(&str) -> bool) -> Result<()> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    for entry in fs::read_dir(source)
        .map_err(|error| format!("cannot list {}: {error}", source.display()))?
    {
        let entry = entry.map_err(|error| format!("cannot list {}: {error}", source.display()))?;
        let name = entry.file_name();
        if !keep(&name.to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if kind.is_symlink() {
            return Err(format!(
                "Unexpected link in release sources: {}",
                path.display()
            ));
        }
        if kind.is_dir() {
            copy_tree(&path, &destination.join(&name), &|name| !ignored(name))?;
        } else {
            fs::copy(&path, destination.join(&name))
                .map_err(|error| format!("cannot copy {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

/// Copies the repository license and Shield's build sources into `destination`.
fn snapshot(workspace: &Path, destination: &Path) -> Result<()> {
    let license = workspace.join("LICENSE");
    if !fs::symlink_metadata(&license).is_ok_and(|metadata| metadata.is_file()) {
        return Err("Supply a source checkout with the repository license".into());
    }
    fs::create_dir(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    fs::copy(&license, destination.join("LICENSE"))
        .map_err(|error| format!("cannot copy LICENSE: {error}"))?;
    for package in SOURCES {
        copy_tree(
            &workspace.join("packages").join(package),
            &destination.join("packages").join(package),
            &|name| SOURCE_NAMES.contains(&name),
        )?;
    }
    Ok(())
}

/// Refuses before any signing when a release output already exists.
fn refuse_existing<'a>(destination: &Path, names: impl IntoIterator<Item = &'a str>) -> Result<()> {
    for name in names {
        if fs::symlink_metadata(destination.join(name)).is_ok() {
            return Err(format!(
                "{name} already exists; choose another output directory"
            ));
        }
    }
    Ok(())
}

/// The builder command: the verifier xtask for `target` and, with
/// `archive`, Shield's archive first.
fn builder_command(target: Target, archive: bool) -> Vec<String> {
    let build = if archive {
        "cargo xtask linux-release _build \"$2\"; cargo xtask linux-release _package \"$2\" /out; "
    } else {
        ""
    };
    let script = format!(
        "cd packages/shield; rustup target add \"$1\"; cargo fetch --locked; {build}\
         cargo build --release --locked --package xtask --target \"$1\"; \
         cp \"$CARGO_TARGET_DIR/$1/release/xtask\" /out/verifier"
    );
    [
        "bash",
        "-euc",
        &script,
        "shield-linux-release",
        target.triple,
        target.name,
    ]
    .map(str::to_owned)
    .into()
}

/// `verify`: check an existing archive built by `builder`, printing the
/// verification whose `artifact_sha256` the signer takes.
fn verify_existing(
    architecture: &str,
    artifact: &Path,
    builder: &str,
    workspace: &Path,
    cache: &Path,
) -> Result<()> {
    let target = target(architecture)?;
    let job = tempfile::Builder::new()
        .prefix("shield-linux-verify-")
        .tempdir()
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let (_, out) = build_run(workspace, job.path(), cache, target, false)?;
    println!(
        "{}",
        verify(target, artifact, builder, &out.join("verifier"))?
    );
    Ok(())
}

/// `release`: build, verify and publish Shield's archive for `architecture`
/// into `destination`, optionally signed with Cosign.
pub fn release(
    architecture: &str,
    workspace: &Path,
    destination: &Path,
    cache: &Path,
    sign: bool,
) -> Result<()> {
    let target = target(architecture)?;
    image("verifier", target)?;
    fs::create_dir_all(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    let job = tempfile::Builder::new()
        .prefix(".linux-release-")
        .tempdir_in(destination)
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let (identifier, out) = build_run(workspace, job.path(), cache, target, true)?;
    let archives: Vec<PathBuf> = fs::read_dir(&out)
        .map_err(|error| format!("cannot list {}: {error}", out.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.to_string_lossy().ends_with(".tar.gz"))
        .collect();
    let [archive] = &archives[..] else {
        return Err("The builder did not produce exactly one archive".into());
    };
    let result = verify(target, archive, &identifier, &out.join("verifier"))?;
    let name = archive
        .file_name()
        .expect("archive name")
        .to_string_lossy()
        .into_owned();
    let mut results = vec![
        (name.clone(), archive.clone()),
        (format!("{name}.sha256"), job.path().join("sha256")),
        (
            format!("{name}.linux.json"),
            job.path().join("verification"),
        ),
    ];
    if sign {
        let bundle = signing::bundle_path(archive);
        results.push((
            bundle
                .file_name()
                .expect("bundle name")
                .to_string_lossy()
                .into_owned(),
            bundle,
        ));
    }
    refuse_existing(destination, results.iter().map(|(name, _)| name.as_str()))?;
    let checksum = result["artifact_sha256"]
        .as_str()
        .ok_or("the verifier reported no digest")?;
    fs::write(job.path().join("sha256"), format!("{checksum}  {name}\n"))
        .map_err(|error| format!("cannot write the checksum: {error}"))?;
    write_json(&job.path().join("verification"), &result)?;
    if sign {
        signing::sign_artifact(archive, checksum)?;
    }
    let mut published = Vec::new();
    for (name, file) in &results {
        let path = destination.join(name);
        if let Err(error) = fs::hard_link(file, &path) {
            for path in published.iter().rev() {
                let _ = fs::remove_file(path);
            }
            return Err(format!("cannot publish {name}: {error}"));
        }
        published.push(path);
    }
    println!("Verified {name}: {checksum}");
    if sign {
        println!("Signed {name}: {name}.sigstore.json");
    }
    Ok(())
}

fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join(program))
        .find(|path| path.is_file())
}

/// The glibc release named in a target `libc.so.6` for `machine`.
fn glibc_release(library: &[u8], machine: u16) -> Result<String> {
    if !elf64_for(library, machine) {
        return Err("Executable does not match the requested Linux architecture".into());
    }
    let pattern =
        regex::bytes::Regex::new(r"GNU C Library[^\x00\n]{0,512}?release version (\d+(?:\.\d+)+)")
            .expect("valid libc pattern");
    let versions: BTreeSet<String> = pattern
        .captures_iter(library)
        .map(|captures| String::from_utf8_lossy(&captures[1]).into_owned())
        .collect();
    let mut versions = versions.into_iter();
    match (versions.next(), versions.next()) {
        (Some(version), None) => Ok(version),
        _ => Err("Cannot determine the compiler's target glibc baseline from libc.so.6".into()),
    }
}

fn target_glibc(compiler: &Path, machine: u16) -> Result<String> {
    let library = PathBuf::from(output(
        Command::new(compiler).arg("-print-file-name=libc.so.6"),
    )?);
    let size = fs::metadata(&library)
        .map(|metadata| metadata.len())
        .ok()
        .filter(|_| library.is_absolute() && library.is_file());
    if size.is_none_or(|size| size > 67_108_864) {
        return Err(
            "Cannot determine the compiler's target glibc baseline: libc.so.6 is unavailable"
                .into(),
        );
    }
    glibc_release(
        &fs::read(&library).map_err(|error| format!("cannot read libc.so.6: {error}"))?,
        machine,
    )
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./_-".contains(&b))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

fn binary_path(triple: &str) -> PathBuf {
    let root =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| PathBuf::from("target"), PathBuf::from);
    let root = if root.is_absolute() {
        root
    } else {
        package_root().join(root)
    };
    root.join(triple).join("release/shield")
}

/// `_build`, inside the builder: compile Shield for `target` with neutral
/// paths and record its glibc baseline beside the executable.
fn build_candidate(target: Target) -> Result<()> {
    let package = package_root();
    let key = target.triple.replace('-', "_");
    let prefix = format!("CARGO_TARGET_{}", key.to_uppercase());
    for name in [
        "RUSTFLAGS".to_owned(),
        "CARGO_ENCODED_RUSTFLAGS".into(),
        format!("{prefix}_RUSTFLAGS"),
        "CFLAGS".into(),
        "CXXFLAGS".into(),
        format!("CFLAGS_{key}"),
    ] {
        if std::env::var_os(&name).is_some_and(|value| !value.is_empty()) {
            return Err(format!("Clear {name} before a distribution build"));
        }
    }
    let linker = compiler_environment(target)
        .into_iter()
        .find(|(name, _)| name.ends_with("_LINKER"))
        .expect("linker setting")
        .1;
    let compiler = which(&linker)
        .ok_or("Install the selected architecture's GNU C cross-compiler and Rust target")?;
    let libc_version = target_glibc(&compiler, target.machine)?;
    require_glibc(&libc_version)?;
    let builder = std::env::var("CANONIC_LINUX_BUILDER_IMAGE").unwrap_or_default();
    if !image_id(&builder) {
        return Err("Build the Linux release in the pinned Canonic builder".into());
    }
    let mappings = publisher_mappings()?;
    if mappings
        .iter()
        .any(|(path, _)| path.to_string_lossy().chars().any(char::is_control))
    {
        return Err("Unsupported control character in a build path".into());
    }
    let prefix_map = mappings
        .iter()
        .map(|(path, neutral)| {
            shell_quote(&format!("-ffile-prefix-map={}={neutral}", path.display()))
        })
        .collect::<Vec<_>>();
    run(Command::new("cargo")
        .arg(format!("build-linux-{}", target.name))
        .current_dir(&package)
        .env("LC_ALL", "C")
        .env("CARGO_ENCODED_RUSTFLAGS", remap_flags(&mappings))
        .env(format!("{prefix}_LINKER"), &compiler)
        .env(format!("CC_{key}"), &compiler)
        .env(format!("CFLAGS_{key}"), prefix_map.join(" ")))?;
    let binary = binary_path(target.triple);
    check_image(&binary, target.machine)?;
    check_remapped(&binary, &mappings)?;
    let graph = notices::metadata(&package, target.triple)?;
    let root = graph["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == graph["resolve"]["root"])
        .ok_or("cargo metadata has no root package")?;
    let abi = elf_requirements(&readelf(&binary)?, target.interpreter)?;
    let names: Vec<&str> = abi["symbol_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut required: Vec<&str> = names
        .iter()
        .filter_map(|name| name.strip_prefix("GLIBC_"))
        .collect();
    required.sort_by_key(|version| symbol_version(version).unwrap_or_default());
    let symbol_requirement = required.last().copied();
    let minimum = match symbol_requirement {
        Some(version) if symbol_version(version)? > symbol_version(&libc_version)? => {
            version.to_owned()
        }
        _ => libc_version.clone(),
    };
    let record = json!({
        "kind": "workspace-candidate", "product": "Shield", "version": root["version"], "target": target.triple,
        "compiler": output(Command::new("rustc").arg("--version").current_dir(&package))?,
        "binary_sha256": digest(&binary)?, "cargo_lock_sha256": digest(&package.join("Cargo.lock"))?,
        "source_revision": null,
        // The target libc baseline is retained: symbol versions alone do not
        // account for every loader ABI or distribution compatibility detail.
        "target_glibc": libc_version, "base_image": BASE_IMAGE, "builder_image": builder,
        "minimum_glibc": minimum, "symbol_glibc_requirement": symbol_requirement,
        "glibc_abi_requirements": names.iter().filter(|name| name.starts_with("GLIBC_ABI_")).collect::<Vec<_>>(),
        "elf": abi,
    });
    write_json(&binary.with_extension("build.json"), &record)?;
    println!(
        "Built {}; required glibc: {minimum}; SHA256: {}",
        target.triple,
        record["binary_sha256"].as_str().unwrap_or_default()
    );
    Ok(())
}

const LINUX_README: &str = "Shield GNU/Linux portable workspace candidate

Extract and copy shield to ~/.local/bin/shield (mode 755); put ~/.local/bin on PATH.
Check shield --version, then run shield init from your project.
Close Shield and connected agents before replacing the executable.
After an update or move, run shield mcp setup --repair for each project registration.
Before removal, run shield mcp remove for each connected agent in each project.
Keep project .shield folders to preserve policy and history.

BUILD.json records the binary's required glibc version; older hosts need a build from an older supported builder.
Checked execution additionally requires a supported glibc 1.1 loader cache, procfs and the documented native command forms.
This candidate does not attest source provenance or unperformed ARM64 acceptance.
LICENSE covers Canonic material; third-party terms are under licenses/.
";

/// `_package`, inside the builder: archive the recorded build with notices.
fn package_candidate(target: Target, out: &Path) -> Result<()> {
    let package = package_root();
    let binary = binary_path(target.triple);
    check_image(&binary, target.machine)?;
    let recorded = binary.with_extension("build.json");
    let mut record: Value = serde_json::from_str(
        &fs::read_to_string(&recorded)
            .map_err(|error| format!("cannot read {}: {error}", recorded.display()))?,
    )
    .map_err(|error| format!("invalid {}: {error}", recorded.display()))?;
    if record["target"] != target.triple
        || record["binary_sha256"] != digest(&binary)?
        || record["cargo_lock_sha256"] != digest(&package.join("Cargo.lock"))?
    {
        return Err("Build or dependency bytes changed; rebuild before packaging".into());
    }
    let builder = record["builder_image"].as_str().unwrap_or_default();
    if record["base_image"] != BASE_IMAGE
        || std::env::var("CANONIC_LINUX_BUILDER_IMAGE").ok().as_deref() != Some(builder)
        || !image_id(builder)
    {
        return Err("Rebuild and package with the same pinned Linux environment".into());
    }
    require_glibc(record["minimum_glibc"].as_str().unwrap_or_default())?;
    fs::create_dir_all(out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    let name = format!(
        "shield-{}-{}",
        record["version"].as_str().unwrap_or_default(),
        target.triple
    );
    let archive = out.join(format!("{name}.tar.gz"));
    if archive.exists() || out.join(format!("{name}.tar.gz.sha256")).exists() {
        return Err("Output exists; select another output directory".into());
    }
    let stage = tempfile::Builder::new()
        .prefix("shield-package-")
        .tempdir()
        .map_err(|error| format!("cannot create a staging folder: {error}"))?;
    let staged = stage.path().join("shield");
    fs::copy(&binary, &staged).map_err(|error| format!("cannot copy the executable: {error}"))?;
    if record["binary_sha256"] != digest(&staged)? {
        return Err("Executable changed while packaging".into());
    }
    fs::copy(package.join("LICENSE"), stage.path().join("LICENSE"))
        .map_err(|error| format!("cannot copy LICENSE: {error}"))?;
    let sysroot = PathBuf::from(output(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .current_dir(&package),
    )?);
    let (notices, count) = notices::stage_notices(
        &package,
        stage.path(),
        &notices::metadata(&package, target.triple)?,
        &sysroot,
    )?;
    merge(&mut record, notices);
    write_json(&stage.path().join("BUILD.json"), &record)?;
    fs::write(stage.path().join("README.txt"), LINUX_README)
        .map_err(|error| format!("cannot write README.txt: {error}"))?;
    archive::write_tar_gz(stage.path(), &name, &archive)?;
    let checksum = crate::release::write_checksum(&archive)?;
    println!("Created {name}.tar.gz; {count} notices; SHA256: {checksum}");
    Ok(())
}

pub const USAGE: &str = "\
  linux-release setup|doctor builder|verifier x64|arm64
      Build, or print the ID of, a pinned GNU/Linux release image.
  linux-release release x64|arm64 --output DIR --cache DIR [--sign]
      Build, verify and publish Shield's GNU/Linux archive from this
      checkout; --sign also signs it with Cosign.
  linux-release verify x64|arm64 ARCHIVE BUILDER_IMAGE_ID --cache DIR
      Check an existing archive in the verifier and print the result whose
      artifact_sha256 linux-sign takes.";

/// `cargo xtask linux-release ...`.
pub fn main(positional: &[String], values: &crate::Options, sign: bool) -> Result<()> {
    let argument = |index: usize| {
        positional
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| format!("missing argument\n\n{USAGE}"))
    };
    match argument(0)? {
        "setup" => setup(argument(1)?, argument(2)?),
        "doctor" => {
            println!("{}", image(stage(argument(1)?)?, target(argument(2)?)?)?);
            Ok(())
        }
        "release" => {
            let output = PathBuf::from(values.require("output")?);
            release(
                argument(1)?,
                &workspace_root()?,
                &output,
                Path::new(values.require("cache")?),
                sign,
            )
        }
        "verify" => verify_existing(
            argument(1)?,
            Path::new(argument(2)?),
            argument(3)?,
            &workspace_root()?,
            Path::new(values.require("cache")?),
        ),
        "_build" => build_candidate(target(argument(1)?)?),
        "_package" => package_candidate(target(argument(1)?)?, Path::new(argument(2)?)),
        "_verify" => {
            let result =
                verify_inside(target(argument(1)?)?, Path::new(argument(2)?), argument(3)?)?;
            println!("{result}");
            Ok(())
        }
        other => Err(format!("unknown linux-release action {other}\n\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
    const REPORT: &str = "Program Headers:
      [Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]

 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]

Version definition section '.gnu.version_d' contains 1 entry:
  0x001c: Rev: 1 Flags: none Index: 2 Cnt: 1 Name: GLIBC_2.99

Version needs section '.gnu.version_r' contains 1 entry:
  000000: Version: 1  File: libc.so.6  Cnt: 2
  0x0010:   Name: GLIBC_2.35  Flags: none  Version: 2
  0x0020:   Name: GLIBC_2.34  Flags: WEAK  Version: 3
";

    fn elf(machine: u16) -> Vec<u8> {
        let mut header = vec![0; 64];
        header[..6].copy_from_slice(b"\x7fELF\x02\x01");
        header[16..18].copy_from_slice(&3u16.to_le_bytes());
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        header
    }

    #[test]
    fn enforces_numeric_glibc_version_needs_including_weak() {
        let report = elf_requirements(REPORT, LOADER).unwrap();
        assert_eq!(
            report["symbol_versions"],
            json!(["GLIBC_2.34", "GLIBC_2.35"])
        );
        assert_eq!(report["weak_symbol_versions"], json!(["GLIBC_2.34"]));
        assert_eq!(report["needed"], json!(["libc.so.6"]));
        for future in ["2.38", "2.39", "2.100"] {
            let error = elf_requirements(
                &REPORT.replace("GLIBC_2.34", &format!("GLIBC_{future}")),
                LOADER,
            )
            .unwrap_err();
            assert!(
                error.contains("exceeds") && error.contains("2.35"),
                "{error}"
            );
        }
        let error = elf_requirements(&REPORT.replace("GLIBC_2.35", "GLIBC_ABI_DT_RELR"), LOADER)
            .unwrap_err();
        assert!(error.contains("Unsupported glibc ABI"), "{error}");
        let error = elf_requirements(&REPORT.replace(LOADER, "/custom/ld"), LOADER).unwrap_err();
        assert!(error.contains("Unexpected ELF interpreter"), "{error}");
        let error = elf_requirements(&REPORT.replace(
            " 0x0000000000000001 (NEEDED)",
            " 0x000000000000001d (RUNPATH)            Library runpath: [/opt/acme]\n 0x0000000000000001 (NEEDED)",
        ), LOADER)
        .unwrap_err();
        assert!(error.contains("Unsupported library search path"), "{error}");
    }

    #[test]
    fn audit_walks_elf_libraries_and_refuses_wrong_abi() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("app"), elf(62)).unwrap();
        fs::create_dir(root.path().join("bundled")).unwrap();
        let library = root.path().join("bundled/libexample.so");
        fs::write(&library, elf(62)).unwrap();
        fs::write(root.path().join("README.txt"), "not ELF").unwrap();
        let report = REPORT.replace("libc.so.6", "libexample.so");
        let reader = |_: &Path| Ok(report.clone());
        let x64 = target("x64").unwrap();
        let found = audit_tree(root.path(), x64, &reader).unwrap();
        assert_eq!(
            found.keys().collect::<Vec<_>>(),
            ["app", "bundled/libexample.so"]
        );
        fs::write(&library, elf(183)).unwrap();
        assert!(
            audit_tree(root.path(), x64, &reader)
                .unwrap_err()
                .contains("wrong ELF architecture")
        );
        fs::remove_file(&library).unwrap();
        assert!(
            audit_tree(root.path(), x64, &reader)
                .unwrap_err()
                .contains("undeclared runtime libraries libexample.so")
        );
    }

    #[test]
    fn reads_selected_target_libc_without_executing_it() {
        for (machine, version) in [(62, "2.39"), (183, "2.43")] {
            let mut library = elf(machine);
            library.extend(
                format!("GNU C Library (Acme) stable release version {version}.\n").bytes(),
            );
            assert_eq!(glibc_release(&library, machine).unwrap(), version);
            let other = if machine == 62 { 183 } else { 62 };
            assert!(
                glibc_release(&library, other)
                    .unwrap_err()
                    .contains("architecture")
            );
        }
        let mut unknown = elf(183);
        unknown.extend(b"unrecognized version");
        assert!(
            glibc_release(&unknown, 183)
                .unwrap_err()
                .contains("baseline")
        );
    }

    /// The compiler's libc.so.6 is the one the native runtime loads, so the
    /// version read from its bytes must match what glibc itself reports.
    #[cfg(target_os = "linux")]
    #[test]
    fn native_compiler_libc_matches_the_native_runtime() {
        let Some(compiler) = which("cc") else {
            eprintln!("skipped: requires a native GNU/Linux compiler");
            return;
        };
        let runtime = output(Command::new("getconf").arg("GNU_LIBC_VERSION")).unwrap();
        assert_eq!(
            target_glibc(&compiler, host().unwrap().machine).unwrap(),
            runtime.trim_start_matches("glibc ")
        );
    }

    #[test]
    fn verifier_runs_the_target_image_without_network() {
        let root = tempfile::tempdir().unwrap();
        let (artifact, verifier) = (root.path().join("app.tar.gz"), root.path().join("verifier"));
        fs::write(&artifact, b"").unwrap();
        fs::write(&verifier, b"").unwrap();
        let (builder, image) = (
            format!("sha256:{}", "1".repeat(64)),
            format!("sha256:{}", "2".repeat(64)),
        );
        let arguments = verify_arguments(
            target("arm64").unwrap(),
            &artifact,
            &verifier,
            &image,
            &builder,
            "41234:41235",
        )
        .unwrap();
        assert_eq!(
            arguments[..7],
            [
                "run",
                "--rm",
                "--platform",
                "linux/arm64",
                "--network",
                "none",
                "--read-only"
            ]
        );
        assert_eq!(
            arguments[arguments.len() - 7..],
            [
                image.as_str(),
                "/verifier",
                "linux-release",
                "_verify",
                "arm64",
                "/artifact",
                builder.as_str()
            ]
        );
        assert!(
            arguments
                .iter()
                .any(|argument| argument.ends_with("dst=/verifier,readonly"))
        );
    }

    #[test]
    fn builder_supplies_a_writable_home_for_an_unmapped_numeric_user() {
        let identifier = format!("sha256:{}", "1".repeat(64));
        let mounts = vec![[
            "--mount".to_owned(),
            "type=bind,src=/acme/cache,dst=/cache".to_owned(),
        ]];
        let arguments = create_arguments(
            &identifier,
            "41234:41235",
            target("x64").unwrap(),
            mounts,
            &["true".to_owned()],
        );
        assert_eq!(arguments[..3], ["create", "--user", "41234:41235"]);
        assert!(arguments.contains(&"HOME=/cache/home".to_owned()));
        assert!(arguments.contains(&"type=bind,src=/acme/cache,dst=/cache".to_owned()));
        assert!(arguments.contains(
            &"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc".to_owned()
        ));
        assert_eq!(arguments.last().map(String::as_str), Some("true"));
    }

    #[test]
    fn existing_outputs_are_refused_before_signing() {
        let root = tempfile::tempdir().unwrap();
        let names: Vec<String> = ["", ".sha256", ".linux.json", ".sigstore.json"]
            .iter()
            .map(|suffix| format!("shield-1.0.0-x86_64-unknown-linux-gnu.tar.gz{suffix}"))
            .collect();
        refuse_existing(root.path(), names.iter().map(String::as_str)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing-signature", root.path().join(&names[3])).unwrap();
        #[cfg(not(unix))]
        fs::write(root.path().join(&names[3]), b"previous").unwrap();
        assert!(
            refuse_existing(root.path(), names.iter().map(String::as_str))
                .unwrap_err()
                .contains("already exists")
        );
    }

    #[test]
    fn snapshot_keeps_build_sources_and_leaves_out_internal_files() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("checkout");
        for package in SOURCES {
            fs::create_dir_all(workspace.join("packages").join(package)).unwrap();
        }
        fs::write(workspace.join("LICENSE"), "Acme license").unwrap();
        fs::create_dir_all(workspace.join("packages/mcp-kit/examples")).unwrap();
        fs::write(
            workspace.join("packages/mcp-kit/examples/authorization.rs"),
            "fn main() {}",
        )
        .unwrap();
        fs::create_dir_all(workspace.join("packages/shield/third-party/acme")).unwrap();
        fs::write(
            workspace.join("packages/shield/third-party/acme/LICENSE"),
            "Acme",
        )
        .unwrap();
        fs::create_dir_all(workspace.join("packages/shield/specs")).unwrap();
        fs::write(
            workspace.join("packages/shield/specs/internal.md"),
            "Internal notes",
        )
        .unwrap();
        fs::create_dir_all(workspace.join("packages/shield/src/target")).unwrap();
        fs::write(workspace.join("packages/shield/src/target/build.o"), "").unwrap();
        fs::write(workspace.join(".git"), "Local Git location").unwrap();
        let snapshot_root = root.path().join("snapshot");
        snapshot(&workspace, &snapshot_root).unwrap();
        assert!(
            snapshot_root
                .join("packages/mcp-kit/examples/authorization.rs")
                .is_file()
        );
        assert!(
            snapshot_root
                .join("packages/shield/third-party/acme/LICENSE")
                .is_file()
        );
        assert!(!snapshot_root.join("packages/shield/specs").exists());
        assert!(!snapshot_root.join("packages/shield/src/target").exists());
        assert!(!snapshot_root.join(".git").exists());
    }

    #[test]
    fn cflags_quote_paths_like_a_posix_shell() {
        assert_eq!(
            shell_quote("-ffile-prefix-map=/home/acme=/publisher"),
            "-ffile-prefix-map=/home/acme=/publisher"
        );
        assert_eq!(
            shell_quote("-ffile-prefix-map=/a b=/c"),
            "'-ffile-prefix-map=/a b=/c'"
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
