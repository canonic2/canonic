use super::{Result, Value, invalid, text};
use serde::Deserialize;
use std::collections::BTreeMap;

/// A private account snapshot. No account plus a provider that does not
/// require `OpenAI` authentication is distinct from missing credentials.
pub struct Account {
    raw: Value,
    requires_openai_auth: bool,
}

impl Account {
    pub(super) fn parse(raw: Value) -> Result<Self> {
        let account = raw.get("account").ok_or_else(invalid)?;
        if !account.is_null() {
            text(&account["type"])?;
        }
        let requires_openai_auth = raw["requiresOpenaiAuth"].as_bool().ok_or_else(invalid)?;
        Ok(Self {
            raw,
            requires_openai_auth,
        })
    }

    #[must_use]
    pub fn requires_openai_auth(&self) -> bool {
        self.requires_openai_auth
    }

    /// The provider's open account discriminator, if signed in.
    #[must_use]
    pub fn kind(&self) -> Option<&str> {
        self.raw["account"]["type"].as_str()
    }

    #[must_use]
    pub fn plan(&self) -> Option<&str> {
        self.raw["account"]["planType"].as_str()
    }

    /// Complete result, including any identity fields and provider extensions.
    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub used_percent: f64,
    pub window_duration_mins: Option<u64>,
    /// Provider timestamp in Unix seconds.
    pub resets_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub limit_id: Option<String>,
    pub primary: Option<Window>,
    pub secondary: Option<Window>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    rate_limits: Bucket,
    rate_limits_by_limit_id: Option<BTreeMap<String, Bucket>>,
    ordinary_usage_allowed: Option<bool>,
}

/// A read result or a partial notification. No access, spending or reset
/// decision is inferred from observed percentages.
pub struct Limits {
    raw: Value,
    snapshot: Snapshot,
}

impl Limits {
    pub(super) fn parse(raw: Value) -> Result<Self> {
        if !raw["rateLimits"].is_object()
            || raw["rateLimitsByLimitId"]
                .as_object()
                .is_some_and(|buckets| buckets.values().any(|b| !b.is_object()))
        {
            return Err(invalid());
        }
        let snapshot = Snapshot::deserialize(&raw).map_err(|_| invalid())?;
        Ok(Self { raw, snapshot })
    }

    /// The legacy single-bucket view, or the bucket changed by this event.
    #[must_use]
    pub fn current(&self) -> &Bucket {
        &self.snapshot.rate_limits
    }

    /// Absent on single-bucket updates. Do not clear other cached buckets.
    #[must_use]
    pub fn buckets(&self) -> Option<&BTreeMap<String, Bucket>> {
        self.snapshot.rate_limits_by_limit_id.as_ref()
    }

    /// The backend's explicit decision, when supplied.
    #[must_use]
    pub fn ordinary_usage_allowed(&self) -> Option<bool> {
        self.snapshot.ordinary_usage_allowed
    }

    /// Includes credits, account association and provider-specific metadata.
    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }
}
