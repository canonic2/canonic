//! Captures every source file of one configuration root in a single bounded
//! read, with a digest over the source set for stale-review detection.

use super::{
    Error, Result,
    layout::{self, Layer, Root},
};
use crate::features::configuration::location::label;
use crate::integrations::mcp_project;
use crate::interface::hash::digest;
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Path, PathBuf},
};

/// A source read and a destination write have different recovery paths.
#[derive(Debug)]
pub(crate) enum SeedError {
    ProjectSource(Error),
    CheckoutSource(Error),
    Copy(Error),
}

/// Most definitions in one folder.
pub(crate) const MAX_DEFINITIONS: usize = 128;
/// Most definition bytes in one resolved scope.
pub(crate) const MAX_TOTAL: usize = 8 * 1024 * 1024;

const BUILTIN_HUB: &str = "<builtin:hub>";
const HUB_DEFINITION: &str = "schema_version: 1\nconnection:\n  transport: stdio\n  command: hub\n  args: [mcp, serve]\npermissions:\n  agents: []\n";

/// One captured source file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
}

impl Source {
    pub(crate) fn name(&self) -> String {
        name(&self.path)
    }
}

/// A source's root-relative path as messages name it, with `/` on every host.
pub(super) fn name(relative: &Path) -> String {
    label(Path::new(""), relative)
}

/// Every source of a root, read once.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub(crate) root: Root,
    pub(crate) config: Source,
    pub(crate) definitions: BTreeMap<String, Source>,
    pub(crate) local_config: Option<Source>,
    pub(crate) local_definitions: BTreeMap<String, Source>,
    pub(crate) skills: BTreeMap<String, super::skills::Bundle>,
    pub(crate) local_skills: BTreeMap<String, super::skills::Bundle>,
    /// Whether this checkout has a private local layer.
    pub(crate) local_layer: bool,
    /// The agents this checkout is set up for, from Hub's private publication
    /// state; `hub setup` replaces them before resolving a new choice.
    pub(crate) agents: Vec<String>,
    /// Whether that state exists. A checkout whose last `hub setup --remove`
    /// forgot the choice keeps it, with no agents.
    pub(crate) recorded: bool,
}

impl Snapshot {
    pub(super) fn payload_bytes(&self) -> usize {
        let sources = std::iter::once(&self.config)
            .chain(&self.local_config)
            .chain(self.definitions.values())
            .chain(self.local_definitions.values())
            .map(|source| source.bytes.len())
            .sum::<usize>();
        let skills = self
            .skills
            .values()
            .chain(self.local_skills.values())
            .flat_map(|bundle| &bundle.files)
            .map(|(name, file)| name.len() + file.bytes.len())
            .sum::<usize>();
        sources + skills
    }

    pub(crate) fn has_builtin_hub(&self) -> bool {
        self.definitions
            .get("hub")
            .is_some_and(|source| source.path == Path::new(BUILTIN_HUB))
    }
    /// Hub is available without requiring users to author its own definition.
    /// A real shared or local definition remains authoritative.
    pub(crate) fn with_hub(mut self) -> Self {
        self.definitions
            .entry("hub".into())
            .or_insert_with(|| Source {
                path: PathBuf::from(BUILTIN_HUB),
                bytes: HUB_DEFINITION.as_bytes().to_vec(),
            });
        self
    }
    pub(crate) fn capture(root: &Root) -> Result<Self> {
        Self::capture_with(root, None)
    }

