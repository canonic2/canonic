//! Build input selection and successful artifact reuse, independent of Cargo I/O.
#[cfg(feature = "objc")]
mod objc;
#[cfg(feature = "objc")]
pub use objc::compile as objc;

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

mod hex {
    pub fn encode(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            text.push(char::from(DIGITS[usize::from(byte >> 4)]));
            text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
        text
    }
}

pub fn inputs(root: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    fn visit(path: &Path, extensions: &[&str], files: &mut Vec<PathBuf>) {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with('.') || matches!(name.as_ref(), "xcuserdata" | "build") {
            return;
        }
        if path.is_dir() {
            for entry in std::fs::read_dir(path).expect("Read build inputs") {
                visit(&entry.expect("Build input").path(), extensions, files);
            }
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            files.push(path.into());
        }
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root).expect("Read build input directory") {
        visit(&entry.expect("Build input").path(), extensions, &mut files);
    }
    files.sort();
    files
}

/// Local path dependencies compiled into `package`, followed transitively.
/// Development-only dependencies never reach the binary and are excluded.
pub fn local_dependencies(package: &Path) -> Vec<PathBuf> {
    let mut pending = vec![package.to_path_buf()];
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(root) = pending.pop() {
        let manifest = read_manifest(&root);
        for dependency in dependency_paths(&root, &manifest) {
            // Preserve the relative spelling for reproducible fingerprints.
            let canonical = dependency.canonicalize().expect("Resolve local dependency");
            if seen.insert(canonical) {
                found.push(dependency.clone());
                pending.push(dependency);
            }
        }
    }
    found.sort();
    found
}

// Watch directories as well as files so new embedded assets invalidate a build.
const INPUT_DIRECTORIES: &[(&str, &[&str])] = &[
    ("src", &["rs", "json", "js", "cjs", "py", "hex"]),
    ("native", &["m", "h", "c", "cpp", "swift", "py", "ps1"]),
    ("helper", &["java"]),
    ("runner", &["swift", "m", "h", "pbxproj", "xcscheme"]),
];

/// Existing roots to watch with Cargo's rerun-if-changed directive.
pub fn dependency_watches(dependency: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["Cargo.toml", "build.rs"]
        .into_iter()
        .chain(INPUT_DIRECTORIES.iter().map(|(name, _)| *name))
        .map(|name| dependency.join(name))
        .filter(|path| path.exists())
}

/// A path dependency's compiled inputs. Cargo.lock records no checksum for
/// path dependencies, so their sources must enter the identity directly.
pub fn dependency_inputs(dependency: &Path) -> Vec<PathBuf> {
    let mut files = vec![dependency.join("Cargo.toml")];
    if dependency.join("build.rs").is_file() {
        files.push(dependency.join("build.rs"));
    }
    for (name, extensions) in INPUT_DIRECTORIES {
        let dir = dependency.join(name);
        if dir.is_dir() {
            files.extend(inputs(&dir, extensions));
        }
    }
    files
}

type Manifest = toml_edit::Document<String>;

fn read_manifest(root: &Path) -> Manifest {
    let source = std::fs::read_to_string(root.join("Cargo.toml")).expect("Read package manifest");
    Manifest::parse(source).expect("Parse Cargo manifest")
}

fn workspace_paths(root: &Path) -> std::collections::HashMap<String, PathBuf> {
    for ancestor in root.ancestors() {
        if !ancestor.join("Cargo.toml").is_file() {
            continue;
        }
        let manifest = read_manifest(ancestor);
        if let Some(workspace) = manifest.get("workspace") {
            return workspace
                .get("dependencies")
                .and_then(toml_edit::Item::as_table_like)
                .into_iter()
                .flat_map(|dependencies| dependencies.iter())
                .filter_map(|(name, spec)| {
                    let path = spec.get("path")?.as_str()?;
                    Some((name.to_owned(), ancestor.join(path)))
                })
                .collect();
        }
    }
    Default::default()
}

