//! The project retains bounded snapshots. A worker holds one kernel slot from
//! reservation through native cleanup and settlement; a reopened server never relaunches it.

use super::super::{
    catalog::AGENT_RUN,
    tasks::{self, RUNNING_TTL, SETTLED_TTL},
};
use crate::{
    features::agents::read,
    integrations::mcp_project,
    workspaces::{model, project::Location},
};
use canonic_mcp_kit::{
    RequestContext, RpcError,
    elicitation::{Action, Requests, Response},
    task::{
        self, InputHistory, Metadata, Snapshot, State, TaskId, TaskOptions, TaskRequest,
        TaskResult, Timestamp,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const FILE: &str = ".hub/local/mcp-agent-tasks-v1.json";
const LOCK: &str = ".hub/local/mcp-agent-tasks.lock";
const RECORD_BYTES: usize = 128 * 1024;
pub(super) const RESULT_BYTES: usize = RECORD_BYTES - 25 * 1024;
const MAX_RECORDS: usize = 32;
const BYTES: u64 = 5 * 1024 * 1024;
const SLOTS: usize = 4;
/// The latest question keys a record keeps. Earlier Hub builds refuse a record
/// with more.
const RECENT_KEYS: usize = 128;
const PREFIX: &str = "agent-";

pub(super) fn id(value: &str) -> bool {
    value.strip_prefix(PREFIX).is_some_and(model::valid_id)
}

pub(super) fn task_id(request: &str) -> String {
    format!("{PREFIX}{request}")
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    fingerprint: String,
    generation: String,
    owner: String,
    client: String,
    slot: usize,
    issued: Vec<String>,
    answers: BTreeMap<String, Answer>,
    cancel: bool,
    snapshot: Value,
}

#[derive(Deserialize, Serialize)]
struct Answer {
    #[serde(with = "StoredAction")]
    action: Action,
    content: Option<Value>,
    meta: Option<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(remote = "Action", rename_all = "lowercase")]
enum StoredAction {
    Accept,
    Decline,
    Cancel,
}

impl From<Response> for Answer {
    fn from(
        Response {
            action,
            content,
            meta,
        }: Response,
    ) -> Self {
        Self {
            action,
            content,
            meta,
        }
    }
}

impl From<Answer> for Response {
    fn from(
        Answer {
            action,
            content,
            meta,
        }: Answer,
    ) -> Self {
        Self {
            action,
            content,
            meta,
        }
    }
}

type Ledger = BTreeMap<String, Record>;

fn policy() -> TaskOptions {
    TaskOptions {
        max_records: MAX_RECORDS,
        max_bytes: usize::try_from(BYTES).expect("bounded ledger"),
        max_running: SLOTS,
        max_input_rounds: RECENT_KEYS as u64,
        execution_timeout: None,
    }
}

pub(super) fn unavailable() -> RpcError {
    RpcError::new(
        -32603,
        "Agent Task tracking is unavailable; inspect the workspace before retrying the turn",
    )
}

/// Why a turn lost the Hub process or connection that drove it.
#[derive(Clone, Copy)]
pub(super) enum Interruption {
    /// The MCP connection that started the turn closed.
    Disconnected,
    /// Hub could not save the Task, so it stopped the turn.
    Unsaved,
    /// Nothing drives the turn any more, and nothing settled its Task.
    OwnerLost,
}

/// `workspace` is the turn's workspace, when the caller still knows it.
pub(super) fn interrupted(cause: Interruption, workspace: Option<&str>) -> State {
    let (reason, message) = match cause {
        Interruption::Disconnected => (
            "client_disconnected",
            "The MCP connection that started this agent turn closed, so Hub stopped the agent",
        ),
        Interruption::Unsaved => (
            "task_unsaved",
            "Hub could not save this agent Task, so it stopped the agent",
        ),
        Interruption::OwnerLost => (
            "owner_lost",
            "The Hub MCP server running this agent turn ended or could not save how the turn settled",
        ),
    };
    let mut data = json!({"reason":reason,"next":{"tool":"process_list"}});
    if let Some(workspace) = workspace {
        data["next"]["arguments"] = json!({"workspace":workspace});
    }
    State::Failed(
        RpcError::new(
            -32603,
            format!(
                "{message}. The agent may already have made changes. Check the workspace's files, and process_list for how the execution ended, before starting another turn"
            ),
        )
        .with_data(data),
    )
}

/// Every turn slot is held. The slots don't name their turns, so the holders
/// come from the project's executions; a turn still launching isn't listed.
fn turns_full(holders: &[Value]) -> RpcError {
    let mut message = format!("This project already runs {SLOTS} agent_run turns, the most it can");
    let names: Vec<_> = holders
        .iter()
        .filter_map(|holder| {
            Some(format!(
                "{} in {} (execution {})",
                holder["kind"].as_str()?,
                holder["workspace"].as_str()?,
                holder["execution"].as_str()?
            ))
        })
        .collect();
    if !names.is_empty() {
        message = format!("{message}: {}", names.join(", "));
    }
    RpcError::new(
        -32000,
        format!(
            "{message}. Retry when one finishes. Stop one with process_stop and its execution only if the user wants it ended"
        ),
    )
    .with_data(json!({
        "code":"agent_turns_full","count":SLOTS,"maximum":SLOTS,"holders":holders,
    }))
}

/// The project keeps as many Tasks as it can. Settled ones leave on a timer.
fn records_full(ledger: &Ledger, now: &Timestamp) -> RpcError {
    let mut finished = 0;
    let mut next = None;
    let elapsed = |from: &Timestamp, to: &Timestamp| {
        to.elapsed_millis_since(from)
            .ok()
            .and_then(|millis| u64::try_from(millis).ok())
            .unwrap_or(0)
    };
    for snapshot in ledger.values().filter_map(|record| record.restore().ok()) {
        if snapshot.terminal() {
            finished += 1;
            let updated = snapshot.metadata().updated_at();
            // A result settled before the clock stepped back expires later.
            let left = (SETTLED_TTL + elapsed(now, updated)).saturating_sub(elapsed(updated, now));
            next = Some(next.map_or(left, |next: u64| next.min(left)));
        }
    }
    let next = next.unwrap_or(SETTLED_TTL);
    RpcError::new(
        -32000,
        format!(
            "This project keeps {} agent_run Tasks, the most it can, and {} of them are finished results. The next result expires in {} minutes; retry then",
            ledger.len(),
            finished,
            next.div_ceil(60_000)
        ),
    )
    .with_data(json!({
        "code":"agent_tasks_full","count":ledger.len(),"maximum":MAX_RECORDS,
        "finished":finished,"retryable":true,"retryAfterMs":next,
    }))
}

/// Every turn and poll in the project shares this lock, so each caller waits
/// for it briefly.
pub(super) fn lock(root: &Path) -> Result<mcp_project::Lease, RpcError> {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(lease) =
            mcp_project::try_lease(root, Path::new(LOCK)).map_err(|_| unavailable())?
        {
            return Ok(lease);
        }
        if Instant::now() >= until {
            return Err(lock_held());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn lock_held() -> RpcError {
    RpcError::new(-32000, "Agent Task tracking is busy; retry shortly")
        .with_data(json!({"code":"agent_tasks_busy","retryable":true,"retryAfterMs":100}))
}

/// Whether [`lock`] gave up, so nothing was read or changed.
pub(super) fn busy(error: &RpcError) -> bool {
    error
        .data
        .as_ref()
        .is_some_and(|data| data["code"] == "agent_tasks_busy")
}

/// Repeats `attempt` while the ledger is busy and `live` holds. An admitted
/// turn uses this where giving up would cancel the agent or lose its result.
pub(super) fn patiently<T>(
    live: impl Fn() -> bool,
    mut attempt: impl FnMut() -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    loop {
        match attempt() {
            Err(error) if busy(&error) && live() => {}
            result => return result,
        }
    }
}

fn slot(root: &Path, index: usize) -> Result<Option<mcp_project::Lease>, RpcError> {
    mcp_project::try_lease(
        root,
        &PathBuf::from(format!(".hub/local/mcp-agent-task-{index}.lock")),
    )
    .map_err(|_| unavailable())
}

fn load(root: &Path) -> Result<Ledger, RpcError> {
    let Some(bytes) =
        mcp_project::read_bounded(root, Path::new(FILE), BYTES).map_err(|_| unavailable())?
    else {
        return Ok(Ledger::new());
    };
    let mut ledger: Ledger = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if ledger.len() > MAX_RECORDS {
        return Err(unavailable());
    }
    for (id, record) in &mut ledger {
        tasks::normalize_retention(&mut record.snapshot);
        if !self::id(id)
            || record.slot >= SLOTS
            || !model::valid_id(&record.owner)
            || !model::valid_id(&record.generation)
            || record.restore()?.metadata().id().as_str() != id
        {
            return Err(unavailable());
        }
    }
    Ok(ledger)
}

fn save(root: &Path, ledger: &Ledger) -> Result<(), RpcError> {
    let bytes = serde_json::to_vec(ledger).map_err(|_| unavailable())?;
    mcp_project::publish_bounded(root, Path::new(FILE), &bytes, true, BYTES)
        .map_err(|_| unavailable())?;
    mcp_project::sync(&std::fs::File::open(root.join(".hub/local")).map_err(|_| unavailable())?)
        .map_err(|_| unavailable())
}

impl Record {
    fn restore(&self) -> Result<Snapshot, RpcError> {
        let snapshot = Snapshot::restore(&self.snapshot).map_err(|_| unavailable())?;
        tasks::validate_result(AGENT_RUN, &snapshot)?;
        Ok(snapshot)
    }

    fn apply(
        &mut self,
        before: &Snapshot,
        state: State,
        message: Option<&str>,
    ) -> Result<Snapshot, RpcError> {
        let clock = tasks::now_for(before)?;
        // Retention starts when the turn settles, however long it ran.
        let ttl = tasks::settled_ttl(&self.snapshot, &clock).ok_or_else(unavailable)?;
        let settle = |metadata: Metadata| {
            metadata
                .updated(clock.clone(), ttl)
                .map_err(|_| unavailable())
        };
        let mut metadata = before
            .updated_metadata(clock.clone())
            .map_err(|_| unavailable())?
            .without_message();
        if matches!(
            state,
            State::Completed(_) | State::Failed(_) | State::Cancelled
        ) {
            metadata = settle(metadata)?;
        }
        if let Some(message) = message {
            metadata = metadata.with_message(message).map_err(|_| unavailable())?;
        }
        let candidate = Snapshot::new(metadata.clone(), state);
        let result = candidate.ok().filter(|snapshot| {
            tasks::validate_result(AGENT_RUN, snapshot).is_ok()
                && serde_json::to_vec(snapshot)
                    .is_ok_and(|bytes| bytes.len() <= RECORD_BYTES - 24 * 1024)
        });
        let snapshot = if let Some(result) = result {
            result
        } else {
            Snapshot::new(
                settle(metadata.without_message())?,
                State::Failed(RpcError::new(
                    -32603,
                    "Agent Task snapshot exceeds its budget or violates its result schema",
                )),
            )
            .map_err(|_| unavailable())?
        };
        before
            .validate_successor(&snapshot, &clock)
            .map_err(|_| unavailable())?;
        let policy = policy();
        for key in snapshot
            .pending_keys()
            .filter(|key| !before.pending_keys().any(|existing| existing == *key))
        {
            // A live turn may ask any number of questions. Keys carry the
            // admission's generation and an increasing sequence, so the
            // latest ones are enough to refuse reuse.
            let expired = (self.issued.len() + 1).saturating_sub(RECENT_KEYS);
            self.issued.drain(..expired);
            InputHistory::restore(self.issued.clone(), &policy)
                .and_then(|mut history| history.issue(key, &policy))
                .map_err(|_| unavailable())?;
            self.issued.push(key.to_owned());
        }
        self.snapshot = json!(snapshot);
        Ok(snapshot)
    }

    fn recover(&mut self, root: &Path) -> Result<(Snapshot, bool), RpcError> {
        let current = self.restore()?;
        if current.terminal()
            || current.ensure_live(&tasks::now_for(&current)?).is_err()
            || slot(root, self.slot)?.is_none()
        {
            return Ok((current, false));
        }
        Ok((self.abandon(&current)?, true))
    }

    fn abandon(&mut self, current: &Snapshot) -> Result<Snapshot, RpcError> {
        self.answers.clear();
        self.apply(current, interrupted(Interruption::OwnerLost, None), None)
    }
}

fn retire_slot(ledger: &mut Ledger, index: usize) -> Result<(), RpcError> {
    for record in ledger.values_mut().filter(|record| record.slot == index) {
        let snapshot = record.restore()?;
        if !snapshot.terminal() && snapshot.ensure_live(&tasks::now_for(&snapshot)?).is_ok() {
            record.abandon(&snapshot)?;
        }
    }
    Ok(())
}

/// `writer` is the ledger's [`lock`].
pub(super) fn reserve(
    writer: mcp_project::Lease,
    root: &Path,
    id: &str,
    owner: &str,
    client: &str,
    fingerprint: String,
) -> Result<(Snapshot, Option<mcp_project::Lease>), RpcError> {
    let mut ledger = load(root)?;
    // Inspect an explicit retry before pruning, so an expired, still-retained
    // request cannot silently turn into a fresh admission.
    if let Some(record) = ledger.get_mut(id) {
        if record.fingerprint != fingerprint {
            return Err(task::not_found());
        }
        let (snapshot, changed) = record.recover(root)?;
        snapshot
            .ensure_live(&tasks::now_for(&snapshot)?)
            .map_err(|_| task::not_found())?;
        if changed {
            save(root, &ledger)?;
        }
        return Ok((snapshot, None));
    }
    for record in ledger.values_mut() {
        record.recover(root)?;
    }
    let clock = tasks::now()?;
    ledger.retain(|_, record| {
        record.restore().is_ok_and(|snapshot| {
            let now = tasks::time_for(&snapshot, &clock);
            snapshot.ensure_live(now).is_ok()
        })
    });
    policy()
        .admit(ledger.len() + 1, (ledger.len() + 1) * RECORD_BYTES, 1)
        .map_err(|_| records_full(&ledger, &clock))?;
    for index in 0..SLOTS {
        let Some(lease) = slot(root, index)? else {
            continue;
        };
        // The previous owner could exit between the recovery scan and this
        // acquisition. Hold the slot while retiring any such live snapshot.
        retire_slot(&mut ledger, index)?;
        let snapshot = Snapshot::new(
            Metadata::new(
                TaskId::new(id).map_err(|_| unavailable())?,
                clock,
                RUNNING_TTL,
            )
            .and_then(|metadata| metadata.with_poll_interval(250))
            .and_then(|metadata| metadata.with_message("Agent turn queued"))
            .map_err(|_| unavailable())?,
            State::Working,
        )
        .map_err(|_| unavailable())?;
        ledger.insert(
            id.into(),
            Record {
                fingerprint,
                generation: model::id().map_err(|_| unavailable())?,
                owner: owner.into(),
                client: client.into(),
                slot: index,
                issued: Vec::new(),
                answers: BTreeMap::new(),
                cancel: false,
                snapshot: json!(snapshot),
            },
        );
        save(root, &ledger)?;
        return Ok((snapshot, Some(lease)));
    }
    // Running turns publish through this lock; don't hold it to read state.
    drop(writer);
    let state = Location::at(root.to_owned()).state;
    Err(turns_full(&read::relayed_turns(&state)))
}

fn remaining(questions: Value, answered: &BTreeMap<String, Answer>) -> Result<State, RpcError> {
    let Value::Object(mut questions) = questions else {
        return Ok(State::Working);
    };
    questions.retain(|key, _| !answered.contains_key(key));
    if questions.is_empty() {
        return Ok(State::Working);
    }
    Requests::restore(&Value::Object(questions)).map(State::RichInputRequired)
}

/// `_writer` is the ledger's [`lock`].
pub(super) fn manage(
    _writer: &mcp_project::Lease,
    root: &Path,
    request: &TaskRequest,
    context: &RequestContext,
    owner: Option<&str>,
    interrupt: impl FnOnce(),
) -> Result<TaskResult, RpcError> {
    let mut ledger = load(root)?;
    let record = ledger
        .get_mut(request.id().as_str())
        .ok_or_else(task::not_found)?;
    if !matches!(request, TaskRequest::Get { .. })
        && (Some(record.owner.as_str()) != owner
            || record.client != super::client_fingerprint(context)?)
    {
        return Err(task::not_found());
    }
    let (snapshot, mut changed) = record.recover(root)?;
    let clock = tasks::now_for(&snapshot)?;
    snapshot
        .ensure_live(&clock)
        .map_err(|_| task::not_found())?;
    let result = match request {
        TaskRequest::Get { .. } => TaskResult::Snapshot(snapshot),
        TaskRequest::Update { .. } => {
            if !record.cancel {
                let answers = snapshot.input_answers(request, context, &clock)?;
                if !answers.is_empty() {
                    record.answers.extend(
                        answers
                            .into_iter()
                            .map(|(key, answer)| (key, answer.into())),
                    );
                    let state =
                        remaining(record.snapshot["inputRequests"].clone(), &record.answers)?;
                    record.apply(&snapshot, state, Some("Processing agent input"))?;
                    if serde_json::to_vec(record).map_err(|_| unavailable())?.len() > RECORD_BYTES {
                        return Err(RpcError::new(
                            -32000,
                            "Pending agent answers exceed the Task storage budget; retry after earlier answers are processed",
                        ));
                    }
                    changed = true;
                }
            }
            TaskResult::Updated
        }
        TaskRequest::Cancel { .. } => {
            if !snapshot.terminal() && !record.cancel {
                record.cancel = true;
                record.answers.clear();
                changed = true;
            }
            TaskResult::Cancelled
        }
    };
    if changed {
        publish_change(|| save(root, &ledger), interrupt)?;
    }
    Ok(result)
}

fn publish_change(
    write: impl FnOnce() -> Result<(), RpcError>,
    interrupt: impl FnOnce(),
) -> Result<(), RpcError> {
    if let Err(error) = write() {
        // A failed flush can follow a successful rename. Stop the native owner
        // under the writer lock before it can deliver an uncertain decision.
        interrupt();
        return Err(error);
    }
    Ok(())
}

/// Ordinary MCP frontends share the worker and ledger, but own their input
/// through a legacy continuation or a connection-bound modern round instead
/// of a public Tasks request. Validate against the current snapshot under lock.
pub(super) fn ordinary(
    root: &Path,
    id: &str,
    owner: &str,
    responses: Option<&Value>,
    interrupt: impl FnOnce(),
) -> Result<Snapshot, RpcError> {
    let _lock = lock(root)?;
    let mut ledger = load(root)?;
    let record = ledger.get_mut(id).ok_or_else(task::not_found)?;
    if record.owner != owner {
        return Err(task::not_found());
    }
    let (mut snapshot, mut changed) = record.recover(root)?;
    snapshot
        .ensure_live(&tasks::now_for(&snapshot)?)
        .map_err(|_| task::not_found())?;
    if let Some(responses) = responses
        && !snapshot.terminal()
        && !record.cancel
        && let Some(questions) = record.snapshot.get("inputRequests")
    {
        let answers = Requests::restore(questions)?.answers(responses)?;
        if !answers.is_empty() {
            record.answers.extend(
                answers
                    .into_iter()
                    .map(|(key, answer)| (key, answer.into())),
            );
            let state = remaining(record.snapshot["inputRequests"].clone(), &record.answers)?;
            snapshot = record.apply(&snapshot, state, Some("Processing agent input"))?;
            if serde_json::to_vec(record).map_err(|_| unavailable())?.len() > RECORD_BYTES {
                return Err(unavailable());
            }
            changed = true;
        }
    }
    if changed {
        publish_change(|| save(root, &ledger), interrupt)?;
    }
    Ok(snapshot)
}

/// Only the worker holding the record's slot calls these methods.
pub(super) struct Job {
    pub(super) root: PathBuf,
    pub(super) id: String,
    pub(super) _lease: mcp_project::Lease,
}

impl Job {
    pub(super) fn cancel_requested(&self) -> Result<bool, RpcError> {
        let _lock = lock(&self.root)?;
        let ledger = load(&self.root)?;
        Ok(ledger.get(&self.id).ok_or_else(task::not_found)?.cancel)
    }

    pub(super) fn publish(
        &self,
        questions: Option<&Requests>,
        message: &str,
    ) -> Result<BTreeMap<String, Response>, RpcError> {
        self.write(|record| {
            if record.cancel {
                return Ok(Some(BTreeMap::new()));
            }
            // Both a caller's recovery ID and native sequence numbers can
            // recur. A new admission always issues different public keys.
            let prefix = format!("{}:", record.generation);
            let questions = questions.map_or(Value::Null, |questions| {
                let Value::Object(entries) = questions.as_value() else {
                    unreachable!("request map")
                };
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, question)| (format!("{prefix}{key}"), question))
                        .collect(),
                )
            });
            let state = remaining(questions, &record.answers)?;
            let before = record.restore()?;
            let snapshot = record.apply(&before, state, Some(message))?;
            if snapshot.terminal() {
                record.answers.clear();
                return Ok(None);
            }
            std::mem::take(&mut record.answers)
                .into_iter()
                .map(|(key, answer)| {
                    let key = key.strip_prefix(&prefix).ok_or_else(unavailable)?;
                    Ok((key.to_owned(), answer.into()))
                })
                .collect::<Result<_, RpcError>>()
                .map(Some)
        })?
        .ok_or_else(unavailable)
    }

    pub(super) fn finish(&self, state: State) -> Result<(), RpcError> {
        self.write(|record| {
            let snapshot = record.restore()?;
            if !snapshot.terminal() {
                record.answers.clear();
                record.apply(&snapshot, state, None)?;
            }
            Ok(())
        })
    }

    fn write<T>(
        &self,
        edit: impl FnOnce(&mut Record) -> Result<T, RpcError>,
    ) -> Result<T, RpcError> {
        let _lock = lock(&self.root)?;
        let mut ledger = load(&self.root)?;
        let record = ledger.get_mut(&self.id).ok_or_else(task::not_found)?;
        let result = edit(record)?;
        save(&self.root, &ledger)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::elicitation::Request;

    /// Takes the ledger lock and reserves, as an admission does.
    fn reserve(
        root: &Path,
        id: &str,
        owner: &str,
        client: &str,
        fingerprint: String,
    ) -> Result<(Snapshot, Option<mcp_project::Lease>), RpcError> {
        super::reserve(lock(root)?, root, id, owner, client, fingerprint)
    }

    #[test]
    fn agent_task_turn_limit_and_retained_result_limit_are_told_apart() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let admit = |index: usize| {
            reserve(
                root,
                &task_id(&format!("{index:032x}")),
                &"b".repeat(32),
                "client",
                "turn".into(),
            )
        };
        let mut leases: Vec<_> = (0..SLOTS).map(|index| admit(index).unwrap().1).collect();
        let error = admit(SLOTS).err().unwrap();
        let data = error.data.unwrap();
        assert_eq!(data["code"], "agent_turns_full", "{data}");
        assert_eq!((&data["count"], &data["maximum"]), (&json!(4), &json!(4)));

        // One turn keeps running while the others leave their results behind.
        leases.truncate(1);
        let now = now_millis();
        let mut ledger = load(root).unwrap();
        for index in 1..MAX_RECORDS {
            let id = task_id(&format!("{index:032x}"));
            // The first result settled 50 minutes ago, so it expires next.
            let settled = if index == 1 { now - 3_000_000 } else { now };
            ledger.insert(
                id.clone(),
                Record {
                    fingerprint: "settled".into(),
                    generation: "e".repeat(32),
                    owner: "b".repeat(32),
                    client: "client".into(),
                    slot: 1,
                    issued: Vec::new(),
                    answers: BTreeMap::new(),
                    cancel: false,
                    snapshot: stored(&id, settled, None, SETTLED_TTL, State::Cancelled),
                },
            );
        }
        save(root, &ledger).unwrap();
        let error = admit(MAX_RECORDS).err().unwrap();
        let data = error.data.unwrap();
        assert_eq!(data["code"], "agent_tasks_full", "{data}");
        assert_eq!((&data["count"], &data["maximum"]), (&json!(32), &json!(32)));
        assert_eq!(data["finished"], 31, "{data}");
        let retry = data["retryAfterMs"].as_u64().unwrap();
        assert!((1..=600_000).contains(&retry), "{data}");
        assert!(error.message.contains("10 minutes"), "{}", error.message);

        // Every result settled just before the clock went back half an hour.
        for (id, record) in &mut ledger {
            if record.restore().unwrap().terminal() {
                record.snapshot = stored(id, now + 1_800_000, None, SETTLED_TTL, State::Cancelled);
            }
        }
        save(root, &ledger).unwrap();
        let data = admit(MAX_RECORDS).err().unwrap().data.unwrap();
        let retry = data["retryAfterMs"].as_u64().unwrap();
        assert!((5_000_000..=5_400_000).contains(&retry), "{data}");
    }

    #[test]
    fn full_turn_slots_name_each_holder_and_its_execution() {
        let holder = json!({"kind":"codex","workspace":"acme#review","execution":"e1"});
        let error = turns_full(std::slice::from_ref(&holder));
        assert!(
            error
                .message
                .contains("codex in acme#review (execution e1)"),
            "{}",
            error.message
        );
        assert_eq!(error.data.unwrap()["holders"], json!([holder]));
    }

    #[test]
    fn agent_task_admission_waits_for_a_lock_another_call_holds() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let held = lock(root).unwrap();
        thread::scope(|scope| {
            scope.spawn(move || {
                thread::sleep(Duration::from_millis(100));
                drop(held);
            });
            let id = task_id(&"a".repeat(32));
            let (_, lease) = reserve(root, &id, &"b".repeat(32), "client", "turn".into()).unwrap();
            assert!(lease.is_some());
        });
    }

    #[test]
    fn agent_task_calls_outlast_a_busy_ledger_until_their_caller_leaves() {
        let mut attempts = 0;
        let settled = patiently(
            || true,
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(lock_held())
                } else {
                    Ok(attempts)
                }
            },
        );
        assert_eq!(settled.unwrap(), 3);
        let left = patiently(|| false, || Err::<(), _>(lock_held())).unwrap_err();
        assert!(busy(&left));
        // Any other failure is final.
        let failed = patiently(|| true, || Err::<(), _>(unavailable())).unwrap_err();
        assert!(!busy(&failed));
    }

    #[test]
    fn agent_task_reopen_reconciles_a_lost_owner_without_reserving_again() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let owner = "b".repeat(32);
        let reserve = || self::reserve(root, &id, &owner, "client", "fingerprint".into()).unwrap();
        let (started, lease) = reserve();
        assert!(lease.is_some());
        let (reopened, duplicate) = reserve();
        assert_eq!(started, reopened);
        assert!(duplicate.is_none());
        drop(lease);
        let (interrupted, duplicate) = reserve();
        assert!(duplicate.is_none());
        assert_eq!(interrupted.status(), "failed");
        assert_eq!(json!(interrupted)["error"]["data"]["reason"], "owner_lost");
        assert_eq!(reserve().0, interrupted);
    }

    #[test]
    fn agent_task_slot_reassigned_after_recovery_scan_retires_its_old_record() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let (_, prior) = reserve(root, &id, &"b".repeat(32), "client", "first".into()).unwrap();
        let _writer = lock(root).unwrap();
        let mut ledger = load(root).unwrap();
        let record = ledger.get_mut(&id).unwrap();
        assert!(!record.recover(root).unwrap().1);
        let index = record.slot;
        drop(prior);
        let _next = slot(root, index).unwrap().unwrap();
        retire_slot(&mut ledger, index).unwrap();
        assert_eq!(ledger[&id].restore().unwrap().status(), "failed");
    }

    #[test]
    fn agent_task_readmitted_after_pruning_never_reuses_an_input_key() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let owner = "b".repeat(32);
        let reserve_job = || Job {
            root: root.into(),
            id: id.clone(),
            _lease: reserve(root, &id, &owner, "client", "turn".into())
                .unwrap()
                .1
                .unwrap(),
        };
        let question = Request::from_params(
            &json!({"message":"Continue?","requestedSchema":{"type":"object","properties":{}}}),
            None,
        )
        .unwrap();
        let requests = Requests::new([("input-1".into(), question)]).unwrap();
        let issue = |job: &Job| {
            job.publish(Some(&requests), "Pending").unwrap();
            load(root).unwrap()[&id]
                .restore()
                .unwrap()
                .pending_key()
                .unwrap()
                .to_owned()
        };
        let first = reserve_job();
        let first_key = issue(&first);
        first.finish(State::Cancelled).unwrap();
        drop(first);
        let mut ledger = load(root).unwrap();
        ledger.get_mut(&id).unwrap().snapshot = json!(
            Snapshot::new(
                Metadata::new(
                    TaskId::new(&id).unwrap(),
                    task::Timestamp::from_unix_millis(1).unwrap(),
                    SETTLED_TTL
                )
                .unwrap(),
                State::Cancelled,
            )
            .unwrap()
        );
        save(root, &ledger).unwrap();
        let other = task_id(&"c".repeat(32));
        reserve(root, &other, &owner, "client", "other".into()).unwrap();
        let second = reserve_job();
        assert_ne!(issue(&second), first_key);
    }

    #[test]
    fn agent_task_keeps_asking_past_its_retained_question_keys() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let job = Job {
            root: root.into(),
            id: id.clone(),
            _lease: reserve(root, &id, &"b".repeat(32), "client", "turn".into())
                .unwrap()
                .1
                .unwrap(),
        };
        let question = Request::from_params(
            &json!({"message":"Continue?","requestedSchema":{"type":"object","properties":{}}}),
            None,
        )
        .unwrap();
        let ask = |key: String| {
            let requests = Requests::new([(key, question.clone())]).unwrap();
            job.publish(Some(&requests), "Pending")
        };
        let last = 2 * RECENT_KEYS;
        for index in 1..=last {
            ask(format!("input-{index}")).unwrap();
        }
        let record = &load(root).unwrap()[&id];
        assert_eq!(record.restore().unwrap().status(), "input_required");
        // An earlier build still reads the record.
        InputHistory::restore(record.issued.clone(), &policy()).unwrap();
        assert!(ask(format!("input-{}", last - 1)).is_err());
    }

    #[test]
    fn agent_task_running_for_hours_stays_live_and_retention_starts_when_it_settles() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let owner = "b".repeat(32);
        let (reserved, lease) = reserve(root, &id, &owner, "client", "turn".into()).unwrap();
        assert_eq!(reserved.metadata().ttl_ms(), RUNNING_TTL);
        let job = Job {
            root: root.into(),
            id: id.clone(),
            _lease: lease.unwrap(),
        };
        // Move the running Task's creation three settled retention periods back.
        let started = now_millis() - 3 * SETTLED_TTL;
        let mut ledger = load(root).unwrap();
        ledger.get_mut(&id).unwrap().snapshot =
            stored(&id, started, None, RUNNING_TTL, State::Working);
        save(root, &ledger).unwrap();

        job.publish(None, "Agent turn working").unwrap();
        // Admitting another turn prunes expired records; the running one stays.
        reserve(
            root,
            &task_id(&"c".repeat(32)),
            &owner,
            "client",
            "other".into(),
        )
        .unwrap();
        assert_eq!(
            load(root).unwrap()[&id].restore().unwrap().status(),
            "working"
        );

        job.finish(State::Cancelled).unwrap();
        let settled = load(root).unwrap()[&id].restore().unwrap();
        assert_eq!(settled.status(), "cancelled");
        let settled_at = started
            + u64::try_from(
                settled
                    .metadata()
                    .updated_at()
                    .elapsed_millis_since(&at(started))
                    .unwrap(),
            )
            .unwrap();
        assert!(
            settled
                .ensure_live(&at(settled_at + SETTLED_TTL - 1))
                .is_ok()
        );
        assert!(settled.ensure_live(&at(settled_at + SETTLED_TTL)).is_err());
    }

    #[test]
    fn agent_task_records_from_older_builds_keep_running_and_retire_after_settling() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let id = task_id(&"a".repeat(32));
        let owner = "b".repeat(32);
        let job = Job {
            root: root.into(),
            id: id.clone(),
            _lease: reserve(root, &id, &owner, "client", "turn".into())
                .unwrap()
                .1
                .unwrap(),
        };
        let started = now_millis() - 3 * SETTLED_TTL;
        let settled = task_id(&"d".repeat(32));
        let mut ledger = load(root).unwrap();
        // An older build gave this running Task a TTL counted from creation.
        ledger.get_mut(&id).unwrap().snapshot =
            stored(&id, started, None, SETTLED_TTL, State::Working);
        // An older build settled this Task two hours ago with the running TTL.
        ledger.insert(
            settled.clone(),
            Record {
                fingerprint: "settled".into(),
                generation: "e".repeat(32),
                owner: owner.clone(),
                client: "client".into(),
                slot: 3,
                issued: Vec::new(),
                answers: BTreeMap::new(),
                cancel: false,
                snapshot: stored(
                    &settled,
                    started,
                    Some(started + SETTLED_TTL),
                    RUNNING_TTL,
                    State::Cancelled,
                ),
            },
        );
        save(root, &ledger).unwrap();

        job.publish(None, "Agent turn working").unwrap();
        reserve(
            root,
            &task_id(&"c".repeat(32)),
            &owner,
            "client",
            "other".into(),
        )
        .unwrap();
        let ledger = load(root).unwrap();
        assert_eq!(ledger[&id].restore().unwrap().status(), "working");
        assert!(!ledger.contains_key(&settled));
    }

    #[test]
    fn agent_task_survives_the_system_clock_stepping_back() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let owner = "b".repeat(32);
        let [settled, running, distant] = ["a", "c", "d"].map(|digit| task_id(&digit.repeat(32)));
        let job = Job {
            root: root.into(),
            id: running.clone(),
            _lease: reserve(root, &running, &owner, "client", "turn".into())
                .unwrap()
                .1
                .unwrap(),
        };
        // Records written before the clock went back a minute, or by a clock
        // that was days ahead.
        let ahead = now_millis() + 60_000;
        let wrong = now_millis() + 100 * SETTLED_TTL;
        let mut ledger = load(root).unwrap();
        ledger.get_mut(&running).unwrap().snapshot =
            stored(&running, ahead, None, RUNNING_TTL, State::Working);
        for (id, at) in [(&settled, ahead), (&distant, wrong)] {
            ledger.insert(
                id.clone(),
                Record {
                    fingerprint: "turn".into(),
                    generation: "e".repeat(32),
                    owner: owner.clone(),
                    client: "client".into(),
                    slot: 3,
                    issued: Vec::new(),
                    answers: BTreeMap::new(),
                    cancel: false,
                    snapshot: stored(id, at, None, SETTLED_TTL, State::Cancelled),
                },
            );
        }
        save(root, &ledger).unwrap();

        let read = |id: &str| ordinary(root, id, &owner, None, || ());
        assert_eq!(read(&settled).unwrap().status(), "cancelled");
        // Admitting another turn prunes expired records.
        let next = task_id(&"f".repeat(32));
        reserve(root, &next, &owner, "client", "next".into()).unwrap();
        assert_eq!(read(&settled).unwrap().status(), "cancelled");
        assert!(read(&distant).is_err());
        job.finish(State::Cancelled).unwrap();
        assert_eq!(read(&running).unwrap().status(), "cancelled");
    }

    fn now_millis() -> u64 {
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    }

    fn at(millis: u64) -> task::Timestamp {
        task::Timestamp::from_unix_millis(millis).unwrap()
    }

    /// A stored snapshot created at `created`, last updated at `updated` or at creation.
    fn stored(id: &str, created: u64, updated: Option<u64>, ttl: u64, state: State) -> Value {
        let mut metadata = Metadata::new(TaskId::new(id).unwrap(), at(created), ttl).unwrap();
        if let Some(updated) = updated {
            metadata = metadata.updated(at(updated), ttl).unwrap();
        }
        json!(Snapshot::new(metadata, state).unwrap())
    }

    #[test]
    fn agent_task_uncertain_commit_signals_the_worker_before_returning_error() {
        let mut signalled = false;
        let mut renamed = false;
        assert!(
            publish_change(
                || {
                    renamed = true;
                    Err(unavailable())
                },
                || signalled = true
            )
            .is_err()
        );
        assert!(renamed && signalled);
    }
}
