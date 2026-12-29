//! `cargo xtask release-build`: build, package and check one Shield release
//! candidate on its native runner. GNU/Linux candidates are built through
//! the pinned containers in `linux`; macOS and Windows build here.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use crate::archive::{self, digest};
use crate::process::{output, run_with_input, run_within};
use crate::{Result, linux, notices, package_root, workspace_root};

pub const TARGETS: &[&str] = &[
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

pub fn archive_name(version: &str, target: &str) -> String {
    let suffix = if target.ends_with("-msvc") {
        ".zip"
    } else {
        ".tar.gz"
    };
    format!("shield-{version}-{target}{suffix}")
}

/// The CHANGELOG.md section for `version`, which must exist once and be nonempty.
pub fn release_notes(changelog: &str, version: &str) -> Result<String> {
    // A Windows checkout with core.autocrlf has CRLF endings; without this the
    // heading reads "1.2.3\r" and a valid changelog is refused.
    let changelog = &changelog.replace("\r\n", "\n");
    let heading = Regex::new(r"(?m)^## .+$").expect("valid heading pattern");
    let mut headings = heading.find_iter(changelog).peekable();
    let matches_version = |entry: &regex::Match<'_>| &entry.as_str()[3..] == version;
    let expected_one = || format!("Expected one '## {version}' entry in CHANGELOG.md");
    let entry = headings.find(matches_version).ok_or_else(expected_one)?;
    let end = headings.peek().map_or(changelog.len(), regex::Match::start);
    if headings.any(|entry| matches_version(&entry)) {
        return Err(expected_one());
    }
    let notes = changelog[entry.end()..end].trim();
    if notes.is_empty() {
        return Err(format!("CHANGELOG.md entry {version} is empty"));
    }
    Ok(format!("{notes}\n"))
}

/// Whether a manifest's `[workspace.package]`, or else a lockfile's or
/// manifest's `canonic-shield` package, carries `version`.
fn declares(manifest: &str, version: &str) -> Result<bool> {
    let document: toml_edit::DocumentMut = manifest
        .parse()
        .map_err(|error| format!("invalid TOML: {error}"))?;
    let has_version = |table: &dyn toml_edit::TableLike| {
        table.get("version").and_then(toml_edit::Item::as_str) == Some(version)
    };
    if let Some(package) = document
        .get("workspace")
        .and_then(|item| item.get("package"))
        .and_then(toml_edit::Item::as_table_like)
    {
        return Ok(has_version(package));
    }
    let matches = |table: &toml_edit::Table| {
        table.get("name").and_then(toml_edit::Item::as_str) == Some("canonic-shield")
            && has_version(table)
    };
    Ok(match document.get("package") {
        Some(toml_edit::Item::Table(table)) => matches(table),
        Some(toml_edit::Item::ArrayOfTables(tables)) => tables.iter().any(matches),
        _ => false,
    })
}

/// Refuses anything but a stable MAJOR.MINOR.PATCH version.
pub fn check_version(version: &str) -> Result<()> {
    let stable = Regex::new(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
        .expect("valid version pattern");
    if stable.is_match(version) {
        Ok(())
    } else {
        Err("Expected a stable version (MAJOR.MINOR.PATCH)".into())
    }
}

/// Checks that the workspace manifest, lockfile and changelog are prepared for
/// `version`, and returns its release notes.
pub fn prepared_release(package: &Path, version: &str) -> Result<String> {
    check_version(version)?;
    for manifest in ["Cargo.toml", "Cargo.lock"] {
        let text = fs::read_to_string(package.join(manifest))
            .map_err(|error| format!("cannot read {manifest}: {error}"))?;
        if !declares(&text, version).map_err(|error| format!("{manifest}: {error}"))? {
            return Err(format!("{manifest} does not declare shield {version}"));
        }
    }
    let changelog = fs::read_to_string(package.join("CHANGELOG.md"))
        .map_err(|error| format!("cannot read CHANGELOG.md: {error}"))?;
    release_notes(&changelog, version)
}

fn initialize_request() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "release-smoke", "version": "1"},
    }})
}

