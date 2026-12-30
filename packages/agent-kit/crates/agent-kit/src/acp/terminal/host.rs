use super::{Client, Launch, Request, protocol};
use crate::{
    acp::{Update, invalid, unsupported},
    relay::{FRAME_BYTES, Result, error},
    terminal::output::{History, Retention},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering},
};

/// Preserve unknown values on platforms without signal or exit code information.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exit {
    pub exit_code: Option<u32>,
    pub signal: Option<String>,
}

/// A trusted supervisor. Dropping the handle must release the job, including
/// stopping it if still running. Implement this for remote or sandboxed jobs.
pub trait Job {
    /// Drain a bounded batch without blocking. Return status only once
    /// all final output has been emitted.
    ///
    /// # Errors
    /// Report a private transport failure without including output.
    fn poll(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<Option<Exit>>;

    /// Start termination without discarding output. Keep supporting `poll`.
    ///
    /// # Errors
    /// Report failure to initiate termination.
    fn kill(&mut self) -> Result<()>;
}

/// Explicit limits for one private, session-scoped host.
#[derive(Clone, Copy)]
pub struct Limits {
    pub running: usize,
    pub unreleased: usize,
    pub snapshots: usize,
    pub default_bytes: usize,
    pub maximum_bytes: usize,
    pub total_bytes: usize,
}

impl Limits {
    /// Opt into T3 Code's hosted terminal budgets.
    pub const T3: Self = Self {
        running: 16,
        unreleased: 64,
        snapshots: 32,
        default_bytes: 4 * 1024 * 1024,
        maximum_bytes: 8 * 1024 * 1024,
        total_bytes: 16 * 1024 * 1024,
    };
}

/// A private host view. A released snapshot has no command authority.
pub struct Snapshot<'a> {
    pub history: &'a History,
    pub status: Option<&'a Exit>,
    pub released: bool,
}

struct Slot<J> {
    id: String,
    job: Option<J>,
    history: History,
    status: Option<Exit>,
}

/// Bind one authorized v1 session on one live connection. Drop this host
/// on disconnection, lost delivery or a change of trust. Never rebind it.
pub struct Host<J> {
    owner: Arc<()>,
    session: String,
    // Keep creation order independently of IDs and release order.
    slots: VecDeque<Slot<J>>,
    limits: Limits,
}

fn failed() -> crate::relay::Error {
    error(
        "acp_terminal",
        "The terminal operation could not be completed",
    )
}

impl<J: Job> Host<J> {
    /// Set the maximum number of unreleased commands and bytes kept per command.
    ///
    /// # Errors
    /// Requires a valid session and explicitly negotiated client terminals.
    pub fn new(client: &Client, session: &str, capacity: usize, bytes: usize) -> Result<Self> {
        Self::with_limits(
            client,
            session,
            Limits {
                running: capacity,
                unreleased: capacity,
                snapshots: 0,
                default_bytes: bytes,
                maximum_bytes: bytes,
                total_bytes: usize::MAX,
            },
        )
    }

    /// Opt into separate running, snapshot and shared byte limits.
    ///
    /// # Errors
    /// Requires the same negotiation as [`Self::new`].
    pub fn with_limits(client: &Client, session: &str, limits: Limits) -> Result<Self> {
        if client.version() != Some(1) {
            return Err(unsupported());
        }
        Ok(Self {
            owner: client.terminals.clone().ok_or_else(unsupported)?,
            session: protocol::id(session)?.to_owned(),
            slots: VecDeque::new(),
            limits,
        })
    }

    /// Inspect private output referenced by a tool call on this session.
    /// A released command is unavailable. Sanitize before display.
    #[must_use]
    pub fn observed(&self, id: &str) -> Option<(&History, Option<&Exit>)> {
        self.snapshot(&self.session, id)
            .filter(|s| !s.released)
            .map(|s| (s.history, s.status))
    }