    /// Capture `root`, reading `marker` as its `config.yml` when that file
    /// does not exist yet because the reviewed setup creates it.
    pub(crate) fn capture_with(root: &Root, marker: Option<&str>) -> Result<Self> {
        let base = &root.path;
        let config = match read(base, &root.config())? {
            Some(config) => config,
            None => marker
                .map(|text| Source {
                    path: root.config(),
                    bytes: text.as_bytes().to_vec(),
                })
                .ok_or_else(|| Error::Incomplete {
                    root: base.clone(),
                    message: format!("Missing {}", root.config().display()),
                })?,
        };
        let mut total = config.bytes.len();
        let definitions = folder(root, Layer::Shared, &mut total)?;
        let (local_config, local_definitions, local_layer) = if root.has_local_layer() {
            let local_config = read_private(base, &root.local_config())?;
            total += local_config.as_ref().map_or(0, |source| source.bytes.len());
            let local_definitions = folder(root, Layer::Local, &mut total)?;
            let present = local_config.is_some()
                || mcp_project::checked(base, &root.mcp(Layer::Local))?.is_dir();
            (local_config, local_definitions, present)
        } else {
            (None, BTreeMap::new(), false)
        };
        let (receipt_bytes, receipts) = super::publication::state::receipts(root)?;
        let skills = super::skills::capture::capture(root, false)?;
        let local_skills = super::skills::capture::capture(root, true)?;
        if skills
            .values()
            .chain(local_skills.values())
            .flat_map(|b| b.files.values())
            .map(|f| f.bytes.len())
            .sum::<usize>()
            > super::skills::capture::TOTAL_LIMIT
        {
            return Err(Error::invalid(
                "skills",
                "capacity",
                "combined skill source set exceeds 128 MiB",
            ));
        }
        // Personal skills have a private customization layer independently of
        // the older user-scope MCP source model.
        let local_config = if root.scope == layout::Scope::User {
            read(base, &root.local_config())?
        } else {
            local_config
        };
        let local_layer = local_layer || local_config.is_some() || !local_skills.is_empty();
        Ok(Self {
            root: root.clone(),
            config,
            definitions,
            local_config,
            local_definitions,
            skills,
            local_skills,
            local_layer,
            recorded: receipt_bytes.is_some(),
            agents: receipts.agents,
        })
    }

    /// Every captured file, shared first.
    pub(crate) fn files(&self) -> impl Iterator<Item = &Source> {
        std::iter::once(&self.config)
            .chain(self.definitions.values())
            .chain(self.local_config.iter())
            .chain(self.local_definitions.values())
    }

    /// A private digest of the whole source set, including the local layer.
    pub(crate) fn digest(&self) -> String {
        let mut content = set_digest(self.files());
        for (layer, bundles) in [("shared", &self.skills), ("local", &self.local_skills)] {
            for (id, bundle) in bundles {
                writeln!(content, "bundle:{layer}/{id}").expect("writing to a String cannot fail");
                for (name, file) in &bundle.files {
                    let _ = writeln!(
                        content,
                        "{layer}/{id}/{name}:{}:{}",
                        file.execute_bits,
                        digest(&file.bytes)
                    );
                }
            }
        }
        digest(content.as_bytes())
    }

    /// Refuse when any source was added, removed or changed since capture.
    pub(crate) fn revalidate(&self) -> Result<()> {
        self.revalidate_with_marker(None)
    }

    pub(crate) fn revalidate_with_marker(&self, marker: Option<&str>) -> Result<()> {
        let mut current = Self::capture_with(&self.root, marker)?;
        if self.has_builtin_hub() {
            current = current.with_hub();
        }
        if current.digest() == self.digest() {
            Ok(())
        } else {
            Err(Error::Stale(
                "Configuration sources changed after review; review the change again".into(),
            ))
        }
    }
}

/// Copies the project's private configuration layer (`local/config.yml` and
/// `local/mcp/*.yml` of its selected source tree) and its recorded MCP tool
/// catalogs into a workspace checkout Hub just created, so it resolves the
/// same configuration and permission evidence. A file the checkout already
/// has, such as one committed to it, is kept; publication receipts and
/// journals are never copied. Returns the copied paths.
fn seed_local(project: &Root, destination: &Root) -> Result<Vec<PathBuf>, SeedError> {
    let mut files = vec![project.local_config()];
    files.extend(
        folder(project, Layer::Local, &mut 0)
            .map_err(SeedError::ProjectSource)?
            .into_values()
            .map(|source| source.path),
    );
    let mut copied = Vec::new();
    for relative in files {
        copied.extend(copy_private(project, destination, &relative)?);
    }
    copied.extend(super::catalog::seed(project, destination));
    Ok(copied)
}

