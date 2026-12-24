//! Provider-normalized token accounting. Saved reports keep each provider's
//! raw counters; this module derives comparable totals from them.
//!
//! - Claude: `input` excludes cache reads and writes; `output` includes
//!   thinking, and no separate reasoning counter is reported.
//! - Codex: `input` includes `cache_read_input`; `output` includes
//!   `reasoning_output`.
//! - ACP hosts (`gemini`, `agy`, `copilot-cli`, `opencode`): the ACP usage
//!   counters are disjoint, as the protocol's `totalTokens` sums them, so
//!   `input` excludes cache counters and `thoughtTokens` add to `output`.
//!
//! Missing counters count as zero; coverage says whether a total is complete.

pub mod codex;
pub mod pricing;
pub mod quota;
mod report;
pub mod trace;
pub use report::{Bucket, ModelFilter, Report, Selector};

use serde::{Deserialize, Serialize};

/// Nearest-rank percentile of ascending observations. Missing for no
/// observations or a percentile outside 1 through 100. Sort once per report.
#[must_use]
pub fn percentile<T: Copy>(sorted: &[T], percent: u8) -> Option<T> {
    if !(1..=100).contains(&percent) {
        return None;
    }
    let p = usize::from(percent);
    let n = sorted.len();
    let rank = (n / 100) * p + ((n % 100) * p).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

/// Canonical agent identifier backed by `crate::SURFACES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Agent(&'static str);

impl Agent {
    pub const CODEX: Self = Self(crate::HostIdentity::CODEX.id);
    pub const CLAUDE: Self = Self(crate::HostIdentity::CLAUDE.id);
    pub const GEMINI: Self = Self(crate::HostIdentity::GEMINI.id);
    pub const AGY: Self = Self(crate::HostIdentity::AGY.id);
    pub const COPILOT_CLI: Self = Self(crate::HostIdentity::COPILOT_CLI.id);
    pub const OPENCODE: Self = Self(crate::HostIdentity::OPENCODE.id);

    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        crate::surface(value).map(|surface| Self(surface.id))
    }

    pub fn ids() -> impl Iterator<Item = &'static str> {
        crate::SURFACES.iter().map(|surface| surface.id)
    }
}

#[cfg(feature = "terminal")]
impl From<crate::terminal::Provider> for Agent {
    fn from(provider: crate::terminal::Provider) -> Self {
        Self(provider.id())
    }
}

