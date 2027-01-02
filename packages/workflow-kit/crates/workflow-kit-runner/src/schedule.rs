//! Five-field schedules evaluated against host-supplied local calendar minutes.
//! The host resolves time zones, omits missing minutes and supplies only the
//! first occurrence of repeated wall times. Persist a tick before moving its cursor.
use std::str::FromStr;

/// Numeric minute, hour, day of month, month and weekday (Sunday 0 or 7).
#[derive(Debug, Clone)]
pub struct Cron {
    fields: [u64; 5],
    either_day: bool,
}

fn field(text: &str, low: u8, high: u8) -> Option<u64> {
    let number = |s: &str| s.parse::<u8>().ok().filter(|v| (low..=high).contains(v));
    let mut bits = 0;
    for entry in text.split(',') {
        let (part, stride) = match entry.split_once('/') {
            Some((part, n)) => (part, n.parse::<u8>().ok().filter(|n| *n > 0)?),
            None => (entry, 1),
        };
        let (a, b) = if part == "*" {
            (low, high)
        } else if let Some((a, b)) = part.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let n = number(part)?;
            (n, if entry.contains('/') { high } else { n })
        };
        if b < a {
            return None;
        }
        for x in (a..=b).step_by(usize::from(stride)) {
            bits |= 1u64 << x;
        }
    }
    Some(bits)
}

impl FromStr for Cron {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.split_whitespace();
        let mut fields = [0; 5];
        let mut either_day = true;
        for (i, (low, high)) in [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)]
            .into_iter()
            .enumerate()
        {
            let part = parts.next().ok_or("expected five cron fields")?;
            if matches!(i, 2 | 4) && part.starts_with('*') {
                either_day = false;
            }
            fields[i] = field(part, low, high).ok_or("invalid cron field")?;
        }
        if parts.next().is_some() {
            return Err("expected five cron fields");
        }
        if fields[4] & (1 << 7) != 0 {
            fields[4] |= 1;
        }
        Ok(Self { fields, either_day })
    }
}

/// A real civil minute supplied by the host calendar, with a UTC delivery time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Minute {
    pub due_ms: u64,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub weekday: u8,
}

impl Cron {
    #[must_use]
    pub fn matches(&self, t: Minute) -> bool {
        let hit = |i: usize, v: u8| v < 64 && self.fields[i] & (1u64 << v) != 0;
        let day = hit(2, t.day);
        let week = hit(4, t.weekday);
        t.weekday < 7
            && (1..=31).contains(&t.day)
            && hit(0, t.minute)
            && hit(1, t.hour)
            && hit(3, t.month)
            && if self.either_day {
                day || week
            } else {
                day && week
            }
    }

    /// Coalesce missed ticks within the supplied recovery window.
    pub fn latest(
        &self,
        minutes: impl IntoIterator<Item = Minute>,
        after: u64,
        now: u64,
    ) -> Option<u64> {
        minutes
            .into_iter()
            .filter(|t| t.due_ms > after && t.due_ms <= now && self.matches(*t))
            .map(|t| t.due_ms)
            .max()
    }
}
