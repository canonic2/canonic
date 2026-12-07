//! Adapts bounded syntax parsing to Shield's interruption and evidence contracts.

use super::{Dialect, Error};
use shield_shell_syntax as syntax;
use std::cell::Cell;

pub(super) mod evidence;
use syntax::HereDoc;
pub(super) use syntax::{CaseArm, Node, Redirection, Span, Substitution, Word, heredoc_span};

impl From<syntax::Error> for Error {
    fn from(error: syntax::Error) -> Self {
        match error {
            syntax::Error::Contract(reason) => Self::Contract(reason),
            syntax::Error::Limit => Self::Limit,
            syntax::Error::Interrupted => Self::Interrupted,
        }
    }
}

fn with_checkpoint<T>(
    checkpoint: &dyn Fn() -> Result<(), Error>,
    parse: impl FnOnce(&dyn Fn() -> Result<(), syntax::Error>) -> Result<T, syntax::Error>,
) -> Result<T, Error> {
    let failure = Cell::new(None);
    parse(&|| {
        checkpoint().map_err(|error| {
            failure.set(Some(error));
            syntax::Error::Interrupted
        })
    })
    .map_err(|error| failure.take().unwrap_or_else(|| error.into()))
}

pub(super) fn parse(
    source: &str,
    dialect: Dialect,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Node, Error> {
    with_checkpoint(checkpoint, |check| syntax::parse(source, dialect, check))
}

pub(super) fn heredoc_substitutions(
    raw: &str,
    offset: usize,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Vec<Substitution>, Error> {
    with_checkpoint(checkpoint, |check| {
        syntax::heredoc_substitutions(raw, offset, check)
    })
}
