//! Host-driven HTTPS callbacks for one authenticated event scope.
use super::{
    Arc, Duration, Instant, MAX_NUMBER, Replay, Result, Value, VecDeque, bounded, invalid, json,
    number,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;

mod client;
mod delivery;
mod signature;
pub use client::{Envelope, Failure, Lifetime, Receipt, Status, Subscribe};
pub use delivery::{Outcome, Report};
pub use signature::{Headers, Post, Secret};

/// Sample both clocks together. Use the same monotonic source as the log.
#[derive(Clone, Copy)]
pub struct Clock {
    pub now: Instant,
    pub unix_ms: u64,
}

fn timestamp(unix_ms: u64) -> Result<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ms) * 1_000_000)
        .map_err(|_| invalid())?
        .format(&Rfc3339)
        .map_err(|_| invalid())
}

/// The host chooses limits per principal and event scope. Each pending
/// delivery can retain up to one relay frame until accepted or abandoned.
#[derive(Clone, Copy)]
pub struct Settings {
    pub subscriptions: usize,
    pub pending: usize,
    pub max_ttl_ms: u64,
    pub attempts: u32,
    pub initial_delay_ms: u64,
    pub retry_window_ms: u64,
    pub rotation_ms: u64,
}

impl Settings {
    /// T3's one-hour cap with a configurable local retry policy.
    #[must_use]
    pub const fn t3(subscriptions: usize, pending: usize) -> Self {
        Self {
            subscriptions,
            pending,
            max_ttl_ms: 3_600_000,
            attempts: 5,
            initial_delay_ms: 1000,
            retry_window_ms: 600_000,
            rotation_ms: 60_000,
        }
    }
}

fn endpoint(raw: &str) -> Result<()> {
    if !raw.starts_with("https://")
        || raw.len() > 4096
        || raw.contains(['#', '\\'])
        || raw.bytes().any(|b| b.is_ascii_control() || b == b' ')
        || raw[8..]
            .split(['/', '?'])
            .next()
            .is_none_or(|authority| authority.is_empty() || authority.contains('@'))
    {
        return Err(invalid());
    }
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.host_str().is_none() || url.port() == Some(0) {
        return Err(invalid());
    }
    Ok(())
}

fn route(principal: &str, source: &Replay, url: &str) -> Result<String> {
    let mut key = json!([principal, url, source.name, source.arguments]);
    key.sort_all_objects();
    let bytes = serde_json::to_vec(&key).map_err(|_| invalid())?;
    Ok(format!(
        "sub_{}",
        crate::storage::hex(&Sha256::digest(bytes))
    ))
}

struct Lease {
    url: String,
    expires: Instant,
    secret: Secret,
    previous: Option<(Instant, Secret)>,
    cursor: String,
    pending: VecDeque<delivery::Pending>,
    failure: Option<(&'static str, String)>,
    delivered: Option<String>,
}

/// A private registry for one authenticated principal and one replay
/// source. Do not share it across access scopes. Drop on logout.
pub struct Subscriptions {
    principal: String,
    identity: Arc<()>,
    settings: Settings,
    leases: BTreeMap<String, Lease>,
    last: Option<Instant>,
}

impl Subscriptions {
    /// Bind an authenticated subject to an event definition and arguments.
    ///
    /// # Errors
    /// Rejects missing identity, unadvertised delivery or invalid limits.
    pub fn new(principal: &str, source: &Replay, settings: Settings) -> Result<Self> {
        if !source.webhook
            || principal.trim().is_empty()
            || principal.len() > 4096
            || settings.subscriptions == 0
            || settings.pending == 0
            || settings.attempts == 0
            || !(1..=MAX_NUMBER).contains(&settings.max_ttl_ms)
            || settings.initial_delay_ms == 0
            || settings.retry_window_ms == 0
        {
            return Err(invalid());
        }
        Ok(Self {
            principal: principal.into(),
            identity: Arc::clone(&source.identity),
            settings,
            leases: BTreeMap::new(),
            last: None,
        })
    }

    fn check(&self, source: &Replay, principal: &str) -> Result<()> {
        if principal != self.principal || !Arc::ptr_eq(&source.identity, &self.identity) {
            return Err(invalid());
        }
        Ok(())
    }

