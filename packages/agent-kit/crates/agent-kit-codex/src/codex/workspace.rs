//! Effective Codex settings, managed constraints and workspace skill discovery.
//! All paths refer to the app-server host. The caller owns trust and selection.
use crate::relay::{self, Result, error};
use serde_json::Value;

mod access;
mod skills;
pub use access::{Access, Approval, Requirements, Reviewer, Sandbox};
pub use skills::{Plugins, Skill, Skills};

fn invalid() -> relay::Error {
    error(
        "codex_workspace",
        "Invalid Codex workspace selection or record",
    )
}

pub(in crate::codex) fn label(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 16 * 1024 || value.contains('\0') {
        return Err(invalid());
    }
    Ok(())
}

/// Effective configuration and optional private layer metadata. A global
/// read remains separate from a read including project overrides.
pub struct Settings {
    cwd: Option<String>,
    raw: Value,
}

impl Settings {
    pub(in crate::codex) fn parse(cwd: Option<String>, raw: Value) -> Result<Self> {
        if !raw["config"].is_object()
            || !(raw["layers"].is_null() || raw["layers"].is_array())
            || raw
                .get("origins")
                .is_some_and(|origins| !origins.is_object())
        {
            return Err(invalid());
        }
        Ok(Self { cwd, raw })
    }

    #[must_use]
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    #[must_use]
    pub fn config(&self) -> &Value {
        &self.raw["config"]
    }
}

/// Host-selected foreground settings. Access persists across a continuation.
/// Skills and imported history apply to this turn only.
#[derive(Clone, Default)]
pub struct Controls {
    pub access: Access,
    cwd: Option<String>,
    skills: Vec<Value>,
    history: Option<super::history::Injection>,
}

impl Controls {
    /// Consume the approved history once when the provider binds the thread.
    pub fn take_history(&mut self) -> Option<super::history::Injection> {
        self.history.take()
    }

    #[must_use]
    pub fn new(access: Access) -> Self {
        Self {
            access,
            ..Self::default()
        }
    }

    /// Append an approved history batch after thread binding, before starting
    /// the turn. The host must authorize the destination account and thread.
    ///
    /// # Errors
    /// Rejects a second batch on this turn.
    pub fn with_history(mut self, batch: super::history::Injection) -> Result<Self> {
        if self.history.is_some() {
            return Err(invalid());
        }
        self.history = Some(batch);
        Ok(self)
    }

    /// Add one authorized skill from a fresh listing for the target checkout.
    /// Never infer authorization from visibility or an enabled flag.
    ///
    /// # Errors
    /// Rejects absent, disabled, repeated and cross-directory selections
    /// and more than 64 additional items or 128 KiB of encoded inputs.
    pub fn with_skill(mut self, listing: &Skills, index: usize) -> Result<Self> {
        if self.skills.len() >= 64 || self.cwd().is_some_and(|cwd| cwd != listing.cwd()) {
            return Err(invalid());
        }
        let item = listing.entries().get(index).ok_or_else(invalid)?.input()?;
        if self.skills.contains(&item) {
            return Err(invalid());
        }
        self.skills.push(item);
        if serde_json::to_vec(&self.skills)
            .map_err(|_| invalid())?
            .len()
            > 128 * 1024
        {
            return Err(invalid());
        }
        self.cwd.get_or_insert_with(|| listing.cwd().to_owned());
        Ok(self)
    }

    #[must_use]
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    #[must_use]
    pub fn inputs(&self) -> &[Value] {
        &self.skills
    }

    /// # Errors
    /// Rejects a checkout that differs from the configured working directory.
    pub fn check_checkout(&self, checkout: &std::path::Path) -> Result<()> {
        if self
            .cwd()
            .is_some_and(|cwd| std::path::Path::new(cwd) != checkout)
        {
            return Err(invalid());
        }
        Ok(())
    }
}
