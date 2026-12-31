use super::{FRAME_BYTES, Failure};
use crate::sessions::{Error, sse::Decoder};
use serde_json::Value;
use std::{collections::VecDeque, io::Read};

/// The host binds the response body to the original request deadline.
/// Consume a bounded number of bytes even if no event terminates.
pub(super) struct Stream<B> {
    body: B,
    decoder: Decoder,
    queue: VecDeque<Value>,
    budget: usize,
    remaining: usize,
}

impl<B: Read> Stream<B> {
    pub(super) fn new(body: B) -> Self {
        Self {
            body,
            decoder: Decoder::default(),
            queue: VecDeque::new(),
            budget: 16 * FRAME_BYTES,
            remaining: 128,
        }
    }

    /// Long-lived subscriptions bound work per delivered event. Ordinary
    /// requests share one budget across all interleaved input and replies.
    pub(super) fn listen(&mut self) -> Result<Value, Failure> {
        self.budget = 16 * FRAME_BYTES;
        self.remaining = 128;
        self.next()
    }

    pub(super) fn next(&mut self) -> Result<Value, Failure> {
        loop {
            if let Some(message) = self.queue.pop_front() {
                return Ok(message);
            }
            let mut bytes = [0u8; 8192];
            let size = self
                .body
                .read(&mut bytes)
                .map_err(|_| Failure::Unavailable)?;
            if size == 0 {
                return Err(Failure::Unavailable);
            }
            self.budget = self.budget.checked_sub(size).ok_or(Failure::Unavailable)?;
            self.decoder.feed(&bytes[..size], |event| {
                self.remaining = self.remaining.checked_sub(1).ok_or(Error::Limit)?;
                if event.data.is_empty() {
                    return Ok(());
                }
                if event.kind != "message" {
                    return Err(Error::Response);
                }
                let frame = canonic_mcp_kit::json::parse(event.data.as_bytes(), FRAME_BYTES)
                    .map_err(|_| Error::Response)?;
                self.queue.push_back(frame);
                Ok(())
            })?;
        }
    }

    pub(super) fn terminal(&self) -> bool {
        self.queue.is_empty()
    }

    pub(super) fn body(&mut self) -> &mut B {
        &mut self.body
    }
}
