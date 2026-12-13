//! Per-launch Codex project trust for workspace checkouts, derived read-only
//! from the user's Codex configuration and Hub's own workspace record.

use std::path::{Path, PathBuf};

/// Codex arguments that trust `checkout` for one launch; see [`grant`].
pub(crate) fn launch_arguments(root: &Path, checkout: &Path) -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let codex_home = crate::integrations::agent_setup::codex_home(
        &crate::integrations::agent_setup::agent_homes(),
        &home,
    );
    arguments(&codex_home, root, checkout, || reviewed(root, checkout))
}

/// Whether Hub's own record vouches for everything Codex loads from
/// `checkout`'s project configuration: Hub created the checkout from the
/// project at `root`, as its per-user record lists, and its reviewed
/// publication accounts for the checkout's Codex configuration file.
pub(crate) fn reviewed(root: &Path, checkout: &Path) -> bool {
    crate::workspaces::checkouts::listed(root, checkout)
        && crate::integrations::agent_config::publication::checkout::codex_launch_reviewed(
            root, checkout,
        )
}

/// [`grant`]'s arguments for the Codex home `codex_home`.
pub(crate) fn arguments(
    codex_home: &Path,
    root: &Path,
    checkout: &Path,
    reviewed: impl FnOnce() -> bool,
) -> Vec<String> {
    grant(codex_home, root, checkout, reviewed)
        .map_or_else(Vec::new, |_| project_arguments(&[checkout]))
}

/// Whether Hub trusts `checkout` for one launch, and if so whether the user's
/// Codex configuration in `codex_home` trusts the project at `root` itself.
/// Hub trusts the checkout when the user trusts the project, or when
/// `reviewed` says Hub's own record accounts for what Codex loads there. It
/// never does when the user marked the project untrusted, already decided
/// for the checkout, or the configuration is unreadable: Codex then asks as
/// usual. Nothing is written.
pub(crate) fn grant(
    codex_home: &Path,
    root: &Path,
    checkout: &Path,
    reviewed: impl FnOnce() -> bool,
) -> Option<bool> {
    let config = configuration(codex_home)?;
    let root_levels = levels(&config, root)?;
    if !levels(&config, checkout)?.is_empty() || root_levels.contains(&Some("untrusted")) {
        return None;
    }
    let root_trusted = root_levels.contains(&Some("trusted"));
    (root_trusted || reviewed()).then_some(root_trusted)
}

/// Whether the user's Codex configuration in `codex_home` decides about none
/// of `paths`, so Codex asks whether to trust the folder it starts in.
#[cfg(target_os = "macos")]
pub(super) fn undecided(codex_home: &Path, paths: &[&Path]) -> bool {
    configuration(codex_home).is_some_and(|config| {
        paths
            .iter()
            .all(|path| levels(&config, path).is_some_and(|levels| levels.is_empty()))
    })
}

/// The user's Codex configuration, empty when the file doesn't exist.
fn configuration(codex_home: &Path) -> Option<toml_edit::DocumentMut> {
    if !codex_home.is_absolute() {
        return None;
    }
    match std::fs::read_to_string(codex_home.join("config.toml")) {
        Ok(text) => text.parse().ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Some(toml_edit::DocumentMut::new())
        }
        Err(_) => None,
    }
}

/// The trust level of each `projects` entry for `path`, or `None` when
/// `projects` is malformed.
fn levels<'a>(config: &'a toml_edit::DocumentMut, path: &Path) -> Option<Vec<Option<&'a str>>> {
    let Some(projects) = config.get("projects") else {
        return Some(Vec::new());
    };
    let forms = forms(path);
    Some(
        projects
            .as_table_like()?
            .iter()
            .filter(|(key, _)| forms.iter().any(|form| Path::new(key) == form))
            .map(|(_, entry)| {
                entry
                    .as_table_like()
                    .and_then(|entry| entry.get("trust_level"))
                    .and_then(toml_edit::Item::as_str)
            })
            .collect(),
    )
}

pub(super) fn project_arguments(paths: &[&Path]) -> Vec<String> {
    let mut projects = toml_edit::InlineTable::new();
    for path in paths {
        let key = forms(path).pop().expect("at least the given path");
        let mut trust = toml_edit::InlineTable::new();
        trust.insert("trust_level", "trusted".into());
        projects.insert(
            key.to_string_lossy().as_ref(),
            toml_edit::Value::InlineTable(trust),
        );
    }
    vec!["-c".into(), format!("projects={projects}")]
}

/// `path` as given and, when it differs, as the operating system resolves it,
/// which is how Codex records the folder it was started in.
fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    if let Ok(resolved) = path.canonicalize()
        && resolved != path
    {
        forms.push(resolved);
    }
    forms
}
