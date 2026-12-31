//! Shield's settings, held as keys of the configuration files: native
//! enforcement, each agent's default session mode, request history, project
//! registries, Shield review of Claude Code auto-mode Asks and which MCP
//! tools ask before they run. A key may
//! appear in the shared or the local layer; the local value wins, leaf by
//! leaf, except `registries`, which the local layer replaces whole so it can
//! also remove a shared registry. Keys earlier releases wrote
//! (`enforcement: paused` and `ask_fallback`) are read as their current
//! names; `protection` loads, is ignored and is reported by status.
use crate::policy::Error;
use canonic_registry_kit::registrations::Registrations;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

/// The most request history entries a project may keep.
pub const MAX_HISTORY_LIMIT: usize = 10_000;
/// History entries kept when no layer sets `history.limit`.
pub const DEFAULT_HISTORY_LIMIT: usize = 5000;
/// Default wall-clock timeout for one agent pre-evaluation turn.
pub const DEFAULT_REVIEWER_TIMEOUT_SECONDS: u64 = 30;
/// Maximum wall-clock timeout for one agent pre-evaluation turn.
pub const MAX_REVIEWER_TIMEOUT_SECONDS: u64 = 120;
/// Local coding agent CLIs supported for pre-evaluation reviews.
pub const REVIEWER_AGENTS: [&str; 3] = ["claude", "codex", "gemini"];

/// Configuration for the local coding agent CLI that pre-evaluates commands
/// matching `agent_review: true` rules. Stored in `~/.shield/reviewer.yml`
/// and optionally overridden in `.shield/config.local.yml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reviewer {
    /// Local coding agent CLI ID (`claude`, `codex` or `gemini`).
    pub agent: String,
    /// Optional model identifier passed to the reviewer CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional explicit absolute executable path; otherwise discovered on PATH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// Wall-clock timeout in seconds (1 to 120; default 30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

impl Reviewer {
    /// Effective timeout in seconds.
    #[must_use]
    pub fn timeout(&self) -> u64 {
        self.timeout_seconds
            .unwrap_or(DEFAULT_REVIEWER_TIMEOUT_SECONDS)
    }

    /// Validate agent ID, optional model, optional executable path and timeout.
    ///
    /// # Errors
    /// Refuses unsupported agents, malformed models, relative executables and
    /// timeouts outside 1 to [`MAX_REVIEWER_TIMEOUT_SECONDS`].
    pub fn validate(&self) -> Result<(), Error> {
        if !REVIEWER_AGENTS.contains(&self.agent.as_str()) {
            return Err(Error::Contract(
                "reviewer.agent must be one of: claude, codex, gemini",
            ));
        }
        if let Some(model) = &self.model {
            let valid = !model.is_empty()
                && model.len() <= 128
                && !model.starts_with('-')
                && model
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace());
            if !valid {
                return Err(Error::Contract(
                    "reviewer.model must be a nonempty ASCII model identifier without spaces or leading '-'",
                ));
            }
        }
        if let Some(executable) = &self.executable
            && (executable.is_empty()
                || executable.len() > 4096
                || executable.contains('\0')
                || executable.chars().any(char::is_control)
                || !std::path::Path::new(executable).is_absolute())
        {
            return Err(Error::Contract(
                "reviewer.executable must be an absolute path without control characters",
            ));
        }
        if let Some(timeout) = self.timeout_seconds
            && !(1..=MAX_REVIEWER_TIMEOUT_SECONDS).contains(&timeout)
        {
            return Err(Error::Contract(
                "reviewer.timeout_seconds must be from 1 to 120",
            ));
        }
        Ok(())
    }
}

/// Whether native hooks apply policy. Earlier releases wrote `paused` for
/// `disabled`; it is read as `disabled` and never written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Enforcement {
    #[default]
    Enabled,
    #[serde(alias = "paused")]
    Disabled,
}

impl From<bool> for Enforcement {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// The session mode an agent's sessions start in, for a host that cannot
/// prompt: its policy Asks are refused (`deny-asks`) or run (`allow-asks`).
/// These are the session modes of the same names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DefaultMode {
    #[default]
    DenyAsks,
    AllowAsks,
}

impl DefaultMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DenyAsks => "deny-asks",
            Self::AllowAsks => "allow-asks",
        }
    }
}

