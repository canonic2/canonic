//! MCP registrations Hub published in a workspace checkout it created.
//!
//! Hub reviews its registrations at `hub setup` and records each one it
//! publishes in the checkout's receipts. A Hub workspace agent runs exactly
//! those registrations, so they identify the servers without the agent's own
//! per-folder approval. A repository can commit any file below a checkout,
//! Hub's `.hub/local/` records included, so the checkout vouches for nothing
//! by itself: Hub's per-user record of the checkouts it created, kept under
//! `~/.hub/` where no repository writes, must list this checkout for the
//! project its workspace link names. Nothing is searched for.
use super::mcp_scopes::Observation;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) use shield_policy::hub_workspace::ManagedRoots;
use shield_policy::hub_workspace::{LINK, LINK_VERSION, REGISTRY_VERSION, registry_path};

const RECEIPTS: &str = ".hub/local/agent-config/receipts.json";
const RECEIPTS_VERSION: u32 = 1;

/// Read selection hints from a canonical project root. A checkout's receipt
/// alone never proves publication or authorizes a connection.
pub(crate) fn selected_agents(root: &Path) -> Vec<String> {
    let path = root.join(RECEIPTS);
    if path.canonicalize().ok().as_ref() != Some(&path) {
        return Vec::new();
    }
    private_document(&mut Observation::new("hub", root, root), &path)
        .filter(|value| value["schema_version"] == RECEIPTS_VERSION)
        .and_then(|mut value| serde_json::from_value(value["agents"].take()).ok())
        .unwrap_or_default()
}

/// Where an agent reads the MCP servers Hub publishes for it.
pub(crate) struct Destination {
    /// The surface Hub publishes for, such as `claude`.
    pub(crate) surface: &'static str,
    /// The checkout-relative file.
    pub(crate) file: &'static str,
    /// The key holding the servers in that file.
    pub(crate) key: &'static str,
}

/// Claude Code's project MCP file.
pub(crate) const CLAUDE: Destination = Destination {
    surface: "claude",
    file: ".mcp.json",
    key: "mcpServers",
};

/// Codex's project configuration file.
pub(crate) const CODEX: Destination = Destination {
    surface: "codex",
    file: ".codex/config.toml",
    key: "mcp_servers",
};

