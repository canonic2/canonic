//! Third-party license notices for a release archive, collected from the
//! locked non-development Cargo graph and the Rust standard library.
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{Value, json};

use crate::Result;
use crate::archive::{files_below, slash_path};
use crate::process::{output, run};

const FIRST_PARTY: &[&str] = &[
    "canonic-shield",
    "shield-app",
    "shield-json",
    "shield-native",
    "shield-policy",
    "shield-shell-syntax",
    "shield-trace",
    "canonic-agent-kit",
    "canonic-agent-kit-core",
    "canonic-agent-kit-files",
    "canonic-agent-kit-registration",
    "canonic-agent-kit-usage",
    "canonic-agent-kit-worktree",
    "canonic-mcp-kit",
    "canonic-supervisor-kit",
    "canonic-registry-kit",
    "canonic-tui-kit",
    "canonic-cli-update",
];
const MAX_NOTICE_BYTES: u64 = 8_388_608;
const MAX_NOTICES: usize = 4096;
const MAX_TOTAL_BYTES: u64 = 67_108_864;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// The locked Cargo graph for one release target.
pub fn metadata(package: &Path, target: &str) -> Result<Value> {
    serde_json::from_str(&output(
        Command::new("cargo")
            .args(["metadata", "--manifest-path"])
            .arg(Path::new(crate::BINARY_CRATE).join("Cargo.toml"))
            .args([
                "--locked",
                "--offline",
                "--format-version",
                "1",
                "--filter-platform",
                target,
            ])
            .current_dir(package),
    )?)
    .map_err(|error| format!("invalid cargo metadata: {error}"))
}

