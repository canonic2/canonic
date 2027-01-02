//! Third-party license notices for a release archive, collected from the
//! locked Cargo release build and the Rust standard library.
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{Value, json};

use crate::archive::{files_below, slash_path};
use crate::process::output;
use crate::{Result, cargo};

const FIRST_PARTY: &[&str] = &[
    "canonic-agent-kit",
    "canonic-agent-kit-acp",
    "canonic-agent-kit-claude",
    "canonic-agent-kit-codex",
    "canonic-agent-kit-context",
    "canonic-agent-kit-core",
    "canonic-agent-kit-dispatch",
    "canonic-agent-kit-files",
    "canonic-agent-kit-history",
    "canonic-agent-kit-lint",
    "canonic-agent-kit-mcp",
    "canonic-agent-kit-plugins",
    "canonic-agent-kit-protocol",
    "canonic-agent-kit-registration",
    "canonic-agent-kit-relay",
    "canonic-agent-kit-skills",
    "canonic-agent-kit-t3",
    "canonic-agent-kit-terminal",
    "canonic-agent-kit-usage",
    "canonic-agent-kit-worktree",
    "canonic-hub",
    "canonic-hub-checkout",
    "canonic-hub-configuration",
    "canonic-hub-execution",
    "canonic-hub-foundation",
    "canonic-hub-proxy-protocol",
    "canonic-hub-skills",
    "canonic-connection-kit-oauth",
    "canonic-connection-kit-providers",
    "canonic-connection-kit-store",
    "canonic-mcp-kit",
    "canonic-supervisor-kit",
    "canonic-tui-kit",
    "canonic-cli-update",
];
const MAX_NOTICE_BYTES: u64 = 8_388_608;
const MAX_NOTICES: usize = 4096;
const MAX_TOTAL_BYTES: u64 = 67_108_864;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// License metadata for packages selected by Hub's locked release build.
pub fn metadata(build: &mut Command, target: &str) -> Result<Vec<Value>> {
    // Workspace metadata unifies features from other members. Use the build
    // unit graph to select Hub's crates, then look up their license metadata.
    let build: Value = serde_json::from_str(&output(build.args([
        "--offline",
        "-Z",
        "unstable-options",
        "--unit-graph",
    ]))?)
    .map_err(|error| format!("invalid Cargo build unit graph: {error}"))?;
    if build["version"] != 1 {
        return Err("unexpected Cargo build unit graph version".into());
    }
    let mut metadata: Value = serde_json::from_str(&output(cargo().args([
        "metadata",
        "--locked",
        "--offline",
        "--format-version",
        "1",
        "--filter-platform",
        target,
    ]))?)
    .map_err(|error| format!("invalid cargo metadata: {error}"))?;
    let packages = metadata["packages"].take();
    dependencies(&build, packages)
}

/// Join release build units to metadata by Cargo package ID and de-duplicate
/// packages that have multiple units (such as a build script and a library).
fn dependencies(build: &Value, packages: Value) -> Result<Vec<Value>> {
    let mut packages = match packages {
        Value::Array(packages) => packages
            .into_iter()
            .map(|item| (text(&item, "id").to_owned(), item))
            .collect::<HashMap<_, _>>(),
        _ => return Err("cargo metadata has no packages".into()),
    };
    let ids: BTreeSet<_> = build["units"]
        .as_array()
        .ok_or("cargo unit graph has no build units")?
        .iter()
        .map(|unit| text(unit, "pkg_id"))
        .collect();
    if ids.is_empty() || ids.len() > 2048 {
        return Err("Unexpected dependency graph size".into());
    }
    ids.into_iter()
        .map(|id| {
            packages
                .remove(id)
                .ok_or_else(|| format!("cargo metadata misses package {id}"))
        })
        .collect()
}