/// The registrations Hub published in a checkout for one destination, and
/// the project root Hub created the checkout from.
pub(crate) struct HubWorkspace {
    pub(crate) project: PathBuf,
    /// The project's key in the agent's own state, which holds rejections.
    pub(crate) project_key: String,
    pub(crate) servers: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Link {
    version: u32,
    project: PathBuf,
}

/// The stable subset of Hub's per-user record this contract reads.
#[derive(Deserialize)]
struct Registry {
    version: u32,
    project: PathBuf,
    workspaces: Vec<Listed>,
}

#[derive(Deserialize)]
struct Listed {
    checkout: PathBuf,
}

/// The stable subset of Hub's receipts this contract reads; Hub's other
/// receipt fields are its own bookkeeping.
#[derive(Deserialize)]
struct Receipts {
    schema_version: u32,
    entries: BTreeMap<String, Receipt>,
}

#[derive(Deserialize)]
struct Receipt {
    destination: String,
    key: Vec<String>,
    alias: String,
    #[serde(default)]
    list: bool,
    surfaces: Vec<String>,
    value: Value,
}

/// Hub's registrations for `destination` in the canonical session project
/// `root`, or `None` when Hub's per-user record doesn't list `root` as a
/// checkout it created: such a folder vouches for nothing.
pub(crate) fn record(
    observed: &mut Observation,
    root: &Path,
    destination: &Destination,
) -> Option<HubWorkspace> {
    let home = std::env::home_dir().filter(|home| home.is_absolute())?;
    record_in(&home, observed, root, destination)
}

/// [`record`] with Hub's per-user folder in the account home `home`.
fn record_in(
    home: &Path,
    observed: &mut Observation,
    root: &Path,
    destination: &Destination,
) -> Option<HubWorkspace> {
    // The link only names the project; Hub's per-user record decides.
    let link: Link = serde_json::from_value(document(observed, &root.join(LINK))?).ok()?;
    if link.version != LINK_VERSION {
        return None;
    }
    let project = root.join(&link.project).canonicalize().ok()?;
    let registry: Registry =
        serde_json::from_value(private_document(observed, &registry_path(home, &project)?)?)
            .ok()?;
    if registry.version != REGISTRY_VERSION
        || registry.project != project
        || !registry
            .workspaces
            .iter()
            .any(|listed| listed.checkout == root)
    {
        return None;
    }
    let receipts_path = root.join(RECEIPTS);
    // A symlinked `.hub` or `.hub/local` would redirect the read elsewhere.
    if receipts_path.canonicalize().ok()? != receipts_path {
        return None;
    }
    let receipts: Receipts =
        serde_json::from_value(private_document(observed, &receipts_path)?).ok()?;
    if receipts.schema_version != RECEIPTS_VERSION {
        return None;
    }
    let mut servers = BTreeMap::new();
    let mut duplicated = Vec::new();
    for receipt in receipts.entries.into_values() {
        if receipt.destination != destination.file
            || receipt.key != [destination.key]
            || receipt.list
            || !receipt
                .surfaces
                .iter()
                .any(|surface| surface == destination.surface)
            || !receipt.value.is_object()
        {
            continue;
        }
        if servers
            .insert(receipt.alias.clone(), receipt.value)
            .is_some()
        {
            duplicated.push(receipt.alias);
        }
    }
    // Two receipts for one alias are not a single registration.
    for alias in duplicated {
        servers.remove(&alias);
    }
    Some(HubWorkspace {
        project_key: project.to_str()?.to_owned(),
        project,
        servers,
    })
}

/// The JSON document at `path`; any problem reads as none.
fn document(observed: &mut Observation, path: &Path) -> Option<Value> {
    let text = observed.read(path).ok()??;
    crate::json::parse(text.as_bytes()).ok()
}

/// [`document`] for a file only Hub writes: private to this user.
fn private_document(observed: &mut Observation, path: &Path) -> Option<Value> {
    if !private(path) {
        return None;
    }
    document(observed, path)
}

/// Hub writes its records owner-only and replaces them atomically. A hard
/// link could lend another private file's contents, so it doesn't count.
#[cfg(unix)]
fn private(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_file()
            && metadata.nlink() == 1
            // No group or other permission bits (mode & 0o077 == 0).
            && metadata.mode().trailing_zeros() >= 6
            && metadata.uid() == rustix::process::getuid().as_raw()
    })
}

