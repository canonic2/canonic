//! A workflow choice is an exact value. Descriptions and links are
//! private display data. No link is opened by the library.
use super::valid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Choice {
    Text(String),
    Detailed {
        value: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(rename = "requireReason", default)]
        require_reason: bool,
    },
}

impl From<&str> for Choice {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}

impl Choice {
    #[must_use]
    pub fn value(&self) -> &str {
        match self {
            Self::Text(value) | Self::Detailed { value, .. } => value,
        }
    }

    pub(super) fn valid_list(choices: &[Self]) -> bool {
        let mut seen = BTreeSet::new();
        !choices.is_empty()
            && choices
                .iter()
                .all(|c| valid(c.value()) && seen.insert(c.value()))
    }

    /// Returns false for duplicate values and missing required reasons.
    #[must_use]
    pub fn accepts(choices: &[Self], value: &str, reason: Option<&str>) -> bool {
        Self::valid_list(choices)
            && choices.iter().any(|item| {
                item.value() == value
                    && (!matches!(
                        item,
                        Self::Detailed {
                            require_reason: true,
                            ..
                        }
                    ) || reason.is_some_and(|text| !text.trim().is_empty()))
            })
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// A private audit record. The application supplies a reviewed actor ID
/// and the clock. The choice and its reason live in the step output.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Answered {
        by: String,
        at_ms: u64,
    },
    Withdrawn {
        by: String,
        at_ms: u64,
        reason: Option<String>,
    },
}

impl Decision {
    pub(super) fn actor(&self) -> &str {
        match self {
            Self::Answered { by, .. } | Self::Withdrawn { by, .. } => by,
        }
    }
}
