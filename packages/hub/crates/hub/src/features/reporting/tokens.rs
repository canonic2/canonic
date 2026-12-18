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

use super::{Agent, Tokens};
use serde::{Deserialize, Serialize};

/// Comparable token counts for one or more executions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Normalized {
    /// Every input and output token, cached or not.
    pub(crate) total: u64,
    /// Input tokens including cache reads and writes.
    pub(crate) total_input: u64,
    /// Input tokens that neither read nor wrote the prompt cache.
    pub(crate) uncached_input: u64,
    pub(crate) cache_read_input: u64,
    pub(crate) cache_write_input: u64,
    /// Output tokens including reasoning.
    pub(crate) output: u64,
    /// The reasoning part of `output`, where the provider reports it.
    pub(crate) reasoning_output: u64,
}

impl Normalized {
    pub(crate) fn from_raw(agent: Agent, tokens: Tokens) -> Self {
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
                input.saturating_sub(cache_read_input + cache_write_input),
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
    pub(crate) fn non_cache_read(&self) -> u64 {
        self.total.saturating_sub(self.cache_read_input)
    }

    /// The share of input served from the prompt cache.
    pub(crate) fn cache_hit_rate(&self) -> Option<f64> {
        ratio(self.cache_read_input, self.total_input)
    }

    /// The counts with their derived `non_cache_read` and `cache_hit_rate`.
    pub(crate) fn view(&self) -> serde_json::Value {
        let mut view = serde_json::json!(self);
        view["non_cache_read"] = self.non_cache_read().into();
        view["cache_hit_rate"] = serde_json::json!(self.cache_hit_rate());
        view
    }

    pub(crate) fn add(&mut self, other: &Self) {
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
pub(crate) fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator > 0).then(|| round(numerator as f64 / denominator as f64))
}

/// Four decimal places keep JSON stable without hiding a meaningful change.
pub(crate) fn round(value: f64) -> f64 {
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
