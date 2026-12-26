//! Creation of an agent configuration marker at an exact root, or of the
//! personal baseline, as part of the reviewed `hub setup` that needs it. It
//! writes the marker and the privacy ignore rule only: no project
//! configuration, workspace, native entry or probe.

use super::{
    Error, Result,
    discovery::{self, State},
    layout::{self, Root, Scope},
    model, sources,
};
use crate::integrations::mcp_project;
use serde_json::{Value, json};
use std::path::Path;

pub(crate) struct Plan {
    root: Root,
    config: String,
    ignore: Option<(Option<Vec<u8>>, String)>,
}

impl Plan {
    pub(super) fn retained_bytes(&self) -> usize {
        self.config.len()
            + self.ignore.as_ref().map_or(0, |(before, after)| {
                before.as_ref().map_or(0, Vec::len) + after.len()
            })
    }
}

/// Prepare initialization of `root`, writing the marker into `source`
/// (relative to it; `.hub` by default). It chooses no agents; `hub setup` does.
pub(crate) fn plan(root: &Path, scope: Scope, source: &Path) -> Result<Plan> {
    let root = Root {
        path: std::fs::canonicalize(root)?,
        scope,
        source: source.to_path_buf(),
    };
    let marker = root.config();
    match scope {
        Scope::Project => {
            discovery::admit_project_root(&root.path)?;
            // Creation never merges into an existing marker.
            if let State::Configured(existing) = discovery::classify(&root.path)? {
                return Err(Error::Incomplete {
                    root: root.path,
                    message: format!(
                        "Already configured: {} exists",
                        existing.join("config.yml").display()
                    ),
                });
            }
        }
        Scope::User => {
            if mcp_project::read(&root.path, &marker)
                .map_err(Error::Other)?
                .is_some()
            {
                return Err(Error::Incomplete {
                    root: root.path,
                    message: "The personal baseline already exists".into(),
                });
            }
        }
    }
    let text = format!(
        "schema_version: {}\npermissions:\n  authority: hub\n",
        model::SCHEMA_VERSION
    );
    model::shared_config(text.as_bytes(), &marker.to_string_lossy())?;
    let ignore = if scope == Scope::Project {
        let before = mcp_project::read(&root.path, &root.ignore()).map_err(Error::Other)?;
        let current = before
            .as_deref()
            .map_or_default(String::from_utf8_lossy)
            .into_owned();
        if current
            .lines()
            .any(|line| line.trim() == layout::IGNORE_RULE)
        {
            None
        } else {
            let mut after = current;
            if !after.is_empty() && !after.ends_with('\n') {
                after.push('\n');
            }
            after.push_str(layout::IGNORE_RULE);
            after.push('\n');
            Some((before, after))
        }
    } else {
        None
    };
    Ok(Plan {
        root,
        config: text,
        ignore,
    })
}

impl Plan {
    /// The marker's text, which the reviewed publication reads as its shared
    /// configuration before the file exists.
    pub(crate) fn config(&self) -> &str {
        &self.config
    }

    /// The root the marker creates.
    pub(crate) fn root(&self) -> &Root {
        &self.root
    }

    /// The files creation writes, for the setup review.
    pub(crate) fn review(&self) -> Value {
        let mut files = vec![sources::name(&self.root.config())];
        if self.ignore.is_some() {
            files.push(sources::name(&self.root.ignore()));
        }
        json!({"root": self.root.path, "files": files})
    }

    /// Write the marker and ignore rule. Refuses when either changed since review.
    pub(crate) fn apply(&self) -> Result<()> {
        let (path, marker, ignore) = (&self.root.path, self.root.config(), self.root.ignore());
        if self.root.scope == Scope::Project {
            let _entries =
                mcp_project::lock_entries(path).map_err(|e| Error::Busy(format!("{e:#}")))?;
            if matches!(discovery::classify(path)?, State::Configured(_)) {
                return Err(Error::Stale(
                    "The folder changed after review; review again".into(),
                ));
            }
            if let Some((before, after)) = &self.ignore {
                if mcp_project::read(path, &ignore).map_err(Error::Other)? != *before {
                    return Err(Error::Stale(format!(
                        "{} changed after review",
                        ignore.display()
                    )));
                }
                mcp_project::publish(path, &ignore, after.as_bytes(), true)
                    .map_err(Error::Other)?;
            }
        }
        if mcp_project::read(path, &marker)
            .map_err(Error::Other)?
            .is_some()
        {
            return Err(Error::Stale(format!(
                "{} appeared after review",
                marker.display()
            )));
        }
        mcp_project::publish(path, &marker, self.config.as_bytes(), true).map_err(Error::Other)
    }
}
