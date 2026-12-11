//! `cargo xtask release-build VERSION TARGET --output DIR`: build, package
//! and check one Hub release candidate. macOS and Windows candidates build
//! on their native runner; GNU/Linux candidates build in the shared builder
//! container (see `linux`), where this task runs again to build natively.
//!
//! DIR receives the archive (a `.zip` for Windows, otherwise a `.tar.gz`),
//! its `.sha256`, `candidate.json` and, on Linux, the verifier's
//! `.linux.json` record.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::archive::{self, digest, lower_hex};
use crate::process::{output, run_with_input, run_within};
use crate::{
    Result, cargo, linux, notices, package_root, without_test_environment, workspace_root,
};

/// Hub publishes GNU/Linux, macOS and Windows on x64 and ARM64.
pub const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

fn windows(target: &str) -> bool {
    target.ends_with("-msvc")
}

fn archive_extension(target: &str) -> &'static str {
    if windows(target) { "zip" } else { "tar.gz" }
}

pub fn archive_name(version: &str, target: &str) -> String {
    format!("hub-{version}-{target}.{}", archive_extension(target))
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value).expect("JSON values serialize");
    fs::write(path, format!("{text}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "neither HOME nor USERPROFILE is set".into())
}

/// The commit being built: the release workflow's `RELEASE_COMMIT`, which
/// can be older than the main tip in Actions' `GITHUB_SHA`; then
/// `GITHUB_SHA`, which the builder container receives; or else the
/// checkout's `HEAD`.
fn commit() -> Result<String> {
    let configured = ["RELEASE_COMMIT", "GITHUB_SHA"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    let commit = match configured {
        Some(commit) => commit,
        None => output(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(package_root()),
        )?,
    };
    if lower_hex(&commit, 40) {
        Ok(commit)
    } else {
        Err("Expected a full commit SHA in GITHUB_SHA or a Git checkout".into())
    }
}

/// `cargo xtask release-build VERSION TARGET --output DIR`.
pub fn release_build(version: &str, target: &str, out: &Path) -> Result<()> {
    if !TARGETS.contains(&target) {
        return Err(format!(
            "unsupported release target {target}; expected one of {}",
            TARGETS.join(", ")
        ));
    }
    let commit = commit()?;
    if out.exists() {
        return Err(format!("Release output already exists: {}", out.display()));
    }
    let parent = out.parent().ok_or("the output needs a parent folder")?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    let in_builder = std::env::var_os("CANONIC_LINUX_BUILDER_IMAGE").is_some();
    if target.ends_with("-linux-gnu") && !in_builder {
        return linux::release_build(version, target, &commit, out);
    }
    native(version, target, &commit, out)
}

/// The publisher folders a distribution build remaps to neutral paths.
fn mappings(target_directory: &Path) -> Result<Vec<(PathBuf, &'static str)>> {
    let home = home()?;
    let cargo = std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    // Cargo passes rustc the Cargo home as given, while canonical paths on
    // Windows are verbatim (`\\?\C:\…`), so both forms are remapped.
    let canonical_cargo = cargo.canonicalize().unwrap_or_else(|_| cargo.clone());
    Ok(vec![
        (home, "/publisher"),
        (workspace_root()?, "/canonic"),
        (cargo, "/cargo"),
        (canonical_cargo, "/cargo"),
        (target_directory.to_path_buf(), "/build"),
    ])
}

/// The compiler flags for a distribution build: neutral source paths, and
/// on Windows a static C runtime so the executable needs no redistributable.
fn rustflags(target: &str, mappings: &[(PathBuf, &str)]) -> String {
    let mut flags: Vec<String> = mappings
        .iter()
        .map(|(path, neutral)| format!("--remap-path-prefix={}={neutral}", path.display()))
        .collect();
    if windows(target) {
        flags.push("-Ctarget-feature=+crt-static".to_owned());
    }
    flags.join("\x1f")
}

/// Compiles Hub for `target` on this host, stages it with its license and
/// dependency notices, archives it and checks the extracted executable.
fn native(version: &str, target: &str, commit: &str, out: &Path) -> Result<()> {
    let package = package_root();
    let host = output(Command::new("rustc").arg("-vV").current_dir(&package))?;
    if !host.lines().any(|line| line == format!("host: {target}")) {
        return Err(format!("Select the native Rust toolchain for {target}"));
    }
    run_within(
        Command::new("cargo")
            .args(["fetch", "--locked", "--target", target])
            .current_dir(&package),
        Duration::from_secs(600),
    )?;
    let parent = out.parent().ok_or("the output needs a parent folder")?;
    let work = tempfile::Builder::new()
        .prefix("hub-release-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let target_directory = work.path().join("target");
    let flags = rustflags(target, &mappings(&target_directory)?);
    let build = || {
        let mut command = cargo();
        without_test_environment(&mut command)
            .args([
                "build",
                "--release",
                "--locked",
                "--bin",
                "hub",
                "--target",
                target,
            ])
            .arg("--target-dir")
            .arg(&target_directory)
            .env("CARGO_ENCODED_RUSTFLAGS", &flags);
        command
    };
    let crates = notices::metadata(&mut build(), target)?;
    let declared = crates
        .iter()
        .find(|item| item["name"] == "canonic-hub")
        .and_then(|item| item["version"].as_str())
        .unwrap_or_default();
    if declared != version {
        return Err(format!(
            "Expected the Hub version from Cargo.toml ({declared})"
        ));
    }
    build_binary(build(), target, &target_directory)?;
    let binary = target_directory
        .join(target)
        .join("release")
        .join(executable_name(target));
    let name = format!("hub-{version}-{target}");
    let staged = work.path().join(&name);
    let mut record = json!({
        "product": "hub", "version": version, "target": target, "source_revision": commit,
        "binary_sha256": digest(&binary)?, "cargo_lock_sha256": digest(&package.join("Cargo.lock"))?,
    });
    if let Ok(builder) = std::env::var("CANONIC_LINUX_BUILDER_IMAGE") {
        record["builder_image"] = json!(builder);
    }
    let sysroot = PathBuf::from(output(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .current_dir(&package),
    )?);
    stage(
        &package,
        &staged,
        &binary,
        record.clone(),
        &crates,
        &sysroot,
    )?;
    let pending = work.path().join("artifacts");
    fs::create_dir(&pending)
        .map_err(|error| format!("cannot create {}: {error}", pending.display()))?;
    let executable = package_candidate(
        target,
        &staged,
        &record,
        &pending,
        &work.path().join("extracted"),
    )?;
    let reported = run_with_input(
        without_test_environment(&mut Command::new(&executable))
            .arg("--version")
            .current_dir(work.path()),
        "",
        Duration::from_secs(30),
    )?;
    if reported.trim() != format!("hub {version}") {
        return Err("The extracted Hub executable has an unexpected version".into());
    }
    fs::rename(&pending, out).map_err(|error| format!("cannot publish {}: {error}", out.display()))
}

/// Keep the Linux report in the mounted cache after the work directory is removed.
fn build_binary(mut command: Command, target: &str, target_directory: &Path) -> Result<()> {
    let linux = target.ends_with("-linux-gnu");
    command.args(linux.then_some("--timings"));
    run_within(&mut command, Duration::from_mins(70))?;
    if linux {
        let cache = std::env::var_os("CARGO_TARGET_DIR")
            .ok_or("The Linux builder must set CARGO_TARGET_DIR")?;
        let timings = PathBuf::from(cache).join("cargo-timings");
        fs::create_dir_all(&timings)
            .map_err(|error| format!("cannot create {}: {error}", timings.display()))?;
        fs::copy(
            target_directory.join("cargo-timings/cargo-timing.html"),
            timings.join("cargo-timing.html"),
        )
        .map_err(|error| format!("cannot keep the Linux Cargo timing report: {error}"))?;
    }
    Ok(())
}

/// The Hub executable's file name on `target`.
fn executable_name(target: &str) -> &'static str {
    if windows(target) { "hub.exe" } else { "hub" }
}

/// Stages the executable, LICENSE, notices and BUILD.json (`record` plus the
/// notice index) in the new folder `staged`.
fn stage(
    package: &Path,
    staged: &Path,
    binary: &Path,
    mut record: Value,
    crates: &[Value],
    sysroot: &Path,
) -> Result<()> {
    fs::create_dir(staged)
        .map_err(|error| format!("cannot create {}: {error}", staged.display()))?;
    let name = binary
        .file_name()
        .ok_or("the executable needs a file name")?;
    fs::copy(binary, staged.join(name))
        .map_err(|error| format!("cannot copy the executable: {error}"))?;
    fs::copy(package.join("LICENSE"), staged.join("LICENSE"))
        .map_err(|error| format!("cannot copy LICENSE: {error}"))?;
    let (notices, _) = notices::stage_notices(package, staged, crates, sysroot)?;
    if let (Some(record), Value::Object(notices)) = (record.as_object_mut(), notices) {
        record.extend(notices);
    }
    write_json(&staged.join("BUILD.json"), &record)
}

/// Archives `staged` into `artifacts` with its `.sha256` and
/// `candidate.json`, extracts it into `extracted` and returns the extracted
/// executable after checking it matches the build.
fn package_candidate(
    target: &str,
    staged: &Path,
    record: &Value,
    artifacts: &Path,
    extracted: &Path,
) -> Result<PathBuf> {
    let name = staged
        .file_name()
        .expect("staged folder name")
        .to_string_lossy();
    let archive = artifacts.join(format!("{name}.{}", archive_extension(target)));
    if windows(target) {
        archive::write_zip(staged, &name, &archive)?;
    } else {
        archive::write_tar_gz(staged, &name, &archive)?;
    }
    archive::unpack(&archive, extracted)?;
    let executable = extracted.join(name.as_ref()).join(executable_name(target));
    if record["binary_sha256"] != digest(&executable)? {
        return Err("Packaged Hub executable differs from the build".into());
    }
    let sha256 = digest(&archive)?;
    let archive_file = archive.file_name().expect("archive name").to_string_lossy();
    fs::write(
        artifacts.join(format!("{archive_file}.sha256")),
        format!("{sha256}  {archive_file}\n"),
    )
    .map_err(|error| format!("cannot write the checksum: {error}"))?;
    write_json(
        &artifacts.join("candidate.json"),
        &json!({"version": record["version"], "target": record["target"],
            "commit": record["source_revision"], "archive": archive_file, "sha256": sha256}),
    )?;
    Ok(executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_candidate_keeps_hub_its_notices_and_its_record() {
        for (target, executable_file) in [
            ("aarch64-apple-darwin", "hub"),
            ("aarch64-pc-windows-msvc", "hub.exe"),
        ] {
            check_candidate(target, executable_file);
        }
    }

    fn check_candidate(target: &str, executable_file: &str) {
        let root = tempfile::tempdir().unwrap();
        let package = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let binary = root.path().join(executable_file);
        fs::write(&binary, b"fixture executable").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let sysroot = root.path().join("sysroot");
        fs::create_dir_all(sysroot.join("share/doc/rust")).unwrap();
        fs::write(
            sysroot.join("share/doc/rust/COPYRIGHT-library.html"),
            "Rust notices",
        )
        .unwrap();
        let crates =
            [json!({"id": "root", "name": "canonic-hub", "version": "1.2.3", "source": null})];
        let record = json!({"product": "hub", "version": "1.2.3", "target": target,
            "source_revision": "b".repeat(40), "binary_sha256": digest(&binary).unwrap()});
        let staged = root.path().join(format!("hub-1.2.3-{target}"));
        stage(package, &staged, &binary, record.clone(), &crates, &sysroot).unwrap();
        let artifacts = root.path().join("artifacts");
        fs::create_dir(&artifacts).unwrap();
        let executable = package_candidate(
            target,
            &staged,
            &record,
            &artifacts,
            &root.path().join("extracted"),
        )
        .unwrap();

        assert_eq!(
            executable.file_name().unwrap().to_string_lossy(),
            executable_file
        );
        assert_eq!(fs::read(&executable).unwrap(), b"fixture executable");
        let installed = executable.parent().unwrap();
        assert_eq!(
            fs::read(installed.join("LICENSE")).unwrap(),
            fs::read(package.join("LICENSE")).unwrap()
        );
        assert!(
            installed
                .join("licenses/rust-standard-library/COPYRIGHT-library.html")
                .is_file()
        );
        let build: Value =
            serde_json::from_str(&fs::read_to_string(installed.join("BUILD.json")).unwrap())
                .unwrap();
        assert_eq!(build["first_party"], json!(["canonic-hub 1.2.3"]));
        assert_eq!(build["source_revision"], json!("b".repeat(40)));

        let archive = artifacts.join(archive_name("1.2.3", target));
        let sha256 = digest(&archive).unwrap();
        let name = archive.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            fs::read_to_string(artifacts.join(format!("{name}.sha256"))).unwrap(),
            format!("{sha256}  {name}\n")
        );
        let candidate: Value =
            serde_json::from_str(&fs::read_to_string(artifacts.join("candidate.json")).unwrap())
                .unwrap();
        assert_eq!(
            candidate,
            json!({"version": "1.2.3", "target": target, "commit": "b".repeat(40),
                "archive": name, "sha256": sha256})
        );
        #[cfg(unix)]
        if !windows(target) {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&executable).unwrap().permissions().mode() & 0o111,
                0
            );
        }
    }

    #[test]
    fn windows_archives_are_zips_and_only_windows_builds_link_the_c_runtime_statically() {
        assert_eq!(
            archive_name("1.2.3", "x86_64-pc-windows-msvc"),
            "hub-1.2.3-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(
            archive_name("1.2.3", "aarch64-apple-darwin"),
            "hub-1.2.3-aarch64-apple-darwin.tar.gz"
        );
        let mappings = [(PathBuf::from("/acme/build"), "/build")];
        assert!(
            rustflags("aarch64-pc-windows-msvc", &mappings)
                .ends_with("\x1f-Ctarget-feature=+crt-static")
        );
        assert_eq!(
            rustflags("aarch64-apple-darwin", &mappings),
            "--remap-path-prefix=/acme/build=/build"
        );
    }

    #[test]
    fn unknown_targets_are_refused_before_building() {
        let out = tempfile::tempdir().unwrap();
        let error = release_build(
            "1.2.3",
            "riscv64gc-unknown-linux-gnu",
            &out.path().join("out"),
        )
        .unwrap_err();
        assert!(error.contains("unsupported release target"), "{error}");
    }
}
