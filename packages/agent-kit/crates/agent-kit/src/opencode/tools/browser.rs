//! An attachment owns only the tabs it opened. Each page operation needs
//! a local tab handle. Native identifiers stay in the transport. Page text,
//! logs and diagnostic records are untrusted, potentially private content.
use crate::opencode::{
    approval::Check,
    definitions::{Effect, Resource},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};
mod actions;
pub use actions::Action;
pub mod keys;

pub const TRANSFER_LIMIT: usize = 5 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum Error {
    #[error("browser operation unavailable")]
    Denied,
    #[error("invalid browser arguments")]
    Input,
    #[error("browser tab unavailable")]
    Target,
    #[error("browser document or attachment changed")]
    Stale,
    #[error("browser dispatch outcome is uncertain")]
    Uncertain,
    #[error("browser transfer exceeds the limit")]
    Limit,
    #[error("browser backend failed")]
    Backend,
}

/// The backend checks the current native tab instance and document on
/// the same connection that opened it. Reused native IDs need a new instance.
pub struct View {
    pub instance: String,
    pub document: String,
    pub focused: bool,
    pub visible: bool,
}

pub struct Opened {
    pub native: String,
    pub instance: String,
}

/// A capture is a stream of bytes. Serve a server-local path after
/// validation. Never trust a file name or path from a page.
pub enum Reply {
    Data(Value),
    Capture(Box<dyn Read>),
    Closed,
}

pub struct Call<'a> {
    pub native: &'a str,
    pub expected: &'a View,
    pub action: Action,
    pub input: &'a Value,
    pub upload: Option<&'a [u8]>,
}

/// One authenticated browser attachment. Enforce URL and origin policy
/// on real requests, including redirects. The application owns cleanup,
/// permissions, cancellation, deadlines and evidence retention.
pub trait Host {
    /// Apply host policy without generating a permission prompt.
    fn permitted(&mut self, action: Action, input: &Value) -> bool;
    /// Open a new owned tab on this attachment.
    ///
    /// # Errors
    /// Reject disallowed URLs, failures and lost receipts.
    fn open(&mut self, url: &str) -> Result<Opened, Error>;
    /// Obtain fresh page, document and foreground state.
    ///
    /// # Errors
    /// Reject missing, foreign and retired targets.
    fn inspect(&mut self, native: &str) -> Result<View, Error>;
    /// Act only on the expected tab and document. Recheck focus and
    /// visibility at screenshot time. Use supplied bytes for uploads.
    /// Redact private fields and bound all JSON responses at the source.
    ///
    /// # Errors
    /// Return an uncertain error when an effect may already have occurred.
    fn perform(&mut self, call: Call<'_>) -> Result<Reply, Error>;
    /// Open an authorized server-local path for reading.
    ///
    /// # Errors
    /// Reject changed paths, invalid references and access failures.
    fn upload(&mut self, path: &str) -> Result<Box<dyn Read>, Error>;
    /// Store an approved capture and return its server-local path.
    ///
    /// # Errors
    /// Reject invalid media, disallowed destinations and failed writes.
    fn save(&mut self, kind: Action, data: &[u8]) -> Result<String, Error>;
}

struct Tab {
    opened: Opened,
    observed: Option<String>,
    tracing: bool,
}

pub struct Browser<H> {
    host: H,
    enabled: BTreeSet<Action>,
    tabs: BTreeMap<String, Tab>,
}

fn text(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|value| valid(value))
        .ok_or(Error::Input)
}

