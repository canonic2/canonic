//! Observe one private T3 Code terminal per host, principal and thread.
//! The caller owns RPC delivery, authorization and the actual renderer.
//! Raw data can include terminal controls. Do not print it to a local TTY.
mod input;
mod playback;
mod replay;
mod sequence;

use crate::relay::{Result, error};
pub use input::{Fragment, Input, Write};
pub use playback::{Draw, Reply, SnapshotReplies};
pub use replay::{Change, Status, View};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

const JS_MAX: u64 = (1 << 53) - 1;

fn invalid() -> crate::relay::Error {
    error("t3_terminal", "Invalid terminal data or stale operation")
}

fn label(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.contains('\0')
}

fn dimensions(cols: Option<u16>, rows: Option<u16>) -> bool {
    cols.is_none_or(|n| (1..=1000).contains(&n)) && rows.is_none_or(|n| (1..=500).contains(&n))
}

/// Select the worktree independently of the current directory.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum Worktree<'a> {
    Clear,
    Path(&'a str),
}

/// Host-selected launch settings. `worktree` distinguishes omission from
/// clearing an existing selection. Never forward unreviewed environment values.
#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a str>,
    #[serde(rename = "worktreePath", skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_on_settle: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<&'a str, &'a str>>,
}

impl Launch<'_> {
    fn params(&self) -> Result<Value> {
        let env_ok = self.env.as_ref().is_none_or(|vars| {
            vars.len() <= 128
                && vars.iter().all(|(key, value)| {
                    !key.is_empty()
                        && key.len() <= 128
                        && key.bytes().enumerate().all(|(index, b)| {
                            b == b'_'
                                || b.is_ascii_alphabetic()
                                || (index > 0 && b.is_ascii_digit())
                        })
                        && !value.contains('\0')
                        && value.encode_utf16().count() <= 8192
                })
        });
        if !env_ok
            || !dimensions(self.cols, self.rows)
            || !self.cwd.is_none_or(label)
            || matches!(self.worktree,Some(Worktree::Path(path)) if !label(path))
            || !self.provider_instance_id.is_none_or(label)
        {
            return Err(invalid());
        }
        Ok(json!(self))
    }
}

/// Send this request once on an authorized transport. Retain the subscription
/// and return it with each event from that stream.
pub struct Subscription {
    identity: Arc<()>,
    method: &'static str,
    params: Value,
}

impl Subscription {
    #[must_use]
    pub fn rpc(&self) -> (&'static str, &Value) {
        (self.method, &self.params)
    }
}

/// One remote terminal. Apply each change to the same local renderer in order.
/// Start a new feed after changing principal or server.
pub struct Feed {
    thread: String,
    terminal: String,
    frame_bytes: usize,
    history_bytes: usize,
    stream: Option<Arc<()>>,
    writable: Arc<()>,
    ready: bool,
    busy: bool,
    view: Option<View>,
    skip: sequence::Continuation,
    playback: Option<playback::Cache>,
}

impl Feed {
    /// Bound the transport before collecting the event. Server-side history
    /// limits are hints to older peers. The frame limit is enforced locally.
    ///
    /// # Errors
    /// Requires unambiguous identifiers and representable limits.
    pub fn new(
        thread: &str,
        terminal: &str,
        frame_bytes: usize,
        history_bytes: usize,
    ) -> Result<Self> {
        if !label(thread)
            || !label(terminal)
            || terminal.encode_utf16().count() > 128
            || frame_bytes == 0
            || history_bytes > frame_bytes
            || history_bytes as u64 > JS_MAX
        {
            return Err(invalid());
        }
        Ok(Self {
            thread: thread.to_owned(),
            terminal: terminal.to_owned(),
            frame_bytes,
            history_bytes,
            stream: None,
            writable: Arc::default(),
            ready: false,
            busy: false,
            view: None,
            skip: sequence::Continuation::default(),
            playback: None,
        })
    }

    fn target(&self, mut fields: Value) -> Value {
        fields["threadId"] = json!(self.thread);
        fields["terminalId"] = json!(self.terminal);
        fields
    }

    /// Build `terminal.open` for an explicitly authorized launch.
    ///
    /// # Errors
    /// Requires a directory and valid launch settings.
    pub fn open(&mut self, launch: &Launch<'_>) -> Result<Value> {
        if launch.cwd.is_none() {
            return Err(invalid());
        }
        let params = launch.params()?;
        self.disconnect();
        self.view = None;
        Ok(self.target(params))
    }

    /// Build `terminal.resize` for this grid.
    ///
    /// # Errors
    /// Refuses out-of-range dimensions.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<Value> {
        if !dimensions(Some(cols), Some(rows)) {
            return Err(invalid());
        }
        Ok(self.target(json!({"cols":cols,"rows":rows})))
    }

    /// Invalidate incremental replay and old writes before an authorized
    /// `terminal.clear`. Re-observe after an uncertain result.
    #[must_use]
    pub fn clear(&mut self) -> Value {
        self.disconnect();
        self.view = None;
        self.target(json!({}))
    }

    /// Prepare `terminal.close` for just this ID. Explicitly select retention.
    #[must_use]
    pub fn close(&mut self, delete_history: bool) -> Value {
        self.disconnect();
        self.view = None;
        self.target(json!({"deleteHistory":delete_history}))
    }

    /// Observe without starting a process. Request a delta only if the
    /// renderer still has the last accepted screen.
    #[must_use]
    pub fn observe(&mut self, keep_screen: bool) -> Subscription {
        self.start("terminal.observe", json!({}), keep_screen)
    }

    /// Attach can create or restart a process. `resume` is a server launch
    /// option independent of whether the client retained its screen.
    ///
    /// # Errors
    /// Refuses invalid launch settings.
    pub fn attach(
        &mut self,
        launch: &Launch<'_>,
        resume: bool,
        restart_if_not_running: bool,
        keep_screen: bool,
    ) -> Result<Subscription> {
        let mut input = launch.params()?;
        input["resume"] = json!(resume);
        input["restartIfNotRunning"] = json!(restart_if_not_running);
        Ok(self.start("terminal.attach", input, keep_screen))
    }

    fn start(&mut self, method: &'static str, mut fields: Value, keep: bool) -> Subscription {
        self.disconnect();
        if !keep {
            self.view = None;
        }
        fields["supportsSnapshotSequenceState"] = json!(true);
        fields["maxHistoryBytes"] = json!(self.history_bytes);
        if let Some(view) = &self.view
            && let (Some(after), Some(generation)) =
                (view.sequence, view.session_generation.as_ref())
        {
            fields["afterSequence"] = json!(after);
            fields["sessionGeneration"] = json!(generation);
        }
        let identity = Arc::default();
        self.stream = Some(Arc::clone(&identity));
        Subscription {
            identity,
            method,
            params: self.target(fields),
        }
    }

    /// Call on EOF, a transport error or a cancelled subscription. A
    /// disconnected feed cannot provide a live view or prepare a write.
    pub fn disconnect(&mut self) {
        if let Some(cache) = &mut self.playback {
            cache.retire();
        }
        self.stream = None;
        self.ready = false;
        self.revoke();
    }

    #[must_use]
    pub fn view(&self) -> Option<&View> {
        self.view.as_ref().filter(|_| self.ready)
    }
}