fn dependency_paths(root: &Path, manifest: &Manifest) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let workspace = std::cell::LazyCell::new(|| workspace_paths(root));
    let mut collect = |table: &toml_edit::Item| {
        for section in ["dependencies", "build-dependencies"] {
            if let Some(dependencies) = table.get(section).and_then(toml_edit::Item::as_table_like)
            {
                for (name, spec) in dependencies.iter() {
                    if let Some(path) = spec.get("path").and_then(toml_edit::Item::as_str) {
                        paths.push(root.join(path));
                    } else if spec.get("workspace").and_then(toml_edit::Item::as_bool) == Some(true)
                        && let Some(path) = workspace.get(name)
                    {
                        paths.push(path.clone());
                    }
                }
            }
        }
    };
    collect(manifest.as_item());
    if let Some(targets) = manifest
        .get("target")
        .and_then(toml_edit::Item::as_table_like)
    {
        for (_, target) in targets.iter() {
            collect(target);
        }
    }
    paths
}

pub fn fingerprint(files: &[PathBuf], configuration: &[String]) -> String {
    let mut digest = Sha256::new();
    for path in files {
        for bytes in [
            path.to_str().expect("Build input name").as_bytes().to_vec(),
            std::fs::read(path).expect("Read build input"),
        ] {
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
        }
    }
    for value in configuration {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    hex::encode(&digest.finalize())
}

pub struct ArtifactCache {
    artifact: PathBuf,
    record: PathBuf,
}
impl ArtifactCache {
    pub fn new(out: &Path, artifact: &str) -> Self {
        Self {
            artifact: out.join(artifact),
            record: out.join(format!("{artifact}.fingerprint")),
        }
    }
    pub fn current(&self, key: &str) -> bool {
        self.artifact.is_file()
            && std::fs::read_to_string(&self.record).is_ok_and(|saved| saved == key)
    }
    pub fn invalidate(&self) {
        match std::fs::remove_file(&self.record) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("Invalidate build artifact: {error}"),
        }
    }
    pub fn commit(&self, key: &str) {
        assert!(self.artifact.is_file(), "Missing compiled artifact");
        std::fs::write(&self.record, key).expect("Record successful build");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_changes_invalidate_identity_but_editor_and_generated_files_do_not() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("main.rs");
        std::fs::write(&source, "fn main() {}").unwrap();
        let identity = || fingerprint(&inputs(root.path(), &["rs", "hex"]), &[]);
        let original = identity();
        for name in [".DS_Store", "main.rs~", "notes.txt"] {
            std::fs::write(root.path().join(name), "editor state").unwrap();
        }
        for name in [".editor", "build", "xcuserdata"] {
            let directory = root.path().join(name);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("generated.rs"), "ignored").unwrap();
        }
        assert_eq!(identity(), original);
        std::fs::write(&source, "fn main() { panic!(); }").unwrap();
        let changed = identity();
        assert_ne!(changed, original);
        std::fs::write(root.path().join("new.rs"), "mod new {}").unwrap();
        let added = identity();
        assert_ne!(added, changed);
        std::fs::write(root.path().join("tone.hex"), "00ff").unwrap();
        assert_ne!(identity(), added);
        std::fs::remove_file(root.path().join("tone.hex")).unwrap();
        assert_eq!(identity(), added);
        assert_ne!(
            fingerprint(&inputs(root.path(), &["rs", "hex"]), &["release".into()]),
            identity()
        );
    }

    #[test]
    fn fingerprint_is_the_lowercase_hex_sha256_of_its_inputs() {
        assert_eq!(
            fingerprint(&[], &[]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn shared_path_dependency_sources_change_identity_but_dev_dependencies_do_not() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "acme/Cargo.toml",
            "[package]\nname = \"acme\"\n\n[[bin]]\npath = \"src/main.rs\"\n\n[dependencies]\nacme-mcp = { path = \"../mcp\" }\nserde = \"1\"\n\n[target.'cfg(unix)'.dependencies.acme-tui]\npath = \"../tui\"\n\n[dev-dependencies]\nacme-fixture = { path = \"../fixture\" }\n",
        );
        write("acme/src/main.rs", "fn main() {}");
        write(
            "mcp/Cargo.toml",
            "[dependencies]\nacme-json = { version = \"0.1\", path = \"../json\" }\n",
        );
        write("mcp/src/lib.rs", "pub fn validate() {}");
        write("tui/Cargo.toml", "[package]\nname = \"acme-tui\"\n");
        write("tui/src/lib.rs", "");
        write("json/Cargo.toml", "[package]\nname = \"acme-json\"\n");
        write("json/src/lib.rs", "");
        write("fixture/Cargo.toml", "[package]\nname = \"acme-fixture\"\n");
        write("fixture/src/lib.rs", "");
        let package = root.path().join("acme");
        let dependencies = local_dependencies(&package);
        let mut resolved: Vec<_> = dependencies
            .iter()
            .map(|path| path.canonicalize().unwrap())
            .collect();
        resolved.sort();
        let expected: Vec<_> = ["json", "mcp", "tui"]
            .iter()
            .map(|name| root.path().join(name).canonicalize().unwrap())
            .collect();
        assert_eq!(resolved, expected);
        let identity = || {
            let files: Vec<_> = dependencies
                .iter()
                .flat_map(|dependency| dependency_inputs(dependency))
                .collect();
            fingerprint(&files, &[])
        };
        let original = identity();
        write("fixture/src/lib.rs", "pub fn changed() {}");
        assert_eq!(identity(), original);
        write("mcp/src/lib.rs", "pub fn validate() { todo!() }");
        let edited = identity();
        assert_ne!(edited, original);
        write("json/src/added.rs", "");
        assert_ne!(identity(), edited);
    }

    #[test]
    fn follows_only_inherited_runtime_and_build_paths_across_workspaces() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, source: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        };
        write(
            "app/Cargo.toml",
            r#"[dependencies]
kit = { path = "../kit/crates/kit" }"#,
        );
        write(
            "kit/Cargo.toml",
            r#"[workspace.dependencies]
engine = { path = "crates/engine" }
support = { path = "crates/support" }
fixture = { path = "crates/fixture" }"#,
        );
        write(
            "kit/crates/kit/Cargo.toml",
            r#"[dependencies]
engine.workspace = true
[dev-dependencies]
fixture.workspace = true"#,
        );
        write(
            "kit/crates/engine/Cargo.toml",
            r#"[build-dependencies]
support = { workspace = true, features = ["native"] }"#,
        );
        write("kit/crates/support/Cargo.toml", "[package]");
        let dependencies = local_dependencies(&root.path().join("app"));
        let names: Vec<_> = dependencies
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["engine", "kit", "support"]);
    }

    #[test]
    fn embedded_dependency_assets_change_runtime_identity() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "[package]").unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let identity = || fingerprint(&dependency_inputs(root.path()), &[]);
        let mut previous = identity();
        for name in [
            "protocol.json",
            "selector.js",
            "node.cjs",
            "script.py",
            "tone.hex",
        ] {
            std::fs::write(root.path().join("src").join(name), "first").unwrap();
            let added = identity();
            assert_ne!(added, previous, "adding {name}");
            std::fs::write(root.path().join("src").join(name), "second").unwrap();
            previous = identity();
            assert_ne!(previous, added, "editing {name}");
        }
    }

    #[test]
    fn reuse_requires_matching_inputs_and_a_successfully_published_artifact() {
        let root = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(root.path(), "classes.dex");
        assert!(!cache.current("one"));
        std::fs::write(&cache.artifact, "compiled").unwrap();
        cache.commit("one");
        assert!(cache.current("one"));
        assert!(!cache.current("two"));
        cache.invalidate();
        // A failed compiler may leave a partial artifact, but no reusable record.
        std::fs::write(&cache.artifact, "partial").unwrap();
        assert!(!cache.current("one"));
        cache.commit("two");
        assert!(cache.current("two"));
        std::fs::remove_file(&cache.artifact).unwrap();
        assert!(!cache.current("two"));
    }
}
