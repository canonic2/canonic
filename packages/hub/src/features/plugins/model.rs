//! Portable bindings and typed adapter observations; no process or state ownership.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verb {
    Run,
    Resume,
    Status,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Invocation {
    pub(super) verb: Verb,
    pub(super) workflow: String,
    pub(super) external_run: Option<String>,
    pub(super) inputs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Outcome {
    pub(super) run_id: String,
    pub(super) workflow_id: String,
    pub(super) status: String,
    pub(super) gate: Option<serde_json::Value>,
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) id: String,
    pub(crate) plugin: String,
    pub(crate) root: String,
    pub(crate) work: String,
}

impl Binding {
    pub(crate) fn validate(&self) -> crate::workspaces::Result<()> {
        if !crate::workspaces::model::valid_id(&self.id) || !valid_id(&self.plugin) {
            return Err(crate::workspaces::Error::new(
                "plugin_binding",
                "invalid binding identity",
            ));
        }
        super::files::relative(&self.root, true)?;
        if self.work.trim().is_empty()
            || self.work.len() > 1024
            || self.work.chars().any(char::is_control)
        {
            return Err(crate::workspaces::Error::new(
                "plugin_binding",
                "external work identity must be bounded nonempty text",
            ));
        }
        Ok(())
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, Serialize)]
pub(super) struct Detection {
    pub(super) detected: bool,
    pub(super) layout: &'static str,
    pub(super) launch: bool,
    pub(super) reason: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Work {
    pub(super) id: String,
    pub(super) title: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Artifact {
    pub(super) path: String,
    pub(super) digest: String,
    pub(super) text: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Context {
    pub(super) work: String,
    pub(super) artifacts: Vec<Artifact>,
    pub(super) warnings: Vec<String>,
}

impl Context {
    pub(super) fn references(&self) -> serde_json::Value {
        use serde_json::json;
        let artifacts: Vec<_> = self
            .artifacts
            .iter()
            .map(|artifact| {
                let line = artifact
                    .text
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("");
                let end = line.floor_char_boundary(line.len().min(160));
                json!({"path":artifact.path,"digest":artifact.digest,"bytes":artifact.text.len(),
                "summary": &line[..end]})
            })
            .collect();
        json!({"work":self.work,"artifacts":artifacts,"warnings":self.warnings})
    }

    pub(super) fn read(
        &self,
        path: &str,
        offset: usize,
    ) -> crate::workspaces::Result<serde_json::Value> {
        let artifact = self
            .artifacts
            .iter()
            .find(|artifact| artifact.path == path)
            .ok_or_else(|| {
                crate::workspaces::Error::new(
                    "plugin_artifact",
                    "select an artifact path from the bound context",
                )
            })?;
        let (text, next_offset) = crate::features::pagination::text_chunk(&artifact.text, offset)?;
        Ok(
            serde_json::json!({"path":artifact.path,"digest":artifact.digest,"bytes":artifact.text.len(),
            "offset":offset,"text":text,"next_offset":next_offset}),
        )
    }
}
