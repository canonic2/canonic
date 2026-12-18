//! Sanitized counters from a bound native turn. Provider fields outside this
//! allowlist never enter a report.

use crate::features::reporting::{Coverage, Tokens};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Usage {
    pub(super) baseline: Option<Tokens>,
    claude: Option<Tokens>,
    acp: Tokens,
    pub(super) model: Option<String>,
}

/// Most distinct Claude API messages one turn keeps usage for.
const CLAUDE_MESSAGES: usize = 4_096;

/// Usage from Claude's `assistant` frames, kept for a turn that ends without
/// a `result`. Each API message counts once, with its latest usage, as
/// stream-JSON can repeat a message for each content block.
#[derive(Default)]
pub(super) struct ClaudeMessages {
    session: Option<String>,
    messages: std::collections::BTreeMap<String, (Tokens, Option<String>)>,
}

impl ClaudeMessages {
    pub(super) fn record(&mut self, frame: &Value) {
        match frame["type"].as_str() {
            // The relay binds the first `init`; so does this observer.
            Some("system") if frame["subtype"] == "init" && self.session.is_none() => {
                self.session = frame["session_id"]
                    .as_str()
                    .filter(|session| !session.is_empty())
                    .map(str::to_owned);
            }
            Some("assistant") if self.session.is_some() => self.message(frame),
            _ => {}
        }
    }

    fn message(&mut self, frame: &Value) {
        // Only the main thread: whether `result.usage` includes subagent
        // messages is unverified, and a partial count must not exceed it.
        if frame["session_id"].as_str() != self.session.as_deref()
            || !frame["parent_tool_use_id"].is_null()
        {
            return;
        }
        let message = &frame["message"];
        let usage = &message["usage"];
        let Some(id) = message["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            return;
        };
        let tokens = Tokens {
            input: usage["input_tokens"].as_u64(),
            output: usage["output_tokens"].as_u64(),
            cache_read_input: usage["cache_read_input_tokens"].as_u64(),
            cache_write_input: usage["cache_creation_input_tokens"].as_u64(),
            reasoning_output: None,
        };
        if tokens == Tokens::default()
            || (self.messages.len() >= CLAUDE_MESSAGES && !self.messages.contains_key(id))
        {
            return;
        }
        let model = message["model"]
            .as_str()
            .filter(|model| crate::features::reporting::model_label(model))
            .map(str::to_owned);
        self.messages.insert(id.to_owned(), (tokens, model));
    }

