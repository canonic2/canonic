//! Only prepare conditional writes. Each accepted fragment requires an
//! explicit receipt before the caller may prepare the next one.
use super::{Feed, Status, invalid};
use crate::relay::Result;
use serde_json::{Value, json};
use std::sync::Arc;

const MAX_UNITS: usize = 65_536;
const START: &str = "\x1b[200~";
const END: &str = "\x1b[201~";

/// Exact host-selected data. Only `Paste` adds bracket markers. Never
/// derive a reply from observed output without a host decision.
#[derive(Clone, Copy)]
pub enum Input<'a> {
    Text(&'a str),
    Paste(&'a str),
    Reply(&'a str),
    Binary(&'a [u8]),
}

/// A payload and its private delivery identity. Correlate the RPC result
/// with this exact fragment. Keep unconfirmed fragments private.
pub struct Fragment {
    token: Arc<()>,
    data: Value,
}

impl Fragment {
    #[must_use]
    pub fn params(&self) -> &Value {
        &self.data
    }
}

/// One exclusive transfer. After an ambiguous write, disconnect and
/// reconcile the remote process. Dropping this does not acknowledge it.
pub struct Write<'a> {
    owner: Arc<()>,
    pid: u32,
    remaining: Input<'a>,
    started: bool,
    pending: Option<Arc<()>>,
    last: bool,
}

impl Feed {
    /// Authorize this exact session and data before starting a transfer.
    ///
    /// # Errors
    /// Refuses empty input, overlapping transfers, stale observation and
    /// peers without conditional PID checks.
    pub fn write<'a>(&mut self, data: Input<'a>) -> Result<Write<'a>> {
        let pid = self.checked_pid()?;
        if self.busy
            || matches!(
                data,
                Input::Text("") | Input::Paste("") | Input::Reply("") | Input::Binary([])
            )
        {
            return Err(invalid());
        }
        self.busy = true;
        Ok(Write {
            owner: Arc::clone(&self.writable),
            pid,
            remaining: data,
            started: false,
            pending: None,
            last: false,
        })
    }

    fn checked_pid(&self) -> Result<u32> {
        let view = self.view().ok_or_else(invalid)?;
        if view.status != Status::Running || !view.supports_conditional_writes {
            return Err(invalid());
        }
        view.pid.ok_or_else(invalid)
    }

    pub(super) fn revoke(&mut self) {
        self.writable = Arc::default();
        self.busy = false;
    }
}

impl Write<'_> {
    fn check(&self, feed: &Feed) -> Result<()> {
        if !feed.busy
            || !Arc::ptr_eq(&feed.writable, &self.owner)
            || feed.checked_pid()? != self.pid
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Return the next `terminal.write` payload. Deliver it at most once.
    ///
    /// # Errors
    /// Rejects a late transfer, a missing receipt or an exhausted input.
    pub fn prepare(&mut self, feed: &Feed) -> Result<Fragment> {
        self.check(feed)?;
        if self.pending.is_some() || self.last {
            return Err(invalid());
        }
        let mut fields = json!({"expectedPid":self.pid});
        let mut data = String::new();
        let paste = matches!(self.remaining, Input::Paste(_));
        if paste && !self.started {
            data.push_str(START);
        }
        match &mut self.remaining {
            Input::Binary(bytes) => {
                let (block, rest) = bytes.split_at(bytes.len().min(MAX_UNITS));
                data.extend(block.iter().copied().map(char::from));
                *bytes = rest;
                self.last = rest.is_empty();
                fields["binary"] = json!(true);
            }
            Input::Text(text) | Input::Reply(text) | Input::Paste(text) => {
                let mut units = data.len();
                let end = text
                    .char_indices()
                    .find_map(|(index, ch)| {
                        units += ch.len_utf16();
                        (units > MAX_UNITS).then_some(index)
                    })
                    .unwrap_or(text.len());
                data.push_str(&text[..end]);
                *text = &text[end..];
                self.last = text.is_empty() && (!paste || units + END.len() <= MAX_UNITS);
                if paste && self.last {
                    data.push_str(END);
                }
            }
        }
        if matches!(self.remaining, Input::Reply(_)) {
            fields["reply"] = json!(true);
        }
        if self.started || !self.last {
            let phase = if !self.started {
                "start"
            } else if self.last {
                "end"
            } else {
                "continue"
            };
            fields[if paste {
                "bracketedPaste"
            } else {
                "plainWrite"
            }] = json!(phase);
        }
        fields["data"] = Value::String(data);
        self.started = true;
        Ok(self.bind(feed.target(fields)))
    }

    fn bind(&mut self, data: Value) -> Fragment {
        let token = Arc::default();
        self.pending = Some(Arc::clone(&token));
        Fragment { token, data }
    }

    /// Record a successful receipt. True releases the transfer after its
    /// final fragment. Never use this to recover from an uncertain delivery.
    ///
    /// # Errors
    /// Rejects duplicate or uncorrelated receipts.
    pub fn delivered(&mut self, feed: &mut Feed, fragment: &Fragment) -> Result<bool> {
        self.check(feed)?;
        if !self
            .pending
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, &fragment.token))
        {
            return Err(invalid());
        }
        self.pending = None;
        if self.last {
            feed.revoke();
        }
        Ok(self.last)
    }

    /// End a multipart write between acknowledged fragments. Deliver the
    /// returned `terminal.write` once and confirm with `delivered`.
    ///
    /// # Errors
    /// Refuses to target a replacement process or abandon an unconfirmed write.
    pub fn abort(&mut self, feed: &Feed) -> Result<Fragment> {
        self.check(feed)?;
        if !self.started || self.last || self.pending.is_some() {
            return Err(invalid());
        }
        self.last = true;
        let mut fields = if matches!(self.remaining, Input::Paste(_)) {
            json!({"data":END,"bracketedPaste":"abort"})
        } else {
            json!({"data":"","plainWrite":"abort"})
        };
        fields["expectedPid"] = json!(self.pid);
        Ok(self.bind(feed.target(fields)))
    }
}
