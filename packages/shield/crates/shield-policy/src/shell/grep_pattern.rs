//! `grep` searches whose pattern comes from a variable, such as
//! `grep -e "$name" notes.md`. The value is known only when grep runs, but it
//! can only be the text to search for, so policy decides the paths and options.
use super::structure::{Span, Word};
use super::{
    Analysis, ArgumentRewrite, Coverage, Data, Decision, Error, Invocation, Operation, ReportFacts,
    Request, State, expansion,
};
use crate::location::{UnknownPattern, grep_unknown_patterns};
use std::path::Path;

impl Analysis<'_> {
    /// Decide a search whose only unknown words are its patterns when policy
    /// allows or denies it whatever they hold. Records nothing otherwise.
    pub(super) fn unknown_search_pattern(
        &mut self,
        span: Span,
        words: &[Word],
        state: &mut State,
        piped: bool,
    ) -> Result<Option<Decision>, Error> {
        if state.cwd_unknown {
            return Ok(None);
        }
        let (Some((arguments, UnknownPattern::Certain)), Some(executable)) =
            (patterns(words, &self.context.cwd), words[0].literal.clone())
        else {
            return Ok(None);
        };
        let written = Request {
            executable,
            arguments,
            ..self.context.clone()
        };
        // An Ask keeps the review of the unknown word.
        let Some(evaluation) = self
            .evaluated_for_any_value(words, &written, state, piped)?
            .filter(|evaluation| evaluation.decision != Decision::Ask)
        else {
            return Ok(None);
        };
        let decision = evaluation.decision;
        self.record(
            Operation::new(
                Coverage::UnknownSearchPattern,
                decision,
                Data::Invocation {
                    request: written,
                    evaluation: Box::new(evaluation),
                    detail: Box::new(Invocation::Bound {
                        evaluation_model: "unknown-search-pattern",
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

/// How to write a search whose pattern grep could read as an option.
pub(super) fn rewrite(words: &[Word], cwd: &str) -> Option<ArgumentRewrite> {
    let (_, UnknownPattern::UnlessOption) = patterns(words, cwd)? else {
        return None;
    };
    let pattern = words.iter().find(|word| word.literal.is_none())?;
    Some(ArgumentRewrite::MarkPattern(pattern.raw.clone()))
}

/// The arguments of a grep whose unknown words can only be its patterns, with
/// their source text in place of each value. One double-quoted variable stays
/// one argument.
fn patterns(words: &[Word], cwd: &str) -> Option<(Vec<String>, UnknownPattern)> {
    let (name, words) = words.split_first()?;
    if !expansion::names_grep(name) {
        return None;
    }
    let mut unknown = Vec::new();
    let mut arguments = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        arguments.push(if let Some(literal) = &word.literal {
            literal.clone()
        } else {
            unknown.push(index);
            expansion::quoted_variable(word)?.to_owned()
        });
    }
    let found = grep_unknown_patterns(&arguments, &unknown, Path::new(cwd))?;
    Some((arguments, found))
}
