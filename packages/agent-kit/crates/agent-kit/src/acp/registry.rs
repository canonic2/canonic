//! Resolve an explicitly trusted ACP v1 registry snapshot. Names, arguments,
//! environment and packages still require application review. Never run a
//! registry command as shell text.
use super::{invalid, protocol, unsupported};
use crate::relay::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct Registry<'a> {
    agents: BTreeMap<&'a str, &'a Value>,
}

/// A selected distribution from the pinned registry. The command is relative
/// to its extracted directory. It is never resolved against PATH.
pub struct Binary<'a> {
    pub archive: &'a str,
    pub command: &'a str,
    pub definition: &'a Value,
    digest: &'a str,
}

impl<'a> Registry<'a> {
    /// # Errors
    /// Rejects unsupported versions, malformed metadata and duplicate IDs.
    pub fn discover(document: &'a Value) -> Result<Self> {
        if document["version"] != "1.0.0" {
            return Err(unsupported());
        }
        let mut agents = BTreeMap::new();
        for agent in document["agents"].as_array().ok_or_else(invalid)? {
            let key = protocol::id(agent["id"].as_str().ok_or_else(invalid)?)?;
            protocol::id(agent["version"].as_str().ok_or_else(invalid)?)?;
            if !agent["distribution"].is_object() || agents.insert(key, agent).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self { agents })
    }

    /// Full metadata for discovery, license review and host update policies.
    pub fn agents(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.agents.iter().map(|(&name, &agent)| (name, agent))
    }

    /// # Errors
    /// Refuses missing agents and unadvertised or malformed package distributions.
    pub fn package(&self, agent: &str, manager: &str) -> Result<&'a Value> {
        let selected = self.agents.get(agent).copied().ok_or_else(unsupported)?;
        let dist = &selected["distribution"][manager];
        if !matches!(manager, "npx" | "uvx") {
            return Err(unsupported());
        }
        let package = protocol::id(dist["package"].as_str().ok_or_else(unsupported)?)?;
        if package.starts_with('-') || package.contains(char::is_whitespace) {
            return Err(invalid());
        }
        validate(dist)?;
        Ok(dist)
    }

    /// Select an exact registry platform. No emulation or package fallback.
    ///
    /// # Errors
    /// Refuses missing digests, non-HTTPS archives and ambiguous command paths.
    pub fn binary(&self, agent: &str, platform: &str) -> Result<Binary<'a>> {
        let selected = self.agents.get(agent).copied().ok_or_else(unsupported)?;
        let definition = &selected["distribution"]["binary"][platform];
        let archive = definition["archive"].as_str().ok_or_else(unsupported)?;
        let command = definition["cmd"].as_str().ok_or_else(invalid)?;
        let command = command.strip_prefix("./").unwrap_or(command);
        let digest = definition["sha256"].as_str().ok_or_else(invalid)?;
        if digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !archive.starts_with("https://")
            || archive.contains(char::is_whitespace)
            || command.contains(['\\', ':'])
            || command.contains(char::is_control)
            || command
                .split('/')
                .any(|p| p.trim().is_empty() || p.ends_with([' ', '.']))
        {
            return Err(invalid());
        }
        validate(definition)?;
        Ok(Binary {
            archive,
            command,
            definition,
            digest,
        })
    }
}

fn validate(definition: &Value) -> Result<()> {
    if let Some(args) = definition.get("args") {
        for arg in args.as_array().ok_or_else(invalid)? {
            if arg.as_str().is_none_or(|v| v.contains('\0')) {
                return Err(invalid());
            }
        }
    }
    if let Some(env) = definition.get("env") {
        for (key, value) in env.as_object().ok_or_else(invalid)? {
            if key.is_empty()
                || key.contains(['=', '\0'])
                || value.as_str().is_none_or(|v| v.contains('\0'))
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

impl Binary<'_> {
    /// Verify the archive against the trusted snapshot before handing these
    /// same bytes to a host installer. The installer must enforce confinement
    /// and extraction limits, stage privately and activate atomically.
    ///
    /// # Errors
    /// On a digest mismatch the installer is never called.
    pub fn install<T>(
        &self,
        archive: &[u8],
        install: impl FnOnce(&[u8], &str) -> Result<T>,
    ) -> Result<T> {
        let actual = crate::storage::hex(&Sha256::digest(archive));
        if !self.digest.eq_ignore_ascii_case(&actual) {
            return Err(invalid());
        }
        install(archive, self.command)
    }
}
