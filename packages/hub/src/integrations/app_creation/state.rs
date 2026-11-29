//! Persists non-secret provisioning phases and uncertain creation outcomes.

use super::Plan;
use crate::integrations::mcp_project;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Validated,
    Creating,
    Created,
    Configured,
    Authorized,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    schema_version: u32,
    pub(super) plan: Plan,
    pub(super) phase: Phase,
    pub(super) app_id: Option<String>,
    pub(super) client_id: Option<String>,
}

impl Checkpoint {
    pub(super) fn new(plan: Plan) -> Self {
        Self {
            schema_version: 1,
            plan,
            phase: Phase::Validated,
            app_id: None,
            client_id: None,
        }
    }

    fn path(key: &str) -> PathBuf {
        PathBuf::from(format!(".hub/local/apps/{key}.json"))
    }

    pub(super) fn load(root: &Path, key: &str) -> Result<Option<Self>> {
        let Some(bytes) = mcp_project::read(root, &Self::path(key))? else {
            return Ok(None);
        };
        let state: Self = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid app checkpoint; preserve it for recovery"))?;
        ensure!(
            state.schema_version == 1 && state.plan.key == key,
            "Checkpoint identity/schema mismatch"
        );
        state.plan.validate()?;
        ensure!(
            matches!(state.phase, Phase::Validated | Phase::Creating) || state.app_id.is_some(),
            "Checkpoint phase requires a recorded app ID; preserve it for recovery"
        );
        ensure!(
            state.app_id.as_deref().is_none_or(super::slack::identifier)
                && state
                    .client_id
                    .as_deref()
                    .is_none_or(super::slack::identifier),
            "Invalid checkpoint app/client ID"
        );
        Ok(Some(state))
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        mcp_project::publish(
            root,
            &Self::path(&self.plan.key),
            &serde_json::to_vec_pretty(self)?,
            true,
        )
        .with_context(|| {
            format!(
                "Save provisioning checkpoint; app ID: {}",
                self.app_id.as_deref().unwrap_or("creation not confirmed")
            )
        })
    }
}
