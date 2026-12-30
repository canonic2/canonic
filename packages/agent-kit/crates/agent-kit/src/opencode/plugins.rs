//! Ordered plugin configuration, discovery and activation. No module is
//! installed, imported or run by inspecting a setting.
pub mod activation;
mod exports;
pub mod manager;
pub mod package;
pub mod watch;
use super::{
    config::Settings,
    definitions::Invalid,
    policy::{Source, Verdict},
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub origin: Source,
    pub package: &'a str,
    pub options: Option<&'a Value>,
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control)
}

fn prefix(pattern: &str) -> Option<&str> {
    pattern
        .strip_suffix(".*")
        .filter(|p| !p.is_empty() && !p.contains(['@', '/', ':', '*']))
}

impl<'a> Entry<'a> {
    /// # Errors
    /// Refuses malformed packages, controls with options and invalid options.
    pub fn parse(origin: Source, value: &'a Value) -> Result<Self, Invalid> {
        let (package, options) = if let Some(name) = value.as_str() {
            (name, None)
        } else {
            if value.as_object().is_none_or(|map| {
                map.keys()
                    .any(|k| !matches!(k.as_str(), "package" | "options"))
            }) {
                return Err(Invalid);
            }
            (
                value["package"].as_str().ok_or(Invalid)?,
                value.get("options"),
            )
        };
        let pattern = package.strip_prefix('-').unwrap_or(package);
        if !valid(pattern) || pattern.starts_with('-') || options.is_some_and(|v| !v.is_object()) {
            return Err(Invalid);
        }
        if (pattern == "*" || prefix(pattern).is_some() || package.starts_with('-'))
            && options.is_some()
        {
            return Err(Invalid);
        }
        Ok(Self {
            origin,
            package,
            options,
        })
    }

    /// An enabled bare name may be a known ID or a package request.
    /// Resolve it against approved inventory before doing any acquisition.
    #[must_use]
    pub fn control_only(self) -> bool {
        self.package.starts_with('-') || self.package == "*" || prefix(self.package).is_some()
    }

    fn applies(self, id: &str, configured: &str) -> Option<bool> {
        let enabled = !self.package.starts_with('-');
        let target = self.package.strip_prefix('-').unwrap_or(self.package);
        let matches = target == "*"
            || target == id
            || target == configured
            || prefix(target)
                .is_some_and(|prefix| id.strip_prefix(prefix).is_some_and(|s| s.starts_with('.')));
        matches.then_some(enabled)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Only for a built-in authenticated by the host.
    Builtin,
    Local,
    Remote,
}

pub struct Candidate<'a> {
    pub id: &'a str,
    pub configured: &'a str,
    /// Verified local path, package name or canonical remote source.
    pub resolved: &'a str,
    pub kind: Kind,
}

/// An effective ordered list for one configuration snapshot.
pub struct Plugins<'a> {
    settings: &'a Settings,
    entries: Vec<Entry<'a>>,
}

impl Settings {
    /// # Errors
    /// Refuses invalid entries before selection.
    pub fn plugins(&self) -> Result<Plugins<'_>, Invalid> {
        let entries = self
            .plugin_entries()
            .map(|(source, value)| Entry::parse(source, value))
            .collect::<Result<_, _>>()?;
        Ok(Plugins {
            settings: self,
            entries,
        })
    }
}

impl Plugins<'_> {
    #[must_use]
    pub fn entries(&self) -> &[Entry<'_>] {
        &self.entries
    }

    /// Apply controls to a verified identity. Administrative denials always
    /// win. The result confers no permission to install or execute anything.
    ///
    /// # Errors
    /// Refuses missing identity and invalid resolution.
    pub fn selected(&self, plugin: &Candidate<'_>, initial: bool) -> Result<bool, Invalid> {
        if ![plugin.id, plugin.configured, plugin.resolved]
            .into_iter()
            .all(valid)
        {
            return Err(Invalid);
        }
        if self
            .settings
            .policies()
            .plugin(
                plugin.configured,
                plugin.resolved,
                plugin.kind == Kind::Remote,
            )
            .is_some_and(|d| d.verdict == Verdict::Deny)
        {
            return Ok(false);
        }
        if plugin.kind == Kind::Builtin
            && matches!(
                plugin.id,
                "opencode.config.policy" | "opencode.provider.opencode"
            )
        {
            return Ok(true);
        }
        Ok(self
            .entries
            .iter()
            .rev()
            .find_map(|e| e.applies(plugin.id, plugin.configured))
            .unwrap_or(initial))
    }
}

/// Discover only direct script files and immediate package directories.
/// Pass the declaring configuration directory and its reviewed inventory.
/// The caller verifies links, ownership and the selected runtime.
#[must_use]
pub fn discovered(source: Source, config: &Path, path: &Path, directory: bool) -> bool {
    matches!(source, Source::Global | Source::Hidden(_) | Source::System)
        && super::config::root(config).is_ok()
        && path
            .parent()
            .is_some_and(|dir| watch::NAMES.iter().any(|name| dir == config.join(name)))
        && path.file_name().is_some()
        && (directory || matches!(path.extension().and_then(|s| s.to_str()), Some("js" | "ts")))
}

#[derive(Default, PartialEq, Eq)]
pub struct Parts {
    pub server: Option<PathBuf>,
    pub rpc: Option<PathBuf>,
}

impl Parts {
    /// A local directory without package exports. Pass only trusted regular
    /// files at the package root. Use `exported` for a package manifest.
    #[must_use]
    pub fn local(root: &Path, files: &BTreeSet<PathBuf>) -> Self {
        let pick = |name: &str| {
            ["ts", "tsx", "js"]
                .into_iter()
                .map(|ext| root.join(format!("{name}.{ext}")))
                .find(|p| files.contains(p))
        };
        Self {
            server: pick("server").or_else(|| pick("index")),
            rpc: pick("rpc"),
        }
    }
}
