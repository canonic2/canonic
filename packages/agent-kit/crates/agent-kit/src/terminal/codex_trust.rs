//! Per-launch Codex project trust using a caller-supplied review decision.
use std::path::{Path, PathBuf};
/// [`grant`]'s arguments for the Codex home `codex_home`.
pub fn arguments(
    codex_home: &Path,
    root: &Path,
    checkout: &Path,
    reviewed: impl FnOnce() -> bool,
) -> Vec<String> {
    grant(codex_home, root, checkout, reviewed)
        .map_or_else(Vec::new, |_| project_arguments(&[checkout]))
}

/// Whether the caller trusts `checkout` for one launch, and if so whether the user's
/// Codex configuration in `codex_home` trusts the project at `root` itself.
/// The caller trusts the checkout when the user trusts the project, or when
/// `reviewed` says the caller's own record accounts for what Codex loads there. It
/// never does when the user marked the project untrusted, already decided
/// for the checkout, or the configuration is unreadable: Codex then asks as
/// usual. Nothing is written.
pub fn grant(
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
#[must_use]
pub fn undecided(codex_home: &Path, paths: &[&Path]) -> bool {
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

#[must_use]
pub fn project_arguments(paths: &[&Path]) -> Vec<String> {
    let mut projects = toml_edit::InlineTable::new();
    for path in paths {
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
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
