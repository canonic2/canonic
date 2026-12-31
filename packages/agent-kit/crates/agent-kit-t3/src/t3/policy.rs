//! Inspect a T3 Code server's managed-policy summary. This is a client-side
//! preflight on an authenticated response. The host and server still authorize
//! each operation, including updates on existing links.

pub mod acp;

use crate::relay::{self, Result, error};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::BTreeMap;

/// T3 permission modes in increasing order.
#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    Desktop,
    LocalBrowser,
    Remote,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    Connect,
    WebhookTasks,
    BrowserCookieImport,
    PreviewTunnel,
    WorktreeLayoutCommands,
    LinkedEnvironments,
    McpGateway,
    Telemetry,
}

fn invalid() -> relay::Error {
    error("t3_policy", "Invalid or unsupported T3 Code policy summary")
}

// Optional wire fields may be omitted. A null list or ceiling must never
// silently remove a restriction.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Providers {
    #[serde(deserialize_with = "present")]
    allowed_drivers: Option<Vec<String>>,
    locked_instance_fields: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Updates {
    mode: UpdateMode,
    #[serde(default, deserialize_with = "present")]
    allow_nightly: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum UpdateMode {
    Auto,
    Off,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Limits {
    #[serde(deserialize_with = "present")]
    max_runtime_mode: Option<Mode>,
    #[serde(deserialize_with = "present")]
    clients: Option<Vec<Client>>,
    providers: Providers,
    #[serde(deserialize_with = "present")]
    updates: Option<Updates>,
    #[serde(flatten)]
    flags: BTreeMap<Capability, bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wire {
    organization: String,
    #[serde(default, deserialize_with = "present")]
    support_url: Option<String>,
    locked_settings: Vec<String>,
    #[serde(default)]
    limits: Limits,
}

/// Private host metadata. Never follow a supplied support URL automatically.
pub struct Summary(Wire);

fn label(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.contains(char::is_control)
}

fn valid_path(path: &str) -> bool {
    path.split('.').all(label)
}

fn overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('.'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('.'))
}

impl Summary {
    /// Decode the effective client summary from the selected server.
    /// Driver identifiers are open. The host resolves instances to drivers.
    ///
    /// # Errors
    /// Rejects unknown limits, invalid modes, empty allowlists, malformed
    /// setting paths and server-only fields. An error is not an absent policy.
    pub fn read(value: &Value) -> Result<Self> {
        if !value.is_object()
            || value.get("limits").is_some_and(|v| !v.is_object())
            || ["providers", "updates"]
                .iter()
                .any(|&k| value["limits"].get(k).is_some_and(|v| !v.is_object()))
        {
            return Err(invalid());
        }
        let wire = Wire::deserialize(value).map_err(|_| invalid())?;
        let providers = &wire.limits.providers;
        if !label(&wire.organization)
            || wire.support_url.as_deref().is_some_and(|s| !label(s))
            || wire.locked_settings.iter().any(|s| !valid_path(s))
            || wire.limits.clients.as_ref().is_some_and(Vec::is_empty)
            || providers
                .allowed_drivers
                .as_ref()
                .is_some_and(|names| names.is_empty() || names.iter().any(|driver| !label(driver)))
            || providers
                .locked_instance_fields
                .iter()
                .any(|(driver, fields)| !label(driver) || fields.iter().any(|s| !valid_path(s)))
        {
            return Err(invalid());
        }
        Ok(Self(wire))
    }

    #[must_use]
    pub fn organization(&self) -> &str {
        &self.0.organization
    }

    #[must_use]
    pub fn support_url(&self) -> Option<&str> {
        self.0.support_url.as_deref()
    }

    #[must_use]
    pub fn permits_client(&self, client: Client) -> bool {
        self.0
            .limits
            .clients
            .as_ref()
            .is_none_or(|list| list.contains(&client))
    }

    /// A positive result removes no application-level restriction. In
    /// particular this never opts an application into telemetry.
    #[must_use]
    pub fn permits(&self, capability: Capability) -> bool {
        (capability != Capability::Connect || self.permits_client(Client::Remote))
            && self.0.limits.flags.get(&capability) != Some(&false)
    }

    #[must_use]
    pub fn permits_update(&self, nightly: bool) -> bool {
        self.0.limits.updates.as_ref().is_none_or(|updates| {
            matches!(updates.mode, UpdateMode::Auto)
                && (!nightly || updates.allow_nightly != Some(false))
        })
    }

    #[must_use]
    pub fn permits_driver(&self, driver: &str) -> bool {
        label(driver)
            && self
                .0
                .limits
                .providers
                .allowed_drivers
                .as_ref()
                .is_none_or(|list| list.iter().any(|value| value == driver))
    }

    /// A managed driver allowlist also excludes independent text generators.
    #[must_use]
    pub fn permits_text_generators(&self) -> bool {
        self.0.limits.providers.allowed_drivers.is_none()
    }

    #[must_use]
    pub fn ceiling(&self) -> Mode {
        self.0.limits.max_runtime_mode.unwrap_or(Mode::FullAccess)
    }

    #[must_use]
    pub fn permits_mode(&self, requested: Mode) -> bool {
        requested <= self.ceiling()
    }

    /// Suggest a supported mode for explicit review. Never widen the request
    /// or change an existing thread automatically.
    #[must_use]
    pub fn suggest(&self, requested: Mode, supported: &[Mode]) -> Option<Mode> {
        supported
            .iter()
            .copied()
            .filter(|&mode| mode <= requested && self.permits_mode(mode))
            .max()
    }

    /// Check a dot path in server settings, including replacement of an
    /// ancestor object or modification of any descendant.
    #[must_use]
    pub fn locked(&self, path: &str) -> bool {
        !valid_path(path) || self.0.locked_settings.iter().any(|p| overlaps(path, p))
    }

    /// Check one field relative to a provider instance, using both the
    /// instance's settings path and the server's per-driver locks. A field
    /// such as `environment` can cover all variables. Check driver admission
    /// separately before enabling or running the instance.
    #[must_use]
    pub fn instance_locked(&self, driver: &str, instance: &str, field: &str) -> bool {
        !label(driver)
            || !label(instance)
            || instance.contains('.')
            || !valid_path(field)
            || self.locked(&format!("providerInstances.{instance}.{field}"))
            || self
                .0
                .limits
                .providers
                .locked_instance_fields
                .get(driver)
                .is_some_and(|locks| locks.iter().any(|p| overlaps(field, p)))
    }
}
