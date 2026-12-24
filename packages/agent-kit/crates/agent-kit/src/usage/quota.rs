//! Subscription observations, independent of token reports and spending decisions.
//! All clocks use Unix milliseconds. Keep separate snapshots per login and source.
use std::collections::{BTreeMap, BTreeSet};

pub mod access;
mod http;
mod pool;
#[cfg(feature = "t3-links")]
pub mod sources;
pub use http::{Account, decode_http};
pub use pool::{Identity, Member, Pace, Pool, Reset, pool};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("quota response exceeds the byte limit")]
    Size,
    #[error("invalid quota response")]
    Format,
    #[error("unsupported quota response version")]
    Version,
    #[error("invalid quota window or identifier")]
    Invalid,
    #[error("duplicate quota identifier")]
    Duplicate,
    #[error("invalid quota reset time")]
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Session,
    Weekly,
    Monthly,
    Other,
}

/// An observation. The host maps native pools to the models they cover.
#[derive(Clone)]
pub struct Window {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
    pub duration_minutes: Option<u64>,
    pub overage_allowed: bool,
    pub models: Option<BTreeSet<String>>,
    pub providers: Option<BTreeSet<String>>,
}

fn valid(text: &str) -> bool {
    !text.is_empty() && text.trim() == text && !text.chars().any(char::is_control)
}

impl Window {
    #[must_use]
    pub fn new(id: &str, kind: Kind, used_percent: f64) -> Self {
        Self {
            id: id.into(),
            label: id.into(),
            kind,
            used_percent,
            resets_at: None,
            duration_minutes: None,
            overage_allowed: false,
            models: None,
            providers: None,
        }
    }

    /// Adapt one native bucket slot without inferring its plan or allowance.
    ///
    /// # Errors
    /// Invalid identifiers, percentages or unrepresentable timestamps.
    #[cfg(feature = "relay")]
    pub fn from_codex(
        id: &str,
        kind: Kind,
        slot: crate::codex::accounts::Window,
    ) -> Result<Self, Error> {
        let mut window = Self::new(id, kind, slot.used_percent);
        window.duration_minutes = slot.window_duration_mins;
        if let Some(seconds) = slot.resets_at {
            window.resets_at = Some(seconds.checked_mul(1000).ok_or(Error::Reset)?);
        }
        window.validate()?;
        Ok(window)
    }

    fn validate(&self) -> Result<(), Error> {
        if valid(&self.id)
            && valid(&self.label)
            && (0.0..=100.0).contains(&self.used_percent)
            && self
                .models
                .iter()
                .chain(&self.providers)
                .flatten()
                .all(|s| valid(s))
        {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    }

    /// An absent scope applies to every value. An empty set matches none.
    #[must_use]
    pub fn applies_to(&self, provider: &str, model: &str) -> bool {
        self.models.as_ref().is_none_or(|ids| ids.contains(model))
            && self
                .providers
                .as_ref()
                .is_none_or(|ids| ids.contains(provider))
    }

    /// A reported hard limit that has not reached its reset time. This
    /// alone never proves that a provider will accept or refuse a turn.
    #[must_use]
    pub fn exhausted(&self, now: i64) -> bool {
        !self.overage_allowed
            && self.used_percent >= 100.0
            && self.resets_at.is_none_or(|time| time > now)
    }
}

pub enum Update {
    /// Replace all windows, including removal of omitted slots.
    Read(Vec<Window>),
    /// An event changes only the named slots.
    Changed(Vec<Window>),
    /// Last good values may be displayed as stale.
    Failed,
    Unsupported,
    NoAccess,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Unknown,
    Available,
    Failed,
    Unsupported,
    NoAccess,
}

/// A private view of one source. Drop on an account or workspace change.
#[derive(Default)]
pub struct Snapshot {
    checked: Option<i64>,
    full: Option<i64>,
    failed: Option<i64>,
    status: Status,
    slots: BTreeMap<String, (i64, Window)>,
}

impl Snapshot {
    /// Supply a strictly increasing observation time for each new result.
    /// Returns false for late or repeated deliveries.
    ///
    /// # Errors
    /// Invalid or duplicate windows reject the entire update.
    pub fn apply(&mut self, at: i64, update: Update) -> Result<bool, Error> {
        if self.checked.is_some_and(|previous| at <= previous) {
            return Ok(false);
        }
        let replace = matches!(update, Update::Read(_));
        match update {
            Update::Read(windows) | Update::Changed(windows) => {
                let mut next = BTreeMap::new();
                for window in windows {
                    window.validate()?;
                    if next.insert(window.id.clone(), (at, window)).is_some() {
                        return Err(Error::Duplicate);
                    }
                }
                if replace {
                    self.full = Some(at);
                    self.slots = next;
                } else {
                    self.slots.extend(next);
                }
                self.status = Status::Available;
            }
            Update::Failed => {
                self.status = Status::Failed;
                self.failed = Some(at);
            }
            Update::Unsupported | Update::NoAccess => {
                self.status = if matches!(update, Update::NoAccess) {
                    Status::NoAccess
                } else {
                    Status::Unsupported
                };
                self.slots.clear();
                self.full = None;
            }
        }
        self.checked = Some(at);
        Ok(true)
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    #[must_use]
    pub fn checked_at(&self) -> Option<i64> {
        self.checked
    }

    /// Observation time of the requested slot, or the last full read
    /// establishing its absence. A different slot's update cannot refresh it.
    #[must_use]
    pub fn observed_at(&self, id: &str) -> Option<i64> {
        self.slots.get(id).map(|(at, _)| *at).or(self.full)
    }

    #[must_use]
    pub fn stale(&self, id: &str) -> bool {
        self.observed_at(id)
            .is_none_or(|at| self.failed.is_some_and(|failed| failed > at))
    }

    #[must_use]
    pub fn window(&self, id: &str) -> Option<&Window> {
        self.slots.get(id).map(|(_, window)| window)
    }

    pub fn windows(&self) -> impl Iterator<Item = &Window> {
        self.slots.values().map(|(_, window)| window)
    }
}
