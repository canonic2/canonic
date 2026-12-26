//! Durable protocol tracking for manager-owned workspace preparation operations.
//! The manager remains the only executor; reopening never replays admission.
use super::{catalog, commands, envelopes};
use crate::integrations::mcp_project;
use crate::interface::cli::Cli;
use crate::workspaces;
use canonic_mcp_kit::{
    RpcError,
    task::{
        self, Metadata, Snapshot, State, TaskId, TaskOptions, TaskRequest, TaskResult, Timestamp,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const FILE: &str = ".hub/local/mcp-tasks.json";
const BYTES: u64 = 4 * 1024 * 1024;
const RECORD_BYTES: usize = 64 * 1024;
/// A working Task's TTL. It never expires while its work runs; half the
/// protocol bound leaves room for later revisions.
pub(super) const RUNNING_TTL: u64 = task::MAX_MILLIS / 2;
/// How long a settled Task stays readable after it settles.
pub(super) const SETTLED_TTL: u64 = 3_600_000;

/// The TTL, counted from the stored snapshot's creation as the protocol
/// requires, that keeps its Task readable for `SETTLED_TTL` after `settled`.
pub(super) fn settled_ttl(snapshot: &Value, settled: &Timestamp) -> Option<u64> {
    let created = Timestamp::parse(snapshot["createdAt"].as_str()?).ok()?;
    u64::try_from(settled.elapsed_millis_since(&created).ok()?)
        .ok()?
        .checked_add(SETTLED_TTL)
}

/// Gives a stored snapshot the retention this build applies, whichever build
/// wrote it: builds that counted a one-hour TTL from creation share these
/// ledgers. A working Task never expires, and a settled one retires
/// `SETTLED_TTL` after it settled.
pub(super) fn normalize_retention(snapshot: &mut Value) {
    let Some(ttl) = snapshot["ttlMs"].as_u64() else {
        return;
    };
    let normalized = match snapshot["status"].as_str() {
        Some("working" | "input_required") if ttl < RUNNING_TTL => Some(RUNNING_TTL),
        Some("completed" | "failed" | "cancelled") if ttl >= RUNNING_TTL => {
            snapshot["lastUpdatedAt"]
                .as_str()
                .and_then(|settled| Timestamp::parse(settled).ok())
                .and_then(|settled| settled_ttl(snapshot, &settled))
        }
        _ => None,
    };
    if let Some(ttl) = normalized {
        snapshot["ttlMs"] = json!(ttl);
    }
}

fn lease(root: &Path) -> Result<mcp_project::Lease, RpcError> {
    mcp_project::try_lease(root, Path::new(".hub/local/mcp-tasks.lock"))
        .map_err(|_| internal())?
        .ok_or_else(|| {
            RpcError::new(-32000, "Task tracking is busy; retry this request shortly")
                .with_data(json!({"retryable":true,"retryAfterMs":100}))
        })
}

pub(super) fn policy() -> TaskOptions {
    TaskOptions {
        max_records: 32,
        max_bytes: usize::try_from(BYTES).expect("task byte limit fits usize"),
        max_running: 32,
        max_input_rounds: 1,
        // The manager operation runs until it settles or is cancelled.
        execution_timeout: None,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    tool: String,
    version: u8,
    request: String,
    operation: Option<String>,
    generation: Option<String>,
    cancel_requested: bool,
    snapshot: Value,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    records: BTreeMap<String, Record>,
}

fn internal() -> RpcError {
    RpcError::new(
        -32603,
        "Task tracking state is unavailable; inspect operation_show or status before retrying work",
    )
}
pub(super) fn now() -> Result<Timestamp, RpcError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| internal())?
        .as_millis();
    Timestamp::from_unix_millis(u64::try_from(millis).map_err(|_| internal())?)
        .map_err(|_| internal())
}

/// The time to judge or revise `snapshot` at: `now`, or its last update when
/// the system clock stepped back since. After a step longer than the retention
/// period neither time can be trusted, so the clock is used as it is.
pub(super) fn time_for<'a>(snapshot: &'a Snapshot, now: &'a Timestamp) -> &'a Timestamp {
    let updated = snapshot.metadata().updated_at();
    let stepped_back = updated
        .elapsed_millis_since(now)
        .is_ok_and(|ahead| ahead <= u128::from(SETTLED_TTL));
    if stepped_back { updated } else { now }
}

pub(super) fn now_for(snapshot: &Snapshot) -> Result<Timestamp, RpcError> {
    Ok(time_for(snapshot, &now()?).clone())
}

pub(super) fn root(cli: &Cli) -> Result<PathBuf, RpcError> {
    let location = workspaces::location(cli).map_err(|_| internal())?;
    workspaces::project::root_of(&location.state)
        .canonicalize()
        .map_err(|_| internal())
}
fn load(root: &Path) -> Result<Ledger, RpcError> {
    let bytes = mcp_project::read_bounded(root, Path::new(FILE), BYTES).map_err(|_| internal())?;
    let mut ledger: Ledger = bytes
        .map_or_else(
            || Ok(Ledger::default()),
            |bytes| serde_json::from_slice(&bytes),
        )
        .map_err(|_| internal())?;
    if ledger.records.len() > policy().max_records {
        return Err(internal());
    }
    for (id, record) in &mut ledger.records {
        normalize_retention(&mut record.snapshot);
        let snapshot = restore(record)?;
        if snapshot.metadata().id().as_str() != id
            || !workspaces::model::valid_id(&record.request)
            || serde_json::to_vec(record).map_err(|_| internal())?.len() > RECORD_BYTES
        {
            return Err(internal());
        }
    }
    Ok(ledger)
}

fn save(root: &Path, ledger: &Ledger) -> Result<(), RpcError> {
    let bytes = serde_json::to_vec(ledger).map_err(|_| internal())?;
    mcp_project::publish_bounded(root, Path::new(FILE), &bytes, true, BYTES)
        .map_err(|_| internal())?;
    mcp_project::sync_directory(&root.join(".hub/local")).map_err(|_| internal())
}
fn restore(record: &Record) -> Result<Snapshot, RpcError> {
    if !eligible(&record.tool) || record.version != 2 {
        return Err(internal());
    }
    let snapshot = Snapshot::restore(&record.snapshot).map_err(|_| internal())?;
    validate_result(&record.tool, &snapshot)?;
    Ok(snapshot)
}

pub(super) fn validate_result(tool: &str, snapshot: &Snapshot) -> Result<(), RpcError> {
    static CONTRACTS: std::sync::OnceLock<
        Result<canonic_mcp_kit::Catalog, canonic_mcp_kit::CatalogError>,
    > = std::sync::OnceLock::new();
    if let Some(schema) = CONTRACTS
        .get_or_init(catalog::catalog)
        .as_ref()
        .map_err(|_| internal())?
        .result_schema(tool)
    {
        schema.validate_snapshot(snapshot).map_err(|_| internal())?;
    }
    Ok(())
}
pub(super) fn eligible(name: &str) -> bool {
    matches!(
        name,
        "workspace_create" | "workspace_attach" | "workspace_prepare"
    )
}

/// The lease covers reservation and no-wait admission, so another connection
/// cannot mistake admission in flight for a crashed admission. No user wait.
pub(super) fn create(
    base: &Cli,
    cli: &Cli,
    name: &str,
    arguments: &Value,
) -> Result<TaskResult, RpcError> {
    create_with(base, cli, name, arguments, crate::envelope)
}

fn create_with(
    base: &Cli,
    cli: &Cli,
    name: &str,
    arguments: &Value,
    mut invoke: impl FnMut(&Cli) -> Value,
) -> Result<TaskResult, RpcError> {
    if let Some(request) = arguments["request_id"].as_str()
        && !workspaces::model::valid_id(request)
    {
        return Err(RpcError::new(
            -32602,
            "request_id must be 32 lowercase hex digits; omit it to generate one automatically",
        ));
    }
    let root = root(cli)?;
    if root != self::root(base)? {
        return Err(RpcError::new(
            -32602,
            "Deferred work must use this server's project; connect a server in the requested project",
        ));
    }
    let _lease = lease(&root)?;
    let clock = now()?;
    let mut ledger = load(&root)?;
    ledger.records.retain(|_, record| {
        Snapshot::restore(&record.snapshot).is_ok_and(|snapshot| {
            let now = time_for(&snapshot, &clock);
            snapshot.metadata().ensure_live(now).is_ok()
        })
    });
    make_room(cli, &mut ledger, &mut invoke)?;
    if serde_json::to_vec(arguments).map_err(|_| internal())?.len() > RECORD_BYTES / 2 {
        return Err(RpcError::new(
            -32602,
            "Deferred arguments exceed the tracking budget; use the ordinary call",
        ));
    }
    let id = workspaces::model::id().map_err(|_| internal())?;
    let request = arguments["request_id"].as_str().unwrap_or(&id).to_owned();
    let snapshot = Snapshot::new(
        Metadata::new(
            TaskId::new(&id).map_err(|_| internal())?,
            clock,
            RUNNING_TTL,
        )
        .map_err(|_| internal())?
        .with_poll_interval(1000)
        .map_err(|_| internal())?,
        State::Working,
    )
    .map_err(|_| internal())?;
    let record = Record {
        tool: name.into(),
        version: 2,
        request: request.clone(),
        operation: None,
        generation: None,
        cancel_requested: false,
        snapshot: json!(snapshot),
    };
    ledger.records.insert(id.clone(), record);
    save(&root, &ledger)?; // Discoverable intent precedes operation admission.
    let mut arguments = arguments.clone();
    arguments["request_id"] = json!(request);
    arguments["no_wait"] = json!(true);
    let command = commands::command(name, &arguments).ok_or_else(internal)?;
    let outcome = invoke(&Cli {
        command,
        ..cli.clone()
    });
    let record = ledger.records.get_mut(&id).expect("reserved task");
    if outcome["ok"] == true {
        record.operation = outcome["data"]["operation"]["id"]
            .as_str()
            .map(str::to_owned);
        record.generation = outcome["data"]["operation"]["generation_id"]
            .as_str()
            .map(str::to_owned);
    } else {
        settle(record, State::Completed(envelopes::result(outcome)))?;
    }
    save(&root, &ledger)?;
    Ok(TaskResult::Created(restore(record_ref(&ledger, &id)?)?))
}

/// Makes room for one more Task in a full ledger: the least recently updated
/// settled Task leaves. Working Tasks never expire and are never evicted, so
/// when none has settled their operations are read and finished ones settle.
/// The record count alone decides: every record may be running, and all of them
/// at `RECORD_BYTES` fit the ledger. `load` refuses more than `max_records`, so
/// one eviction is enough.
fn make_room(
    cli: &Cli,
    ledger: &mut Ledger,
    invoke: &mut impl FnMut(&Cli) -> Value,
) -> Result<(), RpcError> {
    if ledger.records.len() < policy().max_records {
        return Ok(());
    }
    let mut oldest = oldest_settled(ledger);
    if oldest.is_none() {
        for record in ledger.records.values_mut() {
            // A Task whose operation cannot be read now stays working.
            let _ = observe(cli, record, invoke);
        }
        oldest = oldest_settled(ledger);
    }
    let Some(id) = oldest else {
        return Err(RpcError::new(
            -32000,
            "Every Task slot holds running work; poll tasks/get or cancel one with tasks/cancel, then retry",
        ));
    };
    ledger.records.remove(&id);
    Ok(())
}

/// The settled Task updated least recently, if any has settled.
fn oldest_settled(ledger: &Ledger) -> Option<String> {
    ledger
        .records
        .iter()
        .filter_map(|(id, record)| {
            let snapshot = restore(record).ok().filter(Snapshot::terminal)?;
            Some((snapshot.metadata().updated_at().clone(), id))
        })
        .min()
        .map(|(_, id)| id.clone())
}

fn record_ref<'a>(ledger: &'a Ledger, id: &str) -> Result<&'a Record, RpcError> {
    ledger.records.get(id).ok_or_else(task::not_found)
}

