//! Exact project grants in a T3 server settings document.
use crate::relay::{self, Result, error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const FIELD: &str = "codexMcpToolApprovals";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Server {
    #[serde(rename = "t3-code")]
    Gateway,
    #[serde(rename = "t3-code-direct")]
    Direct,
}

impl Server {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Gateway => "t3-code",
            Self::Direct => "t3-code-direct",
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    pub project_id: String,
    pub instance_id: String,
    pub server: Server,
    pub tool: String,
}

pub(super) fn identity(text: &str) -> bool {
    (1..=512).contains(&text.len()) && text.trim() == text && !text.contains(char::is_control)
}

fn invalid() -> relay::Error {
    error("t3_approvals", "Invalid T3 Code project tool approvals")
}

impl Grant {
    pub(super) fn valid(&self) -> bool {
        identity(&self.project_id)
            && identity(&self.instance_id)
            && crate::codex::approvals::valid_tool(&self.tool)
    }

    /// Inspect the grants in one owner's bounded server settings response.
    ///
    /// # Errors
    /// Rejects malformed and duplicate entries without using a partial list.
    pub fn read(settings: &Value) -> Result<Vec<Self>> {
        let Some(field) = settings.as_object().ok_or_else(invalid)?.get(FIELD) else {
            return Ok(Vec::new());
        };
        let rows = field.as_array().ok_or_else(invalid)?;
        let grants = rows
            .iter()
            .map(|row| {
                if !row.is_object() {
                    return Err(invalid());
                }
                Self::deserialize(row).map_err(|_| invalid())
            })
            .collect::<Result<Vec<_>>>()?;
        validate(&grants)?;
        Ok(grants)
    }
}

fn validate(grants: &[Grant]) -> Result<()> {
    let mut seen = BTreeSet::new();
    if grants
        .iter()
        .all(|grant| grant.valid() && seen.insert(grant))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

#[derive(Serialize)]
enum Action {
    #[serde(rename = "rememberCodexMcpToolApproval")]
    Remember(Grant),
    #[serde(rename = "revokeCodexMcpToolApprovals")]
    Revoke(Vec<Grant>),
}

/// A settings service mutation, or a local change to a host-owned document.
pub struct Update(Action);

impl Update {
    pub(super) fn remember(grant: Grant) -> Self {
        Self(Action::Remember(grant))
    }

    /// Select the exact reviewed rows. Later approvals of other tools survive.
    ///
    /// # Errors
    /// Rejects malformed, duplicate and empty selections.
    pub fn revoke(grants: Vec<Grant>) -> Result<Self> {
        if grants.is_empty() {
            return Err(invalid());
        }
        validate(&grants)?;
        Ok(Self(Action::Revoke(grants)))
    }

    /// Argument to the authenticated settings update operation.
    #[must_use]
    pub fn params(&self) -> Value {
        json!(self.0)
    }

    /// For hosts with their own settings store. Apply under the owner's
    /// write lock to a fresh document. Publish only if this returns true.
    ///
    /// # Errors
    /// Refuses invalid settings without changing the document.
    pub fn apply(&self, settings: &mut Value) -> Result<bool> {
        let mut current = Grant::read(settings)?;
        match &self.0 {
            Action::Remember(grant) => {
                if current.contains(grant) {
                    return Ok(false);
                }
                current.push(grant.clone());
            }
            Action::Revoke(selected) => {
                let before = current.len();
                let remove: BTreeSet<_> = selected.iter().collect();
                current.retain(|grant| !remove.contains(grant));
                if current.len() == before {
                    return Ok(false);
                }
            }
        }
        settings[FIELD] = json!(current);
        Ok(true)
    }
}
