use super::{Action, Delivery, Error, Value, identifier};

/// An unread idle event from one session, scoped to the original server
/// and account. A later turn may still be unread after this one is viewed.
pub struct ReadMarker {
    session: String,
    idle: u64,
}

fn timestamps(info: &Value) -> Result<(Option<u64>, Option<u64>), Error> {
    let time = info["time"].as_object().ok_or(Error::Response)?;
    let millis = |field: &str| {
        time.get(field)
            .map(|value| {
                value
                    .as_u64()
                    .filter(|&n| n <= 9_007_199_254_740_991)
                    .ok_or(Error::Response)
            })
            .transpose()
    };
    Ok((millis("idle")?, millis("viewed")?))
}

impl ReadMarker {
    /// Capture just the idle timestamp observed by the viewer. Only
    /// dispatch the result after the user has seen the corresponding turn.
    ///
    /// # Errors
    /// Rejects a missing identity, invalid time record or inexact milliseconds.
    pub fn unread(info: &Value) -> Result<Option<Self>, Error> {
        let session = identifier(&info["id"], "ses")?;
        let (idle, viewed) = timestamps(info)?;
        Ok(idle
            .filter(|&at| viewed.is_none_or(|v| v < at))
            .map(|idle| Self {
                session: session.into(),
                idle,
            }))
    }

    /// Prepare the original marker even if another turn has since finished.
    ///
    /// # Errors
    /// Propagates SDK argument validation failures.
    pub fn operation(&self) -> Result<(&'static str, Value), Error> {
        Action::MarkViewed(self.idle).operation(&self.session)
    }

    /// Check a fresh session read. A successful write alone can mean
    /// the supplied timestamp was ignored.
    ///
    /// # Errors
    /// Rejects unrelated sessions and invalid timestamps.
    pub fn confirmed(&self, fresh: &Value) -> Result<bool, Error> {
        if fresh["id"] != self.session {
            return Err(Error::Response);
        }
        let (idle, viewed) = timestamps(fresh)?;
        Ok(idle.is_some_and(|at| at >= self.idle) && viewed.is_some_and(|at| at >= self.idle))
    }
}

#[derive(PartialEq)]
struct Binding {
    project: String,
    directory: String,
}

impl Binding {
    fn new(project: &Value, directory: &Value) -> Result<Self, Error> {
        fn field(value: &Value) -> Result<String, Error> {
            value
                .as_str()
                .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains('\0'))
                .map(String::from)
                .ok_or(Error::Response)
        }
        Ok(Self {
            project: field(project)?,
            directory: field(directory)?,
        })
    }

    fn session(info: &Value) -> Result<Self, Error> {
        Self::new(&info["projectID"], &info["location"]["directory"])
    }
}

/// A reviewed move between resolved directories on a single server.
/// The server can move children too. Review their scope before admission and
/// verify their resulting bindings individually.
pub struct Relocation {
    session: String,
    source: Binding,
    target: Binding,
    delivery: Delivery,
}

impl Relocation {
    /// Bind a session snapshot and a resolved `location.get` response.
    /// The host approves the exact source, destination and affected tree.
    ///
    /// # Errors
    /// Rejects missing identities, a redundant move or denied approval.
    pub fn prepare(
        info: &Value,
        destination: &Value,
        delivery: Delivery,
        approve: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<Self, Error> {
        let session = identifier(&info["id"], "ses")?;
        let source = Binding::session(info)?;
        let target = Binding::new(&destination["project"]["id"], &destination["directory"])?;
        if source.directory == target.directory || !approve(info, destination) {
            return Err(Error::Parameters);
        }
        Ok(Self {
            session: session.into(),
            source,
            target,
            delivery,
        })
    }

    /// Recheck the source before dispatch. Serialize conflicting writers
    /// in the host. The server does not offer a conditional move.
    ///
    /// # Errors
    /// Rejects changed or already moved sessions.
    pub fn operation(&self, fresh: &Value) -> Result<(&'static str, Value), Error> {
        if self.confirmed(fresh)? {
            return Err(Error::Parameters);
        }
        Action::Move(&self.target.directory, self.delivery).operation(&self.session)
    }

    /// Check this session only. False means it still has the original
    /// binding, including while delivery is queued. Never retry on that
    /// observation alone.
    ///
    /// # Errors
    /// Rejects an unrelated session, project change or third directory.
    pub fn confirmed(&self, fresh: &Value) -> Result<bool, Error> {
        if fresh["id"] != self.session {
            return Err(Error::Response);
        }
        let current = Binding::session(fresh)?;
        if current == self.source {
            Ok(false)
        } else if current == self.target {
            Ok(true)
        } else {
            Err(Error::Response)
        }
    }
}
