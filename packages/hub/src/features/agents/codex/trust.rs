//! Per-launch Codex project trust for workspace checkouts, derived read-only
//! from the user's Codex configuration.

use std::path::{Path, PathBuf};

/// Codex arguments that trust `checkout` for one launch when the user's Codex
/// configuration trusts the project at `root`. Empty when the project is not
/// trusted, the checkout already has its own entry, or the configuration is
/// missing or unreadable, so Codex asks as usual. Nothing is written.
pub(crate) fn launch_arguments(root: &Path, checkout: &Path) -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let codex_home = crate::integrations::agent_setup::codex_home(
        &crate::integrations::agent_setup::agent_homes(),
        &home,
    );
    arguments(&codex_home, root, checkout)
}

/// [`launch_arguments`] for the Codex home `codex_home`.
pub(crate) fn arguments(codex_home: &Path, root: &Path, checkout: &Path) -> Vec<String> {
    if !codex_home.is_absolute() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(codex_home.join("config.toml")) else {
        return Vec::new();
    };
    let Ok(config) = text.parse::<toml_edit::DocumentMut>() else {
        return Vec::new();
    };
    let Some(projects) = config
        .get("projects")
        .and_then(toml_edit::Item::as_table_like)
    else {
        return Vec::new();
    };
    let listed = |path: &Path| {
        let forms = forms(path);
        projects
            .iter()
            .filter(move |(key, _)| forms.iter().any(|form| Path::new(key) == form))
            .map(|(_, entry)| entry)
            .collect::<Vec<_>>()
    };
    let trusted = listed(root).into_iter().any(|entry| {
        entry
            .as_table_like()
            .and_then(|entry| entry.get("trust_level"))
            .and_then(toml_edit::Item::as_str)
            == Some("trusted")
    });
    if !trusted || !listed(checkout).is_empty() {
        return Vec::new();
    }
    project_arguments(&[checkout])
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
