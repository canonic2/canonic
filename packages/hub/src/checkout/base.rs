//! Creation inputs and resolved provenance, independent of provider and copy data.
use crate::features::configuration::model::Base;
use crate::workspaces::{
    model::{Binding, Error, Registry, Result},
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) base: Base,
    pub(crate) bases: BTreeMap<String, Base>,
    pub(crate) no_fetch: bool,
    /// Caller directory, never the manager's working directory.
    pub(crate) caller: PathBuf,
    pub(crate) source: Option<String>,
    pub(crate) copy_source: Option<String>,
    pub(crate) default_copy_source: Option<String>,
}

impl Request {
    /// Project defaults may change after acceptance; explicit invocation changes
    /// still conflict. Resolved defaults remain those in the saved operation.
    pub(crate) fn same_invocation(&self, other: &Self) -> bool {
        self.no_fetch == other.no_fetch
            && self.caller == other.caller
            && self.source == other.source
            && self.copy_source == other.copy_source
    }
    pub(crate) fn copy_selector(&self) -> Option<&str> {
        self.copy_source
            .as_deref()
            .or(self.default_copy_source.as_deref())
    }
}

/// Legacy accepted operations predate selection provenance. Newly resolved
/// defaults cannot conflict with them, but newly explicit choices still do.
pub(crate) fn same_request(saved: Option<&Selection>, request: Option<&Request>) -> bool {
    match (saved, request) {
        (Some(saved), Some(request)) => saved.request.same_invocation(request),
        (None, Some(request)) => {
            !request.no_fetch && request.source.is_none() && request.copy_source.is_none()
        }
        (None, None) => true,
        (Some(_), None) => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolved {
    pub(crate) reference: String,
    pub(crate) commit: String,
    pub(crate) freshness: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub(crate) request: Request,
    #[serde(default)]
    pub(crate) requested_revisions: BTreeMap<String, String>,
    pub(crate) bases: BTreeMap<String, Resolved>,
    pub(crate) copy_source: Binding,
}

/// Add the accepted provenance to either live or offline workspace inspection.
pub(crate) fn decorate(
    value: &mut serde_json::Value,
    operation: &crate::workspaces::model::Operation,
) {
    if let Some(selection) = operation
        .arguments
        .as_ref()
        .and_then(|a| a.selection.as_ref())
    {
        value["base_selection"] = serde_json::json!(selection.bases);
        value["copy_source"] = serde_json::json!(selection.copy_source.path);
    }
}

impl Selection {
    pub(crate) fn valid(&self, arguments: &crate::workspaces::model::Attach) -> bool {
        // Storage validates native and frozen project-relative documents;
        // portability owns path decoding.
        !self.request.caller.as_os_str().is_empty()
            && !self.copy_source.path.as_os_str().is_empty()
            && !self.bases.is_empty()
            && self.bases.len() <= 1024
            && arguments.git.as_ref().is_none_or(|_| self.bases.len() == 1)
            && self.bases.iter().all(|(id, base)| {
                !base.reference.is_empty()
                    && base.reference.len() <= 4096
                    && !base.reference.chars().any(char::is_control)
                    && base.commit.len() == 40
                    && base.commit.bytes().all(|b| b.is_ascii_hexdigit())
                    && matches!(base.freshness.as_str(), "local" | "cached" | "fetched")
                    && if let Some(git) = &arguments.git {
                        id == "git" && base.commit == git.commit
                    } else {
                        arguments
                            .gate
                            .as_ref()
                            .is_some_and(|gate| gate.repo_from.get(id) == Some(&base.commit))
                    }
            })
    }
}

/// Resolve selectors only within this registry. The default copy source is the
/// project, while an explicit revision's default source is the caller checkout.
pub(crate) fn source(
    state: &Registry,
    selector: Option<&str>,
    fallback: &Path,
    project: &Path,
) -> Result<Binding> {
    // The first creation resolves sources before its automatic main registration.
    if selector == Some("main") && state.workspaces.is_empty() {
        return storage::binding(project);
    }
    let path = if let Some(selector) = selector {
        let mut candidates = state
            .workspaces
            .values()
            .filter(|w| w.removal.is_none() && state.selects(w, selector));
        let workspace = candidates.next().ok_or_else(|| {
            Error::new(
                "workspace_not_found",
                "source workspace does not exist in this project",
            )
        })?;
        if candidates.next().is_some() {
            return Err(Error::new(
                "workspace_ambiguous",
                "select an exact source workspace",
            ));
        }
        &workspace.checkout.path
    } else {
        fallback
    };
    storage::binding(path)
}