fn settle(record: &mut Record, state: State) -> Result<(), RpcError> {
    let previous = restore(record)?;
    if previous.terminal() {
        return Ok(());
    }
    // Retention starts when the work settles, however long it ran.
    let clock = now_for(&previous)?;
    let ttl = settled_ttl(&record.snapshot, &clock).ok_or_else(internal)?;
    let metadata = previous
        .metadata()
        .clone()
        .updated(clock.clone(), ttl)
        .map_err(|_| internal())?
        .without_message();
    let mut snapshot = Snapshot::new(metadata.clone(), state).unwrap_or_else(|_| {
        Snapshot::new(metadata.clone(), State::Failed(RpcError::new(-32603,"Operation result cannot fit a Task snapshot; inspect operation_show for its retained outcome"))).expect("bounded failure snapshot")
    });
    if serde_json::to_vec(&snapshot).map_err(|_| internal())?.len() > RECORD_BYTES / 2 {
        snapshot = Snapshot::new(metadata, State::Failed(RpcError::new(-32603,"Operation result exceeds the Task budget; inspect operation_show for the retained outcome"))).map_err(|_| internal())?;
    }
    previous
        .validate_successor(&snapshot, &clock)
        .map_err(|_| internal())?;
    record.snapshot = json!(snapshot);
    restore(record)?;
    Ok(())
}

