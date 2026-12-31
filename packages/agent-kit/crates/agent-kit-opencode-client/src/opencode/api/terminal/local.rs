//! Decode local terminal WebSocket messages. Replay and live output
//! arrive as text. One binary metadata frame
//! marks the end of replay and supplies the absolute UTF-16 position.
use super::Error;
use std::num::NonZeroUsize;

pub(super) const MAX_CURSOR: u64 = 9_007_199_254_740_991;

pub(super) fn validate(cursor: Option<i64>) -> Result<(), Error> {
    if cursor.is_some_and(|c| c != -1 && !u64::try_from(c).is_ok_and(|v| v <= MAX_CURSOR)) {
        return Err(Error::Parameters);
    }
    Ok(())
}

/// One socket. Never carry partial replay or write authority across reconnects.
pub struct LocalStream {
    state: Option<State>,
    limit: usize,
}

enum State {
    Replay {
        requested: Option<u64>,
        text: String,
    },
    Live(u64),
}

/// A contiguous retained tail. Reset the terminal or request a new
/// snapshot before appending if `missing` is nonzero.
pub struct LocalReplay {
    pub text: String,
    /// Number of UTF-16 units the server no longer retained after the
    /// requested position. Starting at the current end reports zero.
    pub missing: u64,
    /// Absolute position immediately after this replay.
    pub cursor: u64,
}

impl LocalStream {
    /// Supply the exact cursor used in the upgrade and the byte limit
    /// for replay as a whole and for each incoming frame.
    ///
    /// # Errors
    /// Rejects cursors outside the server's integer range.
    pub fn new(cursor: Option<i64>, limit: NonZeroUsize) -> Result<Self, Error> {
        validate(cursor)?;
        Ok(Self {
            state: Some(State::Replay {
                requested: u64::try_from(cursor.unwrap_or(0)).ok(),
                text: String::new(),
            }),
            limit: limit.get(),
        })
    }

    /// Buffer a replay chunk, returning `None`. For live data return the
    /// new absolute cursor. Deliver this chunk only in the latter case.
    ///
    /// # Errors
    /// A limit violation or impossible sequence retires the decoder.
    pub fn text(&mut self, chunk: &str) -> Result<Option<u64>, Error> {
        let state = self.state.take().ok_or(Error::Transport)?;
        if chunk.len() > self.limit {
            return Err(Error::Response);
        }
        match state {
            State::Replay {
                requested,
                mut text,
            } => {
                if requested.is_none() || text.len() > self.limit - chunk.len() {
                    return Err(Error::Response);
                }
                text.push_str(chunk);
                self.state = Some(State::Replay { requested, text });
                Ok(None)
            }
            State::Live(cursor) => {
                let next = cursor
                    .checked_add(units(chunk)?)
                    .filter(|&v| v <= MAX_CURSOR)
                    .ok_or(Error::Response)?;
                self.state = Some(State::Live(next));
                Ok(Some(next))
            }
        }
    }

    /// Accept one complete binary frame and release the buffered output.
    /// A connection lost before this marker has no confirmed replay.
    ///
    /// # Errors
    /// A duplicate, oversized, malformed or rewinding frame retires the decoder.
    pub fn metadata(&mut self, frame: &[u8]) -> Result<LocalReplay, Error> {
        let Some(State::Replay { requested, text }) = self.state.take() else {
            return Err(Error::Response);
        };
        if frame.len() > self.limit || frame.first() != Some(&0) {
            return Err(Error::Response);
        }
        let value: serde_json::Value =
            serde_json::from_slice(&frame[1..]).map_err(|_| Error::Response)?;
        let cursor = value["cursor"]
            .as_u64()
            .filter(|&v| v <= MAX_CURSOR)
            .ok_or(Error::Response)?;
        let missing = cursor
            .checked_sub(units(&text)?)
            .and_then(|start| start.checked_sub(requested.unwrap_or(cursor)))
            .ok_or(Error::Response)?;
        self.state = Some(State::Live(cursor));
        Ok(LocalReplay {
            text,
            missing,
            cursor,
        })
    }
}

fn units(text: &str) -> Result<u64, Error> {
    u64::try_from(text.encode_utf16().count()).map_err(|_| Error::Response)
}