    /// Read a private tool reference, including any retained snapshot.
    /// An active command released before exit has only the already drained
    /// bytes and no confirmed exit status.
    #[must_use]
    pub fn snapshot(&self, session: &str, id: &str) -> Option<Snapshot<'_>> {
        if session != self.session {
            return None;
        }
        self.slots.iter().find(|s| s.id == id).map(|slot| Snapshot {
            history: &slot.history,
            status: slot.status.as_ref(),
            released: slot.job.is_none(),
        })
    }

    /// Project an authorized tool update for display, preserving the raw
    /// record. The host sanitizes text and decides how to handle missing
    /// IDs. Returning `None` keeps the original reference.
    ///
    /// # Errors
    /// Rejects a different connection or session, malformed references
    /// and projections larger than the protocol frame limit.
    pub fn project(
        &self,
        client: &Client,
        update: &Update,
        mut render: impl FnMut(&str, Option<Snapshot<'_>>) -> Option<String>,
    ) -> Result<Value> {
        self.check(client, &update.session)?;
        crate::acp::bounded(&update.data)?;
        let mut data = update.data.clone();
        if !matches!(
            data["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            return Ok(data);
        }
        let Some(items) = data.get_mut("content").and_then(Value::as_array_mut) else {
            return Ok(data);
        };
        let mut available = FRAME_BYTES;
        for item in items.iter_mut().filter(|item| item["type"] == "terminal") {
            let id = protocol::id(item["terminalId"].as_str().ok_or_else(invalid)?)?;
            if let Some(text) = render(id, self.snapshot(&update.session, id)) {
                available = available.checked_sub(text.len()).ok_or_else(invalid)?;
                *item = json!({"type":"content","content":{"type":"text","text":text}});
            }
        }
        crate::acp::bounded(&data)?;
        Ok(data)
    }

    fn check(&self, client: &Client, session: &str) -> Result<()> {
        if session != self.session
            || !client
                .terminals
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(owner, &self.owner))
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn trim(&mut self) {
        if self.limits.total_bytes == usize::MAX {
            return;
        }
        let total = self
            .slots
            .iter()
            .map(|s| s.history.retained_bytes() as u128)
            .sum::<u128>();
        let mut excess = total.saturating_sub(self.limits.total_bytes as u128);
        for released in [true, false] {
            if excess == 0 {
                return;
            }
            for slot in self
                .slots
                .iter_mut()
                .filter(|s| s.job.is_none() == released)
            {
                let bytes = usize::try_from(excess).unwrap_or(usize::MAX);
                excess -= slot.history.discard_prefix(bytes) as u128;
                if excess == 0 {
                    return;
                }
            }
        }
    }

    fn release(&mut self, index: usize) {
        if self.limits.snapshots == 0 || self.slots[index].poll().is_err() {
            self.slots.remove(index);
            return;
        }
        let slot = &mut self.slots[index];
        slot.job = None;
        slot.history.close();
        if self.slots.iter().filter(|s| s.job.is_none()).count() > self.limits.snapshots
            && let Some(oldest) = self.slots.iter().position(|s| s.job.is_none())
        {
            self.slots.remove(oldest);
        }
        self.trim();
    }

    /// Drive each live job once even when no requests arrive. Yields the
    /// IDs of commands that just exited or failed. A failed job is released.
    #[must_use]
    pub fn poll(&mut self) -> Vec<(String, Result<()>)> {
        let mut changes = Vec::new();
        let mut index = 0;
        while index < self.slots.len() {
            let slot = &mut self.slots[index];
            if slot.job.is_some() && slot.status.is_none() {
                if slot.poll().is_err() {
                    changes.push((slot.id.clone(), Err(failed())));
                    self.slots.remove(index);
                    continue;
                }
                if slot.status.is_some() {
                    changes.push((slot.id.clone(), Ok(())));
                }
                self.trim();
            }
            index += 1;
        }
        changes
    }

    /// Supply the key from the private request. Review the entire launch
    /// before starting an approved job. Return `Ok(None)` from the callback
    /// to deny it. A prior tool permission does not authorize execution.
    ///
    /// Pass the result to `Client::reply` or the native connection's `answer`.
    /// A pending wait returns `Ok(None)` here. Continue servicing the connection
    /// and retry just that wait while its key is still live.
    ///
    /// # Errors
    /// Denies stale or foreign requests, invalid handles, exhausted capacity,
    /// failed operations and unauthorized launches. Answer a live request
    /// with a suitable host-selected JSON-RPC error. Never retry a launch.
    pub fn handle(
        &mut self,
        client: &Client,
        key: u128,
        launch: impl FnOnce(&Launch) -> Result<Option<J>>,
    ) -> Result<Option<Value>> {
        let (session, request) = client.terminal_request(key).ok_or_else(invalid)?;
        self.check(client, session)?;
        let incoming = client.incoming.get(&key).ok_or_else(invalid)?;
        let ticket = incoming.terminal.as_ref().ok_or_else(invalid)?;
        if ticket.spent.swap(true, Ordering::Relaxed) {
            return Err(invalid());
        }
        let result = match request {
            Request::Create(spec) => self.start(spec, &incoming.id, launch)?,
            Request::Release(id) => {
                self.release(self.active(id)?);
                json!({})
            }
            Request::Output(id) | Request::Kill(id) | Request::Wait(id) => {
                let index = self.active(id)?;
                if self.slots[index].poll().is_err() {
                    self.slots.remove(index);
                    return Err(failed());
                }
                self.trim();
                let slot = &mut self.slots[index];
                if matches!(request, Request::Output(_)) {
                    slot.output(&incoming.id)?
                } else if matches!(request, Request::Kill(_)) {
                    if slot.status.is_none() {
                        slot.job
                            .as_mut()
                            .ok_or_else(invalid)?
                            .kill()
                            .map_err(|_| failed())?;
                    }
                    json!({})
                } else if let Some(status) = &slot.status {
                    json!(status)
                } else {
                    ticket.spent.store(false, Ordering::Relaxed);
                    return Ok(None);
                }
            }
        };
        Ok(Some(result))
    }

    fn active(&self, id: &str) -> Result<usize> {
        self.slots
            .iter()
            .position(|s| s.id == id && s.job.is_some())
            .ok_or_else(invalid)
    }

    fn start(
        &mut self,
        spec: &Launch,
        request: &Value,
        launch: impl FnOnce(&Launch) -> Result<Option<J>>,
    ) -> Result<Value> {
        let active = self.slots.iter().filter(|s| s.job.is_some());
        if active.clone().count() >= self.limits.unreleased
            || active.filter(|s| s.status.is_none()).count() >= self.limits.running
        {
            return Err(failed());
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| failed())?;
        let id = format!("{:032x}", u128::from_be_bytes(nonce));
        if self.slots.iter().any(|s| s.id == id) {
            return Err(failed());
        }
        let created = json!({"terminalId":id});
        crate::acp::bounded(&json!({"jsonrpc":"2.0","id":request,"result":created}))?;
        let bytes = spec
            .output_byte_limit
            .map_or(self.limits.default_bytes, |n| {
                usize::try_from(n).unwrap_or(usize::MAX)
            })
            .min(self.limits.maximum_bytes)
            .min(self.limits.total_bytes);
        let job = launch(spec)
            .map_err(|_| failed())?
            .ok_or_else(|| error("acp_denied", "Terminal launch denied"))?;
        self.slots.push_back(Slot {
            id,
            job: Some(job),
            history: History::new(Retention {
                bytes,
                lines: usize::MAX,
            }),
            status: None,
        });
        Ok(created)
    }
}

impl<J: Job> Slot<J> {
    fn poll(&mut self) -> Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        let mut overflow = false;
        self.status = self
            .job
            .as_mut()
            .ok_or_else(invalid)?
            .poll(&mut |bytes| overflow |= self.history.append(bytes).is_err())?;
        if overflow {
            return Err(failed());
        }
        if self.status.is_some() {
            self.history.close();
        }
        Ok(())
    }

    fn output(&self, id: &Value) -> Result<Value> {
        let (mut text, mut truncated) = self.history.tail();
        let mut result = json!({"output":"","truncated":false});
        if let Some(status) = &self.status {
            result["exitStatus"] = json!(status);
        }
        // Reserve the full envelope before cutting even control-heavy output.
        let empty = json!({"jsonrpc":"2.0","id":id,"result":result});
        let mut free = FRAME_BYTES
            .checked_sub(empty.to_string().len() + 1)
            .ok_or_else(failed)?;
        let mut start = text.len();
        for (index, ch) in text.char_indices().rev() {
            let size = match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if size > free {
                truncated = true;
                break;
            }
            free -= size;
            start = index;
        }
        text.drain(..start);
        result["output"] = Value::String(text);
        result["truncated"] = json!(truncated);
        Ok(result)
    }
}

#[cfg(all(unix, feature = "runtime"))]
impl Job for crate::runtime::CommandTask {
    fn poll(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<Option<Exit>> {
        use std::os::unix::process::ExitStatusExt;
        Ok(Self::poll(self, emit)?.map(|status| Exit {
            exit_code: status.code().and_then(|n| u32::try_from(n).ok()),
            signal: status.signal().map(|n| {
                nix::sys::signal::Signal::try_from(n)
                    .map_or_else(|_| n.to_string(), |sig| sig.as_str().to_owned())
            }),
        }))
    }

    fn kill(&mut self) -> Result<()> {
        Self::kill(self)
    }
}
