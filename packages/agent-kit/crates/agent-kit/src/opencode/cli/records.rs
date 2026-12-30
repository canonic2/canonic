//! Decode newline-delimited native output without projecting fields.
use super::Error;
use serde_json::Value;

/// One bounded run. Discard this decoder after a malformed or oversized
/// record. A record budget includes the line terminator when present.
pub struct Records {
    record: usize,
    remaining: usize,
    pending: Vec<u8>,
    failed: bool,
}

impl Records {
    #[must_use]
    pub fn new(record_bytes: usize, total_bytes: usize) -> Self {
        Self {
            record: record_bytes,
            remaining: total_bytes,
            pending: Vec::new(),
            failed: false,
        }
    }

    fn emit(&mut self, receive: &mut impl FnMut(Value)) -> Result<(), Error> {
        if !self.pending.iter().all(u8::is_ascii_whitespace) {
            let value = serde_json::from_slice(&self.pending).map_err(|_| Error::Output)?;
            receive(value);
        }
        self.pending.clear();
        Ok(())
    }

    /// Feed an arbitrary chunk, including a split UTF-8 sequence.
    ///
    /// # Errors
    /// Exceeding either budget or invalid JSON permanently ends decoding.
    /// Earlier records may already have reached the receiver.
    pub fn push(&mut self, bytes: &[u8], mut receive: impl FnMut(Value)) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Output);
        }
        self.failed = true;
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            self.remaining = self.remaining.checked_sub(part.len()).ok_or(Error::Limit)?;
            if part.len() > self.record.saturating_sub(self.pending.len()) {
                return Err(Error::Limit);
            }
            self.pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.emit(&mut receive)?;
            }
        }
        self.failed = false;
        Ok(())
    }

    /// Accept a final record without a newline.
    ///
    /// # Errors
    /// Rejects incomplete JSON or a previous failure.
    pub fn finish(mut self, mut receive: impl FnMut(Value)) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Output);
        }
        self.emit(&mut receive)
    }
}
