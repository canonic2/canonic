//! Merge private model records, preserving old session references.
use super::{Invalid, Probe, probe::window};
use crate::claude::models::Selection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_MODELS: usize = 4096;

#[derive(Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub name: String,
    pub efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

impl Model {
    pub(super) fn validate(&self) -> Result<(), Invalid> {
        let valid = |id: &str| Selection::explicit(id, None).is_ok();
        let mut levels = BTreeSet::new();
        if self.id == "default"
            || !valid(&self.id)
            || self.name.len() > 4096
            || self.resolved_model.as_deref().is_some_and(|s| !valid(s))
            || self.context_window.is_some_and(|n| !window(n))
            || self.efforts.len() > 64
            || self.efforts.iter().any(|s| !valid(s) || !levels.insert(s))
        {
            return Err(Invalid);
        }
        Ok(())
    }
}

/// Keep snapshots private and keyed to the host's connection and profile.
/// No CLI login data is needed for restoration.
#[derive(Default, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Catalog {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_source: Option<String>,
    pub models: Vec<Model>,
}

pub(super) fn valid_stamp(stamp: &str) -> bool {
    !stamp.is_empty() && stamp.len() <= 4096 && !stamp.chars().any(char::is_control)
}

impl Catalog {
    pub(super) fn restore(saved: &Value) -> Result<Self, Invalid> {
        let rows = saved["models"].as_array().ok_or(Invalid)?;
        if rows.len() > MAX_MODELS {
            return Err(Invalid);
        }
        let catalog = Self::deserialize(saved).map_err(|_| Invalid)?;
        if catalog.stamp.as_deref().is_some_and(|s| !valid_stamp(s))
            || !matches!(
                catalog.price_source.as_deref(),
                None | Some("anthropic" | "amazon-bedrock" | "google-vertex" | "azure")
            )
        {
            return Err(Invalid);
        }
        let mut names = BTreeSet::new();
        for row in &catalog.models {
            row.validate()?;
            if !names.insert(&row.id) {
                return Err(Invalid);
            }
        }
        Ok(catalog)
    }

    pub(super) fn merge(&self, probe: Probe, stamp: Option<String>) -> Result<Self, Invalid> {
        let listed: BTreeSet<_> = probe.models.iter().map(|row| row.id.as_str()).collect();
        let mut saved = BTreeMap::new();
        let mut retired = BTreeMap::new();
        for old in &self.models {
            saved.insert(old.id.as_str(), old);
            if !old.hidden
                && !listed.contains(old.id.as_str())
                && let Some(wire) = &old.resolved_model
            {
                retired.entry(wire.as_str()).or_insert(old);
            }
        }
        let mut models = Vec::new();
        let mut seen = BTreeMap::<String, usize>::new();
        for mut row in probe.models {
            let own = saved.get(row.id.as_str()).copied();
            let alias = row
                .resolved_model
                .as_deref()
                .and_then(|wire| retired.get(wire).copied())
                .filter(|_| own.is_none_or(|old| old.hidden));
            if let Some(prior) = alias.or(own) {
                let moved = prior
                    .resolved_model
                    .as_ref()
                    .zip(row.resolved_model.as_ref())
                    .is_some_and(|(old, new)| old != new);
                if !moved && row.context_window.is_none() {
                    row.context_window = prior.context_window;
                }
            }
            if let Some(old) = alias {
                let active = Model {
                    id: old.id.clone(),
                    ..row.clone()
                };
                if let Some(&index) = seen.get(&old.id) {
                    models[index] = active;
                } else {
                    seen.insert(old.id.clone(), models.len());
                    models.push(active);
                }
                row.hidden = true;
            }
            seen.insert(row.id.clone(), models.len());
            models.push(row);
        }
        for old in &self.models {
            if !seen.contains_key(&old.id) {
                models.push(Model {
                    hidden: true,
                    ..old.clone()
                });
            }
        }
        if models.len() > MAX_MODELS {
            return Err(Invalid);
        }
        Ok(Self {
            stamp,
            price_source: probe.price_source,
            models,
        })
    }

    pub(super) fn measure(&mut self, id: &str, tokens: u64) -> Result<(), Invalid> {
        if !window(tokens) {
            return Err(Invalid);
        }
        let wire = self
            .models
            .iter()
            .find(|m| m.id == id)
            .ok_or(Invalid)?
            .resolved_model
            .clone();
        for row in &mut self.models {
            if row.id == id || (wire.is_some() && row.resolved_model == wire) {
                row.context_window = Some(tokens);
            }
        }
        Ok(())
    }
}