/// Without a supported ownership check, Hub's record vouches for nothing.
#[cfg(not(unix))]
fn private(_: &Path) -> bool {
    false
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};

    pub(crate) fn write_private(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Writes Hub's per-user record for `project` in the home `home`, listing
    /// `checkouts`.
    pub(crate) fn register(home: &Path, project: &Path, checkouts: &[&Path]) -> PathBuf {
        let project = project.canonicalize().unwrap();
        fs::create_dir_all(project.join(".hub/local")).unwrap();
        let path = registry_path(home, &project).unwrap();
        let workspaces: Vec<Value> = checkouts
            .iter()
            .map(|checkout| json!({"id": "w", "checkout": checkout.canonicalize().unwrap()}))
            .collect();
        write_private(
            &path,
            &json!({"version": 1, "project": project, "root_id": "r", "workspaces": workspaces}),
        );
        // Ensure ancestor directories match Hub's private directory permissions
        // even under Linux desktops with umask 0002 (group-writable defaults).
        for directory in path.ancestors().skip(1).take(4) {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        path
    }

    fn receipt(destination: &str, alias: &str, surfaces: &[&str]) -> Value {
        json!({"destination":destination,"format":"json","key":["mcpServers"],"alias":alias,
            "server":alias,"surfaces":surfaces,"value":{"type":"stdio","command":alias,"args":["mcp","serve"]},
            "identity":"","catalog":"","operation":""})
    }

    fn servers(home: &Path, root: &Path) -> Vec<String> {
        let mut observed = Observation::new("claude", root, root);
        record_in(home, &mut observed, root, &CLAUDE).map_or_else(Vec::new, |hub| {
            assert_eq!(hub.project, root.parent().unwrap().join("acme"));
            hub.servers.into_keys().collect()
        })
    }

    #[test]
    fn only_a_checkout_hubs_per_user_record_lists_counts() {
        let temp = assert_fs::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("home");
        let (project, root) = (base.join("acme"), base.join("acme-feature"));
        let receipts = root.join(RECEIPTS);
        let document = json!({"schema_version":1,"next_sequence":3,"agents":["claude","codex"],
        "entries":{
            "a":receipt(".mcp.json","hub",&["claude","copilot-cli"]),
            "b":receipt(".mcp.json","codex-only",&["codex"]),
            "c":receipt(".codex/config.toml","gate",&["claude"]),
        }});
        write_private(&receipts, &document);
        fs::create_dir_all(project.join(".hub/local")).unwrap();
        // A repository can commit the link and receipts; every clone of it
        // receives them, but none is listed in Hub's per-user record.
        let link = json!({"version":1,"project":"../acme","project_id":"p1","workspace_id":"w"});
        write_private(&root.join(LINK), &link);
        assert!(servers(&home, &root).is_empty(), "not in Hub's record");
        let other = base.join("acme-other");
        fs::create_dir_all(&other).unwrap();
        let registry = register(&home, &project, &[&other]);
        assert!(servers(&home, &root).is_empty(), "another checkout listed");
        register(&home, &project, &[&root]);
        assert_eq!(servers(&home, &root), ["hub"]);

        // Hub's own record and receipts are private to the user.
        for path in [&receipts, &registry] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(servers(&home, &root).is_empty(), "{}", path.display());
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let other = base.join("other.json");
        fs::hard_link(&receipts, &other).unwrap();
        assert!(servers(&home, &root).is_empty(), "a hard link");
        fs::remove_file(&other).unwrap();
        assert_eq!(servers(&home, &root), ["hub"]);

        // The record names the project the link names.
        let mut moved = serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap();
        moved["project"] = json!(base.join("elsewhere"));
        write_private(&registry, &moved);
        assert!(servers(&home, &root).is_empty(), "another project");

        // An attached worktree is a member, but Hub did not create it.
        register(&home, &project, &[]);
        let mut attached = serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap();
        attached["attached"] = json!([{"id": "w", "checkout": root}]);
        write_private(&registry, &attached);
        assert!(servers(&home, &root).is_empty(), "attached by the user");
        register(&home, &project, &[&root]);

        let mut unknown = document.clone();
        unknown["schema_version"] = json!(2);
        write_private(&receipts, &unknown);
        assert!(
            servers(&home, &root).is_empty(),
            "an unknown receipt version"
        );
        write_private(&receipts, &json!([]));
        assert!(servers(&home, &root).is_empty(), "malformed receipts");
    }

    #[test]
    fn a_symlinked_record_folder_vouches_for_nothing() {
        let temp = assert_fs::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("home");
        let (project, root, elsewhere) = (
            base.join("acme"),
            base.join("acme-feature"),
            base.join("acme-other"),
        );
        fs::create_dir_all(project.join(".hub/local")).unwrap();
        let link = json!({"version":1,"project":"../acme","project_id":"p1","workspace_id":"w"});
        write_private(&elsewhere.join(LINK), &link);
        write_private(
            &elsewhere.join(RECEIPTS),
            &json!({"schema_version":1,"entries":{"a":receipt(".mcp.json","hub",&["claude"])}}),
        );
        fs::create_dir_all(&root).unwrap();
        register(&home, &project, &[&elsewhere, &root]);
        assert_eq!(servers(&home, &elsewhere), ["hub"]);
        // A listed checkout whose `.hub` links to another checkout's records.
        std::os::unix::fs::symlink(elsewhere.join(".hub"), root.join(".hub")).unwrap();
        assert!(servers(&home, &root).is_empty(), "a symlinked .hub");
    }
}
