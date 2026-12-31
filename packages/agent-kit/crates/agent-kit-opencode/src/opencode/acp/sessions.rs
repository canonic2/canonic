//! Read one session page at a time. The host binds one traversal to one
//! client and reauthorizes all persisted roots before attaching a session.
use super::{Child, Error, id};
use crate::acp::{Client, Event, Open, Session};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub struct Listing<'a> {
    pub session: &'a str,
    pub cwd: &'a Path,
    pub roots: Vec<&'a Path>,
    pub child: Option<Child<'a>>,
    pub raw: &'a Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attach {
    Load,
    Resume,
    Fork,
}

fn absolute(value: &Value) -> Result<&Path, Error> {
    let path = Path::new(
        value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or(Error::Invalid)?,
    );
    if !path.is_absolute() {
        return Err(Error::Invalid);
    }
    Ok(path)
}

impl<'a> Listing<'a> {
    /// The peer's display title, which may be a generated fallback.
    #[must_use]
    pub fn title(&self) -> Option<&'a str> {
        self.raw["title"].as_str()
    }

    /// The timestamp as sent by the server, independent of local time.
    #[must_use]
    pub fn updated_at(&self) -> Option<&'a str> {
        self.raw["updatedAt"].as_str()
    }

    /// Reattach to this session's primary directory. Review a complete
    /// replacement set of roots, including nested roots in caller order.
    /// No previously reported grants are implicitly restored.
    ///
    /// # Errors
    /// Fails on unsupported peers, a denied workspace, invalid arguments
    /// or a client unable to start the request.
    pub fn reopen(
        &self,
        client: &mut Client,
        action: Attach,
        replacement: &[PathBuf],
        servers: &[Value],
        approve: impl FnOnce(&Session<'_>) -> bool,
    ) -> Result<Value, Error> {
        if client.version() != Some(1) {
            return Err(Error::Capability);
        }
        let supports = client
            .capabilities()
            .is_some_and(|caps| caps["sessionCapabilities"]["additionalDirectories"].is_object());
        let mut seen = BTreeSet::from([self.cwd.as_os_str()]);
        let mut roots = Vec::new();
        for path in replacement {
            if !path.is_absolute() || path.to_str().is_none_or(|s| s.contains(['\0', '*', '?'])) {
                return Err(Error::Invalid);
            }
            if seen.insert(path.as_os_str()) {
                roots.push(path.clone());
            }
        }
        if !supports && !roots.is_empty() {
            return Err(Error::Capability);
        }
        let options = Session {
            cwd: self.cwd,
            servers,
            additional_directories: supports.then_some(roots.as_slice()),
        };
        if !approve(&options) {
            return Err(Error::Scope);
        }
        let open = match action {
            Attach::Load => Open::Load(self.session),
            Attach::Resume => Open::Resume(self.session),
            Attach::Fork => Open::Fork(self.session),
        };
        client.open(open, &options).map_err(|_| Error::Capability)
    }

    fn parse(raw: &'a Value) -> Result<Self, Error> {
        let session = id(&raw["sessionId"])?;
        let cwd = absolute(&raw["cwd"])?;
        let mut roots = Vec::new();
        if let Some(paths) = raw.get("additionalDirectories") {
            for item in paths.as_array().ok_or(Error::Invalid)? {
                let path = absolute(item)?;
                if path.to_str().is_none_or(|p| p.contains(['*', '?'])) {
                    return Err(Error::Invalid);
                }
                roots.push(path);
            }
        }
        let child = Child::parse(raw, None)?;
        if child.is_some_and(|c| c.id != session) {
            return Err(Error::Scope);
        }
        Ok(Self {
            session,
            cwd,
            roots,
            child,
            raw,
        })
    }
}

enum State {
    Ready,
    Pending(u64),
    Complete,
    Retired,
}

pub struct Pages {
    filter: Option<PathBuf>,
    cursors: BTreeSet<String>,
    cursor: Option<String>,
    remaining: usize,
    state: State,
}

impl Pages {
    #[must_use]
    pub fn new(filter: Option<PathBuf>, max_pages: usize) -> Self {
        Self {
            filter,
            cursors: BTreeSet::new(),
            cursor: None,
            remaining: max_pages,
            state: State::Ready,
        }
    }

