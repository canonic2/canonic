//! Bounded pages of file names.

use crate::{Error, Result, name};
use std::collections::BTreeSet;

/// How many names one [`Page`] may hold: 1 through 100, and 50 by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageLimit(usize);

impl PageLimit {
    /// The largest limit.
    pub const MAX: Self = Self(100);

    /// Use `limit` names for each page.
    ///
    /// # Errors
    /// Returns [`Error::InvalidLimit`] for 0 and for more than 100.
    pub fn new(limit: usize) -> Result<Self> {
        if (1..=Self::MAX.0).contains(&limit) {
            Ok(Self(limit))
        } else {
            Err(Error::InvalidLimit(limit))
        }
    }
}

impl Default for PageLimit {
    fn default() -> Self {
        Self(50)
    }
}

/// Some of the file names in a folder, in alphabetical order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The names on this page.
    pub names: Vec<String>,
    /// Pass this as `after` to read the next page. `None` on the last page.
    pub next: Option<String>,
}

/// Collects the first names after a position while a folder is read, without
/// keeping the rest.
pub(crate) struct Collector<'a> {
    after: Option<&'a str>,
    limit: usize,
    names: BTreeSet<String>,
}

impl<'a> Collector<'a> {
    pub(crate) fn new(after: Option<&'a str>, limit: PageLimit) -> Result<Self> {
        Ok(Self {
            after: after.map(name::segment).transpose()?,
            limit: limit.0,
            names: BTreeSet::new(),
        })
    }

    pub(crate) fn add(&mut self, name: String) {
        if self.after.is_some_and(|after| name.as_str() <= after) {
            return;
        }
        self.names.insert(name);
        // One name past the limit shows that another page follows.
        if self.names.len() > self.limit + 1 {
            self.names.pop_last();
        }
    }

    pub(crate) fn finish(mut self) -> Page {
        let more = self.names.len() > self.limit;
        if more {
            self.names.pop_last();
        }
        let next = self.names.last().filter(|_| more).cloned();
        Page {
            names: self.names.into_iter().collect(),
            next,
        }
    }
}