/// The `ask_fallback` values earlier releases wrote, read as default modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fallback {
    Block,
    Allow,
}

impl From<Fallback> for DefaultMode {
    fn from(fallback: Fallback) -> Self {
        match fallback {
            Fallback::Block => Self::DenyAsks,
            Fallback::Allow => Self::AllowAsks,
        }
    }
}

/// Agents whose hook asks the user itself. Earlier releases read
/// `ask_fallback.claude: block`; session modes replace it, so the key is
/// ignored when read and reported by status.
const RETIRED_FALLBACKS: [&str; 1] = ["claude"];

/// Whether an `ask_fallback` key for `agent` is dropped rather than read as
/// its default mode.
#[must_use]
pub fn retired_fallback(agent: &str) -> bool {
    RETIRED_FALLBACKS.contains(&agent)
}

/// Reads a map of default modes that earlier records may hold as
/// `ask_fallback` values.
///
/// # Errors
/// Returns the deserializer's error for an invalid legacy mode map.
pub fn legacy_modes<'de, D>(deserializer: D) -> Result<BTreeMap<String, DefaultMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Mode(DefaultMode),
        Fallback(Fallback),
    }
    Ok(BTreeMap::<String, Either>::deserialize(deserializer)?
        .into_iter()
        .map(|(agent, value)| {
            let mode = match value {
                Either::Mode(mode) => mode,
                Either::Fallback(fallback) => fallback.into(),
            };
            (agent, mode)
        })
        .collect())
}

/// The `protection` key earlier releases wrote to open agent settings files.
/// `access_paths` decides those files now, so the key loads with any value,
/// is ignored and is never written.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct RetiredProtection(Value);

/// Whether one of Shield's MCP tools asks the user before it runs. Tools
/// whose own confirmation is Shield's approval always ask; MCP serve refuses
/// a setting that names one with `allow`, or names no tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approval {
    Ask,
    Allow,
}

/// The most tools `approvals` may name in a layer.
const MAX_APPROVALS: usize = 256;

/// Request history, each choice optional in a layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// The settings one file holds, or the merge of both layers. Absent keys take
/// their defaults. Reading a whole configuration document into a layer
/// ignores its other keys; the configuration reader refuses unknown ones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement: Option<Enforcement>,
    #[serde(default, skip_serializing)]
    pub protection: Option<RetiredProtection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_mode: BTreeMap<String, DefaultMode>,
    /// `ask_fallback`, as earlier releases wrote it. Read as `default_mode`
    /// where the layer does not name the agent there; Shield never writes it,
    /// and removes an agent's key when it writes that agent's default mode.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ask_fallback: BTreeMap<String, Fallback>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<History>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registries: Option<Registrations>,
    /// Whether Shield, rather than Claude Code's auto mode, decides policy
    /// Asks in Claude Code auto mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_auto_mode_review: Option<bool>,
    /// MCP tools set to ask before they run, or to run without asking.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approvals: BTreeMap<String, Approval>,
    /// Local-only override for the reviewer agent CLI used by `agent_review` rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<Reviewer>,
}

/// Every setting with its value in effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Values {
    pub enforcement: Enforcement,
    /// Whether a file still names the retired `protection` key, for status.
    pub retired_protection: bool,
    pub default_mode: BTreeMap<String, DefaultMode>,
    /// `ask_fallback` keys the files still name, for status to report: those
    /// read as `default_mode`, and the retired ones that are ignored.
    pub renamed_fallbacks: Vec<String>,
    pub retired_fallbacks: Vec<String>,
    pub history_enabled: bool,
    pub history_limit: usize,
    pub registries: Registrations,
    /// Refuse Claude Code auto-mode Asks and offer Shield's approval; off by
    /// default, so auto mode decides them.
    pub claude_auto_mode_review: bool,
    /// MCP tool approvals both layers set, the local one winning per tool.
    pub approvals: BTreeMap<String, Approval>,
    /// Local-layer reviewer agent override, when set in `config.local.yml`.
    pub reviewer: Option<Reviewer>,
}

impl Default for Values {
    fn default() -> Self {
        Layer::default().values()
    }
}

