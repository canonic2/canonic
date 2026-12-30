//! Session identities and explicit, host-approved destinations.
use super::{Value, changed, invalid};
use crate::{pi::check_idle, relay::Result};
use std::path::{Component, Path};

fn valid(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && id.len() <= 1024 && !id.contains(char::is_control)
}

/// Private metadata from a trusted client. A recorded path does not grant
/// access to the file or its associated working directory.
#[derive(PartialEq, Eq, Clone)]
pub struct Identity {
    pub session: String,
    pub file: Option<String>,
}

impl Identity {
    pub(super) fn check(&self) -> Result<()> {
        if !valid(&self.session)
            || self.file.as_ref().is_some_and(|value| {
                value.is_empty() || value.len() > 4096 || value.contains(char::is_control)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Read the data of a correlated `get_state` response.
    ///
    /// # Errors
    /// Requires an idle session and a well-formed native identity.
    pub fn read(data: &Value) -> Result<Self> {
        check_idle(data)?;
        let identity = Self {
            session: data["sessionId"].as_str().ok_or_else(invalid)?.into(),
            file: data
                .get("sessionFile")
                .map(|value| value.as_str().map(str::to_owned).ok_or_else(invalid))
                .transpose()?,
        };
        identity.check()?;
        Ok(identity)
    }

    pub(super) fn verify(&self, data: &Value) -> Result<()> {
        if *self != Self::read(data)? {
            return Err(changed());
        }
        Ok(())
    }
}

/// A text-only fork candidate from `get_fork_messages`. Treat text as
/// private conversation content, including on inactive branches.
pub struct Choice {
    pub entry: String,
    pub text: String,
}

/// Read the data of a successful `get_fork_messages` response.
///
/// # Errors
/// Rejects malformed lists and duplicate entry IDs.
pub fn choices(data: &Value) -> Result<Vec<Choice>> {
    let list = data["messages"]
        .as_array()
        .filter(|v| v.len() <= 100_000)
        .ok_or_else(invalid)?;
    let mut ids = std::collections::BTreeSet::new();
    let mut items = Vec::with_capacity(list.len());
    for item in list {
        let entry = item["entryId"]
            .as_str()
            .filter(|v| valid(v))
            .ok_or_else(invalid)?;
        if !ids.insert(entry) {
            return Err(invalid());
        }
        let text = item["text"]
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(invalid)?;
        items.push(Choice {
            entry: entry.into(),
            text: text.into(),
        });
    }
    Ok(items)
}

pub enum Action {
    Fresh,
    /// Before the selected user message. Recheck its exact text and ID.
    Fork(Choice),
    /// At the reviewed active leaf, including the selected entry.
    Clone {
        leaf: String,
    },
    /// Only pass an absolute file approved for this process and account.
    Resume(Identity),
}

impl Action {
    pub(super) fn validate(&self, current: &Identity) -> Result<()> {
        match self {
            Self::Fork(choice) => {
                if !valid(&choice.entry) || choice.text.is_empty() {
                    return Err(invalid());
                }
            }
            Self::Clone { leaf } if !valid(leaf) => return Err(invalid()),
            Self::Resume(target) => {
                target.check()?;
                let path = Path::new(target.file.as_deref().ok_or_else(invalid)?);
                if target.session == current.session
                    || target.file == current.file
                    || !path.is_absolute()
                    || path
                        .components()
                        .any(|part| matches!(part, Component::ParentDir))
                {
                    return Err(invalid());
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn verify(&self, data: &Value) -> Result<()> {
        match self {
            Self::Clone { leaf } => {
                if data["leafId"] != *leaf || !data["entries"].is_array() {
                    return Err(changed());
                }
            }
            Self::Fork(choice) => {
                if !choices(data)?
                    .iter()
                    .any(|item| item.entry == choice.entry && item.text == choice.text)
                {
                    return Err(changed());
                }
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
}
