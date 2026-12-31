//! Borrow a window of raw terminal output and continue reading by byte
//! offset. Bind offsets to the owning terminal and generation in the host.
//! The text can include untrusted terminal control sequences.
mod history;
pub use history::{Cursor, History, Read, Retention};
use std::borrow::Cow;

#[derive(Clone, Copy)]
pub struct Window<'a> {
    pub start: u64,
    pub bytes: &'a [u8],
    pub closed: bool,
}

pub struct Page<'a> {
    pub text: Cow<'a, str>,
    pub truncated: bool,
    pub next: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Terminal output is closed")]
    Closed,
    #[error("Invalid terminal cursor")]
    InvalidCursor,
    #[error("Terminal pages require at least four bytes")]
    InvalidLimit,
    #[error("Terminal offset exceeds its supported range")]
    Overflow,
}

// A malformed byte earlier in the buffer must not mask a split character.
fn complete(bytes: &[u8]) -> usize {
    let end = bytes.len();
    let mut at = end.saturating_sub(1);
    let floor = end.saturating_sub(4);
    while at > floor && bytes[at] & 0xc0 == 0x80 {
        at -= 1;
    }
    if std::str::from_utf8(&bytes[at..]).is_err_and(|e| e.error_len().is_none()) {
        at
    } else {
        end
    }
}

impl<'a> Window<'a> {
    /// Delay an incomplete trailing character until completion or close.
    #[must_use]
    pub fn available(self) -> usize {
        if self.closed {
            self.bytes.len()
        } else {
            complete(self.bytes)
        }
    }

    /// An old cursor resumes at the first retained byte and reports loss.
    /// Count original bytes, including malformed ones. A live reader can
    /// poll the returned cursor again even when no new data is available.
    ///
    /// # Errors
    /// Rejects a future cursor, offset overflow and limits below four bytes.
    pub fn page(self, cursor: Option<u64>, limit: usize) -> Result<Page<'a>, Error> {
        if limit < 4 {
            return Err(Error::InvalidLimit);
        }
        let end = self
            .start
            .checked_add(self.bytes.len() as u64)
            .ok_or(Error::Overflow)?;
        let cursor = cursor.unwrap_or(self.start);
        if cursor > end {
            return Err(Error::InvalidCursor);
        }
        let offset =
            usize::try_from(cursor.saturating_sub(self.start)).map_err(|_| Error::Overflow)?;
        let available = self.available().max(offset);
        let mut next = offset.saturating_add(limit).min(available);
        if next < available {
            next = offset + complete(&self.bytes[offset..next]);
        }
        Ok(Page {
            text: String::from_utf8_lossy(&self.bytes[offset..next]),
            truncated: cursor < self.start,
            next: (next < available || !self.closed).then_some(self.start + next as u64),
        })
    }
}
