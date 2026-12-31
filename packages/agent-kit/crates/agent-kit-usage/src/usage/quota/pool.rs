use super::{Error, Snapshot, Window, valid};
use std::{collections::BTreeMap, num::NonZeroU32, time::Duration};

/// Opaque keys assigned by the host. Use Shared only after establishing
/// that the logins refer to the same provider account and workspace.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Identity<'a> {
    Local {
        environment: &'a str,
        source: &'a str,
        account: &'a str,
    },
    Shared {
        provider: &'a str,
        workspace: &'a str,
        account: &'a str,
    },
}

impl Identity<'_> {
    fn valid(self) -> bool {
        let parts = match self {
            Self::Local {
                environment,
                source,
                account,
            } => [environment, source, account],
            Self::Shared {
                provider,
                workspace,
                account,
            } => [provider, workspace, account],
        };
        parts.into_iter().all(valid)
    }
}

/// One provider slot corresponding to the host-selected allowance.
/// Choose comparable capacity units for the whole pool.
#[derive(Clone, Copy)]
pub struct Member<'a> {
    pub identity: Identity<'a>,
    pub snapshot: &'a Snapshot,
    pub slot: &'a str,
    pub capacity: Option<NonZeroU32>,
    /// Optional hard limit on this allowance, e.g. a weekly cap on a session.
    /// An unknown required slot makes the member unmeasured.
    pub requires: Option<&'a str>,
}

impl Member<'_> {
    // Prefer the newest evidence about this slot, including explicit
    // absence. Neither a failed probe nor a sparse sibling event is a read.
    fn rank(self) -> (Option<i64>, bool) {
        (
            self.snapshot.observed_at(self.slot),
            !self.snapshot.stale(self.slot),
        )
    }

    fn measure(self, now: i64) -> Option<Measure> {
        let read = |id: &str| {
            let window = self.snapshot.window(id)?;
            let observed = self.snapshot.observed_at(id)?;
            if self.snapshot.stale(id) || window.resets_at.is_some_and(|t| t <= now.max(observed)) {
                return None;
            }
            Some(window)
        };
        let window = read(self.slot)?;
        if let Some(id) = self.requires {
            let cap = read(id)?;
            if cap.exhausted(now) {
                return Some(Measure::limited(window, cap));
            }
        }
        Some(Measure {
            used: window.used_percent,
            elapsed: elapsed(window, now),
            reset: window.resets_at.map(|at| (at, window.used_percent)),
        })
    }
}

fn elapsed(window: &Window, now: i64) -> Option<f64> {
    let duration = Duration::from_secs(window.duration_minutes?.checked_mul(60)?);
    if duration.is_zero() {
        return None;
    }
    let left = Duration::from_millis(window.resets_at?.abs_diff(now));
    Some((1.0 - left.div_duration_f64(duration)).clamp(0.0, 1.0) * 100.0)
}

struct Measure {
    used: f64,
    elapsed: Option<f64>,
    reset: Option<(i64, f64)>,
}

impl Measure {
    // A weekly cap suppresses availability without consuming session time.
    // Report only the first provable restoration of available capacity.
    fn limited(window: &Window, cap: &Window) -> Self {
        let reset = window.resets_at.zip(cap.resets_at).map(|(own, other)| {
            if own <= other || window.used_percent >= 100.0 {
                (own.max(other), 100.0)
            } else {
                (other, 100.0 - window.used_percent)
            }
        });
        Self {
            used: 100.0,
            elapsed: None,
            reset,
        }
    }
}

/// A comparison over just the measured members with a usable clock.
pub struct Pace {
    pub members: usize,
    pub used_percent: f64,
    pub elapsed_percent: f64,
}

pub struct Reset<'a> {
    pub identity: Identity<'a>,
    pub at: i64,
    /// Percentage points restored across the measured pool.
    pub restores_percent: f64,
}

pub struct Pool<'a> {
    /// One selected observation per identity, including unmeasured members.
    pub members: Vec<Member<'a>>,
    pub measured: usize,
    /// False when at least one measured capacity is unknown, or none reported.
    pub weighted: bool,
    pub used_percent: Option<f64>,
    pub pace: Option<Pace>,
    pub resets: Vec<Reset<'a>>,
}

/// Pool a single allowance at the supplied time. The first report wins
/// exact ties. Unmeasured members never imply unused capacity. Choose
/// comparable windows and restrict the input to authorized sources.
///
/// # Errors
/// Rejects empty or malformed keys and self-dependent windows.
pub fn pool<'a>(
    reports: impl IntoIterator<Item = Member<'a>>,
    now: i64,
) -> Result<Pool<'a>, Error> {
    let mut selected = BTreeMap::new();
    for report in reports {
        if !report.identity.valid()
            || !valid(report.slot)
            || report
                .requires
                .is_some_and(|id| !valid(id) || id == report.slot)
        {
            return Err(Error::Invalid);
        }
        let current = selected.entry(report.identity).or_insert(report);
        if report.rank() > current.rank() {
            *current = report;
        }
    }
    let members: Vec<_> = selected.into_values().collect();
    let measured: Vec<_> = members
        .iter()
        .filter_map(|member| Some((*member, member.measure(now)?)))
        .collect();
    let weighted = !measured.is_empty() && measured.iter().all(|(m, _)| m.capacity.is_some());
    let mut resets = Vec::new();
    let mut weight = 0.0;
    let mut used = 0.0;
    let mut timed = 0;
    let mut timed_weight = 0.0;
    let mut timed_used = 0.0;
    let mut elapsed = 0.0;
    for (member, measure) in &measured {
        let units = if weighted {
            member.capacity.map_or(1.0, |n| f64::from(n.get()))
        } else {
            1.0
        };
        weight += units;
        used += measure.used * units;
        if let Some(share) = measure.elapsed {
            timed += 1;
            timed_weight += units;
            timed_used += measure.used * units;
            elapsed += share * units;
        }
        if let Some((at, restored)) = measure.reset {
            resets.push(Reset {
                identity: member.identity,
                at,
                restores_percent: restored * units,
            });
        }
    }
    for reset in &mut resets {
        reset.restores_percent /= weight;
    }
    resets.sort_by_key(|reset| reset.at);
    Ok(Pool {
        members,
        measured: measured.len(),
        weighted,
        used_percent: (weight > 0.0).then(|| (used / weight).clamp(0.0, 100.0)),
        pace: if timed == 0 {
            None
        } else {
            Some(Pace {
                members: timed,
                used_percent: timed_used / timed_weight,
                elapsed_percent: elapsed / timed_weight,
            })
        },
        resets,
    })
}