    /// Reserve the next request once. None indicates a completed traversal.
    ///
    /// # Errors
    /// Requires a v1 client, listing support and an unspent page budget.
    pub fn request(&mut self, client: &mut Client) -> Result<Option<Value>, Error> {
        match self.state {
            State::Complete => return Ok(None),
            State::Ready => {}
            _ => return Err(Error::Scope),
        }
        if self.remaining == 0 {
            return Err(Error::Limit);
        }
        if client.version() != Some(1) {
            return Err(Error::Capability);
        }
        let frame = client
            .list(self.filter.as_deref(), self.cursor.as_deref())
            .map_err(|_| Error::Capability)?;
        self.state = State::Pending(frame["id"].as_u64().ok_or(Error::Invalid)?);
        self.remaining -= 1;
        Ok(Some(frame))
    }

    /// Only a correlated success advances this traversal.
    ///
    /// # Errors
    /// Refuses stale replies. A failed or malformed page retires this traversal.
    pub fn accept<'a>(&mut self, event: &'a Event) -> Result<Vec<Listing<'a>>, Error> {
        let Event::Reply {
            id: request,
            method: "session/list",
            result,
            ..
        } = event
        else {
            return Err(Error::Scope);
        };
        if !matches!(self.state,State::Pending(key) if key==*request) {
            return Err(Error::Scope);
        }
        self.state = State::Retired;
        let body = result.as_ref().map_err(|_| Error::Invalid)?;
        let list = body["sessions"].as_array().ok_or(Error::Invalid)?;
        if list.len() > 100 {
            return Err(Error::Limit);
        }
        let mut ids = BTreeSet::new();
        let mut entries = Vec::with_capacity(list.len());
        for item in list {
            let listing = Listing::parse(item)?;
            if self
                .filter
                .as_deref()
                .is_some_and(|cwd| cwd.as_os_str() != listing.cwd.as_os_str())
            {
                return Err(Error::Scope);
            }
            if !ids.insert(listing.session) {
                return Err(Error::Invalid);
            }
            entries.push(listing);
        }
        self.cursor = match body.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(cursor)) if !cursor.is_empty() && cursor.len() <= 65536 => {
                if !self.cursors.insert(cursor.clone()) {
                    return Err(Error::Invalid);
                }
                Some(cursor.clone())
            }
            _ => return Err(Error::Invalid),
        };
        self.state = if self.cursor.is_none() {
            State::Complete
        } else {
            State::Ready
        };
        Ok(entries)
    }

    /// Inspect one page on an idle v1 process. Reuse this traversal only
    /// with the same process. Return owned data from `inspect` to keep it
    /// after the reply is released. Each call has its own I/O limits and
    /// `None` signals completion without another write.
    ///
    /// # Errors
    /// Refuses invalid pages, expired budgets and transport failures.
    /// A host request during discovery retires the operation without an
    /// answer. Use [`Self::request`] and [`Self::accept`] directly to
    /// manage concurrent work or inspect raw errors.
    #[cfg(feature = "sessions")]
    pub async fn next_native<T>(
        &mut self,
        process: &mut crate::acp::native::Process,
        limits: crate::sessions::Limits,
        mut notify: impl FnMut(Event),
        inspect: impl FnOnce(&[Listing<'_>]) -> T,
    ) -> crate::relay::Result<Option<T>> {
        if matches!(self.state, State::Complete) {
            return Ok(None);
        }
        let failure = |error: Error| crate::relay::error("opencode_listing", &error.to_string());
        let mut op = process.begin(limits, |client| {
            self.request(client)
                .map_err(failure)?
                .ok_or_else(|| failure(Error::Scope))
        })?;
        loop {
            match op.next().await? {
                reply @ Event::Reply { .. } => {
                    let rows = self.accept(&reply).map_err(failure)?;
                    return Ok(Some(inspect(&rows)));
                }
                Event::Request { .. } => {
                    self.state = State::Retired;
                    return Err(failure(Error::Scope));
                }
                event => notify(event),
            }
        }
    }
}