fn initialized(reply: &Value) -> bool {
    reply["id"] == 1
        && reply["result"]["serverInfo"]["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
}

/// Requires the extracted executable to report `version` and initialize its
/// skills-only MCP server from an empty project.
fn smoke(binary: &Path, version: &str, project: &Path) -> Result<()> {
    let timeout = Duration::from_secs(30);
    let reported = run_with_input(
        Command::new(binary).arg("--version").current_dir(project),
        "",
        timeout,
    )?;
    if reported.trim() != format!("shield {version}") {
        return Err("The extracted Shield executable has an unexpected version".into());
    }
    let replies = run_with_input(
        Command::new(binary)
            .args(["mcp", "serve", "--skills-only"])
            .current_dir(project),
        &format!("{}\n", initialize_request()),
        timeout,
    )?;
    // Every nonblank line must be JSON: a banner or log line on standard
    // output corrupts the stream MCP clients read, even beside a valid reply.
    let replies = replies
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "The extracted Shield executable printed non-JSON MCP output")?;
    if !replies.iter().any(initialized) {
        return Err("The extracted Shield executable did not initialize its MCP server".into());
    }
    Ok(())
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value).expect("JSON values serialize");
    fs::write(path, format!("{text}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

pub fn write_checksum(archive: &Path) -> Result<String> {
    let checksum = digest(archive)?;
    let name = archive
        .file_name()
        .expect("archive name")
        .to_string_lossy()
        .into_owned();
    let path = archive.with_file_name(format!("{name}.sha256"));
    fs::write(&path, format!("{checksum}  {name}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(checksum)
}

pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

/// The publisher folders a distribution build remaps to neutral paths.
pub fn publisher_mappings() -> Result<[(PathBuf, &'static str); 3]> {
    let home = home()?;
    let cargo = std::env::var_os("CARGO_HOME").map_or_else(|| home.join(".cargo"), PathBuf::from);
    let cargo = if cargo.is_absolute() {
        cargo
    } else {
        package_root().join(cargo)
    };
    Ok([
        (home, "/publisher"),
        (workspace_root()?, "/canonic"),
        (cargo.canonicalize().unwrap_or(cargo), "/cargo"),
    ])
}

/// `--remap-path-prefix` flags for `CARGO_ENCODED_RUSTFLAGS`.
pub fn remap_flags(mappings: &[(PathBuf, &str)]) -> String {
    mappings
        .iter()
        .map(|(path, neutral)| format!("--remap-path-prefix={}={neutral}", path.display()))
        .collect::<Vec<_>>()
        .join("\x1f")
}

/// Refuses an executable that still names a remapped publisher folder.
pub fn check_remapped(binary: &Path, mappings: &[(PathBuf, &str)]) -> Result<()> {
    let content =
        fs::read(binary).map_err(|error| format!("cannot read {}: {error}", binary.display()))?;
    for (path, neutral) in mappings {
        let text = path.to_string_lossy();
        // The container roots and canonical source path are public.
        if ["/", "/root", neutral].contains(&text.as_ref()) {
            continue;
        }
        if contains(&content, text.as_bytes()) {
            return Err(format!(
                "Executable contains an unremapped path from {neutral}; do not distribute it"
            ));
        }
    }
    Ok(())
}

/// Native macOS or Windows build: compile, stage with notices, archive,
/// extract and smoke-test. Returns the archive's SHA-256.
fn native_package(
    target: &str,
    architecture: &str,
    version: &str,
    commit: &str,
    work: &Path,
    archive: &Path,
) -> Result<String> {
    let package = package_root();
    let windows = target.ends_with("-msvc");
    let name = if windows { "shield.exe" } else { "shield" };
    let binary = build_native(&package, target, architecture, name, work)?;

    let stage = work.join("stage");
    let manifest = json!({
        "product": "Shield", "version": version, "target": target, "source_revision": commit,
        "compiler": output(Command::new("rustc").arg("--version").current_dir(&package))?,
    });
    let sysroot = PathBuf::from(output(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .current_dir(&package),
    )?);
    stage_native(
        &package,
        &stage,
        &binary,
        name,
        manifest,
        &notices::metadata(&package, target)?,
        &sysroot,
    )?;

    let extracted = work.join("extracted");
    let root = archive
        .file_name()
        .expect("archive name")
        .to_string_lossy()
        .trim_end_matches(".tar.gz")
        .to_owned();
    if windows {
        archive::write_zip(&stage, archive)?;
    } else {
        archive::write_tar_gz(&stage, &root, archive)?;
    }
    archive::unpack(archive, &extracted, windows)?;
    let project = work.join("project");
    fs::create_dir(&project)
        .map_err(|error| format!("cannot create {}: {error}", project.display()))?;
    let installed = if windows {
        extracted.join(name)
    } else {
        extracted.join(&root).join(name)
    };
    smoke(&installed, version, &project)?;
    write_checksum(archive)
}

/// Compiles the release executable for `target` under `work` and, on macOS,
/// checks its architecture and path remapping. Returns the executable's path.
fn build_native(
    package: &Path,
    target: &str,
    architecture: &str,
    name: &str,
    work: &Path,
) -> Result<PathBuf> {
    let windows = target.ends_with("-msvc");
    let target_directory = work.join("target");
    // Each step keeps the deadline the Python builder gave it: a stalled
    // download or build fails the release instead of hanging it.
    let build_deadline = Duration::from_secs(7200);
    run_within(
        Command::new("rustup")
            .args(["target", "add", target])
            .current_dir(package),
        Duration::from_secs(300),
    )?;
    run_within(
        Command::new("cargo")
            .args(["fetch", "--locked", "--target", target])
            .current_dir(package),
        Duration::from_secs(600),
    )?;
    let [publisher, workspace, cargo] = publisher_mappings()?;
    let mappings = [
        publisher,
        workspace,
        cargo,
        (target_directory.clone(), "/build"),
    ];
    if windows {
        run_within(
            Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(package.join("scripts/build-windows.ps1"))
                .args(["-Architecture", architecture])
                .env("CARGO_TARGET_DIR", &target_directory)
                .current_dir(package),
            build_deadline,
        )?;
    } else {
        run_within(
            Command::new("cargo")
                .args([
                    "build",
                    "--release",
                    "--locked",
                    "--bin",
                    "shield",
                    "--target",
                    target,
                    "--target-dir",
                ])
                .arg(&target_directory)
                .env("CARGO_ENCODED_RUSTFLAGS", remap_flags(&mappings))
                .current_dir(package),
            build_deadline,
        )?;
    }
    let binary = target_directory.join(target).join("release").join(name);
    if !windows {
        let expected = if architecture == "x64" {
            "x86_64"
        } else {
            "arm64"
        };
        if output(Command::new("lipo").arg("-archs").arg(&binary))? != expected {
            return Err("The macOS executable does not match its release target".into());
        }
        check_remapped(&binary, &mappings)?;
    }
    Ok(binary)
}

/// Stages the executable, LICENSE, notices, BUILD.json and README.txt.
/// BUILD.json is `manifest` plus the staged executable's SHA-256 and the
/// notice index. The Cargo graph and Rust sysroot are passed in so the
/// archive layout can be tested without a toolchain.
fn stage_native(
    package: &Path,
    stage: &Path,
    binary: &Path,
    name: &str,
    mut manifest: Value,
    graph: &Value,
    sysroot: &Path,
) -> Result<()> {
    fs::create_dir(stage).map_err(|error| format!("cannot create {}: {error}", stage.display()))?;
    fs::copy(binary, stage.join(name))
        .map_err(|error| format!("cannot copy the executable: {error}"))?;
    fs::copy(package.join("LICENSE"), stage.join("LICENSE"))
        .map_err(|error| format!("cannot copy LICENSE: {error}"))?;
    let (notices, _) = notices::stage_notices(package, stage, graph, sysroot)?;
    manifest["binary_sha256"] = json!(digest(&stage.join(name))?);
    merge(&mut manifest, notices);
    write_json(&stage.join("BUILD.json"), &manifest)?;
    fs::write(
        stage.join("README.txt"),
        "Extract the archive into a folder you own. Add the folder to PATH and run shield --version.\n\
         Installation guide: https://canonic.sh/shield/docs/installation/\n\
         Third-party license notices are in licenses/.\n",
    )
    .map_err(|error| format!("cannot write README.txt: {error}"))
}

pub fn contains(content: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && content.windows(needle.len()).any(|window| window == needle)
}

pub fn merge(target: &mut Value, fields: Value) {
    if let (Some(target), Value::Object(fields)) = (target.as_object_mut(), fields) {
        target.extend(fields);
    }
}

fn native_system(target: &str) -> &'static str {
    if target.ends_with("-linux-gnu") {
        "linux"
    } else if target.ends_with("-darwin") {
        "macos"
    } else {
        "windows"
    }
}

/// The candidate record. `cargo xtask release` compares it with exactly
/// these five keys, so adding or renaming one fails the release.
pub fn candidate(
    version: &str,
    target: &str,
    commit: &str,
    archive: &Path,
    checksum: &str,
) -> Value {
    json!({"version": version, "target": target, "commit": commit,
        "archive": archive.file_name().expect("archive name").to_string_lossy(), "sha256": checksum})
}

/// `cargo xtask release-build VERSION TARGET --output DIR`.
pub fn release_build(version: &str, target: &str, out: &Path) -> Result<()> {
    if !TARGETS.contains(&target) {
        return Err(format!(
            "unsupported release target {target}; expected one of {}",
            TARGETS.join(", ")
        ));
    }
    let package = package_root();
    prepared_release(&package, version)?;
    let commit = output(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&package),
    )?;
    if !archive::lower_hex(&commit, 40) {
        return Err("Expected a checked-out Git commit".into());
    }
    let architecture = if target.starts_with("aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let host = output(Command::new("rustc").arg("-vV"))?;
    if native_system(target) != std::env::consts::OS
        || !host.lines().any(|line| line == format!("host: {target}"))
    {
        return Err(format!(
            "Shield release target {target} requires a native runner and Rust toolchain"
        ));
    }
    if out.exists() {
        return Err(format!("Output already exists: {}", out.display()));
    }
    let parent = out.parent().ok_or("the output needs a parent folder")?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    let work = tempfile::Builder::new()
        .prefix("shield-release-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a work folder: {error}"))?;
    let artifacts = work.path().join("artifacts");
    fs::create_dir(&artifacts)
        .map_err(|error| format!("cannot create {}: {error}", artifacts.display()))?;
    let archive = artifacts.join(archive_name(version, target));
    let checksum = if native_system(target) == "linux" {
        linux::setup("builder", architecture)?;
        linux::setup("verifier", architecture)?;
        linux::release(
            architecture,
            &workspace_root()?,
            &artifacts,
            &home()?.join(".cache/shield-release"),
            false,
        )?;
        digest(&archive)?
    } else {
        native_package(
            target,
            architecture,
            version,
            &commit,
            work.path(),
            &archive,
        )?
    };
    write_json(
        &artifacts.join("candidate.json"),
        &candidate(version, target, &commit, &archive, &checksum),
    )?;
    fs::rename(&artifacts, out)
        .map_err(|error| format!("cannot publish {}: {error}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_notes_take_exactly_one_nonempty_section() {
        let changelog = "# Changelog\n\n## 1.2.3\n- Full release notes\n\n## 1.2.2\n- Older\n";
        assert_eq!(
            release_notes(changelog, "1.2.3").unwrap(),
            "- Full release notes\n"
        );
        assert!(
            release_notes(changelog, "1.2.4")
                .unwrap_err()
                .contains("Expected one")
        );
        assert!(
            release_notes("## 1.2.3\n\n## 1.2.2\n- x\n", "1.2.3")
                .unwrap_err()
                .contains("empty")
        );
        assert!(
            release_notes("## 1.2.3\n- First\n## 1.2.3\n- Second\n", "1.2.3")
                .unwrap_err()
                .contains("Expected one")
        );
        // A Windows checkout with core.autocrlf has CRLF line endings.
        assert_eq!(
            release_notes(&changelog.replace('\n', "\r\n"), "1.2.3").unwrap(),
            "- Full release notes\n"
        );
    }

    #[test]
    fn prepared_release_checks_manifest_lockfile_and_version_form() {
        let root = tempfile::tempdir().unwrap();
        let manifest = "name = \"canonic-shield\"\nversion = \"1.2.3\"\n";
        fs::write(
            root.path().join("Cargo.toml"),
            "[workspace.package]\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            root.path().join("Cargo.lock"),
            format!("[[package]]\nname = \"acme\"\nversion = \"9.9.9\"\n\n[[package]]\n{manifest}"),
        )
        .unwrap();
        fs::write(
            root.path().join("CHANGELOG.md"),
            "## 1.2.3\n- Full release notes\n",
        )
        .unwrap();
        assert_eq!(
            prepared_release(root.path(), "1.2.3").unwrap(),
            "- Full release notes\n"
        );
        assert!(
            prepared_release(root.path(), "1.2.4")
                .unwrap_err()
                .contains("Cargo.toml does not declare")
        );
        assert!(
            prepared_release(root.path(), "1.2")
                .unwrap_err()
                .contains("stable version")
        );
        assert!(
            prepared_release(root.path(), "01.2.3")
                .unwrap_err()
                .contains("stable version")
        );
    }

    #[test]
    fn archive_names_use_zip_only_for_windows() {
        assert_eq!(
            archive_name("1.2.3", "aarch64-apple-darwin"),
            "shield-1.2.3-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            archive_name("1.2.3", "aarch64-pc-windows-msvc"),
            "shield-1.2.3-aarch64-pc-windows-msvc.zip"
        );
    }

    #[test]
    fn smoke_requires_a_successful_initialize_reply() {
        assert!(initialized(
            &json!({"jsonrpc": "2.0", "id": 1, "result": {"serverInfo": {"name": "shield"}}})
        ));
        assert!(!initialized(
            &json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32600}})
        ));
        assert!(!initialized(
            &json!({"jsonrpc": "2.0", "id": 2, "result": {"serverInfo": {"name": "shield"}}})
        ));
    }

    #[test]
    fn native_archives_keep_shield_and_its_notices_in_the_portable_layout() {
        let graph = json!({
            "packages": [
                {"id": "root", "name": "canonic-shield", "version": "1.2.3", "source": null},
                {"id": "process", "name": "canonic-supervisor-kit", "version": "1.2.3", "source": null}
            ],
            "resolve": {"root": "root", "nodes": [
                {"id": "root", "deps": [{"pkg": "process", "dep_kinds": [{"kind": null}]}]},
                {"id": "process", "deps": []}
            ]}
        });
        for (target, name) in [
            ("x86_64-apple-darwin", "shield"),
            ("aarch64-pc-windows-msvc", "shield.exe"),
        ] {
            let windows = target.ends_with("-msvc");
            let root = tempfile::tempdir().unwrap();
            let package = root.path().join("package");
            let sysroot = root.path().join("sysroot");
            fs::create_dir_all(sysroot.join("share/doc/rust")).unwrap();
            fs::create_dir(&package).unwrap();
            fs::write(package.join("LICENSE"), "Acme license").unwrap();
            fs::write(
                sysroot.join("share/doc/rust/COPYRIGHT-library.html"),
                "Rust notices",
            )
            .unwrap();
            let binary = root.path().join("built");
            fs::write(&binary, b"test binary").unwrap();
            let stage = root.path().join("stage");
            let manifest = json!({"product": "Shield", "version": "1.2.3", "target": target});
            stage_native(&package, &stage, &binary, name, manifest, &graph, &sysroot).unwrap();

            let archive = root.path().join(archive_name("1.2.3", target));
            let folder = format!("shield-1.2.3-{target}");
            if windows {
                archive::write_zip(&stage, &archive).unwrap();
            } else {
                archive::write_tar_gz(&stage, &folder, &archive).unwrap();
            }
            let checksum = write_checksum(&archive).unwrap();
            let extracted = root.path().join("extracted");
            archive::unpack(&archive, &extracted, windows).unwrap();
            let installed = if windows {
                extracted
            } else {
                extracted.join(&folder)
            };

            assert_eq!(fs::read(installed.join(name)).unwrap(), b"test binary");
            assert_eq!(
                fs::read(installed.join("LICENSE")).unwrap(),
                b"Acme license"
            );
            assert!(
                installed
                    .join("licenses/rust-standard-library/COPYRIGHT-library.html")
                    .is_file()
            );
            let build: Value =
                serde_json::from_str(&fs::read_to_string(installed.join("BUILD.json")).unwrap())
                    .unwrap();
            assert_eq!(
                build["binary_sha256"],
                json!(digest(&installed.join(name)).unwrap())
            );
            assert_eq!(
                build["first_party"],
                json!(["canonic-supervisor-kit 1.2.3", "canonic-shield 1.2.3"])
            );
            let archive_file = archive.file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(
                fs::read_to_string(root.path().join(format!("{archive_file}.sha256"))).unwrap(),
                format!("{checksum}  {archive_file}\n")
            );
            assert_eq!(checksum, digest(&archive).unwrap());
            assert_eq!(
                candidate("1.2.3", target, &"a".repeat(40), &archive, &checksum),
                json!({"version": "1.2.3", "target": target, "commit": "a".repeat(40),
                    "archive": archive_file, "sha256": checksum})
            );
        }
    }

    /// A stand-in executable that answers `--version` and one MCP request
    /// with `reply`, and fails unless it runs as `mcp serve --skills-only`
    /// in `project` with an initialize request.
    #[cfg(unix)]
    fn fake_shield(folder: &Path, project: &Path, version: &str, reply: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = folder.join("shield");
        let project = project.canonicalize().unwrap();
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = --version ]; then echo 'shield {version}'; exit 0; fi\n\
                 [ \"$*\" = 'mcp serve --skills-only' ] || exit 3\n\
                 [ \"$(pwd -P)\" = '{}' ] || exit 4\n\
                 read -r request\n\
                 case \"$request\" in *'\"method\":\"initialize\"'*) ;; *) exit 5 ;; esac\n\
                 echo '{reply}'\n",
                project.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    fn smoke_runs_the_extracted_executable_from_the_empty_project() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        let ready = r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"shield"}}}"#;
        let refused = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600}}"#;

        let binary = fake_shield(root.path(), &project, "1.2.3", ready);
        smoke(&binary, "1.2.3", &project).unwrap();
        let error = smoke(&binary, "1.2.4", &project).unwrap_err();
        assert!(error.contains("unexpected version"), "{error}");

        let binary = fake_shield(root.path(), &project, "1.2.3", refused);
        let error = smoke(&binary, "1.2.3", &project).unwrap_err();
        assert!(error.contains("did not initialize"), "{error}");

        // Anything but JSON-RPC on standard output breaks MCP clients.
        for noisy in [format!("Starting Shield\n{ready}"), format!("{ready}\nbye")] {
            let binary = fake_shield(root.path(), &project, "1.2.3", &noisy);
            let error = smoke(&binary, "1.2.3", &project).unwrap_err();
            assert!(error.contains("non-JSON"), "{error}");
        }
    }

    #[test]
    fn release_build_refuses_unknown_targets_before_building() {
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
