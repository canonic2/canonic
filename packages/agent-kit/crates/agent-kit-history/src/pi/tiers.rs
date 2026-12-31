//! Optional service tiers for Pi. Discovery never changes a request.
//! The caller approves the model, any compatibility preset and the tier.
use super::{invalid, models::Model};
use crate::relay::{Result, error};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{NamedTempFile, TempDir};

pub const STANDARD: &str = "default";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Advertised,
    /// Also offer Fast on known Anthropic Messages models when the provider
    /// has supplied no service tier list.
    AnthropicFast,
}

#[derive(Clone)]
pub struct Tier {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

fn name(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| s.len() <= 1024 && !s.trim().is_empty() && !s.contains(char::is_control))
}

pub(super) fn advertised(entry: &Value) -> Result<Option<Vec<Tier>>> {
    let Some(value) = entry.get("serviceTiers").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Ok(Some(Vec::new()));
    };
    if items.len() > 128 {
        return Err(invalid());
    }
    let mut seen = BTreeSet::from([STANDARD]);
    let mut choices = Vec::new();
    for item in items {
        if let Some(id) = name(&item["id"])
            && seen.insert(id)
        {
            choices.push(Tier {
                id: id.into(),
                label: name(&item["name"]).unwrap_or(id).into(),
                description: name(&item["description"]).map(str::to_owned),
            });
        }
    }
    Ok(Some(choices))
}

impl Model {
    #[must_use]
    pub fn tiers(&self, preset: Preset) -> Vec<Tier> {
        let mut options = match &self.service_tiers {
            Some(choices) => choices.clone(),
            None if preset == Preset::AnthropicFast
                && self.api == "anthropic-messages"
                && matches!(
                    self.key.id.as_str(),
                    "claude-fable-5-2" | "claude-mythos-5-2" | "claude-opus-5-5"
                ) =>
            {
                vec![Tier {
                    id: "fast".into(),
                    label: "Fast".into(),
                    description: None,
                }]
            }
            None => Vec::new(),
        };
        if !options.is_empty() {
            options.insert(
                0,
                Tier {
                    id: STANDARD.into(),
                    label: "Standard".into(),
                    description: None,
                },
            );
        }
        options
    }

    /// A model-bound choice for a direct payload or a Pi request hook.
    /// Standard returns `None`, clearing the active override.
    ///
    /// # Errors
    /// Rejects a tier outside this model's options.
    pub fn tier(&self, preset: Preset, id: &str) -> Result<Option<Selection>> {
        if id == STANDARD {
            return Ok(None);
        }
        if !self.tiers(preset).iter().any(|t| t.id == id) {
            return Err(invalid());
        }
        if self.key.id.is_empty()
            || self.key.provider.is_empty()
            || self.api.is_empty()
            || id.trim().is_empty()
            || id.contains(char::is_control)
            || id.len() > 1024
        {
            return Err(invalid());
        }
        let field = if self.api == "anthropic-messages" && id == "fast" {
            "speed"
        } else {
            "service_tier"
        };
        Ok(Some(Selection {
            provider: self.key.provider.clone(),
            model: self.key.id.clone(),
            api: self.api.clone(),
            field,
            tier: id.into(),
        }))
    }
}

/// Only routing and tier identifiers are retained. No endpoint, payload,
/// prompt, credential or provider headers enter the selection.
#[derive(Serialize)]
pub struct Selection {
    provider: String,
    model: String,
    api: String,
    field: &'static str,
    tier: String,
}

impl Selection {
    /// The one field to merge when constructing the selected model's request.
    #[must_use]
    pub fn patch(&self) -> Value {
        json!({(self.field):self.tier})
    }
}

fn failed() -> crate::relay::Error {
    error("pi_tier", "Cannot prepare Pi service tier extension")
}

/// Keep this handle alive for the lifetime of one child. Update the rule
/// only at an idle boundary. Dropping it removes its private directory.
pub struct Extension {
    directory: TempDir,
    path: PathBuf,
}

impl Extension {
    /// # Errors
    /// Refuses relative roots and failed private file operations.
    pub fn new(root: &Path) -> Result<Self> {
        if !root.is_absolute() {
            return Err(failed());
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("pi-tier-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(root).map_err(|_| failed())?;
        let path = directory.path().join("tier.ts");
        let this = Self { directory, path };
        this.set(None)?;
        let file = serde_json::to_string(&this.selection_file()).map_err(|_| failed())?;
        let hook = include_str!("tiers/hook.mjs");
        let source = format!("const selectionFile = {file};\n{hook}");
        std::fs::write(&this.path, source).map_err(|_| failed())?;
        Ok(this)
    }

    fn selection_file(&self) -> PathBuf {
        self.directory.path().join("selection.json")
    }

    /// The generated extension for hosts that supervise the process directly.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Add only the extension path to a command before `Client::spawn`.
    pub fn attach(&self, command: &mut Command) {
        command.arg("--extension").arg(self.path());
    }

    /// Atomically select a tier for the next request, or clear with `None`.
    ///
    /// # Errors
    /// A failed update leaves the prior selection in effect.
    pub fn set(&self, choice: Option<&Selection>) -> Result<()> {
        let mut file = NamedTempFile::new_in(self.directory.path()).map_err(|_| failed())?;
        serde_json::to_writer(&mut file, &choice).map_err(|_| failed())?;
        file.flush().map_err(|_| failed())?;
        file.persist(self.selection_file()).map_err(|_| failed())?;
        Ok(())
    }
}