impl std::fmt::Display for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::str::FromStr for Agent {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::from_id(value).ok_or_else(|| {
            format!(
                "unknown agent '{value}'; expected one of {}",
                crate::SURFACES
                    .iter()
                    .map(|surface| surface.id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }
}

impl Serialize for Agent {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for Agent {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_id(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown reporting agent '{raw}'")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Incomplete,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl Outcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Unknown,
    Partial,
    Complete,
}

impl Coverage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Partial => "partial",
            Self::Complete => "complete",
        }
    }

    /// The coverage of several executions together: complete only when every
    /// one is complete and none was omitted, unknown only when none is measured.
    pub fn combined(rows: impl Iterator<Item = Self>, omitted: u64) -> Self {
        rows.chain((omitted > 0).then_some(Self::Unknown))
            .reduce(Self::merge)
            .unwrap_or(Self::Unknown)
    }

    fn merge(self, other: Self) -> Self {
        if self == other { self } else { Self::Partial }
    }
}

/// One-pass token totals for a run containing mixed providers. A measured
/// zero is different from an execution without any usage evidence.
#[derive(Default)]
pub struct Summary {
    coverage: Option<Coverage>,
    tokens: Normalized,
}

impl Summary {
    /// Include one execution and return its measured counts for a detail view.
    pub fn record(&mut self, agent: Agent, raw: Tokens, coverage: Coverage) -> Option<Normalized> {
        self.coverage = Some(
            self.coverage
                .map_or(coverage, |prior| prior.merge(coverage)),
        );
        if coverage == Coverage::Unknown {
            return None;
        }
        let row = Normalized::from_raw(agent, raw);
        self.tokens.add(&row);
        Some(row)
    }

    /// Account for executions omitted by the source before publishing totals.
    #[must_use]
    pub fn finish(self, omitted: u64) -> (Coverage, Option<Normalized>) {
        let coverage = Coverage::combined(self.coverage.into_iter(), omitted);
        (
            coverage,
            (coverage != Coverage::Unknown).then_some(self.tokens),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read_input: Option<u64>,
    pub cache_write_input: Option<u64>,
    pub reasoning_output: Option<u64>,
}

#[must_use]
pub fn model_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains("..")
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

/// Comparable token counts for one or more executions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Normalized {
    /// Every input and output token, cached or not.
    pub total: u64,
    /// Input tokens including cache reads and writes.
    pub total_input: u64,
    /// Input tokens that neither read nor wrote the prompt cache.
    pub uncached_input: u64,
    pub cache_read_input: u64,
    pub cache_write_input: u64,
    /// Output tokens including reasoning.
    pub output: u64,
    /// The reasoning part of `output`, where the provider reports it.
    pub reasoning_output: u64,
}

impl Normalized {
    #[must_use]
    pub fn from_raw(agent: Agent, tokens: Tokens) -> Self {
        let input = tokens.input.unwrap_or(0);
        let output = tokens.output.unwrap_or(0);
        let cache_read_input = tokens.cache_read_input.unwrap_or(0);
        let cache_write_input = tokens.cache_write_input.unwrap_or(0);
        let reasoning_output = tokens.reasoning_output.unwrap_or(0);
        let (uncached_input, output) = if agent == Agent::CLAUDE {
            (input, output)
        } else if agent == Agent::CODEX {
            // A counter reset can leave a cache read above the inclusive input.
            (
                input.saturating_sub(cache_read_input.saturating_add(cache_write_input)),
                output.max(reasoning_output),
            )
        } else {
            (input, output.saturating_add(reasoning_output))
        };
        let total_input = uncached_input
            .saturating_add(cache_read_input)
            .saturating_add(cache_write_input);
        Self {
            total: total_input.saturating_add(output),
            total_input,
            uncached_input,
            cache_read_input,
            cache_write_input,
            output,
            reasoning_output,
        }
    }

    /// Tokens that did not come from a cache read: the work a cache could not save.
    #[must_use]
    pub fn non_cache_read(&self) -> u64 {
        self.total.saturating_sub(self.cache_read_input)
    }

    /// The share of input served from the prompt cache.
    #[must_use]
    pub fn cache_hit_rate(&self) -> Option<f64> {
        ratio(self.cache_read_input, self.total_input)
    }

    /// The counts with their derived `non_cache_read` and `cache_hit_rate`.
    #[must_use]
    pub fn view(&self) -> serde_json::Value {
        let mut view = serde_json::json!(self);
        view["non_cache_read"] = self.non_cache_read().into();
        view["cache_hit_rate"] = serde_json::json!(self.cache_hit_rate());
        view
    }

    pub fn add(&mut self, other: &Self) {
        self.total = self.total.saturating_add(other.total);
        self.total_input = self.total_input.saturating_add(other.total_input);
        self.uncached_input = self.uncached_input.saturating_add(other.uncached_input);
        self.cache_read_input = self.cache_read_input.saturating_add(other.cache_read_input);
        self.cache_write_input = self
            .cache_write_input
            .saturating_add(other.cache_write_input);
        self.output = self.output.saturating_add(other.output);
        self.reasoning_output = self.reasoning_output.saturating_add(other.reasoning_output);
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Report ratios are presentation values; counters stay exact"
)]
#[must_use]
pub fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator > 0).then(|| round(numerator as f64 / denominator as f64))
}

/// Four decimal places keep JSON stable without hiding a meaningful change.
#[must_use]
pub fn round(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(
        input: u64,
        output: u64,
        read: u64,
        write: Option<u64>,
        reasoning: Option<u64>,
    ) -> Tokens {
        Tokens {
            input: Some(input),
            output: Some(output),
            cache_read_input: Some(read),
            cache_write_input: write,
            reasoning_output: reasoning,
        }
    }

    #[test]
    fn providers_map_their_counter_definitions_onto_one_shape() {
        // One call: 100 uncached, 800 cache-read and (except Codex, which has
        // no write counter) 50 cache-write input tokens; 40 output tokens of
        // which 10 are reasoning.
        let claude = Normalized::from_raw(Agent::CLAUDE, raw(100, 40, 800, Some(50), None));
        let codex = Normalized::from_raw(Agent::CODEX, raw(900, 40, 800, None, Some(10)));
        let acp = Normalized::from_raw(Agent::GEMINI, raw(100, 30, 800, Some(50), Some(10)));
        assert_eq!(
            claude,
            Normalized {
                total: 990,
                total_input: 950,
                uncached_input: 100,
                cache_read_input: 800,
                cache_write_input: 50,
                output: 40,
                reasoning_output: 0,
            }
        );
        assert_eq!(claude.non_cache_read(), 190);
        assert_eq!(claude.cache_hit_rate(), Some(0.8421));
        assert_eq!(
            (
                codex.total,
                codex.total_input,
                codex.uncached_input,
                codex.output
            ),
            (940, 900, 100, 40)
        );
        assert_eq!(codex.non_cache_read(), 140);
        assert_eq!(
            acp,
            Normalized {
                reasoning_output: 10,
                ..claude
            }
        );
        for agent in [Agent::AGY, Agent::COPILOT_CLI, Agent::OPENCODE] {
            assert_eq!(
                Normalized::from_raw(agent, raw(100, 30, 800, Some(50), Some(10))),
                acp
            );
        }
    }

    #[test]
    fn missing_or_inconsistent_counters_never_underflow_or_invent_tokens() {
        assert_eq!(
            Normalized::from_raw(Agent::CLAUDE, Tokens::default()),
            Normalized::default()
        );
        assert_eq!(Normalized::default().cache_hit_rate(), None);
        let reset = Normalized::from_raw(Agent::CODEX, raw(5, 2, 9, None, Some(4)));
        assert_eq!(
            (reset.uncached_input, reset.total_input, reset.output),
            (0, 9, 4)
        );
        let partial = Normalized::from_raw(
            Agent::CLAUDE,
            Tokens {
                output: Some(7),
                ..Tokens::default()
            },
        );
        assert_eq!((partial.total, partial.non_cache_read()), (7, 7));
        let mut sum = partial;
        sum.add(&reset);
        assert_eq!(sum.total, 7 + 13);
    }
}
