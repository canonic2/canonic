//! `test` string checks on command output, such as
//! `test "$(git rev-parse HEAD)" = abc1234`, decided by the commands inside.
use super::structure::{Span, Word};
use super::{
    Analysis, Coverage, Data, Decision, Error, Invocation, LiteralLaunch, Operation, ReportFacts,
    Request, State, budget,
};

impl Analysis<'_> {
    /// Decide a string check on command output by the commands inside it, when
    /// policy allows the check whatever that output is. Any other command is
    /// left to the caller.
    pub(super) fn output_comparison(
        &mut self,
        span: Span,
        words: &[Word],
        state: &mut State,
        depth: usize,
        piped: bool,
    ) -> Result<Option<Decision>, Error> {
        if state.cwd_unknown || !compares_output(words) {
            return Ok(None);
        }
        let Some(known) = self.known_prefix(words) else {
            return Ok(None);
        };
        if state.functions.contains_key(&known.executable) {
            return Ok(None);
        }
        // The source text stands in for the output, which is known only when
        // the command runs. The bound finds a rule the output could match.
        let written = Request {
            arguments: words[1..]
                .iter()
                .map(|word| word.literal.clone().unwrap_or_else(|| word.raw.clone()))
                .collect(),
            ..known.clone()
        };
        let evaluation = self.contextual_argv(
            &written,
            state,
            &LiteralLaunch {
                piped,
                ..Default::default()
            },
        )?;
        if evaluation.decision != Decision::Allow
            || !self
                .evaluator
                .evaluate_unknown_arguments(&known, self.checkpoint, true)?
                .unmatched_fallback()
        {
            return Ok(None);
        }
        let mut decision = Decision::Allow;
        for word in words {
            if word.literal.is_some() {
                let expanded = self.expansions(std::slice::from_ref(word), state, depth)?;
                decision = decision.max(expanded);
                continue;
            }
            for substitution in &word.substitutions {
                let (nested, branch) = self.nested_commands(substitution, state, depth)?;
                state.subshell_effects(&branch);
                decision = decision.max(nested);
            }
        }
        budget::measure(
            &evaluation,
            budget::MAX_EVIDENCE_BYTES.saturating_sub(self.evidence_bytes),
            self.checkpoint,
        )?;
        self.record(
            Operation::new(
                Coverage::ComparedOutput,
                Decision::Allow,
                Data::Invocation {
                    request: known,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Bound {
                        evaluation_model: "compared-command-output",
                        context: ReportFacts::cwd(true)
                            .environment(!state.environment_unknown)
                            .arguments(false),
                        rewrite: None,
                    }),
                },
            )
            .at(span),
        )?;
        state.command_outcomes();
        Ok(Some(decision))
    }
}

/// Whether these words are a `test` or `[` string check on command output. The
/// quoted output stays one argument, and it can only change whether the check
/// succeeds. File checks use it as a path, and zsh evaluates numeric operands,
/// so neither qualifies.
fn compares_output(words: &[Word]) -> bool {
    let operands = match words {
        [name, operands @ ..] if name.literal.as_deref() == Some("test") => operands,
        [name, operands @ .., end]
            if name.literal.as_deref() == Some("[") && end.literal.as_deref() == Some("]") =>
        {
            operands
        }
        _ => return false,
    };
    let operands = match operands {
        [not, rest @ ..] if not.literal.as_deref() == Some("!") => rest,
        _ => operands,
    };
    let compared: &[&Word] = match operands {
        [left, comparison, right]
            if matches!(comparison.literal.as_deref(), Some("=" | "==" | "!=")) =>
        {
            &[left, right]
        }
        [check, output] if matches!(check.literal.as_deref(), Some("-n" | "-z")) => &[output],
        _ => return false,
    };
    compared.iter().any(|word| word.literal.is_none())
        && compared
            .iter()
            .all(|word| word.literal.is_some() || quoted_output(word))
}

/// A single double-quoted word whose only expansions are command substitutions.
fn quoted_output(word: &Word) -> bool {
    matches!(word.fragments.as_slice(), [fragment] if fragment.kind == "double-quoted")
        && !word.substitutions.is_empty()
        && word.substitutions.iter().all(|substitution| {
            matches!(
                substitution.kind,
                "command-substitution" | "backtick-substitution"
            )
        })
        && plain_around_substitutions(word).unwrap_or(false)
}

/// Whether the text outside the substitutions expands nothing.
fn plain_around_substitutions(word: &Word) -> Option<bool> {
    let plain = |text: &str| !text.contains(['$', '`']);
    let mut at = 0;
    for substitution in &word.substitutions {
        let start = substitution.span.start.checked_sub(word.span.start)?;
        if !plain(word.raw.get(at..start)?) {
            return Some(false);
        }
        at = substitution.span.end.checked_sub(word.span.start)?;
    }
    word.raw.get(at..).map(plain)
}
