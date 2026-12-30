//! One host-owned provider catalog for an exact workspace and directory.
//! The host drives requests, timers, cancellation and access checks.
use crate::{
    dispatch::Binding,
    relay::{Result, error},
};
use std::{
    num::NonZeroU8,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub struct Policy {
    pub lifetime: Duration,
    pub cooldown: Duration,
    pub attempts: NonZeroU8,
}

impl Policy {
    /// Optional timing for a T3 composer.
    pub const T3: Self = Self {
        lifetime: Duration::from_mins(5),
        cooldown: Duration::from_secs(10),
        attempts: NonZeroU8::new(3).expect("three attempts"),
    };
}

struct Target {
    binding: Binding,
    cwd: String,
}

/// Send this request only on the bound provider connection. A response
/// can update only the catalog that issued the request.
pub struct Scan {
    target: Arc<Target>,
    token: Arc<()>,
    fresh: bool,
}

impl Scan {
    #[must_use]
    pub fn binding(&self) -> &Binding {
        &self.target.binding
    }

    #[must_use]
    pub fn cwd(&self) -> &str {
        &self.target.cwd
    }

    /// Bypass a provider's cached discovery on an explicit refresh.
    #[must_use]
    pub fn fresh(&self) -> bool {
        self.fresh
    }
}

/// Keep fallback data from another directory out of command selection.
/// A host that displays it separately must check access to that directory.
pub enum Reply<T> {
    Complete(T),
    StillScanning,
    OtherDirectory,
    Failed,
}

enum State<T> {
    Empty,
    Scanning {
        token: Arc<()>,
        started: Instant,
    },
    Waiting {
        since: Instant,
        delay: Duration,
        fresh: bool,
        pending: bool,
    },
    Ready {
        since: Instant,
        catalog: T,
    },
}

/// Keep one per authorized provider instance, account, environment,
/// workspace and directory. Drop it on an access or identity change.
pub struct Catalog<T> {
    target: Arc<Target>,
    policy: Policy,
    state: State<T>,
    failures: u8,
    mentions: Vec<String>,
}

impl<T> Catalog<T> {
    /// Supply the provider instance as the binding's agent identity.
    ///
    /// # Errors
    /// Rejects missing scope, invalid directory labels or zero durations.
    pub fn new(binding: Binding, cwd: String, policy: Policy) -> Result<Self> {
        if !binding.complete()
            || cwd.trim().is_empty()
            || cwd.contains(char::is_control)
            || policy.lifetime.is_zero()
            || policy.cooldown.is_zero()
        {
            return Err(error(
                "workspace_catalog",
                "Invalid workspace catalog scope or timing",
            ));
        }
        Ok(Self {
            target: Arc::new(Target { binding, cwd }),
            policy,
            state: State::Empty,
            failures: 0,
            mentions: Vec::new(),
        })
    }

    /// Discard the snapshot, pending receipt and any retry delay.
    /// Explicitly retained names survive. Drop the catalog on revocation.
    pub fn invalidate(&mut self) {
        self.state = State::Empty;
        self.failures = 0;
    }

    /// A complete snapshot remains usable only within its original lifetime.
    #[must_use]
    pub fn current(&self, now: Instant) -> Option<&T> {
        match &self.state {
            State::Ready { since, catalog }
                if now.saturating_duration_since(*since) < self.policy.lifetime =>
            {
                Some(catalog)
            }
            _ => None,
        }
    }

    /// Save names from the current listing for rendering old messages
    /// during rediscovery. A complete replacement clears these names.
    pub fn retain_mentions(&mut self, now: Instant, names: impl FnOnce(&T) -> Vec<String>) -> bool {
        let Some(listing) = self.current(now) else {
            return false;
        };
        self.mentions = names(listing);
        true
    }

    /// Display only. For invocation always consult the current listing.
    #[must_use]
    pub fn retained_mentions(&self, now: Instant) -> &[String] {
        if self.current(now).is_none() {
            &self.mentions
        } else {
            &[]
        }
    }

    /// Whether discovery is in flight, including a pending server scan
    /// between retries. A failure or the last attempt clears this signal.
    #[must_use]
    pub fn scanning(&self) -> bool {
        matches!(
            self.state,
            State::Scanning { .. } | State::Waiting { pending: true, .. }
        )
    }

    /// Zero means a scan is due. While a request is in flight, wait for
    /// its reply or explicit cancellation instead of polling.
    #[must_use]
    pub fn next_check(&self, now: Instant) -> Option<Duration> {
        let (since, delay) = match &self.state {
            State::Empty => return Some(Duration::ZERO),
            State::Scanning { .. } => return None,
            State::Ready { since, .. } => (*since, self.policy.lifetime),
            State::Waiting { since, delay, .. } => (*since, *delay),
        };
        Some(delay.saturating_sub(now.saturating_duration_since(since)))
    }

    /// Begin ordinary discovery when due. Keep the returned receipt
    /// until a complete, missing, failed or pending response arrives.
    /// Retries of a forced refresh still bypass the provider's cache.
    #[must_use]
    pub fn due(&mut self, now: Instant) -> Option<Scan> {
        let fresh = matches!(self.state, State::Waiting { fresh: true, .. });
        self.next_check(now)?
            .is_zero()
            .then(|| self.start(now, fresh))
    }

    /// Force fresh discovery even during backoff or an older request.
    #[must_use]
    pub fn refresh(&mut self, now: Instant) -> Scan {
        self.invalidate();
        self.start(now, true)
    }

    /// Optional T3 command handling. Call only after the connected
    /// provider accepts the sent text, never for an unsent draft.
    #[must_use]
    pub fn after_send(&mut self, sent: &str, now: Instant) -> Option<Scan> {
        let sent = sent.trim();
        (sent.eq_ignore_ascii_case("/reload-skills")
            || sent.eq_ignore_ascii_case("/reload-plugins"))
        .then(|| self.refresh(now))
    }

    fn start(&mut self, now: Instant, fresh: bool) -> Scan {
        let token = Arc::new(());
        self.state = State::Scanning {
            token: Arc::clone(&token),
            started: now,
        };
        Scan {
            target: Arc::clone(&self.target),
            token,
            fresh,
        }
    }

    /// Resolve only the current scan. Associate the native reply with its
    /// request and verify the response directory before reporting success.
    /// Returns true when this receipt closed the active request, even on
    /// failure or expiry. Read `current` to check for a usable snapshot.
    pub fn finish(&mut self, scan: &Scan, reply: Reply<T>, now: Instant) -> bool {
        let State::Scanning { token, started } = &self.state else {
            return false;
        };
        if !Arc::ptr_eq(token, &scan.token) {
            return false;
        }
        if now.saturating_duration_since(*started) >= self.policy.lifetime {
            self.invalidate();
        } else if let Reply::Complete(catalog) = reply {
            self.failures = 0;
            self.mentions.clear();
            self.state = State::Ready {
                since: *started,
                catalog,
            };
        } else {
            self.failures += 1;
            let exhausted = self.failures >= self.policy.attempts.get();
            let (since, delay) = if exhausted {
                self.failures = 0;
                (*started, self.policy.lifetime)
            } else {
                (now, self.policy.cooldown)
            };
            self.state = State::Waiting {
                since,
                delay,
                fresh: scan.fresh,
                pending: !exhausted && matches!(reply, Reply::StillScanning),
            };
        }
        true
    }
}