impl Values {
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enforcement == Enforcement::Enabled
    }
    /// An agent's default mode; absent means `deny-asks`.
    #[must_use]
    pub fn default_mode(&self, agent: &str) -> DefaultMode {
        self.default_mode.get(agent).copied().unwrap_or_default()
    }
}

/// Agent IDs a settings map may name.
fn agent_ids_valid<V>(map: &BTreeMap<String, V>) -> bool {
    map.len() <= 64
        && map.keys().all(|agent| {
            !agent.is_empty()
                && agent.len() <= 64
                && agent
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl Layer {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Refuse values no layer may hold.
    ///
    /// # Errors
    /// Refuses a history limit outside 1 to [`MAX_HISTORY_LIMIT`], default
    /// mode agent IDs that are not short identifiers, and more registries
    /// than one scope holds.
    pub fn validate(&self) -> Result<(), Error> {
        if self
            .history
            .and_then(|history| history.limit)
            .is_some_and(|limit| !(1..=MAX_HISTORY_LIMIT).contains(&limit))
        {
            return Err(Error::Contract("history.limit must be from 1 to 10000"));
        }
        if !agent_ids_valid(&self.default_mode) || !agent_ids_valid(&self.ask_fallback) {
            return Err(Error::Contract(
                "default_mode and ask_fallback keys must be agent IDs such as codex",
            ));
        }
        if self.registries.as_ref().is_some_and(|registries| {
            registries.sources.len() > canonic_registry_kit::registrations::MAX_REGISTRATIONS
        }) {
            return Err(Error::Limit);
        }
        if self.approvals.len() > MAX_APPROVALS
            || !self.approvals.keys().all(|tool| {
                (1..=128).contains(&tool.len())
                    && tool
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
        {
            return Err(Error::Contract(
                "approvals keys must be Shield MCP tool names such as policy_show",
            ));
        }
        if let Some(reviewer) = &self.reviewer {
            reviewer.validate()?;
        }
        Ok(())
    }

    /// This layer with `local` applied over it.
    #[must_use]
    pub fn under(&self, local: &Self) -> Self {
        let history = match (self.history, local.history) {
            (Some(shared), Some(local)) => Some(History {
                enabled: local.enabled.or(shared.enabled),
                limit: local.limit.or(shared.limit),
            }),
            (shared, local) => local.or(shared),
        };
        // Each layer's earlier `ask_fallback` keys count as its own default
        // modes, so a local key of either name wins over the shared layer.
        let mut default_mode = BTreeMap::new();
        self.extend_modes(&mut default_mode);
        local.extend_modes(&mut default_mode);
        // Kept only so status can name the earlier keys still written.
        let mut ask_fallback = self.ask_fallback.clone();
        ask_fallback.extend(local.ask_fallback.clone());
        let mut approvals = self.approvals.clone();
        approvals.extend(local.approvals.clone());
        Self {
            approvals,
            enforcement: local.enforcement.or(self.enforcement),
            protection: local.protection.clone().or_else(|| self.protection.clone()),
            default_mode,
            ask_fallback,
            history,
            registries: local.registries.clone().or_else(|| self.registries.clone()),
            claude_auto_mode_review: local
                .claude_auto_mode_review
                .or(self.claude_auto_mode_review),
            reviewer: local.reviewer.clone().or_else(|| self.reviewer.clone()),
        }
    }

    /// Apply this layer's legacy keys first so its current keys win.
    fn extend_modes(&self, modes: &mut BTreeMap<String, DefaultMode>) {
        modes.extend(
            self.ask_fallback
                .iter()
                .filter(|(agent, _)| !retired_fallback(agent))
                .map(|(agent, fallback)| (agent.clone(), DefaultMode::from(*fallback))),
        );
        modes.extend(
            self.default_mode
                .iter()
                .map(|(agent, mode)| (agent.clone(), *mode)),
        );
    }

    /// The value of every setting, with defaults for those absent.
    #[must_use]
    pub fn values(&self) -> Values {
        let history = self.history.unwrap_or_default();
        let mut default_mode = BTreeMap::new();
        self.extend_modes(&mut default_mode);
        let (retired_fallbacks, renamed_fallbacks) = self
            .ask_fallback
            .keys()
            .cloned()
            .partition(|agent| retired_fallback(agent));
        Values {
            enforcement: self.enforcement.unwrap_or_default(),
            retired_protection: self.protection.is_some(),
            default_mode,
            renamed_fallbacks,
            retired_fallbacks,
            history_enabled: history.enabled.unwrap_or(true),
            history_limit: history.limit.unwrap_or(DEFAULT_HISTORY_LIMIT),
            registries: self.registries.clone().unwrap_or_default(),
            claude_auto_mode_review: self.claude_auto_mode_review.unwrap_or(false),
            approvals: self.approvals.clone(),
            reviewer: self.reviewer.clone(),
        }
    }

    /// The keys a local layer must set so that, over `self`, the settings in
    /// effect become `target`. Default modes `target` names are written unless
    /// `self` names the same one, so a confirmed `deny-asks` stays confirmed;
    /// those it does not name are left as they are.
    #[must_use]
    pub fn changes_to(&self, target: &Values) -> Self {
        let current = self.values();
        let mut changes = Self::default();
        if current.enforcement != target.enforcement {
            changes.enforcement = Some(target.enforcement);
        }
        for (agent, mode) in &target.default_mode {
            if current.default_mode.get(agent) != Some(mode) {
                changes.default_mode.insert(agent.clone(), *mode);
            }
        }
        let mut history = History::default();
        if current.history_enabled != target.history_enabled {
            history.enabled = Some(target.history_enabled);
        }
        if current.history_limit != target.history_limit {
            history.limit = Some(target.history_limit);
        }
        if history != History::default() {
            changes.history = Some(history);
        }
        if current.registries != target.registries {
            changes.registries = Some(target.registries.clone());
        }
        if current.claude_auto_mode_review != target.claude_auto_mode_review {
            changes.claude_auto_mode_review = Some(target.claude_auto_mode_review);
        }
        for (tool, approval) in &target.approvals {
            if current.approvals.get(tool) != Some(approval) {
                changes.approvals.insert(tool.clone(), *approval);
            }
        }
        if current.reviewer != target.reviewer {
            changes.reviewer.clone_from(&target.reviewer);
        }
        changes
    }
}

/// The keys of a configuration document that hold settings, including the
/// local layer's settings as the layer merge carries them.
pub const KEYS: [&str; 10] = [
    "approvals",
    "enforcement",
    "protection",
    "default_mode",
    "ask_fallback",
    "history",
    "registries",
    "claude_auto_mode_review",
    "reviewer",
    "local_settings",
];

/// The digest a merged configuration document contributes to the policy
/// revision: its bytes, or, when it holds settings, the document without
/// them. Settings are not policy, so changing one leaves the revision alone.
///
/// # Errors
/// Refuses text that is not a configuration document.
pub(crate) fn config_digest(merged: &str) -> Result<String, Error> {
    let mut document: Value = crate::policy::parse(merged)?;
    // Every key is removed; counting keeps the removal from short-circuiting.
    let removed = document.as_object_mut().is_some_and(|fields| {
        KEYS.iter()
            .filter(|key| fields.remove(**key).is_some())
            .count()
            > 0
    });
    Ok(if removed {
        crate::policy::fingerprint(document.to_string().as_bytes())
    } else {
        crate::policy::fingerprint(merged.as_bytes())
    })
}

/// Set `changes` into a configuration document, leaf by leaf, keeping its
/// other keys and the leaves `changes` does not name. Writing an agent's
/// default mode removes the agent's earlier `ask_fallback` key, and the key
/// itself once it names no agent.
pub fn set_into(document: &mut Map<String, Value>, changes: &Layer) {
    if let Some(Value::Object(earlier)) = document.get_mut("ask_fallback") {
        earlier.retain(|agent, _| !changes.default_mode.contains_key(agent));
        if earlier.is_empty() {
            document.remove("ask_fallback");
        }
    }
    let Value::Object(changes) = json!(changes) else {
        return;
    };
    for (key, value) in changes {
        match (document.get_mut(&key), value) {
            // `registries` and `reviewer` are replaced whole, like the layer merge.
            (Some(Value::Object(existing)), Value::Object(leaves))
                if key != "registries" && key != "reviewer" =>
            {
                existing.extend(leaves);
            }
            (_, value) => {
                document.insert(key, value);
            }
        }
    }
}
