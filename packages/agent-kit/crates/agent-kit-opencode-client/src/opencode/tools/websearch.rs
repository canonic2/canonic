//! Web search admission and failover. Use one pool per workspace and
//! server identity. The caller supplies the currently connected providers,
//! classified failures and a monotonic clock. No credentials are discovered.
use crate::opencode::{approval::Check, definitions::Resource};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

/// Classify only explicit provider replies as retryable. Keep raw errors,
/// request headers and query text out of diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Failure {
    #[error("invalid search request or result")]
    Invalid,
    #[error("search requires provider selection")]
    Selection,
    #[error("no search provider available")]
    Unavailable,
    #[error("search not authorized")]
    Denied,
    #[error("search cancelled")]
    Cancelled,
    #[error("search delivery uncertain")]
    Uncertain,
    #[error("search rate limit reached")]
    RateLimit(Option<Duration>),
    #[error("search quota exhausted")]
    Quota,
    #[error("search provider reported an error")]
    Service,
}

impl Failure {
    fn cooldown(self) -> Option<Duration> {
        match self {
            Self::RateLimit(retry) => Some(retry.unwrap_or(Duration::from_secs(60))),
            Self::Quota | Self::Service => Some(Duration::from_mins(15)),
            _ => None,
        }
    }
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains('\0')
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode<'a> {
    Disabled,
    Select,
    Fixed(&'a str),
    Random,
}

impl<'a> Mode<'a> {
    /// Read the optional websearch setting. Unconfigured clients select
    /// a provider explicitly. Never enable random billing implicitly.
    ///
    /// # Errors
    /// Refuses invalid or ambiguous selections.
    pub fn from_config(settings: &'a Value) -> Result<Self, Failure> {
        match settings
            .as_object()
            .ok_or(Failure::Invalid)?
            .get("websearch")
        {
            None => Ok(Self::Select),
            Some(Value::Bool(false)) => Ok(Self::Disabled),
            Some(item) => match item["provider"].as_str() {
                Some("random") => Ok(Self::Random),
                Some(id) if valid(id) => Ok(Self::Fixed(id)),
                _ => Err(Failure::Invalid),
            },
        }
    }
}

pub struct Query(String);

impl Query {
    #[must_use]
    pub fn schema() -> Value {
        json!({"type":"object","required":["query"],"additionalProperties":false,
            "properties":{"query":{"type":"string","minLength":1}}})
    }

    /// # Errors
    /// Rejects a blank query or attempts to choose providers through model input.
    pub fn parse(input: &Value) -> Result<Self, Failure> {
        let fields = input
            .as_object()
            .filter(|o| o.len() == 1)
            .ok_or(Failure::Invalid)?;
        let text = fields
            .get("query")
            .and_then(Value::as_str)
            .filter(|s| valid(s))
            .ok_or(Failure::Invalid)?;
        Ok(Self(text.into()))
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn check(&self) -> Check<'_> {
        Check {
            action: "websearch",
            resource: Resource::Literal(self.text()),
            remember: Some("*"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub session: &'a str,
    pub query: &'a Query,
    pub mode: Mode<'a>,
}

/// An attempt is authorized separately even after a rate limit or outage.
#[derive(Clone, Copy)]
pub struct Attempt<'a> {
    pub session: &'a str,
    pub query: &'a Query,
    pub provider: &'a str,
}

/// Memory shared by the sessions of one workspace. Drop at server stop.
#[derive(Default)]
pub struct Pool {
    sticky: BTreeMap<String, String>,
    cooldowns: BTreeMap<String, Instant>,
}

pub(crate) fn results(data: &Value, provider: &str) -> Result<(), Failure> {
    if data["providerID"] != provider {
        return Err(Failure::Invalid);
    }
    let items = data["results"].as_array().ok_or(Failure::Invalid)?;
    for item in items {
        if !item["url"].as_str().is_some_and(valid)
            || !item["time"].is_object()
            || item["time"]
                .get("published")
                .is_some_and(|value| !value.is_number())
            || ["title", "content"]
                .iter()
                .any(|key| item.get(*key).is_some_and(|v| !v.is_string()))
        {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

impl Pool {
    /// Forget a moved or retired session. Keep workspace cooldowns.
    pub fn forget(&mut self, session: &str) {
        self.sticky.remove(session);
    }

    #[must_use]
    pub fn retry_at(&self, provider: &str) -> Option<Instant> {
        self.cooldowns.get(provider).copied()
    }

    /// Use the connected and policy-visible provider IDs only. Supply an
    /// unbiased chooser for random selection. Call each provider at most
    /// once, checking the query and the actual recipient before disclosure.
    /// Results retain citation metadata. Never follow a result URL implicitly.
    ///
    /// # Errors
    /// Returns the final provider failure, or stops immediately on denial,
    /// cancellation, an invalid response or uncertain delivery.
    pub fn run(
        &mut self,
        call: Call<'_>,
        providers: &[&str],
        mut choose: impl FnMut(usize) -> Result<usize, Failure>,
        mut now: impl FnMut() -> Instant,
        mut approve: impl FnMut(Attempt<'_>) -> bool,
        mut send: impl FnMut(Attempt<'_>) -> Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        if !valid(call.session) {
            return Err(Failure::Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut options = Vec::new();
        let start = now();
        self.cooldowns.retain(|_, until| *until > start);
        for &id in providers {
            if !valid(id) || !seen.insert(id) {
                return Err(Failure::Invalid);
            }
            match call.mode {
                Mode::Fixed(provider) if id == provider => options.push(id),
                Mode::Random if !self.cooldowns.contains_key(id) => options.push(id),
                _ => {}
            }
        }
        match call.mode {
            Mode::Disabled => return Err(Failure::Denied),
            Mode::Select => return Err(Failure::Selection),
            _ => {}
        }
        let random = matches!(call.mode, Mode::Random);
        let mut last = Failure::Unavailable;
        while !options.is_empty() {
            let index = if options.len() == 1 {
                0
            } else if let Some(index) = self
                .sticky
                .get(call.session)
                .and_then(|saved| options.iter().position(|&id| id == saved.as_str()))
            {
                index
            } else {
                choose(options.len())?
            };
            if index >= options.len() {
                return Err(Failure::Invalid);
            }
            let provider = options.remove(index);
            let attempt = Attempt {
                query: call.query,
                session: call.session,
                provider,
            };
            if !approve(attempt) {
                return Err(Failure::Denied);
            }
            match send(attempt) {
                Ok(value) => {
                    results(&value, provider)?;
                    if random {
                        self.sticky.insert(call.session.into(), provider.into());
                    }
                    return Ok(value);
                }
                Err(failure) => {
                    let Some(delay) = failure.cooldown().filter(|_| random) else {
                        return Err(failure);
                    };
                    let until = now().checked_add(delay).ok_or(Failure::Invalid)?;
                    self.cooldowns.insert(provider.into(), until);
                    self.forget(call.session);
                    last = failure;
                }
            }
        }
        Err(last)
    }
}
