use super::{Options, Result, ThreadTier, Value, identifier, invalid};
use serde::Deserialize;
use std::collections::BTreeSet;

/// A provider's reasoning option, including its native explanation.
#[derive(Deserialize)]
pub struct Effort {
    #[serde(rename = "reasoningEffort")]
    pub id: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
pub struct Tier {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    id: String,
    model: String,
    display_name: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    supported_reasoning_efforts: Vec<Effort>,
    default_reasoning_effort: Option<String>,
    #[serde(default)]
    service_tiers: Vec<Tier>,
    default_service_tier: Option<String>,
    #[serde(default)]
    additional_speed_tiers: Vec<String>,
}

fn distinct<'a>(names: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in names {
        identifier(id)?;
        if !seen.insert(id) || seen.len() > 100 {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Provider-specific metadata is retained privately alongside the common
/// controls. Treat labels and descriptions as untrusted text.
pub struct Model {
    raw: Value,
    fields: Fields,
    pub(super) bytes: usize,
}

impl Model {
    pub(super) fn parse(raw: Value) -> Result<Self> {
        if !raw.is_object()
            || ["serviceTiers", "supportedReasoningEfforts"]
                .iter()
                .any(|field| {
                    raw[*field]
                        .as_array()
                        .is_some_and(|a| a.len() > 100 || a.iter().any(|v| !v.is_object()))
                })
        {
            return Err(invalid());
        }
        let mut fields = Fields::deserialize(&raw).map_err(|_| invalid())?;
        identifier(&fields.id)?;
        identifier(&fields.model)?;
        if fields.display_name.trim().is_empty() || fields.additional_speed_tiers.len() > 100 {
            return Err(invalid());
        }
        if fields.service_tiers.is_empty() {
            fields.service_tiers = fields
                .additional_speed_tiers
                .drain(..)
                .map(|id| Tier {
                    name: id.clone(),
                    id,
                    description: String::new(),
                })
                .collect();
        }
        distinct(fields.input_modalities.iter().map(String::as_str))?;
        distinct(
            fields
                .supported_reasoning_efforts
                .iter()
                .map(|v| v.id.as_str()),
        )?;
        distinct(fields.service_tiers.iter().map(|v| v.id.as_str()))?;
        let bytes = serde_json::to_vec(&raw).map_err(|_| invalid())?.len();
        Ok(Self { raw, fields, bytes })
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.fields.id
    }

    #[must_use]
    pub fn slug(&self) -> &str {
        &self.fields.model
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.fields.display_name
    }

    #[must_use]
    pub fn hidden(&self) -> bool {
        self.fields.hidden
    }

    #[must_use]
    pub fn is_default(&self) -> bool {
        self.fields.is_default
    }

    #[must_use]
    pub fn modalities(&self) -> &[String] {
        &self.fields.input_modalities
    }

    #[must_use]
    pub fn efforts(&self) -> &[Effort] {
        &self.fields.supported_reasoning_efforts
    }

    #[must_use]
    pub fn service_tiers(&self) -> &[Tier] {
        &self.fields.service_tiers
    }

    /// A suggestion is usable only if advertised among the choices.
    #[must_use]
    pub fn default_effort(&self) -> Option<&str> {
        self.fields
            .default_reasoning_effort
            .as_deref()
            .filter(|id| self.efforts().iter().any(|v| v.id == *id))
    }

    #[must_use]
    pub fn default_service_tier(&self) -> Option<&str> {
        self.fields
            .default_service_tier
            .as_deref()
            .filter(|id| self.service_tiers().iter().any(|v| v.id == *id))
    }

    /// Includes native upgrades, availability and access-program metadata.
    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    pub(super) fn check(&self, options: &Options) -> Result<()> {
        let has = |tier: &str| self.service_tiers().iter().any(|v| v.id == tier);
        if options
            .effort
            .as_ref()
            .is_some_and(|effort| !self.efforts().iter().any(|v| v.id == *effort))
            || matches!(&options.service_tier,ThreadTier::Named(tier) if !has(tier))
            || options
                .service_tier_for_turn
                .as_deref()
                .is_some_and(|tier| tier != "default" && !has(tier))
        {
            return Err(invalid());
        }
        Ok(())
    }
}
