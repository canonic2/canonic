//! A bounded raw stream for reconnecting clients. Neither the contents
//! nor the local cursor authorize access. Keep each buffer private.
use super::{Error, Window};
use memchr::memchr_iter;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Copy)]
pub struct Retention {
    pub bytes: usize,
    /// A final unterminated row counts as a line.
    pub lines: usize,
}

impl Retention {
    /// Opt into the documented T3 Code server scrollback budgets.
    pub const T3: Self = Self {
        bytes: 8 * 1024 * 1024,
        lines: 5000,
    };
}

/// Local continuation, bound to one buffer until the next reset.
#[derive(Clone)]
pub struct Cursor {
    generation: Arc<()>,
    offset: u64,
}

/// Raw text, possibly including partial terminal escape sequences. Render
/// through a terminal emulator or an appropriate host sanitizer.
pub struct Read {
    pub text: String,
    pub truncated: bool,
    pub next: Option<Cursor>,
}

pub struct History {
    limits: Retention,
    bytes: VecDeque<u8>,
    breaks: VecDeque<u64>,
    end: u64,
    generation: Arc<()>,
    closed: bool,
}

impl History {
    #[must_use]
    pub fn new(limits: Retention) -> Self {
        Self {
            limits,
            bytes: VecDeque::new(),
            breaks: VecDeque::new(),
            end: 0,
            generation: Arc::new(()),
            closed: false,
        }
    }

    /// Clear output and invalidate every prior cursor. Use this after
    /// restarting the process or resuming after a private interval.
    pub fn reset(&mut self) {
        *self = Self::new(self.limits);
    }

    /// Accept only observed bytes from this terminal. Retain the smaller
    /// suffix allowed by the byte budget and the number of lines.
    ///
    /// # Errors
    /// Refuses a closed stream and absolute byte offset overflow.
    pub fn append(&mut self, input: &[u8]) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        if input.is_empty() {
            return Ok(());
        }
        let end = self
            .end
            .checked_add(input.len() as u64)
            .ok_or(Error::Overflow)?;
        let start = self.end - self.bytes.len() as u64;
        let mut keep = start.max(end.saturating_sub(self.limits.bytes as u64));
        if self.limits.lines == 0 {
            keep = end;
        }
        while self.breaks.front().is_some_and(|offset| *offset <= keep) {
            self.breaks.pop_front();
        }
        let partial = usize::from(!input.ends_with(b"\n"));
        let complete = self.limits.lines.saturating_sub(partial);
        // Byte-only consumers need no newline index.
        let suffix = if self.limits.lines == usize::MAX {
            input.len()
        } else {
            usize::try_from(keep.saturating_sub(self.end)).map_err(|_| Error::Overflow)?
        };
        for index in memchr_iter(b'\n', &input[suffix..]) {
            self.breaks
                .push_back(self.end + (suffix + index + 1) as u64);
            if self.breaks.len() > complete {
                keep = self.breaks.pop_front().ok_or(Error::Overflow)?;
            }
        }
        // Adding only a partial line can displace a previously complete row.
        if self.breaks.len() > complete {
            keep = self.breaks.pop_front().ok_or(Error::Overflow)?;
        }
        let old = usize::try_from(keep.min(self.end) - start).map_err(|_| Error::Overflow)?;
        let new = usize::try_from(keep.saturating_sub(self.end)).map_err(|_| Error::Overflow)?;
        self.bytes.drain(..old);
        self.bytes.extend(&input[new..]);
        self.end = end;
        Ok(())
    }

    /// Release the last incomplete UTF-8 character as replacement text.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Raw bytes retained, before lossy decoding and frame limits.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Evict up to this many bytes under a shared budget without changing
    /// the stream's future limits. Cursors still use absolute byte offsets.
    /// Return the number of raw bytes discarded.
    pub fn discard_prefix(&mut self, bytes: usize) -> usize {
        let count = bytes.min(self.bytes.len());
        if count == 0 {
            return 0;
        }
        self.bytes.drain(..count);
        let start = self.end - self.bytes.len() as u64;
        while self.breaks.front().is_some_and(|offset| *offset <= start) {
            self.breaks.pop_front();
        }
        if self.bytes.len() <= self.bytes.capacity() / 2 {
            self.bytes.shrink_to_fit();
        }
        if self.breaks.len() <= self.breaks.capacity() / 2 {
            self.breaks.shrink_to_fit();
        }
        count
    }

    /// The retained suffix as text within the original byte cap. Skip
    /// continuation bytes if eviction split the first character. Replacement
    /// text for malformed bytes also counts against the cap.
    #[must_use]
    pub fn tail(&self) -> (String, bool) {
        let mut lost = self.end > self.bytes.len() as u64;
        let bytes: Vec<_> = self
            .bytes
            .iter()
            .copied()
            .skip_while(|b| lost && *b & 0xc0 == 0x80)
            .collect();
        let end = Window {
            start: 0,
            bytes: &bytes,
            closed: self.closed,
        }
        .available();
        let mut text = String::from_utf8_lossy(&bytes[..end]).into_owned();
        if text.len() > self.limits.bytes {
            let start = text.ceil_char_boundary(text.len() - self.limits.bytes);
            text.drain(..start);
            lost = true;
        }
        (text, lost)
    }

    /// Start with `None` or continue from the previous read. Report
    /// truncation when the start or a requested offset has been evicted.
    ///
    /// # Errors
    /// Refuses a stale or unrelated cursor and limits below four bytes.
    pub fn read(&self, cursor: Option<&Cursor>, limit: usize) -> Result<Read, Error> {
        if cursor.is_some_and(|c| !Arc::ptr_eq(&self.generation, &c.generation)) {
            return Err(Error::InvalidCursor);
        }
        let cursor = cursor.map_or(0, |c| c.offset);
        let base = self.end - self.bytes.len() as u64;
        let start = cursor.max(base);
        let from = usize::try_from(start - base).map_err(|_| Error::Overflow)?;
        // A page may straddle the ring boundary. Copy only the requested
        // region instead of rotating all retained bytes on each read.
        let to = from.saturating_add(limit).min(self.bytes.len());
        let bytes: Vec<_> = self.bytes.range(from..to).copied().collect();
        let page = Window {
            start,
            bytes: &bytes,
            closed: self.closed && to == self.bytes.len(),
        }
        .page(Some(cursor), limit)?;
        Ok(Read {
            text: page.text.into_owned(),
            truncated: page.truncated,
            next: page.next.map(|offset| Cursor {
                generation: Arc::clone(&self.generation),
                offset,
            }),
        })
    }
}
