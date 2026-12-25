//! Incremental server-sent events. The host owns reconnection and decides
//! whether a request is safe to retry. A cursor is scoped to its source.
use crate::Error;
use std::time::Duration;

pub struct Event {
    pub kind: String,
    pub data: String,
}

/// A bounded decoder for an arbitrary number of records, including CR, LF,
/// CRLF and multiline data. Only a blank line commits a new replay cursor.
#[derive(Default)]
pub struct Decoder {
    line: Vec<u8>,
    size: usize,
    cr: bool,
    started: bool,
    failed: bool,
    data: String,
    kind: String,
    id: Option<String>,
    cursor: Option<String>,
    retry: Option<Duration>,
}

impl Decoder {
    #[must_use]
    pub fn last_event_id(&self) -> Option<&str> {
        self.cursor.as_deref().filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry
    }

    /// # Errors
    /// Invalid UTF-8, a record over one MiB or a consumer error stops decoding.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(Event) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Response);
        }
        self.failed = true;
        for &byte in bytes {
            let skip = self.cr && byte == b'\n';
            self.cr = byte == b'\r';
            if skip {
                continue;
            }
            self.size += 1;
            if self.size > 1024 * 1024 {
                return Err(Error::Limit);
            }
            if matches!(byte, b'\r' | b'\n') {
                self.complete_line(&mut emit)?;
                self.line.clear();
            } else {
                self.line.push(byte);
            }
        }
        self.failed = false;
        Ok(())
    }

    fn complete_line(
        &mut self,
        emit: &mut impl FnMut(Event) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut line = std::str::from_utf8(&self.line).map_err(|_| Error::Response)?;
        if !self.started {
            self.started = true;
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
        }
        if line.is_empty() {
            self.size = 0;
            if !self.data.is_empty() {
                self.data.pop();
                let mut kind = std::mem::take(&mut self.kind);
                if kind.is_empty() {
                    kind = "message".into();
                }
                emit(Event {
                    kind,
                    data: std::mem::take(&mut self.data),
                })?;
            }
            self.kind.clear();
            if let Some(id) = self.id.take() {
                self.cursor = Some(id);
            }
            return Ok(());
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(key, value)| {
            (key, value.strip_prefix(' ').unwrap_or(value))
        });
        match field {
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => value.clone_into(&mut self.kind),
            "id" if !value.contains('\0') => self.id = Some(value.into()),
            "retry" if value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(ms) = value.parse() {
                    self.retry = Some(Duration::from_millis(ms));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// # Errors
    /// Rejects failed streams and truncated records. Long-lived subscribers can
    /// reconnect from the previous committed cursor without accepting a partial event.
    pub fn finish(self) -> Result<(), Error> {
        if self.failed || self.size != 0 {
            Err(Error::Response)
        } else {
            Ok(())
        }
    }
}
