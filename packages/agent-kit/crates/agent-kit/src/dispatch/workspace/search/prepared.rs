use super::{Matcher, Query};
use crate::relay::Result;
use std::{borrow::Cow, num::NonZeroUsize, path::Path};

pub(super) enum Prepared<'a> {
    Literal(&'a str),
    Mention(Cow<'a, str>),
    Contents(Matcher<'a>, Option<NonZeroUsize>),
}

// Treat the prefix as composer syntax only. Candidate names are never
// reconstructed from the input, joined to it or resolved against it.
fn mention(mut text: &str) -> &str {
    while let Some(rest) = text
        .strip_prefix("./")
        .or_else(|| text.strip_prefix("../"))
        .or_else(|| text.strip_prefix('/'))
    {
        text = rest;
    }
    text
}

fn separators(text: &str) -> Cow<'_, str> {
    if cfg!(windows) && text.contains('\\') {
        Cow::Owned(text.replace('\\', "/"))
    } else {
        Cow::Borrowed(text)
    }
}

impl<'a> Prepared<'a> {
    pub(super) fn new(query: Query<'a>) -> Result<Self> {
        Ok(match query {
            Query::Paths(text) => Self::Literal(text),
            Query::Mention(text) => {
                let text = match separators(text) {
                    Cow::Borrowed(raw) => Cow::Borrowed(mention(raw)),
                    Cow::Owned(normalized) => Cow::Owned(mention(&normalized).to_owned()),
                };
                Self::Mention(text)
            }
            Query::Contents(pattern) => Self::Contents(pattern.prepare()?, None),
            Query::Preview { pattern, columns } => {
                Self::Contents(pattern.prepare()?, Some(columns))
            }
        })
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        path.to_str().is_some_and(|name| match self {
            Self::Literal(needle) => name.contains(*needle),
            Self::Mention(needle) => {
                !needle.starts_with(char::is_whitespace)
                    && separators(name).contains(needle.as_ref())
            }
            Self::Contents(..) => false,
        })
    }
}