fn observe(
    cli: &Cli,
    record: &mut Record,
    invoke: &mut impl FnMut(&Cli) -> Value,
) -> Result<(), RpcError> {
    if restore(record)?.terminal() {
        return Ok(());
    }
    let arguments = json!({"id":record.operation.as_deref().unwrap_or(&record.request)});
    let command = commands::command("operation_show", &arguments).ok_or_else(internal)?;
    let outcome = invoke(&Cli {
        command,
        ..cli.clone()
    });
    if outcome["ok"] != true {
        if outcome["error"]["code"] == "operation_missing" {
            return settle(
                record,
                State::Failed(RpcError::new(
                    -32603,
                    "Admission outcome is unknown or the operation was retired. Inspect status before retrying; this task never replays work",
                )),
            );
        }
        return Err(internal());
    }
    let operation = &outcome["data"]["operation"];
    record.operation = operation["id"]
        .as_str()
        .map(str::to_owned)
        .or(record.operation.take());
    record.generation = operation["generation_id"]
        .as_str()
        .map(str::to_owned)
        .or(record.generation.take());
    match operation["phase"].as_str() {
        Some("cancelled") => settle(record, State::Cancelled),
        Some("succeeded" | "failed" | "recovery_required") => {
            settle(record, State::Completed(envelopes::result(outcome)))
        }
        _ => describe(
            record,
            super::creation::preparation_message(&outcome["data"]),
        ),
    }
}

/// Shows a working task's current copy in its status message, or clears it.
fn describe(record: &mut Record, message: Option<String>) -> Result<(), RpcError> {
    let previous = restore(record)?;
    if previous.metadata().status_message() == message.as_deref() {
        return Ok(());
    }
    let clock = now_for(&previous)?;
    let mut metadata = previous
        .metadata()
        .clone()
        .updated(clock.clone(), RUNNING_TTL)
        .map_err(|_| internal())?
        .without_message();
    if let Some(message) = message {
        // A path too long for the message bound leaves the message empty.
        metadata = metadata.clone().with_message(message).unwrap_or(metadata);
    }
    let snapshot = Snapshot::new(metadata, State::Working).map_err(|_| internal())?;
    previous
        .validate_successor(&snapshot, &clock)
        .map_err(|_| internal())?;
    record.snapshot = json!(snapshot);
    Ok(())
}

