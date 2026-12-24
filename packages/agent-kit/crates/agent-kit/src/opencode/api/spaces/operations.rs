//! Bind acknowledgments to an exact collection of writes or subscriptions.
use super::{Change, Error, Follow, MAX_REVISION, Receipt, Replica, check, identifier, key};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A batch validated before contacting the server.
#[must_use]
pub struct Transaction<'a> {
    names: Vec<&'a str>,
    pub(super) input: Value,
}

impl<'a> Transaction<'a> {
    /// Prepare one ordered `experimental.space.write` operation.
    ///
    /// # Errors
    /// Rejects a bad name, key, number of changes or total value size.
    pub fn prepare(changes: &[Change<'a>]) -> Result<Self, Error> {
        if !(1..=1024).contains(&changes.len()) {
            return Err(Error::Parameters);
        }
        let mut bytes = 0usize;
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for entry in changes {
            if !identifier(entry.space) || !key(entry.key) {
                return Err(Error::Parameters);
            }
            bytes = bytes.saturating_add(entry.value.map_or(0, str::len));
            if bytes > 1024 * 1024 {
                return Err(Error::Parameters);
            }
            if seen.insert(entry.space) {
                names.push(entry.space);
            }
        }
        Ok(Self {
            names,
            input: json!({"changes":changes}),
        })
    }

    /// Send once. Resolve a lost receipt through sync before writing again.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Check each space in order of first appearance. Acknowledgements
    /// include other writers' changes and do not update the local replica.
    ///
    /// # Errors
    /// Rejects a malformed or mismatched receipt.
    pub fn confirm(self, mut response: Value) -> Result<Vec<Receipt>, Error> {
        let receipts: Vec<Receipt> =
            serde_json::from_value(response["spaces"].take()).map_err(|_| Error::Response)?;
        if receipts.len() != self.names.len()
            || receipts
                .iter()
                .zip(self.names)
                .any(|(entry, id)| entry.space != id || entry.revision > MAX_REVISION)
        {
            return Err(Error::Response);
        }
        Ok(receipts)
    }
}

/// A subscription change awaiting confirmation. While it is pending,
/// buffer incoming events for exactly this stream in the host.
#[must_use]
pub struct Subscription<'a> {
    replicas: &'a mut [Replica],
    action: Follow,
    stream: &'a str,
    pub(super) input: Value,
}
impl Follow {
    /// Prepare a change and retire the old source. An ambiguous failure
    /// requires fresh subscription before events can be applied again.
    ///
    /// # Errors
    /// Rejects a missing checkpoint, unknown stream or duplicate space.
    pub fn begin<'a>(
        self,
        replicas: &'a mut [Replica],
        stream: &'a str,
    ) -> Result<Subscription<'a>, Error> {
        check(replicas)?;
        if stream.is_empty() {
            return Err(Error::Parameters);
        }
        let mut spaces = Vec::new();
        for state in replicas.iter() {
            spaces.push(match self {
                Self::Subscribe => json!({"space":state.name, "cursor": state.saved.as_ref().ok_or(Error::Parameters)?.cursor}),
                Self::Unsubscribe if state.stream.as_deref()==Some(stream) => json!(state.name),
                Self::Unsubscribe => return Err(Error::Parameters),
            });
        }

        for state in replicas.iter_mut() {
            state.stream = None;
        }
        Ok(Subscription {
            replicas,
            action: self,
            stream,
            input: json!({"stream":stream,"spaces":spaces}),
        })
    }
}

impl Subscription<'_> {
    /// SDK operation and arguments for this specific connection.
    #[must_use]
    pub fn operation(&self) -> (&'static str, &Value) {
        let op = match self.action {
            Follow::Subscribe => "experimental.space.subscribe",
            Follow::Unsubscribe => "experimental.space.unsubscribe",
        };
        (op, &self.input)
    }
    /// Call only after receiving an empty success response. On failure,
    /// discard this plan and the corresponding buffered events.
    pub fn confirm(self) {
        if matches!(self.action, Follow::Subscribe) {
            for state in self.replicas {
                state.stream = Some(self.stream.into());
            }
        }
    }
}