    /// The summed counters and the model when every message names the same one.
    pub(super) fn total(&self) -> (Tokens, Option<String>) {
        let mut total = Tokens::default();
        let mut models = std::collections::BTreeSet::new();
        for (tokens, model) in self.messages.values() {
            total = combine(total, *tokens, |sum, value| match (sum, value) {
                (Some(sum), Some(value)) => Some(sum.saturating_add(value)),
                (sum, value) => sum.or(value),
            });
            models.insert(model);
        }
        let model = if models.len() == 1 {
            models.pop_first().cloned().flatten()
        } else {
            None
        };
        (total, model)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct CodexSnapshots {
    total: Option<Tokens>,
    earliest: Tokens,
    observed: Tokens,
    regression: bool,
}

impl Usage {
    pub(super) fn codex(resumed: bool) -> Self {
        Self {
            baseline: (!resumed).then_some(Tokens {
                input: Some(0),
                output: Some(0),
                cache_read_input: Some(0),
                reasoning_output: Some(0),
                cache_write_input: None,
            }),
            ..Self::default()
        }
    }

    pub(super) fn codex_result(
        &self,
        snapshots: CodexSnapshots,
        complete: bool,
    ) -> (Tokens, Coverage) {
        let (Some(before), Some(after)) = (self.baseline, self.continuation(snapshots)) else {
            return (Tokens::default(), Coverage::Unknown);
        };
        let tokens = combine(before, after, |before, after| {
            before
                .zip(after)
                .and_then(|(before, after)| after.checked_sub(before))
        });
        let sealed = complete
            && [
                tokens.input,
                tokens.output,
                tokens.cache_read_input,
                tokens.reasoning_output,
            ]
            .iter()
            .all(Option::is_some);
        (tokens, coverage(tokens, sealed))
    }

    pub(super) fn continuation(&self, snapshots: CodexSnapshots) -> Option<Tokens> {
        snapshots.continuation().filter(|_| {
            self.baseline
                .is_none_or(|before| !decreased(before, snapshots.earliest))
        })
    }

    pub(super) fn claude_result(&mut self, result: &Value) {
        let usage = &result["usage"];
        let counters = Tokens {
            input: usage["input_tokens"].as_u64(),
            output: usage["output_tokens"].as_u64(),
            cache_read_input: usage["cache_read_input_tokens"].as_u64(),
            cache_write_input: usage["cache_creation_input_tokens"].as_u64(),
            reasoning_output: None,
        };
        self.model = result["modelUsage"].as_object().and_then(|models| {
            let (model, usage) = models.iter().next().filter(|_| models.len() == 1)?;
            (counters.input.is_some()
                && counters.output.is_some()
                && counters.input == usage["inputTokens"].as_u64()
                && counters.output == usage["outputTokens"].as_u64()
                && counters.cache_read_input == usage["cacheReadInputTokens"].as_u64()
                && counters.cache_write_input == usage["cacheCreationInputTokens"].as_u64())
            .then(|| model.clone())
        });
        self.claude = Some(counters);
    }

    /// The matching `result` is authoritative and can seal complete coverage.
    /// Without one, usage observed in `assistant` frames is at most partial.
    pub(super) fn claude_counters(
        &mut self,
        complete: bool,
        partial: impl FnOnce() -> (Tokens, Option<String>),
    ) -> (Tokens, Coverage, Option<String>) {
        let Some(tokens) = self.claude else {
            let (tokens, model) = partial();
            return (tokens, coverage(tokens, false), model);
        };
        let sealed = complete
            && [
                tokens.input,
                tokens.output,
                tokens.cache_read_input,
                tokens.cache_write_input,
            ]
            .iter()
            .all(Option::is_some);
        (tokens, coverage(tokens, sealed), self.model.take())
    }

    pub(super) fn acp_result(&mut self, result: &Value) {
        let usage = &result["usage"];
        self.acp = Tokens {
            input: usage["inputTokens"].as_u64(),
            output: usage["outputTokens"].as_u64(),
            cache_read_input: usage["cachedReadTokens"].as_u64(),
            cache_write_input: usage["cachedWriteTokens"].as_u64(),
            reasoning_output: usage["thoughtTokens"].as_u64(),
        };
    }

    pub(super) fn acp_counters(&self, complete: bool) -> (Tokens, Coverage) {
        let tokens = self.acp;
        let sealed = complete
            && [
                tokens.input,
                tokens.output,
                tokens.cache_read_input,
                tokens.cache_write_input,
                tokens.reasoning_output,
            ]
            .iter()
            .all(Option::is_some);
        (tokens, coverage(tokens, sealed))
    }
}

impl CodexSnapshots {
    pub(super) fn record(&mut self, value: &Value) {
        let next = Tokens {
            input: value["inputTokens"].as_u64(),
            output: value["outputTokens"].as_u64(),
            cache_read_input: value["cachedInputTokens"].as_u64(),
            reasoning_output: value["reasoningOutputTokens"].as_u64(),
            cache_write_input: None,
        };
        // Aggregate every snapshot before discarding it, including across
        // gaps. A caller parked at approval does not drain this observation.
        self.earliest = combine(self.earliest, next, Option::or);
        self.regression |= decreased(self.observed, next);
        self.observed = combine(next, self.observed, Option::or);
        self.total = Some(next);
    }

    pub(super) fn continuation(self) -> Option<Tokens> {
        self.total.filter(|_| !self.regression)
    }
}

fn decreased(before: Tokens, after: Tokens) -> bool {
    let mut decreased = false;
    combine(before, after, |before, after| {
        decreased |= before
            .zip(after)
            .is_some_and(|(before, after)| after < before);
        None
    });
    decreased
}

fn coverage(tokens: Tokens, sealed: bool) -> Coverage {
    if sealed {
        Coverage::Complete
    } else if tokens == Tokens::default() {
        Coverage::Unknown
    } else {
        Coverage::Partial
    }
}

fn combine(
    before: Tokens,
    after: Tokens,
    mut combine: impl FnMut(Option<u64>, Option<u64>) -> Option<u64>,
) -> Tokens {
    Tokens {
        input: combine(before.input, after.input),
        output: combine(before.output, after.output),
        cache_read_input: combine(before.cache_read_input, after.cache_read_input),
        cache_write_input: combine(before.cache_write_input, after.cache_write_input),
        reasoning_output: combine(before.reasoning_output, after.reasoning_output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_snapshot_gaps_cannot_hide_a_counter_reset_or_charge_an_unknown_baseline() {
        let initial = json!({"inputTokens":20,"outputTokens":5,"cachedInputTokens":3,"reasoningOutputTokens":1});
        let fresh = Usage::codex(false);
        let mut original = CodexSnapshots::default();
        original.record(&initial);
        assert_eq!(fresh.codex_result(original, false).1, Coverage::Partial);
        assert_eq!(fresh.codex_result(original, true).1, Coverage::Complete);
        let mut resumed = Usage::codex(true);
        resumed.baseline = original.continuation();
        let mut restarted = CodexSnapshots::default();
        restarted.record(&json!({"inputTokens":30,"outputTokens":7}));
        assert_eq!(resumed.codex_result(restarted, true).1, Coverage::Partial);
        assert_eq!(resumed.codex_result(restarted, true).0.input, Some(10));
        restarted.record(&json!({"outputTokens":8}));
        restarted.record(&json!({"inputTokens":25,"outputTokens":9}));
        assert_eq!(
            resumed.codex_result(restarted, true),
            (Tokens::default(), Coverage::Unknown)
        );
        let no_baseline = Usage::codex(true);
        assert_eq!(
            no_baseline.codex_result(original, true),
            (Tokens::default(), Coverage::Unknown)
        );
    }
}
