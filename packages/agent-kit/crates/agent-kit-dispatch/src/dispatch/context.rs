//! Explicit context transfer between provider sessions. The host approves
//! text, supplies annotations and renders the result for the destination.
//! Message references belong to one host-authorized thread revision.

pub mod files;
pub mod input;
pub mod search;

use super::{Entry, Role, Thread, stale};
use crate::relay::{Result, error};
pub use canonic_agent_kit_context::selection::*;

/// A UTF-8 fragment. The next offset is in bytes from the start of the text.
pub struct Fragment<'a> {
    pub role: Role,
    pub text: &'a str,
    pub next_offset: Option<usize>,
}

impl<S> Thread<S> {
    /// Read a saved message from the authorized thread. Recheck thread
    /// revision and disclosure for every fragment, including continuations.
    /// Missing and forbidden items return the same diagnostic.
    ///
    /// # Errors
    /// Refuses failed authorization, absent records, invalid offsets and
    /// limits below 4 bytes or above 256 KiB.
    pub fn read_message(
        &self,
        location: Location,
        offset: usize,
        limit: usize,
        approve: impl FnOnce(Location, &Entry) -> bool,
    ) -> Result<Fragment<'_>> {
        if !(4..=256 * 1024).contains(&limit) {
            return Err(error("agent_context", "Invalid message read limit"));
        }
        let entry = self
            .history
            .binary_search_by_key(&location.turn, |r| r.id)
            .ok()
            .and_then(|i| self.history[i].messages.get(location.index))
            .filter(|entry| approve(location, entry))
            .ok_or_else(stale)?;
        let text = entry.text.get(offset..).ok_or_else(stale)?;
        let length = text.floor_char_boundary(limit);
        Ok(Fragment {
            role: entry.role,
            text: &text[..length],
            next_offset: (length < text.len()).then_some(offset + length),
        })
    }
}