pub(super) fn manage(cli: &Cli, request: &TaskRequest) -> Result<TaskResult, RpcError> {
    manage_with(cli, request, crate::envelope)
}

fn manage_with(
    cli: &Cli,
    request: &TaskRequest,
    mut invoke: impl FnMut(&Cli) -> Value,
) -> Result<TaskResult, RpcError> {
    let root = root(cli)?;
    if mcp_project::read_bounded(&root, Path::new(FILE), BYTES)
        .map_err(|_| internal())?
        .is_none()
    {
        return Err(task::not_found());
    }
    let _lease = lease(&root)?;
    let mut ledger = load(&root)?;
    let id = request.id().as_str();
    let record = ledger.records.get_mut(id).ok_or_else(task::not_found)?;
    let snapshot = restore(record)?;
    snapshot
        .metadata()
        .ensure_live(&now_for(&snapshot)?)
        .map_err(|_| task::not_found())?;
    if matches!(request, TaskRequest::Update { .. }) {
        return Err(RpcError::new(
            -32602,
            "These tasks accept no input; poll tasks/get or cancel tasks/cancel",
        ));
    }
    observe(cli, record, &mut invoke)?;
    if matches!(request, TaskRequest::Cancel { .. }) {
        record.cancel_requested = true;
    }
    if record.cancel_requested && !restore(record)?.terminal() {
        record.cancel_requested = true;
        // Persist cancellation intent before requesting cooperative cancellation.
        save(&root, &ledger)?;
        let record = ledger.records.get_mut(id).expect("retained task");
        let (Some(operation), Some(generation)) = (&record.operation, &record.generation) else {
            return Err(internal());
        };
        let command = commands::command(
            "operation_cancel",
            &json!({"id":operation,"generation":generation}),
        )
        .ok_or_else(internal)?;
        let outcome = invoke(&Cli {
            command,
            ..cli.clone()
        });
        if outcome["ok"] != true {
            return Err(internal());
        }
    }
    let snapshot = restore(record_ref(&ledger, id)?)?;
    save(&root, &ledger)?;
    Ok(match request {
        TaskRequest::Get { .. } => TaskResult::Snapshot(snapshot),
        TaskRequest::Cancel { .. } => TaskResult::Cancelled,
        TaskRequest::Update { .. } => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        working("a".repeat(32))
    }

    /// Fills the ledger with working Tasks; the one at index N in the returned
    /// IDs tracks the operation whose ID is N in 32 hex digits.
    fn fill(root: &Path) -> Vec<String> {
        let mut ledger = Ledger::default();
        let ids: Vec<_> = (0..policy().max_records)
            .map(|index| {
                let id = workspaces::model::id().unwrap();
                let mut record = working(id.clone());
                record.operation = Some(format!("{index:032x}"));
                ledger.records.insert(id.clone(), record);
                id
            })
            .collect();
        let _lease = mcp_project::lease(root).unwrap();
        save(root, &ledger).unwrap();
        ids
    }

    fn working(id: String) -> Record {
        let snapshot = Snapshot::new(
            Metadata::new(TaskId::new(&id).unwrap(), now().unwrap(), RUNNING_TTL).unwrap(),
            State::Working,
        )
        .unwrap();
        Record {
            tool: "workspace_create".into(),
            version: 2,
            request: id,
            operation: None,
            generation: None,
            cancel_requested: false,
            snapshot: json!(snapshot),
        }
    }

    #[test]
    fn tasks_require_per_call_capability_and_preserve_ordinary_tool_discovery() {
        use canonic_mcp_kit::{Inbound, Session};
        for supported in [false, true] {
            let mut session = Session::try_new(
                std::sync::Arc::new(catalog::catalog().unwrap()),
                super::super::options("", crate::features::agents::ProjectSelection::Explicit)
                    .unwrap()
                    .session,
            )
            .unwrap();
            let capabilities = if supported {
                json!({"extensions":{"io.modelcontextprotocol/tasks":{}}})
            } else {
                json!({})
            };
            let params = json!({"name":"workspace_create","arguments":{"name":"feature","deferred":true},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":capabilities}});
            assert!(matches!(
                session.receive_value(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})
                ),
                Inbound::Tool { .. }
            ));
            assert_eq!(
                session
                    .request_context(&json!(1))
                    .unwrap()
                    .require_tasks()
                    .is_ok(),
                supported
            );
        }
        for tool in catalog::catalog().unwrap().tools() {
            assert_eq!(
                tool.input_schema["properties"].get("deferred").is_some(),
                eligible(&tool.name)
            );
        }
    }

    #[test]
    fn invalid_request_ids_leave_existing_tasks_pollable_and_cancellable() {
        use crate::interface::cli::{Command, OperationCommand};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let task_id = TaskId::new("a".repeat(32)).unwrap();
        let operation = "b".repeat(32);
        let generation = "c".repeat(32);
        let mut existing = record();
        existing.operation = Some(operation.clone());
        existing.generation = Some(generation.clone());
        let mut ledger = Ledger::default();
        ledger.records.insert(task_id.as_str().into(), existing);
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        let before = std::fs::read(root.join(FILE)).unwrap();
        let catalog = catalog::catalog().unwrap();
        for name in ["workspace_create", "workspace_attach"] {
            for request in ["g".repeat(32), "A".repeat(32)] {
                let arguments = json!({"name":"feature","path":"/fixture","deferred":true,"request_id":request});
                // The published schema and the persistence boundary both refuse.
                assert!(
                    canonic_mcp_kit::schema::validate(
                        &catalog.get(name).unwrap().input_schema,
                        &arguments,
                    )
                    .is_err()
                );
                let error = create_with(&cli, &cli, name, &arguments, |_| {
                    panic!("invalid request must refuse before operation admission")
                })
                .expect_err("invalid request ID");
                assert_eq!(error.code, -32602);
                assert_eq!(std::fs::read(root.join(FILE)).unwrap(), before);
            }
        }
        let view = envelopes::success(
            2,
            json!({"operation":{"id":operation,"generation_id":generation,"phase":"effect_pending"}}),
        );
        let TaskResult::Snapshot(snapshot) = manage_with(
            &cli,
            &TaskRequest::Get {
                task_id: task_id.clone(),
            },
            |_| view.clone(),
        )
        .unwrap() else {
            panic!("existing task remains pollable")
        };
        assert_eq!(snapshot.status(), "working");
        let mut cancelled = false;
        manage_with(
            &cli,
            &TaskRequest::Cancel { task_id },
            |invocation| match &invocation.command {
                Command::Operation {
                    command: OperationCommand::Show { .. },
                } => view.clone(),
                Command::Operation {
                    command:
                        OperationCommand::Cancel {
                            ids,
                            generation: actual,
                            ..
                        },
                } => {
                    assert_eq!(ids, &vec![operation.clone()]);
                    assert_eq!(actual.as_ref(), Some(&generation));
                    cancelled = true;
                    envelopes::success(2, json!({}))
                }
                _ => panic!("unexpected command"),
            },
        )
        .unwrap();
        assert!(cancelled, "existing task remains cancellable");
        assert!(matches!(
            create_with(
                &cli,
                &cli,
                "workspace_create",
                &json!({"name":"next"}),
                |_| view.clone()
            )
            .unwrap(),
            TaskResult::Created(_)
        ));
        assert_eq!(load(&root).unwrap().records.len(), 2);
    }

    #[test]
    fn deferred_work_refuses_a_folder_inside_the_servers_project() {
        use crate::interface::cli::{Command, WorkspaceCommand};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
        let inside = root.join("packages/web");
        std::fs::create_dir_all(&inside).unwrap();
        let base = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        // Attaching takes the folder as a project of its own, not this one.
        let cli = Cli {
            root: inside.clone(),
            command: Command::Workspace {
                command: WorkspaceCommand::Attach {
                    initial: crate::features::task::initial::Initial::default(),
                    name: "feature".into(),
                    path: inside,
                    request_id: None,
                    no_wait: true,
                    provider: "directory".into(),
                },
            },
            ..base.clone()
        };
        let error = create_with(
            &base,
            &cli,
            "workspace_attach",
            &json!({"name":"feature"}),
            |_| panic!("another project must refuse before admission"),
        )
        .unwrap_err();
        assert_eq!(error.code, -32602);
        assert!(!root.join(FILE).exists());
    }

    #[test]
    fn task_lock_is_independent_of_config_and_contention_is_retryable() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let _config = mcp_project::lease(&root).unwrap();
        let result = create_with(
            &cli,
            &cli,
            "workspace_create",
            &json!({"name":"feature"}),
            |_| envelopes::failure(2, "fixture", "finished"),
        );
        let TaskResult::Created(snapshot) = result.unwrap() else {
            panic!("config lease cannot block tasks")
        };
        let task_id = snapshot.metadata().id().clone();
        let held = lease(&root).unwrap();
        let error = manage_with(
            &cli,
            &TaskRequest::Get {
                task_id: task_id.clone(),
            },
            |_| panic!("busy ledger does not inspect operations"),
        )
        .err()
        .unwrap();
        assert_eq!(error.code, -32000);
        assert_eq!(error.data.unwrap()["retryable"], true);
        drop(held);
        assert!(
            manage_with(&cli, &TaskRequest::Get { task_id }, |_| panic!(
                "terminal result"
            ))
            .is_ok()
        );
    }

    #[test]
    fn terminal_cancellation_acknowledges_without_rewriting_or_restarting() {
        for state in [
            State::Completed(envelopes::result(envelopes::success(2, json!({})))),
            State::Failed(internal()),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let cli = Cli {
                root: root.clone(),
                root_explicit: true,
                ..super::super::tests::cli()
            };
            let mut record = record();
            settle(&mut record, state).unwrap();
            let original = record.snapshot.clone();
            let task_id = TaskId::new("a".repeat(32)).unwrap();
            let mut ledger = Ledger::default();
            ledger.records.insert(task_id.as_str().into(), record);
            {
                let _lease = lease(&root).unwrap();
                save(&root, &ledger).unwrap();
            }
            assert!(matches!(
                manage_with(
                    &cli,
                    &TaskRequest::Cancel {
                        task_id: task_id.clone()
                    },
                    |_| panic!("terminal cancellation never restarts execution")
                )
                .unwrap(),
                TaskResult::Cancelled
            ));
            assert_eq!(
                load(&root).unwrap().records[task_id.as_str()].snapshot,
                original
            );
        }
    }

    #[test]
    fn task_capacity_refuses_before_operation_admission() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        fill(&root);
        // Every slot holds running work: no Task is evicted and nothing is admitted.
        let error = create_with(
            &cli,
            &cli,
            "workspace_create",
            &json!({"name":"feature"}),
            |invocation| match &invocation.command {
                crate::interface::cli::Command::Operation {
                    command: crate::interface::cli::OperationCommand::Show { ids },
                } => envelopes::success(
                    2,
                    json!({"operation":{"id":ids[0],"phase":"effect_pending"}}),
                ),
                _ => panic!("capacity must refuse before effects"),
            },
        )
        .unwrap_err();
        assert_eq!(error.code, -32000);
        let ledger = load(&root).unwrap();
        assert_eq!(ledger.records.len(), 32);
        assert!(
            ledger
                .records
                .values()
                .all(|record| !restore(record).unwrap().terminal())
        );
    }

    #[test]
    fn a_full_ledger_settles_finished_work_and_evicts_the_oldest_settled_task() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let ids = fill(&root);
        // The first Task's operation has finished; the rest still run.
        let finished = format!("{:032x}", 0);
        let created = create_with(
            &cli,
            &cli,
            "workspace_create",
            &json!({"name":"feature"}),
            |invocation| match &invocation.command {
                crate::interface::cli::Command::Operation {
                    command: crate::interface::cli::OperationCommand::Show { ids },
                } => {
                    let id = &ids[0];
                    let phase = if id == &finished {
                        "succeeded"
                    } else {
                        "effect_pending"
                    };
                    envelopes::success(2, json!({"operation":{"id":id,"phase":phase}}))
                }
                _ => envelopes::failure(2, "fixture", "finished"),
            },
        );
        assert!(matches!(created.unwrap(), TaskResult::Created(_)));
        let ledger = load(&root).unwrap();
        assert_eq!(ledger.records.len(), 32);
        assert!(
            !ledger.records.contains_key(&ids[0]),
            "settled Task evicted"
        );
        assert!(ids[1..].iter().all(|id| ledger.records.contains_key(id)));
    }

    #[test]
    fn a_full_ledger_with_settled_tasks_evicts_the_oldest_without_reading_operations() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let ids = fill(&root);
        let created = now().unwrap();
        let millis = u64::try_from(
            created
                .elapsed_millis_since(&Timestamp::from_unix_millis(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        let mut ledger = load(&root).unwrap();
        // Three Tasks settled at different times; the second settled first.
        for (index, minutes_ago) in [(0, 10), (1, 30), (2, 20)] {
            let settled = Timestamp::from_unix_millis(millis - minutes_ago * 60_000).unwrap();
            ledger.records.get_mut(&ids[index]).unwrap().snapshot = json!(
                Snapshot::new(
                    Metadata::new(TaskId::new(&ids[index]).unwrap(), settled, SETTLED_TTL).unwrap(),
                    State::Cancelled,
                )
                .unwrap()
            );
        }
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        create_with(
            &cli,
            &cli,
            "workspace_create",
            &json!({"name":"feature"}),
            |invocation| {
                assert!(
                    !matches!(
                        invocation.command,
                        crate::interface::cli::Command::Operation { .. }
                    ),
                    "a settled Task already makes room"
                );
                envelopes::failure(2, "fixture", "finished")
            },
        )
        .unwrap();
        let ledger = load(&root).unwrap();
        assert_eq!(ledger.records.len(), 32);
        let gone: Vec<_> = ids
            .iter()
            .filter(|id| !ledger.records.contains_key(*id))
            .collect();
        assert_eq!(gone, [&ids[1]]);
    }

    #[test]
    fn working_tasks_never_expire_and_settled_ones_retire_an_hour_after_settling() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        // An older build gave this Task a one-hour TTL from creation, days ago.
        let id = "a".repeat(32);
        let mut record = record();
        record.operation = Some("b".repeat(32));
        record.snapshot = json!(
            Snapshot::new(
                Metadata::new(
                    TaskId::new(&id).unwrap(),
                    Timestamp::from_unix_millis(1).unwrap(),
                    SETTLED_TTL
                )
                .unwrap(),
                State::Working
            )
            .unwrap()
        );
        let mut ledger = Ledger::default();
        ledger.records.insert(id.clone(), record);
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        let task_id = TaskId::new(&id).unwrap();
        let view = |phase: &str| {
            envelopes::success(2, json!({"operation":{"id":"b".repeat(32),"phase":phase}}))
        };
        let TaskResult::Snapshot(working) = manage_with(
            &cli,
            &TaskRequest::Get {
                task_id: task_id.clone(),
            },
            |_| view("effect_pending"),
        )
        .unwrap() else {
            panic!("snapshot")
        };
        assert_eq!(working.status(), "working");
        let TaskResult::Snapshot(settled) =
            manage_with(&cli, &TaskRequest::Get { task_id }, |_| view("succeeded")).unwrap()
        else {
            panic!("snapshot")
        };
        let settled_at = settled.metadata().updated_at().clone();
        let at = |offset: u64| {
            let since_one = u64::try_from(
                settled_at
                    .elapsed_millis_since(&Timestamp::from_unix_millis(1).unwrap())
                    .unwrap(),
            )
            .unwrap();
            Timestamp::from_unix_millis(1 + since_one + offset).unwrap()
        };
        assert!(settled.ensure_live(&at(SETTLED_TTL - 1)).is_ok());
        assert!(settled.ensure_live(&at(SETTLED_TTL)).is_err());
    }

    #[test]
    fn a_task_survives_the_system_clock_stepping_back_within_the_retention_period() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let millis = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let at = |millis| Timestamp::from_unix_millis(millis).unwrap();
        let working = |id: &str, updated| {
            Snapshot::new(
                Metadata::new(TaskId::new(id).unwrap(), at(updated), RUNNING_TTL).unwrap(),
                State::Working,
            )
            .unwrap()
        };
        let id = "a".repeat(32);
        let updated = millis + 60_000;
        let snapshot = working(&id, updated);
        let furthest = at(updated - SETTLED_TTL);
        assert_eq!(time_for(&snapshot, &furthest), &at(updated));
        let further = at(updated - SETTLED_TTL - 1);
        assert_eq!(time_for(&snapshot, &further), &further);

        // Written before the clock went back a minute.
        let mut record = record();
        record.operation = Some("b".repeat(32));
        record.snapshot = json!(snapshot);
        let mut ledger = Ledger::default();
        ledger.records.insert(id.clone(), record);
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        let get = || {
            let request = TaskRequest::Get {
                task_id: TaskId::new(&id).unwrap(),
            };
            let view = envelopes::success(
                2,
                json!({"operation":{"id":"b".repeat(32),"phase":"succeeded"}}),
            );
            match manage_with(&cli, &request, |_| view.clone()).unwrap() {
                TaskResult::Snapshot(snapshot) => snapshot.status().to_owned(),
                _ => panic!("snapshot"),
            }
        };
        assert_eq!(get(), "completed");
        // Admitting another Task prunes expired records.
        create_with(
            &cli,
            &cli,
            "workspace_create",
            &json!({"name":"feature"}),
            |_| envelopes::failure(2, "fixture", "finished"),
        )
        .unwrap();
        assert_eq!(get(), "completed");
    }

    #[test]
    fn admission_is_journaled_first_and_cancel_uses_the_recorded_generation() {
        use crate::interface::cli::{Command, OperationCommand, WorkspaceCommand};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let operation = "b".repeat(32);
        let generation = "c".repeat(32);
        let view = |phase: &str| {
            envelopes::success(
                2,
                json!({"operation":{"id":operation,"generation_id":generation,"phase":phase}}),
            )
        };
        let created = create_with(
            &cli,
            &cli,
            "workspace_attach",
            &json!({"name":"feature","path":"/fixture"}),
            |invocation| {
                let ledger = load(&root).unwrap();
                assert_eq!(ledger.records.len(), 1, "intent exists before admission");
                let record = ledger.records.values().next().unwrap();
                assert!(!restore(record).unwrap().terminal());
                let Command::Workspace {
                    command:
                        WorkspaceCommand::Attach {
                            no_wait,
                            request_id,
                            ..
                        },
                } = &invocation.command
                else {
                    panic!("attach admission")
                };
                assert!(*no_wait);
                assert_eq!(request_id.as_deref(), Some(record.request.as_str()));
                view("effect_pending")
            },
        )
        .unwrap();
        let TaskResult::Created(snapshot) = created else {
            panic!("created task")
        };
        let task_id = snapshot.metadata().id().clone();
        let mut cancelled = false;
        manage_with(
            &cli,
            &TaskRequest::Cancel {
                task_id: task_id.clone(),
            },
            |invocation| match &invocation.command {
                Command::Operation {
                    command: OperationCommand::Show { ids },
                } => {
                    assert_eq!(ids, &vec![operation.clone()]);
                    view("effect_pending")
                }
                Command::Operation {
                    command:
                        OperationCommand::Cancel {
                            ids,
                            generation: actual,
                            ..
                        },
                } => {
                    assert!(load(&root).unwrap().records[task_id.as_str()].cancel_requested);
                    assert_eq!(ids, &vec![operation.clone()]);
                    assert_eq!(actual.as_ref(), Some(&generation));
                    cancelled = true;
                    envelopes::success(2, json!({}))
                }
                _ => panic!("unexpected command"),
            },
        )
        .unwrap();
        assert!(cancelled);
        let TaskResult::Snapshot(snapshot) = manage_with(
            &cli,
            &TaskRequest::Get {
                task_id: task_id.clone(),
            },
            |_| view("cancelled"),
        )
        .unwrap() else {
            panic!("snapshot")
        };
        assert_eq!(snapshot.status(), "cancelled");
        let TaskResult::Snapshot(reopened) =
            manage_with(&cli, &TaskRequest::Get { task_id }, |_| {
                panic!("terminal results never re-query or replay")
            })
            .unwrap()
        else {
            panic!("reopened snapshot")
        };
        assert_eq!(json!(reopened), json!(snapshot));
    }

    #[test]
    fn working_tasks_show_the_current_copy_until_they_settle() {
        let cli = super::super::tests::cli();
        let mut record = record();
        record.operation = Some("b".repeat(32));
        let observe_view = |record: &mut Record, data: Value| {
            observe(&cli, record, &mut |_| envelopes::success(2, data.clone())).unwrap();
            restore(record)
                .unwrap()
                .metadata()
                .status_message()
                .map(str::to_owned)
        };
        let copying = json!({"operation":{"phase":"effect_pending"},
            "copying":{"done":1,"total":3,"path":"apps/web/node_modules"}});
        assert_eq!(
            observe_view(&mut record, copying).as_deref(),
            Some("Copying 2 of 3: apps/web/node_modules")
        );
        assert_eq!(
            observe_view(&mut record, json!({"operation":{"phase":"effect_pending"}})),
            None
        );
        observe_view(
            &mut record,
            json!({"operation":{"phase":"effect_pending"},
                "copying":{"done":2,"total":3,"path":"vendor"}}),
        );
        assert_eq!(
            observe_view(&mut record, json!({"operation":{"phase":"succeeded"}})),
            None,
            "a settled task drops the last copy message"
        );
        assert!(restore(&record).unwrap().terminal());
    }

    #[test]
    fn task_records_reopen_with_stable_identity_and_immutable_results() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let _lease = mcp_project::lease(root).unwrap();
        let mut ledger = Ledger::default();
        let mut record = record();
        settle(
            &mut record,
            State::Completed(envelopes::result(envelopes::success(
                2,
                json!({"operation":{"id":"op","phase":"succeeded"}}),
            ))),
        )
        .unwrap();
        let terminal = record.snapshot.clone();
        settle(&mut record, State::Cancelled).unwrap();
        assert_eq!(record.snapshot, terminal);
        ledger.records.insert("a".repeat(32), record);
        save(root, &ledger).unwrap();
        assert_eq!(
            load(root).unwrap().records[&"a".repeat(32)].snapshot,
            terminal
        );
        assert!(
            load(root).unwrap().records[&"a".repeat(32)]
                .operation
                .is_none()
        );
    }

    #[test]
    fn crashed_admission_never_replays_work_and_unrelated_ids_are_not_found() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        let mut ledger = Ledger::default();
        ledger.records.insert("a".repeat(32), record());
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        // Finding out what became of the work reads workspace operations, which
        // only Unix hosts have.
        #[cfg(unix)]
        {
            let result = manage(
                &cli,
                &TaskRequest::Get {
                    task_id: TaskId::new("a".repeat(32)).unwrap(),
                },
            )
            .unwrap();
            let TaskResult::Snapshot(snapshot) = result else {
                panic!("snapshot")
            };
            assert_eq!(snapshot.status(), "failed");
            assert!(!root.join(".hub/local/state/format.json").exists());
        }
        assert!(
            manage(
                &cli,
                &TaskRequest::Get {
                    task_id: TaskId::new("b".repeat(32)).unwrap()
                }
            )
            .is_err()
        );
        let other = tempfile::tempdir().unwrap();
        let other_cli = Cli {
            root: other.path().into(),
            ..cli
        };
        assert!(
            manage(
                &other_cli,
                &TaskRequest::Get {
                    task_id: TaskId::new("a".repeat(32)).unwrap()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn expired_handles_cannot_resume_work() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let cli = Cli {
            root: root.clone(),
            root_explicit: true,
            ..super::super::tests::cli()
        };
        // Settled long ago: its retention has passed.
        let mut record = record();
        record.snapshot = json!(
            Snapshot::new(
                Metadata::new(
                    TaskId::new("a".repeat(32)).unwrap(),
                    Timestamp::from_unix_millis(1).unwrap(),
                    SETTLED_TTL
                )
                .unwrap(),
                State::Cancelled
            )
            .unwrap()
        );
        let mut ledger = Ledger::default();
        ledger.records.insert("a".repeat(32), record);
        {
            let _lease = mcp_project::lease(&root).unwrap();
            save(&root, &ledger).unwrap();
        }
        assert!(
            manage(
                &cli,
                &TaskRequest::Cancel {
                    task_id: TaskId::new("a".repeat(32)).unwrap()
                }
            )
            .is_err()
        );
        assert!(!load(&root).unwrap().records[&"a".repeat(32)].cancel_requested);
    }

    #[test]
    fn oversized_results_settle_as_bounded_failures() {
        let mut record = record();
        settle(
            &mut record,
            State::Completed(envelopes::result(envelopes::success(
                2,
                json!({"large":"x".repeat(1_100_000)}),
            ))),
        )
        .unwrap();
        assert_eq!(restore(&record).unwrap().status(), "failed");
        assert!(serde_json::to_vec(&record).unwrap().len() < RECORD_BYTES);
    }
}
