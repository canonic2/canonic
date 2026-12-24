//! Host-driven instruction file rescans. Supply elapsed times on one
//! monotonic clock. The host owns OS subscriptions and read policy.
use super::{Discovery, Invalid, Plan, Reader, Refresh, Roots, Settings, Source, State, Update};
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

/// File event quiet period in `OpenCode` 2.7.0.
pub const DEBOUNCE: Duration = Duration::from_millis(100);

impl Plan {
    /// Includes missing conventional files and masked fallbacks. Keep
    /// paths private. Remote sources require a configuration refresh.
    #[must_use]
    pub fn paths(&self) -> BTreeSet<&Path> {
        self.local_files().collect()
    }

    fn local_files(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .flat_map(|(first, second)| std::iter::once(first).chain(second))
            .filter_map(|source| match source {
                Source::File(path) => Some(path.as_path()),
                Source::Remote(_) => None,
            })
    }
}

#[derive(Clone, Copy)]
enum Pending {
    Configuration,
    Local(Duration),
    Idle,
}

/// One location and trust domain. Queue incoming events during reads
/// and publication, then deliver them in order after releasing the scan.
pub struct Watch<'a> {
    roots: Roots<'a>,
    settings: &'a Settings,
    discovery: Discovery,
    delay: Duration,
    plan: Option<Plan>,
    pending: Pending,
    state: State,
}

impl<'a> Watch<'a> {
    /// The first scan is due immediately. Use a fresh state or a
    /// previously admitted state for this exact trust domain.
    #[must_use]
    pub fn new(
        roots: Roots<'a>,
        settings: &'a Settings,
        discovery: Discovery,
        delay: Duration,
        state: State,
    ) -> Self {
        Self {
            roots,
            settings,
            discovery,
            delay,
            state,
            plan: None,
            pending: Pending::Configuration,
        }
    }

    /// Schedule a full rescan immediately, including remote sources. A later
    /// file event cannot demote it to a local-only update.
    pub fn configure(&mut self, settings: &'a Settings, discovery: Discovery) {
        self.settings = settings;
        self.discovery = discovery;
        self.pending = Pending::Configuration;
    }

    /// Feed only authorized paths. A new deadline can extend the quiet
    /// period but an older event cannot move it earlier.
    pub fn notify(&mut self, path: &Path, now: Duration) -> bool {
        if !self
            .plan
            .as_ref()
            .is_some_and(|plan| plan.local_files().any(|target| target == path))
        {
            return false;
        }
        let due = now.saturating_add(self.delay);
        self.pending = match self.pending {
            Pending::Configuration => Pending::Configuration,
            Pending::Local(previous) => Pending::Local(previous.max(due)),
            Pending::Idle => Pending::Local(due),
        };
        true
    }

    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        match self.pending {
            Pending::Configuration => Some(Duration::ZERO),
            Pending::Local(time) => Some(time),
            Pending::Idle => None,
        }
    }

    /// Prepare new subscriptions and contents together. A local event
    /// rediscovers matching files without refetching remote bodies.
    /// Reject or drop the scan to leave the request pending.
    ///
    /// # Errors
    /// Fails on discovery or read errors, including authorization denial.
    /// Do not deliver stale guidance on failure. Apply host retry policy.
    pub fn scan(
        &mut self,
        now: Duration,
        reader: &mut impl Reader,
    ) -> Result<Option<Scan<'_>>, Invalid> {
        if self.deadline().is_none_or(|time| time > now) {
            return Ok(None);
        }
        let mut next = self
            .roots
            .plan_with(self.settings, self.discovery, reader)?;
        let phase = if matches!(self.pending, Pending::Local(_)) {
            let prior = self.plan.as_ref().ok_or(Invalid)?;
            next.identity = Arc::clone(&prior.identity);
            Refresh::BeforeTurn
        } else {
            Refresh::Configuration
        };
        let update = self.state.refresh(&next, phase, reader)?;
        Ok(Some(Scan {
            update,
            next,
            plan: &mut self.plan,
            pending: &mut self.pending,
        }))
    }
}

pub struct Scan<'a> {
    update: Update<'a>,
    next: Plan,
    plan: &'a mut Option<Plan>,
    pending: &'a mut Pending,
}

impl Scan<'_> {
    /// Inspect subscription paths even if the visible text is unchanged.
    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.next
    }

    #[must_use]
    pub fn update(&self) -> &Update<'_> {
        &self.update
    }

    /// Acknowledge after installing the watches and admitting the
    /// document snapshot. Drop obsolete subscriptions after commit.
    pub fn commit(self) {
        self.update.commit();
        *self.plan = Some(self.next);
        *self.pending = Pending::Idle;
    }
}
