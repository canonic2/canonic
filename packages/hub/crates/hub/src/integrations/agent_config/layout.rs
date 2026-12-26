//! Source and state paths of the `.hub/` layout, relative to a configuration root.

use std::path::{Path, PathBuf};

/// The default shared configuration and project marker.
pub(crate) const CONFIG: &str = ".hub/config.yml";
/// The marker of the grouped source tree, used when `.hub/config.yml` is absent.
pub(crate) const GROUPED_CONFIG: &str = ".config/hub/config.yml";
/// The pattern the source folder's `.gitignore` must contain.
pub(crate) const IGNORE_RULE: &str = "/local/";
/// Publication receipts and operation journals for project scope. The
/// runtime's project state is the sibling `state/` folder.
pub(crate) const PROJECT_STATE: &str = ".hub/local/agent-config";
/// Publication receipts and operation journals for user scope, under the home
/// folder and separate from credential-manager files.
pub(crate) const USER_STATE: &str = ".hub/agent-config";

/// Which sources a resolution reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    /// A project's shared and local layers; publishes project destinations.
    Project,
    /// The personal baseline under the home folder; publishes user destinations.
    User,
}

impl From<Scope> for crate::integrations::hosts::Scope {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Project => Self::Project,
            Scope::User => Self::User,
        }
    }
}

impl From<crate::integrations::agent_setup::Scope> for Scope {
    fn from(scope: crate::integrations::agent_setup::Scope) -> Self {
        match scope {
            crate::integrations::agent_setup::Scope::Project => Self::Project,
            crate::integrations::agent_setup::Scope::User => Self::User,
        }
    }
}

/// A source layer within a scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Layer {
    Shared,
    Local,
}

/// The default source folder, holding `config.yml`; `.config/hub` is used when
/// it is absent, and `--agent-config` names another marker in the project.
pub(crate) const SOURCE: &str = ".hub";
/// The grouped source folder.
pub(crate) const GROUPED_SOURCE: &str = ".config/hub";

/// A resolved configuration root: a project folder, or the home folder for
/// user scope. Every path is relative to it. Authoring sources live in
/// `source`; publication receipts and runtime state stay under `.hub/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub(crate) path: PathBuf,
    pub(crate) scope: Scope,
    /// The folder holding the selected `config.yml` marker, relative to `path`.
    pub(crate) source: PathBuf,
}

impl Root {
    /// A root whose sources are in the default `.hub/` folder.
    pub(crate) fn new(path: PathBuf, scope: Scope) -> Self {
        Self {
            path,
            scope,
            source: PathBuf::from(SOURCE),
        }
    }

    pub(crate) fn state(&self) -> &'static Path {
        Path::new(match self.scope {
            Scope::Project => PROJECT_STATE,
            Scope::User => USER_STATE,
        })
    }

    pub(crate) fn has_local_layer(&self) -> bool {
        self.scope == Scope::Project
    }

    /// The shared configuration marker.
    pub(crate) fn config(&self) -> PathBuf {
        self.source.join("config.yml")
    }

    /// The privacy ignore file of the source folder.
    pub(crate) fn ignore(&self) -> PathBuf {
        self.source.join(".gitignore")
    }

    /// The private authoring folder; owner-only and ignored.
    pub(crate) fn local(&self) -> PathBuf {
        self.source.join("local")
    }

    /// Private selections and permission overrides.
    pub(crate) fn local_config(&self) -> PathBuf {
        self.local().join("config.yml")
    }

    /// The definitions folder of `layer`.
    pub(crate) fn mcp(&self, layer: Layer) -> PathBuf {
        match layer {
            Layer::Shared => self.source.join("mcp"),
            Layer::Local => self.local().join("mcp"),
        }
    }

    /// The skills folder of `layer`.
    pub(crate) fn skills(&self, layer: Layer) -> PathBuf {
        match layer {
            Layer::Shared => self.source.join("skills"),
            Layer::Local => self.local().join("skills"),
        }
    }

    /// The source path of a definition in `layer`.
    pub(crate) fn definition(&self, layer: Layer, id: &str) -> PathBuf {
        self.mcp(layer).join(format!("{id}.yml"))
    }

    /// The name receipts, journals and reviews give the native file at `path`:
    /// relative inside the root, otherwise absolute. Project names use `/` on
    /// every host, as the host catalog's project files do, so one file never
    /// has two names. User names keep the host's spelling, which existing
    /// receipts hold.
    pub(crate) fn destination(&self, path: &Path) -> String {
        match self.scope {
            Scope::Project => crate::features::configuration::location::label(&self.path, path),
            Scope::User => path
                .strip_prefix(&self.path)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned(),
        }
    }

    /// What reviews report: the selected marker and default markers that
    /// exist but were not selected.
    pub(crate) fn sources_view(&self) -> serde_json::Value {
        let marker = self.config();
        let shadowed: Vec<&str> = [CONFIG, GROUPED_CONFIG]
            .into_iter()
            .filter(|default| {
                self.scope == Scope::Project
                    && Path::new(default) != marker
                    && self.path.join(default).symlink_metadata().is_ok()
            })
            .collect();
        serde_json::json!({"marker": super::sources::name(&marker), "shadowed": shadowed})
    }
}

/// File-manager metadata that source folders skip when it is a regular file:
/// `.DS_Store`, `Thumbs.db` and `desktop.ini` (case-insensitively) and macOS
/// resource-fork (`._*`) files.
pub(crate) fn os_metadata(name: &str) -> bool {
    name.starts_with("._")
        || [".DS_Store", "Thumbs.db", "desktop.ini"]
            .iter()
            .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

/// Server IDs: 1–80 lowercase ASCII letters, digits or hyphens, starting
/// with a letter or digit.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
