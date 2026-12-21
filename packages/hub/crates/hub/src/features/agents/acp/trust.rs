//! Per-launch folder trust for ACP-speaking CLIs in checkouts Hub created.
//! Hub reads the user's decisions and writes nothing.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// How an agent takes the user's trust in the folder it starts in. Every
/// adapter names one, so a new agent can't skip the question.
#[derive(Clone, Copy)]
pub(super) enum FolderTrust {
    /// Antigravity asks before it works in a folder `trustedWorkspaces` doesn't
    /// name. Its `--settings` option adds settings for one launch.
    AntigravitySettings,
    /// Gemini skips an untrusted folder's hooks, MCP servers and agents.
    /// An environment variable trusts the folder for one launch.
    GeminiEnvironment,
    /// The agent keeps its own trust list, and Hub knows no option that trusts
    /// a folder for one launch. The user answers it in the agent.
    AgentOnly,
    /// The agent has no folder trust step.
    NotAsked,
}

impl FolderTrust {
    /// Arguments that trust `checkout` for one launch.
    pub(super) fn arguments(self, root: &Path, checkout: &Path) -> Vec<String> {
        match self {
            Self::AntigravitySettings if created(root, checkout) => antigravity_arguments(checkout),
            _ => Vec::new(),
        }
    }

    /// The environment assignment that trusts `checkout` for one launch.
    #[cfg(target_os = "macos")]
    pub(super) fn environment(self, root: &Path, checkout: &Path) -> Option<&'static str> {
        (matches!(self, Self::GeminiEnvironment)
            && created(root, checkout)
            && gemini_decisions()
                .iter()
                .all(|file| gemini_allows(file, &[root, checkout])))
        .then_some("GEMINI_CLI_TRUST_WORKSPACE=true")
    }
}

/// Whether Hub created `checkout` from the project at `root`.
fn created(root: &Path, checkout: &Path) -> bool {
    crate::workspaces::checkouts::listed(crate::workspaces::project::root_of(root), checkout)
}

fn antigravity_arguments(checkout: &Path) -> Vec<String> {
    let folders: Option<Vec<_>> = forms(checkout)
        .iter()
        .map(|path| path.to_str().map(str::to_owned))
        .collect();
    folders.map_or_else(Vec::new, |folders| {
        vec![
            "--settings".into(),
            json!({"trustedWorkspaces": folders}).to_string(),
        ]
    })
}

/// Every file where Gemini may have saved the user's folder decisions. The
/// agent starts without Hub's `GEMINI_CLI_*` variables unless the project
/// passes them on, so a refusal in any of these files counts.
#[cfg(target_os = "macos")]
fn gemini_decisions() -> Vec<PathBuf> {
    let variable = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let saved = |home: PathBuf| home.join(".gemini/trustedFolders.json");
    [
        variable("GEMINI_CLI_TRUSTED_FOLDERS_PATH"),
        variable("GEMINI_CLI_HOME").map(saved),
        dirs::home_dir().map(saved),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Whether the user's saved decisions in `file` refuse none of `folders`. The
/// nearest decision at or above a folder counts. An unreadable file allows
/// nothing, so Gemini applies it as usual.
#[cfg_attr(
    not(any(test, target_os = "macos")),
    expect(dead_code, reason = "managed launches run on macOS")
)]
fn gemini_allows(file: &Path, folders: &[&Path]) -> bool {
    let decisions = match std::fs::read(file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(decisions)) => decisions,
            _ => return false,
        },
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    // Gemini saves paths in lowercase on macOS.
    let comparable = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    folders
        .iter()
        .flat_map(|folder| forms(folder))
        .all(|folder| {
            let folder = comparable(&folder);
            decisions
                .iter()
                .filter_map(|(path, decision)| {
                    let path = comparable(Path::new(path));
                    let covered = if decision == "TRUST_PARENT" {
                        path.parent()?.to_owned()
                    } else {
                        path
                    };
                    folder
                        .starts_with(&covered)
                        .then(|| (covered.components().count(), decision == "DO_NOT_TRUST"))
                })
                .max()
                .is_none_or(|(_, refused)| !refused)
        })
}

/// `path` as given and, when it differs, as the operating system resolves it.
fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    forms.extend(path.canonicalize().ok().filter(|resolved| resolved != path));
    forms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_trusts_one_checkout_for_one_launch() {
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path().join(r#"acme "api""#);
        std::fs::create_dir(&checkout).unwrap();
        let arguments = antigravity_arguments(&checkout);
        assert_eq!(arguments[0], "--settings");
        let settings: Value = serde_json::from_str(&arguments[1]).unwrap();
        let trusted = settings["trustedWorkspaces"].as_array().unwrap();
        assert!(trusted.contains(&json!(checkout)));
        assert!(trusted.contains(&json!(checkout.canonicalize().unwrap())));
        assert_eq!(settings.as_object().unwrap().len(), 1);
    }

    #[test]
    fn folders_hub_did_not_create_keep_the_agents_own_question() {
        let folder = tempfile::tempdir().unwrap();
        for trust in [
            FolderTrust::AntigravitySettings,
            FolderTrust::AgentOnly,
            FolderTrust::NotAsked,
        ] {
            assert_eq!(
                trust.arguments(folder.path(), folder.path()),
                Vec::<String>::new()
            );
        }
        #[cfg(target_os = "macos")]
        assert_eq!(
            FolderTrust::GeminiEnvironment.environment(folder.path(), folder.path()),
            None
        );
    }

    #[test]
    fn gemini_keeps_the_nearest_saved_refusal() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("trustedFolders.json");
        let root = Path::new("/Acme/code/project");
        let checkout = Path::new("/Acme/code/project-feature");
        let allows = || gemini_allows(&file, &[root, checkout]);
        assert!(allows(), "no saved decision");
        for (decisions, allowed) in [
            (json!({}), true),
            (json!({"/acme/code/other":"DO_NOT_TRUST"}), true),
            (json!({"/acme/code/project":"DO_NOT_TRUST"}), false),
            (json!({"/acme/code/project-feature":"DO_NOT_TRUST"}), false),
            (json!({"/acme":"DO_NOT_TRUST"}), false),
            (
                json!({"/acme":"DO_NOT_TRUST","/acme/code":"TRUST_FOLDER"}),
                true,
            ),
            (
                json!({"/acme":"DO_NOT_TRUST","/acme/code/project":"TRUST_FOLDER"}),
                false,
            ),
            (
                json!({"/acme":"DO_NOT_TRUST","/acme/code/project":"TRUST_PARENT"}),
                true,
            ),
            (json!([]), false),
        ] {
            std::fs::write(&file, decisions.to_string()).unwrap();
            assert_eq!(allows(), allowed, "{decisions}");
        }
        std::fs::write(&file, "{").unwrap();
        assert!(!allows(), "malformed decisions");
    }
}