fn valid(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

fn transfer(reader: Box<dyn Read>) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader
        .take(TRANSFER_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Backend)?;
    if bytes.len() > TRANSFER_LIMIT {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

/// Resolve the catalog permission against the acting agent before exposing
/// any browser actions. A later denial must also stop existing handles.
#[must_use]
pub fn check() -> Check<'static> {
    Check {
        action: "browser",
        resource: Resource::Literal("*"),
        remember: None,
    }
}

impl<H: Host> Browser<H> {
    #[must_use]
    pub fn new(host: H, enabled: impl IntoIterator<Item = Action>) -> Self {
        Self {
            host,
            enabled: enabled.into_iter().collect(),
            tabs: BTreeMap::new(),
        }
    }

    pub fn catalog(&self, access: Effect) -> impl Iterator<Item = Action> + '_ {
        self.enabled
            .iter()
            .copied()
            .filter(move |_| access == Effect::Allow)
    }

    /// Return the attachment for explicit shutdown, discarding every local
    /// tab handle. The backend must still clean up owned pages.
    #[must_use]
    pub fn into_host(self) -> H {
        self.host
    }

    fn open(&mut self, input: &Value) -> Result<Value, Error> {
        let mut key = [0_u8; 16];
        getrandom::fill(&mut key).map_err(|_| Error::Backend)?;
        let id = format!("tab_{}", crate::storage::hex(&key));
        if self.tabs.contains_key(&id) {
            return Err(Error::Backend);
        }
        let opened = self.host.open(text(&input["url"])?)?;
        if !valid(&opened.native)
            || !valid(&opened.instance)
            || self
                .tabs
                .values()
                .any(|tab| tab.opened.native == opened.native)
        {
            return Err(Error::Uncertain);
        }
        self.tabs.insert(
            id.clone(),
            Tab {
                opened,
                observed: None,
                tracing: false,
            },
        );
        Ok(json!({"tabID":id}))
    }

    /// Accept direct and nested calls under the same attachment permission.
    /// Fetch a snapshot or search the current document before using elements.
    /// A lost dispatch retires the affected handle. Never retry automatically.
    ///
    /// # Errors
    /// Rejects unknown or stale tabs, background captures, stale elements,
    /// inconsistent trace transitions, unsupported tools and oversized files.
    pub fn run(&mut self, access: Effect, name: &str, input: &Value) -> Result<Value, Error> {
        let action = self
            .catalog(access)
            .find(|a| a.path() == name || a.direct() == name)
            .ok_or(Error::Denied)?;
        action.validate(input)?;
        if !self.host.permitted(action, input) {
            return Err(Error::Denied);
        }
        match action {
            Action::List => {
                return Ok(
                    json!({"tabs":self.tabs.keys().map(|id|json!({"tabID":id})).collect::<Vec<_>>()}),
                );
            }
            Action::Open => return self.open(input),
            _ => {}
        }
        let id = text(&input["tabID"])?;
        let tab = self.tabs.get_mut(id).ok_or(Error::Target)?;
        let result = tab.perform(&mut self.host, action, input);
        if matches!(result, Err(Error::Stale | Error::Uncertain | Error::Target))
            || (action == Action::Close && result.is_ok())
        {
            self.tabs.remove(id);
        }
        result
    }
}

impl Tab {
    fn view(&self, host: &mut impl Host, action: Action) -> Result<View, Error> {
        let view = host.inspect(&self.opened.native)?;
        if view.instance != self.opened.instance || !valid(&view.document) {
            return Err(Error::Stale);
        }
        if action == Action::Screenshot && !(view.focused && view.visible) {
            return Err(Error::Denied);
        }
        Ok(view)
    }

    fn perform(
        &mut self,
        host: &mut impl Host,
        action: Action,
        input: &Value,
    ) -> Result<Value, Error> {
        let view = self.view(host, action)?;
        if action.element() && self.observed.as_deref() != Some(view.document.as_str()) {
            self.observed = None;
            return Err(Error::Input);
        }
        if (action == Action::TraceStart && self.tracing)
            || (action == Action::TraceStop && !self.tracing)
        {
            return Err(Error::Input);
        }
        let upload = if action == Action::Upload {
            Some(transfer(host.upload(text(&input["path"])?)?)?)
        } else {
            None
        };
        let reply = host.perform(Call {
            native: &self.opened.native,
            expected: &view,
            action,
            input,
            upload: upload.as_deref(),
        })?;
        if action == Action::Close {
            return if matches!(reply, Reply::Closed) {
                Ok(json!({"closed":true}))
            } else {
                Err(Error::Uncertain)
            };
        }
        if matches!(
            action,
            Action::Navigate | Action::Back | Action::Forward | Action::Reload
        ) {
            self.observed = None;
        }
        if action == Action::TraceStop {
            self.tracing = false;
        }
        match reply {
            Reply::Data(value) if !action.capture() => {
                if matches!(action, Action::Snapshot | Action::Search) {
                    self.observed = Some(view.document);
                }
                if action == Action::TraceStart {
                    self.tracing = true;
                }
                Ok(value)
            }
            Reply::Capture(stream) if action.capture() => {
                let bytes = transfer(stream)?;
                let after = self.view(host, action)?;
                if action == Action::Screenshot && view.document != after.document {
                    return Err(Error::Stale);
                }
                let path = host.save(action, &bytes)?;
                if !valid(&path) {
                    return Err(Error::Backend);
                }
                Ok(json!({"path":path,"bytes":bytes.len()}))
            }
            _ => Err(Error::Uncertain),
        }
    }
}
