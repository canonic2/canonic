//! Third-party license notices for a release archive, collected from the
//! locked Cargo release build.
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{Value, json};

use crate::Result;
use crate::archive::{entries, slash_path};
use crate::process::output;

// Keep exact names so unrelated local and Git dependencies still fail admission.
const FIRST_PARTY: &[&str] = &[
    "canonic-agent-kit",
    "canonic-agent-kit-core",
    "canonic-agent-kit-files",
    "canonic-agent-kit-registration",
    "canonic-agent-kit-sessions",
    "canonic-agent-kit-usage",
    "canonic-agent-kit-worktree",
    "canonic-connection-kit",
    "canonic-connection-kit-accounts",
    "canonic-connection-kit-credentials",
    "canonic-connection-kit-oauth",
    "canonic-connection-kit-providers",
    "canonic-connection-kit-setup",
    "canonic-connection-kit-store",
    "canonic-driver-kit",
    "canonic-driver-kit-android",
    "canonic-driver-kit-browser",
    "canonic-driver-kit-browser-cdp",
    "canonic-driver-kit-browser-contracts",
    "canonic-driver-kit-browser-devtools",
    "canonic-driver-kit-browser-media",
    "canonic-driver-kit-browser-network",
    "canonic-driver-kit-browser-playwright",
    "canonic-driver-kit-browser-preparation",
    "canonic-driver-kit-browser-regexp",
    "canonic-driver-kit-browser-runtime",
    "canonic-driver-kit-browser-wire",
    "canonic-driver-kit-build",
    "canonic-driver-kit-control",
    "canonic-driver-kit-core",
    "canonic-driver-kit-desktop",
    "canonic-driver-kit-device",
    "canonic-driver-kit-host",
    "canonic-driver-kit-http",
    "canonic-driver-kit-ios",
    "canonic-driver-kit-media",
    "canonic-driver-kit-native",
    "canonic-driver-kit-program",
    "canonic-driver-kit-selectors",
    "canonic-mcp-kit",
    "canonic-storage-kit",
    "canonic-supervisor-kit",
    "canonic-workflow-kit",
    "canonic-workflow-kit-core",
    "canonic-workflow-kit-engine",
    "canonic-workflow-kit-runner",
    "canonic-workflow-kit-scripts",
    "canonic-testrun",
    "canonic-testrun-diagnostics",
    "canonic-tui-kit",
    "canonic-cli-update",
];
const MAX_NOTICE_BYTES: u64 = 8_388_608;
const MAX_NOTICES: usize = 4096;
const MAX_TOTAL_BYTES: u64 = 67_108_864;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// License metadata for packages selected by Testrun's locked release build.
pub fn metadata(build: &mut Command, target: &str) -> Result<Vec<Value>> {
    // Workspace metadata unifies features from other members. Use the build
    // unit graph to select Testrun's crates, then look up their license metadata.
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
    let mut metadata: Value = serde_json::from_str(&output(
        Command::new("cargo")
            .current_dir(crate::package_root())
            .args([
                "metadata",
                "--locked",
                "--offline",
                "--format-version",
                "1",
                "--filter-platform",
                target,
            ]),
    )?)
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
    let (name, version, repository, license) = (
        text(item, "name"),
        text(item, "version"),
        text(item, "repository"),
        text(item, "license"),
    );
    if license == "MIT"
        && matches!(name, "uuid-simd" | "vsimd")
        && version == "0.8.0"
        && repository == "https://github.com/Nugine/simd"
    {
        let reviewed =
            published_commit(item).as_deref() == Some("d74c030d9dc4f3cae02146d1f497ff62726ef09a");
        return reviewed.then(|| package.join("../shield/third-party/simd-0.8.0.LICENSE"));
    }
    if license == "MIT"
        && matches!(
            (name, version),
            ("jsonschema-regex" | "jsonschema-value", "0.64.1")
                | (
                    "jsonschema-graph" | "jsonschema-regex" | "jsonschema-value",
                    "0.65.0" | "0.67.0",
                )
        )
        && repository == "https://github.com/Stranger6667/jsonschema"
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
    let revision = match (name, version, repository, license) {
        (
            "alloc-stdlib",
            "0.3.0",
            "https://github.com/dropbox/rust-alloc-no-stdlib",
            "BSD-3-Clause",
        ) => "0a81fd6928ea3b33c8cd484aa4575d50ffb98012",
        ("idevice", "0.1.68", "https://github.com/jkcoxson/idevice", "MIT") => {
            "d32c8189c51c2789496b0768039419c3705498c3"
        }
        (
            "ns-keyed-archive",
            "0.1.5",
            "https://github.com/jkcoxson/ns_keyed_archive",
            "MIT OR Apache-2.0",
        ) => "f8cec65e865cb48301d33b2244bec45a2f3d2bc2",
        ("plist-macro", "0.1.6", "https://github.com/jkcoxson/plist_macro", "MIT") => {
            "d1d48559ddc8e9bd263f36180bbe1d4f2a3d55e5"
        }
        _ => return None,
    };
    (published_commit(item).as_deref() == Some(revision)).then(|| {
        package
            .join("third-party/cargo-notices")
            .join(format!("{name}.LICENSE"))
    })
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
/// BUILD.json fields that list them.
pub fn stage_notices(package: &Path, stage: &Path, crates: &[Value]) -> Result<Value> {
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
        let mut files: BTreeSet<PathBuf> = entries(&root)?
            .into_iter()
            .filter(|path| {
                pattern.is_match(&path.file_name().unwrap_or_default().to_string_lossy())
            })
            .map(|path| root.join(path))
            .filter(|path| path.is_file())
            .collect();
        if let Some(license) = item["license_file"].as_str() {
            files.insert(root.join(license));
        }
        // The font files carry their own notices in addition to the Rust wrapper's.
        if name == "dejavu" {
            files.insert(root.join("assets/dejavu-fonts-ttf-2.37/LICENSE"));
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
    Ok(json!({"first_party": first_party, "dependencies": rows}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_the_unique_packages_in_the_release_build() {
        let packages = json!([
            {"id": "testrun", "name": "canonic-testrun"},
            {"id": "runtime", "name": "acme-runtime"},
            {"id": "dev", "name": "acme-dev"}
        ]);
        let build = json!({"units": [
            {"pkg_id": "testrun"}, {"pkg_id": "runtime"}, {"pkg_id": "runtime"}
        ]});
        let selected = dependencies(&build, packages).unwrap();
        let names: Vec<_> = selected.iter().map(|item| text(item, "name")).collect();
        assert_eq!(names, ["acme-runtime", "canonic-testrun"]);
    }

    #[test]
    fn stages_every_declared_product_crate_as_first_party() {
        let package = crate::package_root();
        let workspace = fs::read_to_string(package.join("Cargo.toml"))
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        let version = workspace["workspace"]["package"]["version"]
            .as_str()
            .unwrap();
        let names: Vec<String> = workspace["workspace"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|member| member.as_str().unwrap())
            .filter(|member| *member != "xtask")
            .map(|member| {
                let manifest = fs::read_to_string(package.join(member).join("Cargo.toml"))
                    .unwrap()
                    .parse::<toml_edit::DocumentMut>()
                    .unwrap();
                manifest["package"]["name"].as_str().unwrap().to_owned()
            })
            .collect();
        assert!(names.len() > 1);
        let crates: Vec<_> = names
            .iter()
            .map(|name| json!({"name": name, "version": version, "source": null}))
            .collect();
        let stage = tempfile::tempdir().unwrap();
        let record = stage_notices(&package, stage.path(), &crates).unwrap();
        let expected: Vec<_> = names
            .iter()
            .map(|name| format!("{name} {version}"))
            .collect();
        assert_eq!(record, json!({"first_party": expected, "dependencies": []}));
    }

    #[test]
    fn rejects_unknown_local_and_git_sources() {
        let stage = tempfile::tempdir().unwrap();
        for (name, source) in [
            ("canonic-testrun-unreviewed", Value::Null),
            ("acme-runtime", Value::Null),
            (
                "canonic-driver-kit-android",
                json!("git+https://example.com/runtime#unreviewed"),
            ),
        ] {
            let crates = [json!({"name": name, "version": "0.24.0", "source": source})];
            assert_eq!(
                stage_notices(Path::new("."), stage.path(), &crates).unwrap_err(),
                format!("Unreviewed dependency source: {name}")
            );
        }
    }

    #[test]
    fn jsonschema_split_licenses_require_a_matching_reviewed_parent() {
        let parent = json!({
            "name": "jsonschema", "version": "0.67.0", "license": "MIT",
            "repository": "https://github.com/Stranger6667/jsonschema",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "manifest_path": "/cache/jsonschema-0.67.0/Cargo.toml"
        });
        for name in ["jsonschema-graph", "jsonschema-regex", "jsonschema-value"] {
            let mut split = parent.clone();
            split["name"] = json!(name);
            assert_eq!(
                reviewed_license(Path::new("."), &split, std::slice::from_ref(&parent)),
                Some(PathBuf::from("/cache/jsonschema-0.67.0/LICENSE"))
            );
            let mut mismatched = parent.clone();
            mismatched["source"] = json!("git+https://example.com/unreviewed");
            assert!(reviewed_license(Path::new("."), &split, &[mismatched]).is_none());
            let mut unreviewed = parent.clone();
            unreviewed["version"] = json!("0.66.0");
            split["version"] = json!("0.66.0");
            assert!(reviewed_license(Path::new("."), &split, &[unreviewed]).is_none());
        }
    }

    #[test]
    fn stages_notices_from_the_locked_native_testrun_build() {
        let package = crate::package_root();
        let host = output(Command::new("rustc").arg("-vV").current_dir(&package)).unwrap();
        let target = host
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        let crates = metadata(
            Command::new("cargo").current_dir(&package).args([
                "build",
                "--release",
                "--locked",
                "--bin",
                "testrun",
                "--target",
                target,
            ]),
            target,
        )
        .unwrap();
        assert!(crates.iter().any(|item| item["name"] == "canonic-testrun"));
        assert!(crates.iter().all(|item| item["name"] != "xtask"));
        let stage = tempfile::tempdir().unwrap();
        let record = stage_notices(&package, stage.path(), &crates).unwrap();
        assert!(record["dependencies"].as_array().unwrap().len() > 100);
    }
}
