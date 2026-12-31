use super::{Feed, JS_MAX, Subscription, dimensions, invalid, label, sequence::Continuation};
use crate::relay::Result;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Starting,
    Running,
    Exited,
    Error,
}

/// Last observed metadata. Paths, labels and errors are private remote data.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub thread_id: String,
    pub terminal_id: String,
    pub cwd: String,
    pub worktree_path: Option<String>,
    pub status: Status,
    pub pid: Option<u32>,
    #[serde(default)]
    pub supports_conditional_writes: bool,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub label: String,
    pub updated_at: String,
    pub sequence: Option<u64>,
    pub session_generation: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub error: Option<String>,
    #[serde(skip)]
    pub has_running_subprocess: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    history: String,
    history_sequence_state: Option<u32>,
    #[serde(default)]
    incremental: bool,
    #[serde(flatten)]
    view: View,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Event {
    Snapshot {
        snapshot: Snapshot,
    },
    Restarted {
        snapshot: Snapshot,
    },
    Output {
        data: String,
    },
    Activity {
        has_running_subprocess: bool,
        label: String,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    Exited {
        exit_code: Option<i32>,
        exit_signal: Option<i32>,
    },
    Cleared {
        pending_control_sequence: Option<String>,
    },
    Error {
        message: String,
    },
    Closed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    #[serde(flatten)]
    event: Event,
    thread_id: Option<String>,
    terminal_id: Option<String>,
    sequence: Option<u64>,
}

/// Reset the renderer before feeding replacement data. Incremental snapshots
/// and live output both append to an existing renderer. Inspect `Feed::view`
/// after each accepted change, including empty updates.
#[derive(PartialEq, Eq)]
pub enum Change {
    Replace(String),
    Append(String),
    Activity,
    Exited,
    Error,
    Closed,
}

impl Feed {
    /// Accept one ordered `terminal.observe` or `terminal.attach` event.
    /// A delayed event from another stream cannot disturb the current one.
    ///
    /// # Errors
    /// A malformed event, missing snapshot, sequence gap, stale incremental
    /// base or mismatched identity on this stream requires a fresh observation.
    pub fn receive(&mut self, stream: &Subscription, bytes: &[u8]) -> Result<Change> {
        if !self
            .stream
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &stream.identity))
        {
            return Err(invalid());
        }
        let snapshot = !self.ready;
        let result = self.apply(stream, bytes).and_then(|change| {
            if let Some(cache) = &mut self.playback {
                cache.observe(&change, snapshot, self.frame_bytes)?;
            }
            Ok(change)
        });
        if result.is_err() {
            self.disconnect();
            self.view = None;
        }
        result
    }

    fn apply(&mut self, stream: &Subscription, bytes: &[u8]) -> Result<Change> {
        if bytes.len() > self.frame_bytes {
            return Err(invalid());
        }
        let frame: Frame = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if let Event::Snapshot { snapshot } = frame.event {
            if self.ready
                || frame
                    .thread_id
                    .as_ref()
                    .is_some_and(|id| id != &self.thread)
                || frame
                    .terminal_id
                    .as_ref()
                    .is_some_and(|id| id != &self.terminal)
            {
                return Err(invalid());
            }
            return self.install(stream, snapshot, false);
        }
        if !self.ready
            || frame.thread_id.as_ref() != Some(&self.thread)
            || frame.terminal_id.as_ref() != Some(&self.terminal)
        {
            return Err(invalid());
        }
        if let Event::Restarted { snapshot } = frame.event {
            return self.install(stream, snapshot, true);
        }
        let view = self.view.as_mut().ok_or_else(invalid)?;
        if let Some(seq) = frame.sequence
            && (seq > JS_MAX || view.sequence.is_some_and(|prev| seq != prev + 1))
        {
            return Err(invalid());
        }
        // Legacy unnumbered events can be rendered but break replay continuity.
        if frame.sequence.is_none() {
            view.session_generation = None;
        }
        view.sequence = frame.sequence;
        match frame.event {
            Event::Output { data } => Ok(Change::Append(self.skip.filter(data))),
            Event::Exited {
                exit_code,
                exit_signal,
            } => {
                view.status = Status::Exited;
                view.exit_code = exit_code;
                view.exit_signal = exit_signal;
                view.pid = None;
                view.has_running_subprocess = Some(false);
                Ok(Change::Exited)
            }
            Event::Error { message } if !message.is_empty() => {
                view.status = Status::Error;
                view.error = Some(message);
                Ok(Change::Error)
            }
            Event::Closed => {
                self.disconnect();
                self.view = None;
                Ok(Change::Closed)
            }
            Event::Activity {
                has_running_subprocess,
                label,
                cols,
                rows,
            } if dimensions(cols, rows) && label.encode_utf16().count() <= 128 => {
                view.has_running_subprocess = Some(has_running_subprocess);
                view.label = label;
                view.cols = cols.or(view.cols);
                view.rows = rows.or(view.rows);
                Ok(Change::Activity)
            }
            Event::Cleared {
                pending_control_sequence,
            } => {
                view.session_generation = None;
                self.revoke();
                self.skip = Continuation::default();
                Ok(Change::Replace(
                    pending_control_sequence.unwrap_or_default(),
                ))
            }
            _ => Err(invalid()),
        }
    }

    fn install(
        &mut self,
        stream: &Subscription,
        snapshot: Snapshot,
        restart: bool,
    ) -> Result<Change> {
        let Snapshot {
            history,
            history_sequence_state,
            incremental,
            view,
        } = snapshot;
        if view.thread_id != self.thread
            || view.terminal_id != self.terminal
            || view.cwd.is_empty()
            || view.worktree_path.as_deref().is_some_and(|p| !label(p))
            || view.pid == Some(0)
            || view.sequence.is_some_and(|seq| seq > JS_MAX)
            || (view.status == Status::Running
                && (view.exit_code.is_some() || view.exit_signal.is_some()))
            || view
                .session_generation
                .as_deref()
                .is_some_and(|g| !label(g) || g.encode_utf16().count() > 128)
            || view.label.encode_utf16().count() > 128
            || !dimensions(view.cols, view.rows)
            || view.error.as_deref() == Some("")
        {
            return Err(invalid());
        }
        let change = if incremental {
            let prior = self.view.as_ref().ok_or_else(invalid)?;
            let after = stream.params["afterSequence"]
                .as_u64()
                .ok_or_else(invalid)?;
            if restart
                || prior.pid != view.pid
                || prior.session_generation != view.session_generation
                || prior.sequence != Some(after)
                || view
                    .sequence
                    .is_none_or(|seq| seq < after || (after == seq && !history.is_empty()))
                || history_sequence_state.is_some()
            {
                return Err(invalid());
            }
            Change::Append(self.skip.filter(history))
        } else {
            self.skip = Continuation::from_wire(history_sequence_state)?;
            Change::Replace(history)
        };
        self.revoke();
        self.view = Some(view);
        self.ready = true;
        Ok(change)
    }
}