/// Copies the project's private definition of the server `id` alone, if it has
/// one, keeping a definition the checkout already has.
pub(crate) fn seed_definition(
    project: &Root,
    destination: &Root,
    id: &str,
) -> Result<(), SeedError> {
    copy_private(project, destination, &project.definition(Layer::Local, id)).map(drop)
}

/// Copies `relative`, a file of the project's private layer, into the
/// checkout's. Returns the path it wrote: none when the project has no such
/// file or the checkout has its own.
fn copy_private(
    project: &Root,
    destination: &Root,
    relative: &Path,
) -> Result<Option<PathBuf>, SeedError> {
    let checkout = destination.path.as_path();
    let Some(source) = read_private(&project.path, relative).map_err(SeedError::ProjectSource)?
    else {
        return Ok(None);
    };
    let relative = destination
        .local()
        .join(relative.strip_prefix(project.local()).unwrap_or(relative));
    let failed = |error: anyhow::Error| {
        SeedError::Copy(Error::invalid(name(&relative), "", format!("{error:#}")))
    };
    let target = mcp_project::checked(checkout, &relative).map_err(failed)?;
    if target.symlink_metadata().is_ok() {
        return Ok(None);
    }
    mcp_project::prepare_private(checkout, &destination.local())
        .and_then(|()| mcp_project::publish(checkout, &relative, &source.bytes, false))
        .map_err(failed)?;
    Ok(Some(relative))
}

/// Seeds a checkout Hub just created: from the project's selected source tree
/// into the checkout's own selected tree, each chosen as discovery chooses
/// it. Nothing is copied when either has no marker; the shadowed tree is
/// never read.
pub(crate) fn seed_checkout(project: &Path, checkout: &Path) -> Result<Vec<PathBuf>, SeedError> {
    use super::discovery::classify;
    let project = classify(project)
        .map_err(SeedError::ProjectSource)?
        .project_root(project);
    let checkout = classify(checkout)
        .map_err(SeedError::CheckoutSource)?
        .project_root(checkout);
    let (Some(project), Some(checkout)) = (project, checkout) else {
        return Ok(Vec::new());
    };
    seed_local(&project, &checkout)
}

fn set_digest<'a>(files: impl Iterator<Item = &'a Source>) -> String {
    let mut text = String::new();
    for file in files {
        text.push_str(&file.name());
        text.push('\0');
        text.push_str(&digest(&file.bytes));
        text.push('\n');
    }
    digest(text.as_bytes())
}

pub(crate) fn read(root: &Path, relative: &Path) -> Result<Option<Source>> {
    read_with(root, relative, false)
}

/// A private-layer file, which must have owner-only permissions wherever its
/// source tree is.
pub(crate) fn read_private(root: &Path, relative: &Path) -> Result<Option<Source>> {
    read_with(root, relative, true)
}

fn read_with(root: &Path, relative: &Path, private: bool) -> Result<Option<Source>> {
    let name = name(relative);
    let bytes = if private {
        mcp_project::read_private(root, relative)
    } else {
        mcp_project::read(root, relative)
    }
    .map_err(|error| Error::invalid(&name, "", format!("{error:#}")))?;
    Ok(bytes.map(|bytes| Source {
        path: relative.to_path_buf(),
        bytes,
    }))
}