/// A license that these crate versions left out of their archives, taken
/// from the matching upstream release or a reviewed copy in third-party/.
fn reviewed_license(package: &Path, item: &Value, crates: &[Value]) -> Option<PathBuf> {
    if text(item, "license") != "MIT" {
        return None;
    }
    let (name, version, repository) = (
        text(item, "name"),
        text(item, "version"),
        text(item, "repository"),
    );
    if matches!(name, "uuid-simd" | "vsimd")
        && version == "0.8.0"
        && repository == "https://github.com/Nugine/simd"
    {
        let reviewed =
            published_commit(item).as_deref() == Some("d74c030d9dc4f3cae02146d1f497ff62726ef09a");
        return reviewed.then(|| package.join("../shield/third-party/simd-0.8.0.LICENSE"));
    }
    // These reviewed split-crate releases omit the license bundled by their
    // matching jsonschema release. Keep unknown versions fail-closed.
    if matches!(
        (name, version),
        ("jsonschema-regex" | "jsonschema-value", "0.63.2")
            | (
                "jsonschema-graph" | "jsonschema-regex" | "jsonschema-value",
                "0.65.0" | "0.67.0",
            )
    ) && repository == "https://github.com/Stranger6667/jsonschema"
    {
        return crates
            .iter()
            .find(|sibling| {
                text(sibling, "name") == "jsonschema"
                    && ["version", "source", "repository", "license"]
                        .iter()
                        .all(|field| sibling[*field] == item[*field])
            })
            .map(|sibling| Path::new(text(sibling, "manifest_path")).with_file_name("LICENSE"));
    }
    if name == "pratt" && version == "0.4.0" && repository == "https://github.com/segeljakt/pratt/"
    {
        let reviewed =
            published_commit(item).as_deref() == Some("4a00d5eaf44aabc0856ae4e1d05fcd8eab646a94");
        return reviewed.then(|| package.join("third-party/pratt-0.4.0.LICENSE"));
    }
    None
}

/// The upstream commit a published crate records in `.cargo_vcs_info.json`.
fn published_commit(item: &Value) -> Option<String> {
    let vcs = Path::new(text(item, "manifest_path")).with_file_name(".cargo_vcs_info.json");
    let value: Value = serde_json::from_str(&fs::read_to_string(vcs).ok()?).ok()?;
    value["git"]["sha1"].as_str().map(str::to_owned)
}

struct Copier<'a> {
    stage: &'a Path,
    count: usize,
    total: u64,
}

impl Copier<'_> {
    fn copy(&mut self, source: &Path, relative: &Path) -> Result<String> {
        let metadata = fs::symlink_metadata(source)
            .map_err(|error| format!("cannot read notice {}: {error}", source.display()))?;
        if !metadata.is_file() {
            return Err("A notice must be an ordinary file".into());
        }
        self.count += 1;
        self.total += metadata.len();
        if metadata.len() > MAX_NOTICE_BYTES
            || self.count > MAX_NOTICES
            || self.total > MAX_TOTAL_BYTES
        {
            return Err("Notice size bound exceeded".into());
        }
        let target = self.stage.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        fs::copy(source, &target)
            .map_err(|error| format!("cannot copy {}: {error}", source.display()))?;
        Ok(slash_path(relative))
    }
}

