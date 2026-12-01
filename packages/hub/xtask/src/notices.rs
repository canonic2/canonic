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
use crate::process::output;

const FIRST_PARTY: &[&str] = &[
    "canonic-agent-kit",
    "canonic-hub",
    "canonic-hub-proxy-protocol",
    "canonic-mcp-kit",
    "canonic-process-kit",
    "canonic-tui-kit",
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
            .args([
                "metadata",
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

/// A license that this crate version left out of its archive, taken from a
/// reviewed copy in third-party/ that matches the published source revision.
fn reviewed_license(package: &Path, item: &Value) -> Option<PathBuf> {
    let published = (
        text(item, "name"),
        text(item, "version"),
        text(item, "license"),
        text(item, "repository"),
    );
    if published
        != (
            "pratt",
            "0.4.0",
            "MIT",
            "https://github.com/segeljakt/pratt/",
        )
    {
        return None;
    }
    let vcs = Path::new(text(item, "manifest_path")).with_file_name(".cargo_vcs_info.json");
    let commit = fs::read_to_string(vcs)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value["git"]["sha1"].as_str().map(str::to_owned));
    (commit.as_deref() == Some("4a00d5eaf44aabc0856ae4e1d05fcd8eab646a94"))
        .then(|| package.join("third-party/pratt-0.4.0.LICENSE"))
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
            let Some(reviewed) = reviewed_license(package, item) else {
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
        assert!(reviewed_license(package, &item).unwrap().is_file());
        fs::write(&vcs, r#"{"git":{"sha1":"another-revision"}}"#).unwrap();
        assert_eq!(reviewed_license(package, &item), None);
    }

    #[test]
    fn runtime_graph_skips_development_only_edges() {
        let graph = json!({
            "packages": [
                {"id": "root", "name": "canonic-hub"},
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
        assert_eq!(names, ["canonic-hub", "acme-runtime"]);
    }
}
