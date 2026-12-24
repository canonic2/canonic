//! Locate messages without exposing their bodies or host checkpoints.
use super::{Entry, Location, Thread};
use crate::{
    dispatch::workspace::search::{self, Match},
    relay::{Result, error},
};
use std::borrow::Cow;

/// First occurrence in one authorized message. Columns and byte offset
/// refer to the text supplied by the host for this query.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub message: Location,
    pub position: search::Location,
    pub offset: usize,
}

/// A forward-only search of committed messages in one immutable thread.
/// Keep this cursor local to the approved thread revision and audience.
pub struct Messages<'a, S, F> {
    thread: &'a Thread<S>,
    matcher: search::Matcher<'a>,
    view: F,
    record: usize,
    index: usize,
}

impl<'a, S> Thread<S> {
    /// Search the text the recipient may see. Return `None` for hidden
    /// entries. Supply the original text for raw byte offsets or rendered
    /// text for highlights that cross inline markup.
    ///
    /// # Errors
    /// Refuses an empty, multiline or oversized pattern.
    pub fn search_messages<F>(&'a self, pattern: Match<'a>, view: F) -> Result<Messages<'a, S, F>>
    where
        F: FnMut(Location, &'a Entry) -> Option<Cow<'a, str>>,
    {
        Ok(Messages {
            thread: self,
            matcher: pattern.prepare()?,
            view,
            record: 0,
            index: 0,
        })
    }
}

impl<'a, S, F> Messages<'a, S, F>
where
    F: FnMut(Location, &'a Entry) -> Option<Cow<'a, str>>,
{
    /// One hit per message in turn and entry order. A full page may be
    /// followed by an empty one. Resume on this cursor without rescanning.
    ///
    /// # Errors
    /// Rejects a limit outside 1 through 100 before reading any entries.
    pub fn page(&mut self, limit: usize) -> Result<Vec<Hit>> {
        if !(1..=100).contains(&limit) {
            return Err(error("agent_context", "Invalid message search limit"));
        }
        let mut hits = Vec::new();
        while let Some(record) = self.thread.history.get(self.record) {
            while let Some(entry) = record.messages.get(self.index) {
                let message = Location {
                    turn: record.id,
                    index: self.index,
                };
                self.index += 1;
                if let Some(text) = (self.view)(message, entry) {
                    self.matcher.visit(&text, None, |position, offset| {
                        hits.push(Hit {
                            message,
                            position,
                            offset,
                        });
                        true
                    });
                    if hits.len() == limit {
                        return Ok(hits);
                    }
                }
            }
            self.record += 1;
            self.index = 0;
        }
        Ok(hits)
    }
}