/// The packages reachable from the graph's root through non-development edges.
fn dependencies(graph: &Value) -> Result<Vec<&Value>> {
    let packages: HashMap<&str, &Value> = graph["packages"]
        .as_array()
        .ok_or("cargo metadata has no packages")?
        .iter()
        .map(|item| (text(item, "id"), item))
        .collect();
    let nodes: HashMap<&str, &Value> = graph["resolve"]["nodes"]
        .as_array()
        .ok_or("cargo metadata has no resolved graph")?
        .iter()
        .map(|node| (text(node, "id"), node))
        .collect();
    let mut seen = BTreeSet::new();
    let mut pending = vec![text(&graph["resolve"], "root")];
    while let Some(identity) = pending.pop() {
        if !seen.insert(identity) {
            continue;
        }
        if seen.len() > 2048 {
            return Err("Unexpected dependency graph size".into());
        }
        let node = nodes
            .get(identity)
            .ok_or_else(|| format!("cargo metadata misses node {identity}"))?;
        for dependency in node["deps"].as_array().into_iter().flatten() {
            let runtime = dependency["dep_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|kind| kind["kind"].as_str() != Some("dev"));
            if runtime {
                pending.push(text(dependency, "pkg"));
            }
        }
    }
    seen.into_iter()
        .map(|identity| {
            packages
                .get(identity)
                .copied()
                .ok_or_else(|| format!("cargo metadata misses package {identity}"))
        })
        .collect()
}

/// A license that these crate versions left out of their archives, taken
/// from the matching upstream release or a reviewed copy in third-party/.
fn shared_upstream_license(package: &Path, item: &Value, crates: &[&Value]) -> Option<PathBuf> {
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
        let vcs = Path::new(text(item, "manifest_path")).with_file_name(".cargo_vcs_info.json");
        let commit = fs::read_to_string(vcs)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value["git"]["sha1"].as_str().map(str::to_owned));
        return (commit.as_deref() == Some("d74c030d9dc4f3cae02146d1f497ff62726ef09a"))
            .then(|| package.join("third-party/simd-0.8.0.LICENSE"));
    }
    if matches!(
        name,
        "jsonschema-graph" | "jsonschema-regex" | "jsonschema-value"
    ) && matches!(version, "0.63.2" | "0.64.1" | "0.65.0" | "0.67.0")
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
    if name == "windows-permissions" && version == "0.2.4" {
        return Some(package.join("third-party/windows-permissions-0.2.4/NOTICE.txt"));
    }
    None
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
    graph: &Value,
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
    let crates = dependencies(graph)?;
    for &item in &crates {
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
            let Some(upstream) = shared_upstream_license(package, item, &crates) else {
                missing.push(format!("{name} {version}"));
                continue;
            };
            let basename = if name == "windows-permissions" {
                "NOTICE.txt"
            } else {
                "LICENSE"
            };
            notices.push(copier.copy(&upstream, &folder.join(basename))?);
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

/// `cargo xtask check-notices`: stages the notices of every release target,
/// as its release build does, without building Shield.
pub fn check(package: &Path, targets: &[&str]) -> Result<()> {
    // Without a target, Cargo downloads the crates of every platform.
    run(Command::new("cargo")
        .args(["fetch", "--locked"])
        .current_dir(package))?;
    let sysroot = PathBuf::from(output(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .current_dir(package),
    )?);
    // Platform-only crates differ, so report every target before failing.
    let mut failures = Vec::new();
    for target in targets {
        let stage = tempfile::tempdir()
            .map_err(|error| format!("cannot create a notices folder: {error}"))?;
        let graph = metadata(package, target)?;
        match stage_notices(package, stage.path(), &graph, &sysroot) {
            Ok((_, count)) => println!("{target}: {count} notices"),
            Err(error) => failures.push(format!("{target}: {error}")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_without_a_license_file_is_reported_missing() {
        let root = tempfile::tempdir().unwrap();
        let graph = json!({
            "packages": [
                {"id": "root", "name": "canonic-shield", "version": "1.2.3", "source": null},
                {"id": "acme", "name": "acme", "version": "1.0.0", "source": "registry+acme",
                    "manifest_path": root.path().join("Cargo.toml")}
            ],
            "resolve": {"root": "root", "nodes": [
                {"id": "root", "deps": [{"pkg": "acme", "dep_kinds": [{"kind": null}]}]},
                {"id": "acme", "deps": []}
            ]}
        });
        let stage = root.path().join("stage");
        assert_eq!(
            stage_notices(root.path(), &stage, &graph, root.path()).unwrap_err(),
            "Missing notices: acme 1.0.0"
        );
    }

    #[test]
    fn uses_the_license_from_the_matching_locked_upstream_release() {
        let package = Path::new("/acme/shield");
        let fields = json!({"version": "0.67.0", "source": "registry+locked",
            "repository": "https://github.com/Stranger6667/jsonschema", "license": "MIT"});
        let mut parent = fields.clone();
        parent["name"] = json!("jsonschema");
        parent["manifest_path"] = json!("/registry/jsonschema/Cargo.toml");
        for name in ["jsonschema-graph", "jsonschema-regex", "jsonschema-value"] {
            let mut child = fields.clone();
            child["name"] = json!(name);
            assert_eq!(
                shared_upstream_license(package, &child, &[&parent]),
                Some(PathBuf::from("/registry/jsonschema/LICENSE"))
            );
            let mut newer = parent.clone();
            newer["version"] = json!("0.67.1");
            assert_eq!(shared_upstream_license(package, &child, &[&newer]), None);
        }
        let mut unrelated = fields;
        unrelated["name"] = json!("unrelated");
        assert_eq!(
            shared_upstream_license(package, &unrelated, &[&parent]),
            None
        );
    }

    #[test]
    fn uses_the_vendored_simd_license_for_the_published_revision() {
        let folder = tempfile::tempdir().unwrap();
        let manifest = folder.path().join("Cargo.toml");
        let vcs = folder.path().join(".cargo_vcs_info.json");
        let item = json!({"name": "vsimd", "version": "0.8.0", "license": "MIT",
            "manifest_path": manifest, "repository": "https://github.com/Nugine/simd"});
        let package = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        fs::write(
            &vcs,
            r#"{"git":{"sha1":"d74c030d9dc4f3cae02146d1f497ff62726ef09a"}}"#,
        )
        .unwrap();
        let notice = shared_upstream_license(package, &item, &[]).unwrap();
        assert!(
            fs::read_to_string(notice)
                .unwrap()
                .contains("Copyright (c) 2021 Nugine")
        );
        fs::write(&vcs, r#"{"git":{"sha1":"other"}}"#).unwrap();
        assert_eq!(shared_upstream_license(package, &item, &[]), None);
    }

    /// A local dependency missing from one of these lists fails only when a
    /// release builds.
    #[test]
    fn release_lists_cover_every_local_dependency() {
        let package = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let rustc = output(Command::new("rustc").arg("-vV")).unwrap();
        let host = rustc
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        let windows = fs::read_to_string(package.join("scripts/package-windows.ps1")).unwrap();
        let graph = metadata(package, host).unwrap();
        for item in dependencies(&graph).unwrap() {
            if !item["source"].is_null() {
                continue;
            }
            let name = text(item, "name");
            assert!(FIRST_PARTY.contains(&name), "FIRST_PARTY misses {name}");
            assert!(
                windows.contains(&format!("'{name}'")),
                "package-windows.ps1 misses {name}"
            );
            let source = Path::new(text(item, "manifest_path"))
                .strip_prefix(package.parent().unwrap())
                .unwrap();
            let folder = source.iter().next().unwrap().to_str().unwrap();
            assert!(
                crate::linux::SOURCES.contains(&folder),
                "the Linux builder's SOURCES misses {folder}"
            );
        }
    }

    #[test]
    fn runtime_graph_skips_development_only_edges() {
        let graph = json!({
            "packages": [
                {"id": "root", "name": "canonic-shield"},
                {"id": "runtime", "name": "acme-runtime"},
                {"id": "dev", "name": "acme-dev"}
            ],
            "resolve": {"root": "root", "nodes": [
                {"id": "root", "deps": [
                    {"pkg": "runtime", "dep_kinds": [{"kind": null}]},
                    {"pkg": "dev", "dep_kinds": [{"kind": "dev"}]}
                ]},
                {"id": "runtime", "deps": []},
                {"id": "dev", "deps": []}
            ]}
        });
        let names: Vec<_> = dependencies(&graph)
            .unwrap()
            .iter()
            .map(|item| text(item, "name").to_owned())
            .collect();
        assert_eq!(names, ["canonic-shield", "acme-runtime"]);
    }
}
