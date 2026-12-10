//! Sanitized counters from a bound native turn. Provider fields outside this
//! allowlist never enter a report.

use crate::features::reporting::{Coverage, Tokens};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Usage {
    pub(super) baseline: Option<Tokens>,
    claude: Tokens,
    acp: Tokens,
    pub(super) model: Option<String>,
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
        self.claude = counters;
    }

    pub(super) fn claude_counters(&self, complete: bool) -> (Tokens, Coverage) {
        let tokens = self.claude;
        let sealed = complete
            && [
                tokens.input,
                tokens.output,
                tokens.cache_read_input,
                tokens.cache_write_input,
            ]
            .iter()
            .all(Option::is_some);
        (tokens, coverage(tokens, sealed))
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