/// Definitions in one layer's folder, keyed by ID. Every entry must be a
/// regular `<id>.yml` file; `.gitkeep` and regular OS metadata files are
/// skipped, and anything else refuses.
fn folder(root: &Root, layer: Layer, total: &mut usize) -> Result<BTreeMap<String, Source>> {
    let relative = root.mcp(layer);
    let relative = relative.as_path();
    let name = name(relative);
    let base = root.path.as_path();
    let path = mcp_project::checked(base, relative)
        .map_err(|error| Error::invalid(&name, "", format!("{error:#}")))?;
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(Error::invalid(name, "", "expected a folder"));
        }
        Err(error) => return Err(error.into()),
    };
    let mut definitions = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let Some(file) = file.to_str() else {
            return Err(Error::invalid(&name, "", "file names must be UTF-8"));
        };
        if file == ".gitkeep" || (layout::os_metadata(file) && entry.file_type()?.is_file()) {
            continue;
        }
        if layer == Layer::Shared
            && file
                .strip_suffix(".catalog.json")
                .is_some_and(layout::valid_id)
            && entry.file_type()?.is_file()
        {
            continue;
        }
        let id = file
            .strip_suffix(".yml")
            .filter(|id| layout::valid_id(id))
            .ok_or_else(|| {
                Error::invalid(
                    format!("{name}/{file}"),
                    "",
                    "expected `<id>.yml` with a lowercase ID of letters, digits and hyphens",
                )
            })?;
        if !entry.file_type()?.is_file() {
            return Err(Error::invalid(
                format!("{name}/{file}"),
                "",
                "definitions must be regular files",
            ));
        }
        if definitions.len() == MAX_DEFINITIONS {
            return Err(Error::invalid(
                &name,
                "",
                format!("more than {MAX_DEFINITIONS} definitions"),
            ));
        }
        let relative = root.definition(layer, id);
        let source = match layer {
            Layer::Shared => read(base, &relative)?,
            Layer::Local => read_private(base, &relative)?,
        }
        .ok_or_else(|| Error::Stale(format!("{name}/{file} disappeared while reading")))?;
        *total += source.bytes.len();
        if *total > MAX_TOTAL {
            return Err(Error::invalid(
                &name,
                "",
                "definitions exceed 8 MiB in total",
            ));
        }
        definitions.insert(id.to_owned(), source);
    }
    Ok(definitions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_file(root: &Path, relative: &str, text: &str) {
        mcp_project::prepare_local(root).unwrap();
        mcp_project::publish(root, Path::new(relative), text.as_bytes(), true).unwrap();
    }

    #[test]
    fn seeding_copies_the_private_layer_and_keeps_what_the_checkout_has() {
        let temp = tempfile::tempdir().unwrap();
        let (project, checkout) = (temp.path().join("acme"), temp.path().join("acme-a"));
        fs_folders(&[&project, &checkout]);
        private_file(&project, ".hub/local/config.yml", "schema_version: 1\n");
        private_file(
            &project,
            ".hub/local/mcp/acme.yml",
            "schema_version: 1\n# project\n",
        );
        private_file(&project, ".hub/local/mcp/docs.yml", "schema_version: 1\n");
        private_file(&project, ".hub/local/agent-config/receipts.json", "{}");
        private_file(
            &checkout,
            ".hub/local/mcp/acme.yml",
            "schema_version: 1\n# checkout\n",
        );

        let root = |path: &Path| Root::new(path.to_path_buf(), layout::Scope::Project);
        let copied = seed_local(&root(&project), &root(&checkout)).unwrap();
        assert_eq!(
            copied,
            [
                PathBuf::from(".hub/local/config.yml"),
                PathBuf::from(".hub/local/mcp/docs.yml"),
            ]
        );
        // Publication receipts stay where they are.
        assert!(
            !checkout
                .join(".hub/local/agent-config/receipts.json")
                .exists()
        );
        let text = |relative: &str| {
            String::from_utf8(read(&checkout, Path::new(relative)).unwrap().unwrap().bytes).unwrap()
        };
        assert_eq!(
            text(".hub/local/mcp/acme.yml"),
            "schema_version: 1\n# checkout\n"
        );
        assert_eq!(text(".hub/local/mcp/docs.yml"), "schema_version: 1\n");
        // Seeding again copies nothing.
        assert_eq!(
            seed_local(&root(&project), &root(&checkout)).unwrap(),
            [] as [PathBuf; 0],
        );
        // A project without a private layer seeds nothing.
        let bare = temp.path().join("bare");
        fs_folders(&[&bare]);
        assert_eq!(
            seed_local(&root(&bare), &root(&checkout)).unwrap(),
            [] as [PathBuf; 0],
        );
    }

    #[test]
    fn seeding_follows_each_side_s_selected_tree_and_skips_unconfigured_checkouts() {
        let temp = tempfile::TempDir::new().unwrap();
        let (project, checkout) = (temp.path().join("acme"), temp.path().join("acme-a"));
        fs_folders(&[&project.join(".config/hub"), &checkout.join(".hub")]);
        std::fs::write(
            project.join(".config/hub/config.yml"),
            "schema_version: 1\n",
        )
        .unwrap();
        let grouped = Root {
            path: project.clone(),
            scope: layout::Scope::Project,
            source: ".config/hub".into(),
        };
        mcp_project::prepare_private(&project, &grouped.local()).unwrap();
        mcp_project::publish(
            &project,
            &grouped.definition(Layer::Local, "docs"),
            b"schema_version: 1\n",
            false,
        )
        .unwrap();
        // The checkout has no marker yet: nothing is copied into it.
        assert_eq!(
            seed_checkout(&project, &checkout).unwrap(),
            [] as [std::path::PathBuf; 0]
        );
        std::fs::write(checkout.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        assert_eq!(
            seed_checkout(&project, &checkout).unwrap(),
            [PathBuf::from(".hub/local/mcp/docs.yml")]
        );
        // The grouped private layer is ignored and owner-only, like .hub/local.
        assert_eq!(
            read(&project, Path::new(".config/hub/local/.gitignore"))
                .unwrap()
                .unwrap()
                .bytes,
            b"*\n"
        );
    }

    fn project_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        for (relative, text) in files {
            let path = temp.path().join(relative);
            fs_folders(&[path.parent().unwrap()]);
            std::fs::write(path, text).unwrap();
        }
        temp
    }

    fn capture(path: &Path) -> Result<Snapshot> {
        Snapshot::capture(&Root::new(path.to_path_buf(), layout::Scope::Project))
    }

    #[test]
    fn os_metadata_beside_definitions_is_skipped_in_both_layers() {
        let temp = project_with(&[
            (".hub/config.yml", "schema_version: 1\n"),
            (".hub/mcp/acme.yml", "schema_version: 1\n"),
        ]);
        private_file(
            temp.path(),
            ".hub/local/mcp/docs.yml",
            "schema_version: 1\n",
        );
        for folder in [".hub/mcp", ".hub/local/mcp"] {
            for name in [".DS_Store", "._acme.yml", "Thumbs.db", "desktop.ini"] {
                std::fs::write(temp.path().join(folder).join(name), "metadata").unwrap();
            }
        }
        let snapshot = capture(temp.path()).unwrap();
        assert_eq!(snapshot.definitions.keys().collect::<Vec<_>>(), ["acme"]);
        assert_eq!(
            snapshot.local_definitions.keys().collect::<Vec<_>>(),
            ["docs"]
        );
        // A metadata name that is not a regular file is still refused.
        std::fs::remove_file(temp.path().join(".hub/mcp/.DS_Store")).unwrap();
        fs_folders(&[&temp.path().join(".hub/mcp/.DS_Store")]);
        let error = capture(temp.path()).unwrap_err().to_string();
        assert!(error.contains(".hub/mcp/.DS_Store"), "{error}");
    }

    #[test]
    fn misnamed_definitions_still_refuse() {
        for name in ["Acme.yml", "acme.yaml"] {
            let path = format!(".hub/mcp/{name}");
            let temp = project_with(&[
                (".hub/config.yml", "schema_version: 1\n"),
                (&path, "schema_version: 1\n"),
            ]);
            let error = capture(temp.path()).unwrap_err().to_string();
            assert!(error.contains(name), "{error}");
            assert!(
                error.contains(
                    "expected `<id>.yml` with a lowercase ID of letters, digits and hyphens"
                ),
                "{error}"
            );
        }
    }

    /// Project definitions for `ids`, and the checkout's view of them:
    /// `moved` keeps its ID with another connection, `retired` is gone.
    fn catalog_projects(temp: &Path) -> (Root, Root) {
        use crate::integrations::agent_config::{catalog, resolve, resolve::tests::write};
        let stdio = |command: &str| {
            format!("schema_version: 1\nconnection: {{transport: stdio, command: {command}}}\n")
        };
        let (project, checkout) = (temp.join("acme"), temp.join("acme-a"));
        let shared = |root: &Path, moved: &str, retired: bool| {
            let mut files = vec![
                (
                    ".hub/config.yml".to_owned(),
                    "schema_version: 1\n".to_owned(),
                ),
                (".hub/mcp/acme.yml".to_owned(), stdio("acme-mcp")),
                (".hub/mcp/docs.yml".to_owned(), stdio("docs-mcp")),
                (".hub/mcp/moved.yml".to_owned(), stdio(moved)),
            ];
            if retired {
                files.push((".hub/mcp/retired.yml".to_owned(), stdio("retired-mcp")));
            }
            let files: Vec<_> = files
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            write(root, &files);
        };
        shared(&project, "moved-mcp", true);
        shared(&checkout, "moved-v2-mcp", false);
        let root = |path: &Path| Root::new(path.canonicalize().unwrap(), layout::Scope::Project);
        let (project, checkout) = (root(&project), root(&checkout));
        let tools = br#"[{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}]"#;
        let servers = resolve::resolve(Snapshot::capture(&project).unwrap())
            .unwrap()
            .servers;
        for id in ["acme", "docs", "moved", "retired"] {
            catalog::save(&project, &servers[id], tools).unwrap();
        }
        (project, checkout)
    }

    #[test]
    fn seeding_copies_catalogs_recorded_for_the_checkout_s_own_connections() {
        let temp = tempfile::tempdir().unwrap();
        let (project, checkout) = catalog_projects(temp.path());
        let catalog = |id: &str| format!(".hub/local/agent-config/tool-catalogs/{id}.json");
        private_file(&checkout.path, &catalog("acme"), "{\"checkout\":true}");
        private_file(&project.path, ".hub/local/agent-config/receipts.json", "{}");

        // `acme` is the checkout's own; `moved` was recorded for another
        // connection; `retired` is not a server of the checkout.
        assert_eq!(
            seed_local(&project, &checkout).unwrap(),
            [PathBuf::from(catalog("docs"))]
        );
        let text = |relative: &str| {
            String::from_utf8(
                read(&checkout.path, Path::new(relative))
                    .unwrap()
                    .unwrap()
                    .bytes,
            )
            .unwrap()
        };
        assert_eq!(text(&catalog("acme")), "{\"checkout\":true}");
        for absent in [catalog("moved"), catalog("retired")] {
            assert!(!checkout.path.join(absent).exists());
        }
        assert!(
            !checkout
                .path
                .join(".hub/local/agent-config/receipts.json")
                .exists()
        );
        assert_eq!(seed_local(&project, &checkout).unwrap(), [] as [PathBuf; 0]);
    }

    #[cfg(unix)]
    #[test]
    fn seeding_skips_catalogs_it_cannot_read_or_write_safely() {
        let temp = tempfile::tempdir().unwrap();
        let (project, checkout) = catalog_projects(temp.path());
        let folder = ".hub/local/agent-config/tool-catalogs";
        // A FIFO in place of a server's evidence must not block creation.
        let fifo = project.path.join(folder).join("docs.json");
        std::fs::remove_file(&fifo).unwrap();
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        // A linked destination folder is refused, and creation goes on.
        mcp_project::prepare_local(&checkout.path).unwrap();
        std::fs::create_dir_all(checkout.path.join(".hub/local/agent-config")).unwrap();
        std::os::unix::fs::symlink(temp.path(), checkout.path.join(folder)).unwrap();

        assert_eq!(seed_local(&project, &checkout).unwrap(), [] as [PathBuf; 0]);
        assert!(!temp.path().join("acme.json").exists());
    }

    fn fs_folders(folders: &[&Path]) {
        for folder in folders {
            std::fs::create_dir_all(folder).unwrap();
        }
    }
}
