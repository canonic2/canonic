//! Settings for a caller-driven compaction loop. Enabling the native
//! preset does not start any model requests.
use super::{Error, Value};
use crate::opencode::config::Settings;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Strategy {
    Summary,
    Native,
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub automatic: bool,
    pub background: bool,
    pub keep: u64,
    reserve: Reserve,
}

#[derive(Clone, Copy)]
enum Reserve {
    Default,
    Tokens(u64),
    Percent(f64),
}

/// The smaller positive limit controls the input window.
#[derive(Clone, Copy, Default)]
pub struct Window {
    pub input: Option<u64>,
    pub context: Option<u64>,
}

fn percent(s: &str) -> Result<Reserve, Error> {
    let raw = s.strip_suffix('%').ok_or(Error::Settings)?;
    let (whole, fraction) = raw
        .split_once('.')
        .map_or((raw, None), |(a, b)| (a, Some(b)));
    if whole.starts_with('0')
        || !(1..=2).contains(&whole.len())
        || !whole.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Settings);
    }
    if fraction
        .is_some_and(|digits| digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Error::Settings);
    }
    Ok(Reserve::Percent(raw.parse().map_err(|_| Error::Settings)?))
}

// Preserve the SDK's order of operations for window and retry arithmetic.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "The SDK uses binary64 token arithmetic and rounds nonnegative counts before conversion."
)]
pub(super) fn scaled_tokens(count: u64, adjust: impl FnOnce(f64) -> f64) -> u64 {
    adjust(count as f64) as u64
}

fn reserve(window: u64, setting: Reserve) -> u64 {
    let requested = match setting {
        Reserve::Tokens(n) => Some(n),
        Reserve::Percent(rate) => Some(scaled_tokens(window, |n| (n * rate / 100.0).round())),
        Reserve::Default => None,
    };
    if let Some(n) = requested.filter(|&n| n < window) {
        return n;
    }
    let floor = if window >= 32_000 { 16_000 } else { 0 };
    scaled_tokens(window, |n| (n * 0.15).floor()).max(floor)
}

fn tokens(value: &Value) -> Result<u64, Error> {
    value
        .as_u64()
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or(Error::Settings)
}

impl Window {
    fn limit(self) -> Option<u64> {
        [self.input, self.context]
            .into_iter()
            .flatten()
            .filter(|n| *n > 0)
            .min()
    }

    /// Reserve up to 16,000 output tokens for a summary. Use the
    /// model's output cap if known. A smaller input buffer alone
    /// should not reduce the summary's available output.
    #[must_use]
    pub fn summary_room(self, output: Option<u64>) -> Option<u64> {
        self.limit()
            .map(|size| size.saturating_sub(output.unwrap_or(16_000).min(16_000)))
    }
}

impl Policy {
    #[must_use]
    pub fn preset() -> Self {
        Self {
            automatic: true,
            background: true,
            keep: 15_000,
            reserve: Reserve::Default,
        }
    }

    /// # Errors
    /// Rejects malformed flags, budgets and percentages.
    pub fn configured(settings: &Settings) -> Result<Self, Error> {
        let Some(config) = settings.values().get("compaction") else {
            return Ok(Self::preset());
        };
        if !config.is_object() {
            return Err(Error::Settings);
        }
        let flag = |name: &str| {
            config
                .get(name)
                .map_or(Ok(true), |v| v.as_bool().ok_or(Error::Settings))
        };
        let mut policy = Self {
            automatic: flag("auto")?,
            background: flag("background")?,
            ..Self::preset()
        };
        if let Some(keep) = config.get("keep") {
            let map = keep.as_object().ok_or(Error::Settings)?;
            if let Some(count) = map.get("tokens") {
                policy.keep = tokens(count)?;
            }
        }
        if let Some(buffer) = config.get("buffer") {
            policy.reserve = match buffer.as_str() {
                Some(s) => percent(s)?,
                None => Reserve::Tokens(tokens(buffer)?),
            };
        }
        Ok(policy)
    }

    #[must_use]
    pub fn with_reserve(mut self, tokens: u64) -> Self {
        self.reserve = Reserve::Tokens(tokens);
        self
    }

    #[must_use]
    pub fn threshold(&self, window: Window) -> Option<u64> {
        let limit = window.limit()?;
        Some(limit - reserve(limit, self.reserve))
    }

    /// Measured input for choosing the summary output limit, before
    /// fitting the prepared prompt or applying host reductions.
    #[must_use]
    pub fn summary_input(&self, window: Window) -> Option<u64> {
        Some(self.threshold(window)?.min(window.summary_room(None)?))
    }

    /// Background preparation starts at most sixty thousand tokens early.
    /// On smaller windows wait for half the remaining space to fill.
    #[must_use]
    pub fn preparation(&self, window: Window, first_response: u64) -> Option<u64> {
        let due = self.threshold(window)?;
        Some(due.saturating_sub((due.saturating_sub(first_response) / 2).min(60_000)))
    }
}

impl Strategy {
    /// Resolve the model setting first, then the provider. The host must
    /// confirm native support before dispatch.
    ///
    /// # Errors
    /// Refuses unsupported compaction types.
    pub fn select(provider: &Value, model: &Value) -> Result<Self, Error> {
        match model
            .get("compaction")
            .or_else(|| provider.get("compaction"))
        {
            None => Ok(Self::Summary),
            Some(value) => match value["type"].as_str() {
                Some("summary") => Ok(Self::Summary),
                Some("native") => Ok(Self::Native),
                _ => Err(Error::Settings),
            },
        }
    }
}