/// Copies each dependency's notices under `stage/licenses` and returns the
/// BUILD.json fields that list them, with the number of files copied.
pub fn stage_notices(
    package: &Path,
    stage: &Path,
    crates: &[Value],
    rust_sysroot: &Path,
) -> Result<(Value, usize)> {
    let pattern =
        Regex::new(r"(?i)licen[sc]e|copying|copyright|notice").expect("valid notice pattern");
    let mut copier = Copier {
        stage,
        count: 0,
        total: 0,
    };
    let (mut rows, mut first_party, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for item in crates {
        let (name, version) = (text(item, "name"), text(item, "version"));
        if FIRST_PARTY.contains(&name) && item["source"].is_null() {
            first_party.push(format!("{name} {version}"));
            continue;
        }
        if !text(item, "source").starts_with("registry+") {
            return Err(format!("Unreviewed dependency source: {name}"));
        }
        let root = Path::new(text(item, "manifest_path"))
            .parent()
            .ok_or("dependency manifest has no folder")?
            .canonicalize()
            .map_err(|error| format!("cannot resolve the {name} sources: {error}"))?;
        let mut files: BTreeSet<PathBuf> = files_below(&root)?
            .into_iter()
            .filter(|path| {
                pattern.is_match(&path.file_name().unwrap_or_default().to_string_lossy())
            })
            .collect();
        if let Some(license) = item["license_file"].as_str() {
            files.insert(root.join(license));
        }
        let folder = PathBuf::from("licenses").join(format!("{name}-{version}"));
        let mut notices = Vec::new();
        for file in &files {
            let resolved = file
                .canonicalize()
                .map_err(|error| format!("cannot resolve {}: {error}", file.display()))?;
            let relative = resolved
                .strip_prefix(&root)
                .map_err(|_| format!("{} is outside its crate", file.display()))?;
            notices.push(copier.copy(file, &folder.join(relative))?);
        }
        if notices.is_empty() {
            let Some(reviewed) = reviewed_license(package, item, crates) else {
                missing.push(format!("{name} {version}"));
                continue;
            };
            notices.push(copier.copy(&reviewed, &folder.join("LICENSE"))?);
        }
        rows.push(json!({"name": name, "version": version, "license": item["license"], "notices": notices}));
    }
    if !missing.is_empty() {
        return Err(format!("Missing notices: {}", missing.join(", ")));
    }
    copier.copy(
        &rust_sysroot.join("share/doc/rust/COPYRIGHT-library.html"),
        Path::new("licenses/rust-standard-library/COPYRIGHT-library.html"),
    )?;
    Ok((
        json!({"first_party": first_party, "dependencies": rows}),
        copier.count,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonschema_split_crates_use_only_the_matching_release_license() {
        let package = Path::new("/acme/hub");
        let parent = json!({"name":"jsonschema", "version":"0.67.0", "license":"MIT",
            "source":"registry+https://github.com/rust-lang/crates.io-index",
            "repository":"https://github.com/Stranger6667/jsonschema",
            "manifest_path":"/registry/jsonschema/Cargo.toml"});
        for name in ["jsonschema-graph", "jsonschema-regex", "jsonschema-value"] {
            let mut child = parent.clone();
            child["name"] = json!(name);
            assert_eq!(
                reviewed_license(package, &child, std::slice::from_ref(&parent)),
                Some(PathBuf::from("/registry/jsonschema/LICENSE"))
            );
            assert_eq!(reviewed_license(package, &child, &[]), None);
            for field in ["version", "source", "repository", "license"] {
                let mut different = parent.clone();
                different[field] = json!("different");
                assert_eq!(reviewed_license(package, &child, &[different]), None);
            }
            child["version"] = json!("0.67.1");
            let mut newer = parent.clone();
            newer["version"] = child["version"].clone();
            assert_eq!(reviewed_license(package, &child, &[newer]), None);
        }
    }

    #[test]
    fn internal_language_crates_stage_as_first_party() {
        let folder = tempfile::tempdir().unwrap();
        let sysroot = folder.path().join("sysroot");
        let rust_notices = sysroot.join("share/doc/rust");
        fs::create_dir_all(&rust_notices).unwrap();
        fs::write(rust_notices.join("COPYRIGHT-library.html"), "Rust notices").unwrap();
        let stage = folder.path().join("stage");
        let crates = [
            json!({"name":"canonic-hub-checkout", "version":"0.1.0", "source":null}),
            json!({"name":"canonic-hub-configuration", "version":"0.1.0", "source":null}),
            json!({"name":"canonic-hub-execution", "version":"0.1.0", "source":null}),
            json!({"name":"canonic-hub-foundation", "version":"0.1.0", "source":null}),
            json!({"name":"canonic-hub-skills", "version":"0.1.0", "source":null}),
        ];
        let (record, count) = stage_notices(folder.path(), &stage, &crates, &sysroot).unwrap();
        assert_eq!(record["dependencies"], json!([]));
        assert_eq!(
            record["first_party"],
            json!([
                "canonic-hub-checkout 0.1.0",
                "canonic-hub-configuration 0.1.0",
                "canonic-hub-execution 0.1.0",
                "canonic-hub-foundation 0.1.0",
                "canonic-hub-skills 0.1.0"
            ])
        );
        assert_eq!(count, 1);
        assert!(
            stage
                .join("licenses/rust-standard-library/COPYRIGHT-library.html")
                .is_file()
        );

        let unreviewed = [json!({"name":"acme-unreviewed", "source":null})];
        assert!(stage_notices(folder.path(), &stage, &unreviewed, &sysroot).is_err());
    }

    #[test]
    fn uses_the_reviewed_pratt_license_for_the_published_revision() {
        let folder = tempfile::tempdir().unwrap();
        let vcs = folder.path().join(".cargo_vcs_info.json");
        let item = json!({"name": "pratt", "version": "0.4.0", "license": "MIT",
            "manifest_path": folder.path().join("Cargo.toml"),
            "repository": "https://github.com/segeljakt/pratt/"});
        let package = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        fs::write(
            &vcs,
            r#"{"git":{"sha1":"4a00d5eaf44aabc0856ae4e1d05fcd8eab646a94"}}"#,
        )
        .unwrap();
        assert!(reviewed_license(package, &item, &[]).unwrap().is_file());
        fs::write(&vcs, r#"{"git":{"sha1":"another-revision"}}"#).unwrap();
        assert_eq!(reviewed_license(package, &item, &[]), None);
    }

    #[test]
    fn joins_only_unique_build_packages_to_metadata() {
        let packages = json!([
            {"id": "hub", "name": "canonic-hub"},
            {"id": "runtime", "name": "acme-runtime"},
            {"id": "dev", "name": "acme-dev"},
            {"id": "xtask-feature", "name": "acme-workspace-feature"}
        ]);
        let graph = json!({
            "units": [
                {"pkg_id": "hub"},
                {"pkg_id": "runtime"},
                {"pkg_id": "runtime"}
            ]
        });
        let selected = dependencies(&graph, packages).unwrap();
        let names: Vec<_> = selected.iter().map(|item| text(item, "name")).collect();
        assert_eq!(names, ["canonic-hub", "acme-runtime"]);
    }

    #[test]
    #[ignore = "requires the locked dependencies for the native release target in Cargo's cache"]
    fn stages_notices_from_the_locked_native_hub_build() {
        let package = crate::package_root();
        let host = output(Command::new("rustc").arg("-vV").current_dir(&package)).unwrap();
        let target = host
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        let crates = metadata(
            cargo().args([
                "build",
                "--release",
                "--locked",
                "--bin",
                "hub",
                "--target",
                target,
            ]),
            target,
        )
        .unwrap();
        assert!(crates.iter().any(|item| item["name"] == "canonic-hub"));
        assert!(
            crates
                .iter()
                .all(|item| item["name"] != "xtask" && item["name"] != "zip")
        );
        let sysroot = output(
            Command::new("rustc")
                .args(["--print", "sysroot"])
                .current_dir(&package),
        )
        .unwrap();
        let stage = tempfile::tempdir().unwrap();
        let (record, count) =
            stage_notices(&package, stage.path(), &crates, Path::new(&sysroot)).unwrap();
        assert!(count > record["dependencies"].as_array().unwrap().len());
        assert!(
            stage
                .path()
                .join("licenses/rust-standard-library/COPYRIGHT-library.html")
                .is_file()
        );
    }
}
