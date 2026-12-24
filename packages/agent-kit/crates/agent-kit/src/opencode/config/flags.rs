//! Optional `OpenCode` feature flag resolution. Supply the channel and
//! overrides explicitly. These values do not grant permission to run tools.
use super::{Invalid, Value};
use std::collections::BTreeMap;

/// Flag keys from the 2.6.7 registry. Other experimental settings,
/// including video configuration, remain in the full settings document.
pub const NAMES: &[&str] = &[
    "artifacts",
    "bifrost",
    "browser_stream_tunnel",
    "codemode_agents",
    "codemode_repl",
    "codemode_shell_timeout",
    "compaction_jobs",
    "console_watches",
    "full_codemode",
    "home_memory",
    "litellm_gateways",
    "machines",
    "mcp_apps",
    "media_blob",
    "model_promotions",
    "model_speeds",
    "no_project",
    "opencode_api",
    "portkey",
    "project_overlay",
    "rich_media",
    "session_asset",
    "sidebar_multi_select",
    "sqlite_fts",
    "subagent_join",
    "todo",
];

/// Select the registry and precedence rules matching the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Release {
    #[default]
    V2_6_7,
    V2_7_0,
    /// Post-2.7.0 registry with model-driven tool changes.
    Development,
}

impl Release {
    /// Prepare the experimental fields of a global configuration update.
    /// Pass the result to the configuration update operation for this
    /// server. Re-read effective flags after saving. A higher-priority
    /// document or an environment setting can override the write.
    ///
    /// # Errors
    /// Rejects keys without a patch route in this release and values
    /// other than booleans or null (remove the explicit setting).
    pub fn experimental_patch(self, fields: &Value) -> Result<Value, Invalid> {
        for (name, value) in fields.as_object().ok_or(Invalid)? {
            if name != "mcp_apps" || !(value.is_boolean() || value.is_null()) {
                return Err(Invalid);
            }
        }
        Ok(serde_json::json!({"experimental": fields}))
    }

    #[must_use]
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Self::V2_6_7 => NAMES,
            Self::V2_7_0 => RECENT,
            Self::Development => &RECENT[..RECENT.len() - 1],
        }
    }
}

const RECENT: &[&str] = &[
    "artifacts",
    "bifrost",
    "browser_stream_tunnel",
    "codemode_agents",
    "codemode_repl",
    "console_watches",
    "full_codemode",
    "home_memory",
    "machines",
    "mcp_apps",
    "media_blob",
    "model_promotions",
    "model_speeds",
    "portkey",
    "project_overlay",
    "rich_media",
    "session_asset",
    "side_threads",
    "sidebar_multi_select",
    "sqlite_fts",
    "todo",
    "tool_updates",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Environment,
    Config,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flag {
    pub enabled: bool,
    pub origin: Origin,
}

/// Resolve admitted documents before merging. Version 2.6.7 uses the
/// last whole block. Version 2.7.0 takes the last value of each key.
#[derive(Default)]
pub struct Flags {
    release: Release,
    explicit: BTreeMap<&'static str, bool>,
    all: bool,
}

impl Flags {
    /// Whether the selected upstream profile permits updates on models
    /// that support them. The host still reviews the projection and
    /// selects the actual tool definitions and delivery mechanism.
    #[must_use]
    pub fn tool_updates(&self, channel: &str, overrides: &str) -> bool {
        match self.release {
            Release::V2_6_7 => false,
            Release::V2_7_0 => self.resolve(channel, overrides)["tool_updates"].enabled,
            Release::Development => true,
        }
    }

    /// Read an ordered, unwrapped `config.get` response. Only document
    /// entries carry experimental settings.
    ///
    /// # Errors
    /// Rejects malformed entries or non-boolean registered flags.
    pub fn from_entries(entries: &Value) -> Result<Self, Invalid> {
        Self::from_entries_for(Release::default(), entries)
    }

    pub(super) fn new(release: Release) -> Self {
        Self {
            release,
            ..Self::default()
        }
    }

    /// Read ordered configuration documents for a specific registry.
    ///
    /// # Errors
    /// Rejects malformed entries and non-boolean registered flags.
    pub fn from_entries_for(release: Release, entries: &Value) -> Result<Self, Invalid> {
        let mut flags = Self::new(release);
        for entry in entries.as_array().ok_or(Invalid)? {
            if entry["type"].as_str().ok_or(Invalid)? == "document" {
                flags.apply(&entry["info"])?;
            }
        }
        Ok(flags)
    }

    pub(super) fn apply(&mut self, document: &Value) -> Result<(), Invalid> {
        let Some(block) = document.as_object().ok_or(Invalid)?.get("experimental") else {
            return Ok(());
        };
        let fields = block.as_object().ok_or(Invalid)?;
        if let Some(value) = fields.get("all_flags") {
            self.all = value.as_bool().ok_or(Invalid)?;
        }
        if self.release == Release::V2_6_7 {
            self.explicit.clear();
        }
        for &name in self.release.names() {
            if let Some(value) = fields.get(name) {
                self.explicit.insert(name, value.as_bool().ok_or(Invalid)?);
            }
        }
        Ok(())
    }

    /// Resolve the registered flags for a selected release channel and
    /// caller-provided `OPENCODE_FLAGS` string. Use an empty string to
    /// omit overrides. Only the local and dev channels get developer defaults.
    #[must_use]
    pub fn resolve(&self, channel: &str, overrides: &str) -> BTreeMap<&'static str, Flag> {
        let development = matches!(channel, "local" | "dev");
        let mut env = BTreeMap::new();
        for entry in overrides
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let name = entry.strip_prefix('-');
            env.insert(name.unwrap_or(entry), name.is_none());
        }
        let mut flags = BTreeMap::new();
        for &name in self.release.names() {
            let eligible = !matches!(name, "todo" | "model_speeds");
            let environment = env
                .get(name)
                .copied()
                .or_else(|| (eligible && env.get("all") == Some(&true)).then_some(true));
            let configured = self
                .explicit
                .get(name)
                .copied()
                .or_else(|| (eligible && self.all).then_some(true));
            let (enabled, origin) = if name == "opencode_api" && !development {
                (false, Origin::Default)
            } else if let Some(value) = environment {
                (value, Origin::Environment)
            } else if let Some(value) = configured {
                (value, Origin::Config)
            } else {
                (development && eligible, Origin::Default)
            };
            flags.insert(name, Flag { enabled, origin });
        }
        flags
    }
}
