//! Provider revision-selection inputs and pinned provenance.
use canonic_hub_configuration::model::Base;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub base: Base,
    pub bases: BTreeMap<String, Base>,
    pub no_fetch: bool,
    /// Caller directory, never the manager's working directory.
    pub caller: PathBuf,
    pub source: Option<String>,
    pub copy_source: Option<String>,
    pub default_copy_source: Option<String>,
}

impl Request {
    /// Project defaults may change after acceptance; explicit invocation changes
    /// still conflict. Resolved defaults remain those in the saved operation.
    #[must_use]
    pub fn same_invocation(&self, other: &Self) -> bool {
        self.no_fetch == other.no_fetch
            && self.caller == other.caller
            && self.source == other.source
            && self.copy_source == other.copy_source
    }
    #[must_use]
    pub fn copy_selector(&self) -> Option<&str> {
        self.copy_source
            .as_deref()
            .or(self.default_copy_source.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Resolved {
    pub reference: String,
    pub commit: String,
    pub freshness: String,
    pub reason: String,
}
