//! The milestone feed of a foreground `agent_run` turn. The turn has no
//! interactive terminal, so its endpoint answers followers and refuses
//! attachments and input. The relay that drives the turn journals the
//! questions it carries and the turn's outcome; the endpoint's worker adds
//! the workspace task's changes.

use super::{
    Arc, AsFd, CLOSED_GRACE, Duration, Errno, Event, Instant, Journal, Listener, Mutex, MutexGuard,
    OBSERVE, Path, PathBuf, PoisonError, PollFd, PollFlags, PollTimeout, Result, Selection, Source,
    TaskWatch, UnixStream, Value, accept_retryable, json, permission_observation::TIMEOUT, poll,
    read_frame, task_changes, thread, write_frame,
};
use crate::features::{agents::milestones::clip, agents::wait::POLL, reporting::Outcome};
use canonic_agent_kit::relay::Request;

pub(crate) struct Feed {
    root: PathBuf,
    workspace: String,
    kind: String,
    permission_mode: Option<Selection>,
    state: Mutex<State>,
}

struct State {
    journal: Journal,
    /// The key of the question the journal last reported as waiting.
    asking: Option<String>,
    settled: bool,
    closed: bool,
}

/// Keeps the turn's feed open. Dropping it seals the journal; the endpoint
/// then answers followers for `CLOSED_GRACE`.
pub(super) struct Owner {
    pub(super) feed: Arc<Feed>,
    _open: UnixStream,
}

impl Drop for Owner {
    fn drop(&mut self) {
        // A turn that ended without an outcome never got as far as running.
        self.feed.settle(Outcome::Failed);
    }
}

impl Feed {
    pub(super) fn new(
        root: &Path,
        workspace: &str,
        kind: &str,
        permission_mode: Option<Selection>,
        journal: Journal,
    ) -> Self {
        Self {
            root: root.to_owned(),
            workspace: workspace.to_owned(),
            kind: kind.to_owned(),
            permission_mode,
            state: Mutex::new(State {
                journal,
                asking: None,
                settled: false,
                closed: false,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Journals the first question waiting for the caller, or that the last
    /// one no longer waits.
    pub(crate) fn ask(&self, question: Option<(&str, &Request)>) {
        let mut state = self.state();
        if state.asking.as_deref() == question.map(|(key, _)| key) {
            return;
        }
        if state.asking.take().is_some() {
            state.push("agent.input_resolved", json!({}));
        }
        if let Some((key, request)) = question {
            let params = &request.as_value()["params"];
            // The relay presents a native approval as a form without fields.
            let kind = match params["requestedSchema"]["properties"].as_object() {
                Some(fields) if fields.is_empty() => "approval",
                _ => "question",
            };
            let excerpt = clip(params["message"].as_str().unwrap_or_default());
            state.push(
                "agent.needs_input",
                json!({"kind": kind, "excerpt": excerpt}),
            );
            state.asking = Some(key.to_owned());
        }
    }

    /// Journals how the turn ended, once.
    pub(crate) fn settle(&self, outcome: Outcome) {
        self.ask(None);
        let mut state = self.state();
        if std::mem::replace(&mut state.settled, true) {
            return;
        }
        let outcome = match outcome {
            Outcome::Completed => "completed",
            Outcome::Failed => "failed",
            Outcome::Interrupted | Outcome::Cancelled => "interrupted",
            Outcome::Incomplete => "unknown",
        };
        state.push("agent.turn_settled", json!({"outcome": outcome}));
    }

    /// The milestones after `since`, as one journal page.
    pub(crate) fn page(&self, since: u64) -> Value {
        self.state().journal.page(since)
    }

    /// The turn's state and the milestones `request` asks for.
    fn observation(&self, request: &Value) -> Result<Value> {
        let state = self.state();
        let pending = state.journal.pending();
        let screen = if state.closed {
            None
        } else if pending.is_some() {
            Some("attention")
        } else if state.settled {
            Some("idle")
        } else {
            Some("working")
        };
        let mut observation = json!({
            "relay": true,
            "kind": self.kind,
            "workspace_id": self.workspace,
            "closed": state.closed,
            "sealed": state.closed,
            "screen": screen,
        });
        if let Some(pending) = pending {
            observation["excerpt"] = pending["excerpt"].clone();
        }
        if request["permission_mode"] == true
            && let Some(mode) = &self.permission_mode
        {
            mode.extend(&mut observation);
        }
        state
            .journal
            .answer(request, !state.closed, &mut observation)?;
        Ok(observation)
    }

    fn read_task(&self, task: &mut Option<TaskWatch>) {
        let execution = self.state().journal.execution().to_owned();
        let events = task_changes(&self.root, &self.workspace, &execution, task);
        let mut state = self.state();
        for event in events {
            state.journal.push(event);
        }
    }
}

impl State {
    fn push(&mut self, kind: &'static str, fields: Value) {
        self.journal.push(Event::new(kind, Source::Relay, fields));
    }
}

/// Serves `feed` on `listener`. `task` holds the workspace task as of the
/// launch, so only later changes count.
pub(super) fn serve(feed: Feed, listener: Listener, mut task: Option<TaskWatch>) -> Result<Owner> {
    let feed = Arc::new(feed);
    let (open, closed) = UnixStream::pair()?;
    let served = Arc::clone(&feed);
    thread::Builder::new()
        .name("hub-relay-feed".into())
        .spawn(move || run(&served, &listener, &closed, &mut task))?;
    Ok(Owner { feed, _open: open })
}

fn run(feed: &Feed, listener: &Listener, closed: &UnixStream, task: &mut Option<TaskWatch>) {
    let mut watched = [
        PollFd::new(closed.as_fd(), PollFlags::POLLIN),
        PollFd::new(listener.socket.as_fd(), PollFlags::POLLIN),
    ];
    let mut sealed = false;
    // The next task read, or once sealed the end of the grace period.
    let mut due = Instant::now() + POLL;
    loop {
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if sealed {
                return;
            }
            feed.read_task(task);
            due = Instant::now() + POLL;
            continue;
        }
        // Rounded up, so the last millisecond is waited for, not spun through.
        let timeout =
            PollTimeout::try_from(left + Duration::from_millis(1)).unwrap_or(PollTimeout::MAX);
        // A sealed feed's owner has gone and would always read as ready.
        match poll(&mut watched[usize::from(sealed)..], timeout) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(_) => return,
        }
        let ended = watched[0]
            .revents()
            .is_some_and(|events| !events.is_empty());
        if ended && !sealed {
            feed.read_task(task);
            feed.state().closed = true;
            sealed = true;
            due = Instant::now() + CLOSED_GRACE;
        }
        match listener.socket.accept() {
            Ok((stream, _)) => {
                if canonic_process_kit::endpoint::check_peer(&stream).is_ok() {
                    let _ = answer(feed, &stream);
                }
            }
            Err(error) if accept_retryable(&error) => {}
            Err(_) => return,
        }
    }
}

/// Each read and write is bounded by `TIMEOUT`, not the whole frame: a
/// same-user peer that trickles a frame can hold this worker, and delay the
/// feed, until the frame limit. Only the account's own processes pass the
/// peer check, and they can already stop the agent, so this protects nothing
/// an absolute deadline would add.
fn answer(feed: &Feed, stream: &UnixStream) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    if let Some((OBSERVE, payload)) = read_frame(stream)? {
        let request = serde_json::from_slice::<Value>(&payload).unwrap_or(Value::Null);
        write_frame(
            stream,
            OBSERVE,
            &serde_json::to_vec(&feed.observation(&request))?,
        )?;
    }
    Ok(())
}
