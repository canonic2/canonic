//! Timers use a caller-owned clock. The application chooses whether to
//! catch up on missed intervals and resolves local calendar rules.
use super::{Definition, Result, Run, Store, Trigger, Value, conflict, identity, valid};
use std::num::NonZeroU64;

mod preparation;
pub(super) use preparation::Preparation;
pub use preparation::{Backoff, FetchFailure, Once};

/// A recurring timer anchored to its first occurrence.
#[derive(Clone, Copy)]
pub struct Interval {
    pub first_ms: u64,
    pub period_ms: NonZeroU64,
}

impl Interval {
    const T3_MIN_MS: u64 = 60_000;

    /// Apply the T3 Code minimum interval only when requested.
    ///
    /// # Errors
    /// Rejects periods shorter than one minute.
    pub fn t3(first_ms: u64, period_ms: u64) -> Result<Self> {
        if period_ms < Self::T3_MIN_MS {
            return Err(conflict());
        }
        Ok(Self {
            first_ms,
            period_ms: NonZeroU64::new(period_ms).ok_or_else(conflict)?,
        })
    }

    /// Compute the effective period of an existing T3 task, including
    /// positive legacy intervals shorter than the current minimum.
    ///
    /// # Errors
    /// Rejects a zero period.
    pub fn t3_saved(first_ms: u64, period_ms: u64) -> Result<Self> {
        if period_ms == 0 {
            return Err(conflict());
        }
        Self::t3(first_ms, period_ms.max(Self::T3_MIN_MS))
    }

    /// The first occurrence strictly after a cursor. Pass the prior due
    /// time to catch up, or the current time to skip older occurrences.
    /// Returns `None` if the next instant would overflow.
    #[must_use]
    pub fn next(self, after: Option<u64>) -> Option<u64> {
        let Some(last) = after.filter(|t| *t >= self.first_ms) else {
            return Some(self.first_ms);
        };
        let delta = self.period_ms.get() - (last - self.first_ms) % self.period_ms;
        last.checked_add(delta)
    }

    /// Find the first due tick after the supplied cursor. Update the
    /// cursor only after persisting the run.
    #[must_use]
    pub fn due_after(self, after: Option<u64>, now_ms: u64) -> Option<Tick> {
        self.next(after)
            .filter(|due| *due <= now_ms)
            .map(Tick::interval)
    }

    /// Coalesce missed intervals into the most recent due occurrence.
    #[must_use]
    pub fn latest(self, now_ms: u64) -> Option<Tick> {
        let elapsed = now_ms.checked_sub(self.first_ms)?;
        let due_ms = now_ms - elapsed % self.period_ms;
        Some(Tick::interval(due_ms))
    }
}

/// A local time of day, without a time zone or implicit DST policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Daily {
    hour: u8,
    minute: u8,
    pub grace_ms: u64,
}

/// A calendar day and the resolved instant in the host clock. Use the
/// same day number for both occurrences of a repeated local hour.
pub struct LocalDay {
    pub day: i64,
    pub due_ms: u64,
}

impl Daily {
    /// Select a local wall clock and an allowed catch-up window.
    ///
    /// # Errors
    /// Rejects invalid hours and minutes.
    pub fn new(hour: u8, minute: u8, grace_ms: u64) -> Result<Self> {
        if hour > 23 || minute > 59 {
            return Err(conflict());
        }
        Ok(Self {
            hour,
            minute,
            grace_ms,
        })
    }

    /// Parse a local `H:MM` or `HH:MM` and allow a ten-minute catch-up window.
    ///
    /// # Errors
    /// Rejects malformed clock values and invalid hours or minutes.
    pub fn t3(clock: &str) -> Result<Self> {
        let (hour, minute) = clock.split_once(':').ok_or_else(conflict)?;
        if !(1..=2).contains(&hour.len())
            || minute.len() != 2
            || !hour
                .bytes()
                .chain(minute.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(conflict());
        }
        let hour = hour.parse::<u8>().map_err(|_| conflict())?;
        let minute = minute.parse::<u8>().map_err(|_| conflict())?;
        Self::new(hour, minute, 600_000)
    }

    /// Resolve a daily occurrence for UTC or a fixed offset east of UTC.
    /// For a zone with clock changes use [`Self::latest`] instead.
    ///
    /// # Errors
    /// Rejects offsets of a full day or more.
    pub fn fixed(self, now_ms: u64, offset_seconds: i32) -> Result<Option<Tick>> {
        const DAY: i128 = 86_400_000;
        if offset_seconds.unsigned_abs() >= 86_400 {
            return Err(conflict());
        }
        self.latest(now_ms, |hour, minute, now| {
            let offset = i128::from(offset_seconds) * 1000;
            let wall = (i128::from(hour) * 60 + i128::from(minute)) * 60_000;
            let day = (i128::from(now) + offset - wall).div_euclid(DAY);
            let due = day * DAY + wall - offset;
            if due < 0 {
                return Ok(None);
            }
            Ok(Some(LocalDay {
                day: i64::try_from(day).map_err(|_| conflict())?,
                due_ms: u64::try_from(due).map_err(|_| conflict())?,
            }))
        })
    }

    /// Ask the host for the most recent occurrence in the selected zone.
    /// Return `None` from the callback to skip a nonexistent local time.
    ///
    /// # Errors
    /// Rejects future instants and propagates calendar lookup errors.
    pub fn latest(
        self,
        now_ms: u64,
        resolve: impl FnOnce(u8, u8, u64) -> Result<Option<LocalDay>>,
    ) -> Result<Option<Tick>> {
        let Some(day) = resolve(self.hour, self.minute, now_ms)? else {
            return Ok(None);
        };
        let late = now_ms.checked_sub(day.due_ms).ok_or_else(conflict)?;
        Ok((late <= self.grace_ms).then(|| Tick {
            due_ms: day.due_ms,
            key: format!("daily-{}", day.day),
            grace_ms: Some(self.grace_ms),
        }))
    }
}

/// One occurrence. Always check for an existing claim before executing.
pub struct Tick {
    due_ms: u64,
    key: String,
    grace_ms: Option<u64>,
}

impl Tick {
    fn interval(due_ms: u64) -> Self {
        Self {
            due_ms,
            key: format!("interval-{due_ms}"),
            grace_ms: None,
        }
    }

    #[must_use]
    pub fn due_ms(&self) -> u64 {
        self.due_ms
    }

    /// Start or recover an authorized occurrence by workflow, stable
    /// schedule name and instant or local day. A second resolution of
    /// the same local day to a different instant is a conflict.
    ///
    /// # Errors
    /// Rejects early or expired ticks, changed inputs and invalid schedules.
    /// Propagates publication and recovery failures.
    pub fn start(
        &self,
        store: &Store,
        definition: Definition,
        schedule: &str,
        input: Value,
        now_ms: u64,
    ) -> Result<Run> {
        let late = now_ms.checked_sub(self.due_ms).ok_or_else(conflict)?;
        if !valid(schedule) || self.grace_ms.is_some_and(|grace| late > grace) {
            return Err(conflict());
        }
        let key = format!("timer-{}", identity(schedule, &self.key));
        store.start_or_resume(
            definition,
            &key,
            Trigger::Scheduled {
                due_ms: self.due_ms,
            },
            input,
            now_ms,
        )
    }
}
