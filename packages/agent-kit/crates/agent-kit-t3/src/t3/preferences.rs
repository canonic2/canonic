//! Project provider preferences from one authorized T3 environment.
//! Host applications own settings writes, credentials and routing policy.
#[cfg(feature = "sessions")]
use crate::sessions::inference::generation::{Choice, Runner};
use crate::{
    relay::{self, Result, error},
    usage::quota::access::Access,
};
use serde_json::{Value, json};

fn invalid() -> relay::Error {
    error(
        "t3_preferences",
        "Invalid or ambiguous provider preferences",
    )
}

fn id(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.chars().any(char::is_control))
        .ok_or_else(invalid)
}

fn flag(value: &Value, key: &str) -> Result<bool> {
    value
        .get(key)
        .map_or(Ok(false), |v| v.as_bool().ok_or_else(invalid))
}

/// The saved answer for one provider instance, independent of agent login.
///
/// # Errors
/// Refuses malformed records and unknown consent values.
pub fn usage_access(instance: &Value) -> Result<Access> {
    match instance.as_object().ok_or_else(invalid)?.get("usageAccess") {
        None => Ok(Access::Unanswered),
        Some(value) => match value.as_str() {
            Some("allowed") => Ok(Access::Allowed),
            Some("denied") => Ok(Access::Denied),
            _ => Err(invalid()),
        },
    }
}

/// Produce the access fields of a fresh usage snapshot. A denied or unknown
/// decision suppresses all prior readings, including private probe messages.
#[must_use]
pub fn usage_limits(access: Access, current: impl FnOnce() -> Value) -> Value {
    match access {
        Access::Unanswered => json!({"needsUsageAccess":true,"windows":[]}),
        Access::Denied => json!({"usageAccessDenied":true,"windows":[]}),
        Access::Allowed => {
            let mut current = current();
            if let Some(map) = current.as_object_mut() {
                map.remove("usageAccessDenied");
                map.remove("needsUsageAccess");
            }
            current
        }
    }
}

/// The host chooses the localized text. No server error message is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    RequestAccess,
    Unsupported,
    ProbeFailed,
    NoWindows,
}

/// Inspect one provider's optional `usageLimits` after host visibility checks.
/// Set `signed_out` for a known unauthenticated account. An external usage
/// link can explain unsupported limits to an authenticated user.
///
/// # Errors
/// Refuses malformed access flags, reasons or window lists.
pub fn notice(limits: &Value, signed_out: bool) -> Result<Option<Notice>> {
    if limits.is_null() || flag(limits, "usageAccessDenied")? {
        return Ok(None);
    }
    if flag(limits, "needsUsageAccess")? {
        return Ok(Some(Notice::RequestAccess));
    }
    if let Some(reason) = limits.get("unavailable") {
        match reason["reason"].as_str() {
            Some("unsupported") => {
                let explained = reason["message"].as_str().is_some_and(|s| !s.is_empty());
                let external = !limits["externalUsage"].is_null();
                return Ok((explained && (signed_out || !external)).then_some(Notice::Unsupported));
            }
            Some("probeFailed") => return Ok(Some(Notice::ProbeFailed)),
            _ => return Err(invalid()),
        }
    }
    let windows = limits["windows"].as_array().ok_or_else(invalid)?;
    Ok(windows.is_empty().then_some(Notice::NoWindows))
}

/// Keep configured generators distinct from coding agents, even when an
/// endpoint is disabled or no longer eligible for new work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Agent,
    Generator { enabled: bool },
}

/// A saved selection. A runtime fallback never changes this record.
pub struct TextGeneration<'a> {
    instance: &'a str,
    model: &'a str,
    source: Source,
}

impl<'a> TextGeneration<'a> {
    /// Read a settings snapshot, including its configured `textGenerators`.
    /// An omitted selection means that the host owns the default.
    ///
    /// # Errors
    /// Rejects malformed selections and malformed generator records.
    pub fn read(settings: &'a Value) -> Result<Option<Self>> {
        let settings = settings.as_object().ok_or_else(invalid)?;
        let Some(selection) = settings.get("textGenerationModelSelection") else {
            return Ok(None);
        };
        let instance = id(&selection["instanceId"])?;
        let model = id(&selection["model"])?;
        let generator = match settings.get("textGenerators") {
            None => None,
            Some(map) => map.as_object().ok_or_else(invalid)?.get(instance),
        };
        let source = if let Some(record) = generator {
            let record = record.as_object().ok_or_else(invalid)?;
            Source::Generator {
                enabled: record
                    .get("enabled")
                    .map_or(Ok(true), |v| v.as_bool().ok_or_else(invalid))?,
            }
        } else {
            Source::Agent
        };
        Ok(Some(Self {
            instance,
            model,
            source,
        }))
    }

    #[must_use]
    pub fn instance(&self) -> &str {
        self.instance
    }

    #[must_use]
    pub fn model(&self) -> &str {
        self.model
    }

    #[must_use]
    pub fn source(&self) -> Source {
        self.source
    }

    /// Whether to reset the saved field on a permitted transition from an
    /// enabled agent to a disabled one. The caller supplies the new default
    /// and rechecks the settings revision before saving either change.
    #[must_use]
    pub fn reset_on_disable(&self, agent: &str, was_enabled: bool, can_edit: bool) -> bool {
        can_edit && was_enabled && self.source == Source::Agent && self.instance == agent
    }

    /// Match the saved selection against the host's approved choices for
    /// this environment. The host supplies options, checks managed policy
    /// and decides if any fallback is allowed.
    ///
    /// # Errors
    /// Rejects ambiguous routes to the same instance and model.
    #[cfg(feature = "sessions")]
    pub fn choice<'b>(&self, choices: &[Choice<'b>]) -> Result<Option<Choice<'b>>> {
        let mut found = choices.iter().copied().filter(|choice| {
            self.instance == choice.instance
                && self.model == choice.model
                && matches!(
                    (self.source, choice.runner),
                    (Source::Agent, Runner::Agent | Runner::ReadOnlyAgent)
                        | (Source::Generator { enabled: true }, Runner::Api(_))
                )
        });
        let selected = found.next();
        if found.next().is_some() {
            return Err(invalid());
        }
        Ok(selected)
    }
}
