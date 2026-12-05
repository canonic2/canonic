//! Literal word decoding for Shield's shell evaluation.

use super::{Dialect, Error};
pub(super) use shield_shell_syntax::{assignment, identifier};

pub(super) fn literal_words(source: &str, dialect: Dialect) -> Result<Option<Vec<String>>, Error> {
    Ok(shield_shell_syntax::literal_words(source, dialect)?)
}