    /// Forget expired leases and pending messages. Drive this on a timer
    /// even when there are no events.
    ///
    /// # Errors
    /// Rejects a backward monotonic clock.
    pub fn expire(&mut self, now: Instant) -> Result<()> {
        if self.last.is_some_and(|last| last > now) {
            return Err(invalid());
        }
        self.last = Some(now);
        self.leases.retain(|_, lease| {
            if lease
                .previous
                .as_ref()
                .is_some_and(|(until, _)| *until <= now)
            {
                lease.previous = None;
            }
            lease.expires > now
        });
        Ok(())
    }

    /// Handle one authorized `events/subscribe`. Require prior consent for
    /// this exact callback, such as an application allowlist. Checking
    /// consent does not replace address checks before every HTTPS POST.
    ///
    /// # Errors
    /// Rejects another scope, invalid arguments, denied callbacks, invalid
    /// secrets or lifetimes, and subscriptions over the host's limit.
    pub fn subscribe(
        &mut self,
        source: &Replay,
        principal: &str,
        params: &Value,
        clock: Clock,
        consent: impl FnOnce(&str) -> bool,
    ) -> Result<Value> {
        self.check(source, principal)?;
        let start = source.start(params, clock.now)?;
        let delivery = &params["delivery"];
        let url = delivery["url"].as_str().ok_or_else(invalid)?;
        endpoint(url)?;
        if delivery["mode"] != "webhook" || params.get("id").is_some() {
            return Err(invalid());
        }
        let secret = Secret::read(delivery["secret"].as_str().ok_or_else(invalid)?)?;
        let limit = self.settings.max_ttl_ms;
        let ms = if params["ttlMs"].is_null() {
            limit
        } else {
            number(params, "ttlMs")?.ok_or_else(invalid)?.min(limit)
        };
        if ms == 0 || !consent(url) {
            return Err(invalid());
        }
        let expires = clock
            .now
            .checked_add(Duration::from_millis(ms))
            .ok_or_else(invalid)?;
        let refresh = timestamp(clock.unix_ms.checked_add(ms).ok_or_else(invalid)?)?;
        let id = route(principal, source, url)?;
        self.expire(clock.now)?;
        let mut gap = start.gap;
        if let Some(live) = self.leases.get_mut(&id) {
            // A refresh cannot skip outstanding work or roll back a live reader.
            gap = live.pending.is_empty() && source.locate(&live.cursor).is_none();
            if gap {
                live.cursor.clone_from(&source.floor);
            }
            live.expires = expires;
            if secret.expose() != live.secret.expose() {
                let old = std::mem::replace(&mut live.secret, secret);
                live.previous = clock
                    .now
                    .checked_add(Duration::from_millis(self.settings.rotation_ms.min(ms)))
                    .map(|until| (until, old));
            }
        } else {
            if self.leases.len() >= self.settings.subscriptions {
                return Err(invalid());
            }
            self.leases.insert(
                id.clone(),
                Lease {
                    url: url.into(),
                    expires,
                    secret,
                    previous: None,
                    cursor: start.cursor.into(),
                    pending: VecDeque::new(),
                    failure: None,
                    delivered: None,
                },
            );
        }
        let live = self.leases.get(&id).ok_or_else(invalid)?;
        let mut status = json!({"active":true,"lastError":null,"lastDeliveryAt":live.delivered});
        if let Some((category, at)) = &live.failure {
            status["lastError"] = json!(category);
            status["failedSince"] = json!(at);
        }
        Ok(
            json!({"resultType":"complete","id":id,"cursor":live.cursor,"refreshBefore":refresh,"truncated":gap,"deliveryStatus":status}),
        )
    }

    /// Stop a reviewed callback, including all retries, using the full
    /// subscription key. The public routing ID is never sufficient.
    ///
    /// # Errors
    /// Rejects unauthenticated, mismatched and malformed requests.
    pub fn unsubscribe(
        &mut self,
        source: &Replay,
        principal: &str,
        params: &Value,
    ) -> Result<Value> {
        self.check(source, principal)?;
        bounded(params)?;
        let url = params["delivery"]["url"].as_str().ok_or_else(invalid)?;
        endpoint(url)?;
        if params.get("id").is_some()
            || params["name"] != source.name
            || params.get("arguments").unwrap_or(&json!({})) != &source.arguments
        {
            return Err(invalid());
        }
        self.leases.remove(&route(principal, source, url)?);
        Ok(json!({}))
    }
}
