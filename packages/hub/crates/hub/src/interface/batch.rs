//! Multi-item preflight, bounded parallel execution, combined confirmation
//! digests and uniform batch envelopes for Hub's CLI and MCP surfaces.

pub(crate) mod cleanup;

use crate::interface::cli::Cli;
use crate::workspaces::{self, Error, Result};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    path::Path,
    sync::{
        Condvar, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Maximum items accepted in one multi-item CLI or MCP invocation.
pub(crate) const MAX_ITEMS: usize = 64;

/// Maximum concurrent worker threads for independent batch items.
const MAX_WORKERS: usize = 8;

/// Combines repeatable selector flags and positional targets in caller order.
pub(crate) fn combine_selectors(flags: &[String], positionals: &[String]) -> Vec<String> {
    flags.iter().chain(positionals.iter()).cloned().collect()
}

/// Validates a non-empty, bounded, duplicate-free batch of identifiers.
pub(crate) fn validate_items(items: &[String], label: &str) -> Result<()> {
    if items.is_empty() {
        return Err(Error::new(
            "invocation",
            format!("select at least one {label}"),
        ));
    }
    if items.len() > MAX_ITEMS {
        return Err(Error::new(
            "invocation",
            format!(
                "at most {MAX_ITEMS} {label} items may be selected at once; received {}",
                items.len()
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for item in items {
        if item.trim().is_empty() {
            return Err(Error::new(
                "invocation",
                format!("{label} entries must not be empty"),
            ));
        }
        if !seen.insert(item.as_str()) {
            return Err(Error::new(
                "invocation",
                format!("duplicate {label} in batch: {item}"),
            ));
        }
    }
    Ok(())
}

/// Validates that resolved canonical identifiers contain no duplicates.
pub(crate) fn validate_unique_resolved(ids: &[String], label: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        if !seen.insert(id.as_str()) {
            return Err(Error::new(
                "invocation",
                format!("duplicate {label} in batch: {id}"),
            ));
        }
    }
    Ok(())
}

/// Resolves every workspace selector to its ID as `(selector, id)` pairs and
/// refuses the batch when two selectors name the same workspace.
pub(crate) fn resolve_workspaces(
    state: &Path,
    selected: &[String],
) -> Result<Vec<(String, String)>> {
    targets(state, selected)?
        .into_iter()
        .map(|(label, id)| Ok((label, id?)))
        .collect()
}

/// Pin every resolvable selector once, even when an earlier name is missing.
/// Two selectors for the same workspace remain an invalid invocation.
fn targets(state: &Path, selected: &[String]) -> Result<Vec<(String, Result<String>)>> {
    let registry = workspaces::storage::Store::snapshot(state)?;
    let resolved: Vec<_> = selected
        .iter()
        .map(|selector| (selector.clone(), workspaces::select_in(&registry, selector)))
        .collect();
    let ids: Vec<_> = resolved
        .iter()
        .filter_map(|(_, id)| id.as_ref().ok().cloned())
        .collect();
    validate_unique_resolved(&ids, "workspace")?;
    Ok(resolved)
}

/// Runs each prepared single-item command in parallel and returns the batch envelope.
pub(crate) fn run_commands(
    state_root: Option<&Path>,
    items: Vec<(String, Cli)>,
    wait: Option<&workspaces::Wait<'_>>,
) -> Value {
    envelope(run_reporting(state_root, items, wait, None))
}

/// Receives an item's name and one of its progress observations, from the
/// thread running that item.
pub(crate) type Report<'a> = &'a (dyn Fn(&str, &Value) + Sync);

/// [`run_commands`], passing each item's progress to `report`.
///
/// Items whose operations outlive the command are each recorded without waiting
/// for another item's operation to finish: a removal can take minutes, and an
/// item not recorded by the caller's limit is lost.
fn run_reporting(
    state_root: Option<&Path>,
    items: Vec<(String, Cli)>,
    wait: Option<&workspaces::Wait<'_>>,
    report: Option<Report<'_>>,
) -> Vec<ItemOutcome> {
    let follows = items
        .iter()
        .all(|(_, single)| workspaces::outlives_command(&single.command, wait));
    let admissions = Admissions::new(MAX_WORKERS);
    let workers = if follows { items.len() } else { MAX_WORKERS };
    map_with(workers, state_root, items, |(item, single)| {
        let mut admitting = follows.then(|| admissions.enter());
        // The first progress is the recorded operation.
        let mut progress = |value: &Value| {
            admitting.take();
            if let Some(report) = report {
                report(&item, value);
            }
        };
        let result = workspaces::command_waiting(&single, Some(&mut progress), wait);
        ItemOutcome::from_workspace_result(item, result)
    })
}

/// Bounds how many items of a batch are being recorded at once.
struct Admissions {
    free: Mutex<usize>,
    released: Condvar,
}

/// One item's place among [`Admissions`], given back when it is dropped.
struct Admitting<'a>(&'a Admissions);

impl Admissions {
    fn new(limit: usize) -> Self {
        Self {
            free: Mutex::new(limit),
            released: Condvar::new(),
        }
    }

    fn enter(&self) -> Admitting<'_> {
        let free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let mut free = self
            .released
            .wait_while(free, |free| *free == 0)
            .unwrap_or_else(PoisonError::into_inner);
        *free -= 1;
        Admitting(self)
    }
}

impl Drop for Admitting<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0.released.notify_one();
    }
}

/// Runs `work` across `items` concurrently with bounded parallelism while
/// preserving exact caller input order. When `state_root` is provided on Unix
/// and no background manager is running, worker threads borrow a shared
/// in-process `Engine` so they do not contend on the project writer lease.
pub(crate) fn parallel_map<T, R, F>(state_root: Option<&Path>, items: Vec<T>, work: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    map_with(MAX_WORKERS, state_root, items, work)
}

/// [`parallel_map`] with at most `limit` worker threads.
fn map_with<T, R, F>(limit: usize, state_root: Option<&Path>, items: Vec<T>, work: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    if items.len() <= 1 {
        return items.into_iter().map(work).collect();
    }
    #[cfg(unix)]
    let _local = workspaces::manager::transport::Local::enter();
    #[cfg(unix)]
    let shared_engine = state_root.and_then(workspaces::manager::transport::share_local);
    #[cfg(not(unix))]
    let _ = state_root;

    let count = items.len();
    let workers = count.min(limit);
    let queue: Vec<Mutex<Option<T>>> = items
        .into_iter()
        .map(|item| Mutex::new(Some(item)))
        .collect();
    let slots: Vec<Mutex<Option<R>>> = (0..count).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let queue = &queue;
            let slots = &slots;
            let next = &next;
            let work = &work;
            #[cfg(unix)]
            let shared_engine = &shared_engine;
            scope.spawn(move || {
                #[cfg(unix)]
                let _borrowed = shared_engine.as_ref().map(|(root, engine)| {
                    workspaces::manager::transport::Local::borrow(
                        root.clone(),
                        std::sync::Arc::clone(engine),
                    )
                });
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    let item = queue[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .expect("each batch index is claimed once");
                    let outcome = work(item);
                    *slots[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
                }
            });
        }
    });

    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .expect("every batch slot is populated")
        })
        .collect()
}

/// Deterministic combined digest over an ordered list of `(id, item_digest)` pairs.
pub(crate) fn combined_digest(kind: &str, items: &[(String, String)]) -> String {
    let payload = json!({
        "version": 1,
        "kind": kind,
        "items": items
            .iter()
            .map(|(id, digest)| json!({"id": id, "digest": digest}))
            .collect::<Vec<_>>(),
    });
    let bytes = serde_json::to_vec(&payload).expect("batch digest serialization");
    crate::interface::hash::digest(&bytes)
}

/// One settled item outcome in a multi-item batch envelope.
pub(crate) struct ItemOutcome {
    pub(crate) item: String,
    pub(crate) ok: bool,
    pub(crate) data: Option<Value>,
    pub(crate) error: Option<Value>,
}

impl ItemOutcome {
    pub(crate) fn success(item: String, data: Value) -> Self {
        let failed = item_result_failed(&data);
        Self {
            item,
            ok: !failed,
            data: Some(data),
            error: None,
        }
    }

    pub(crate) fn failure(item: String, code: &str, message: &str, context: &Value) -> Self {
        Self {
            item,
            ok: false,
            data: None,
            error: Some(json!({
                "code": code,
                "message": message,
                "context": context,
            })),
        }
    }

    pub(crate) fn from_workspace_result(item: String, result: Result<Value>) -> Self {
        match result {
            Ok(data) => Self::success(item, data),
            Err(error) => {
                let context = serde_json::to_value(&error).unwrap_or_else(|_| json!({}));
                Self::failure(item, &error.code, &error.message, &context)
            }
        }
    }

    fn into_json(self) -> Value {
        if self.ok {
            json!({
                "item": self.item,
                "ok": true,
                "data": self.data.unwrap_or(Value::Null),
            })
        } else if let Some(error) = self.error {
            json!({
                "item": self.item,
                "ok": false,
                "error": error,
            })
        } else {
            json!({
                "item": self.item,
                "ok": false,
                "data": self.data.unwrap_or(Value::Null),
            })
        }
    }
}

/// Whether a single-item `Ok(Value)` payload itself represents a partial or failed operation.
fn item_result_failed(data: &Value) -> bool {
    data["stop_outcome"] == "recovery_required"
        || matches!(
            data["operation"]["detail"].as_str(),
            Some("cleanup_partial" | "cleanup_cancelled")
        )
        || (data["operation"]["cleanup"]["kind"] == "cleanup"
            && matches!(
                data["operation"]["phase"].as_str(),
                Some("failed" | "recovery_required")
            ))
        || data["forget_error"].is_object()
}

/// Builds the uniform multi-item batch data object.
pub(crate) fn envelope(outcomes: Vec<ItemOutcome>) -> Value {
    let total = outcomes.len();
    let succeeded = outcomes.iter().filter(|item| item.ok).count();
    let failed = total - succeeded;
    let results: Vec<Value> = outcomes.into_iter().map(ItemOutcome::into_json).collect();
    json!({
        "batch": true,
        "total": total,
        "succeeded": succeeded,
        "failed": failed,
        "results": results,
    })
}

/// Replaces each `selected` result of a settled batch with the outcome in the
/// envelope `settle` returns for its error context, and counts the batch again.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn settle_again(
    batch: &mut Value,
    selected: impl Fn(&Value) -> bool,
    settle: impl Fn(&Value) -> Value + Sync,
) {
    let Some(results) = batch["results"].as_array_mut() else {
        return;
    };
    let chosen = results.iter_mut().filter(|result| selected(result));
    parallel_map(None, chosen.collect(), |result: &mut Value| {
        let item = result["item"].as_str().unwrap_or_default().to_owned();
        let envelope = settle(&result["error"]["context"]);
        let outcome = if envelope["ok"] == true {
            ItemOutcome::success(item, envelope["data"].clone())
        } else {
            let error = &envelope["error"];
            let context = &error["context"];
            ItemOutcome::failure(
                item,
                error["code"].as_str().unwrap_or("internal"),
                context["message"].as_str().unwrap_or_default(),
                context,
            )
        };
        *result = outcome.into_json();
    });
    let total = results.len();
    let succeeded = results.iter().filter(|item| item["ok"] == true).count();
    batch["succeeded"] = json!(succeeded);
    batch["failed"] = json!(total - succeeded);
}

pub(crate) fn workspace_count(count: u64) -> String {
    let noun = if count == 1 {
        "workspace"
    } else {
        "workspaces"
    };
    format!("{count} {noun}")
}

/// Renders a multi-item batch preview or settled batch result for human CLI output.
pub(crate) fn render(data: &Value) -> (String, u8) {
    if data["confirmation_required"] == true {
        let count = data["count"].as_u64().unwrap_or(0);
        let action = data["action"].as_str().unwrap_or("modify");
        let mut out = format!("Reviewing {action} for {}:", workspace_count(count));
        for entry in data["workspaces"].as_array().into_iter().flatten() {
            let address = entry["address"]
                .as_str()
                .or_else(|| entry["workspace_id"].as_str())
                .unwrap_or("workspace");
            let id = entry["workspace_id"].as_str().unwrap_or_default();
            let stops = entry["stops"].as_array().map_or(0, Vec::len);
            if stops > 0 {
                let _ = write!(out, "\n  - {address} ({id}; stops {stops} running)");
            } else {
                let _ = write!(out, "\n  - {address} ({id})");
            }
            if let Some(warning) =
                crate::interface::output::unreadable_task_message(&entry["agent_usage"])
            {
                let _ = write!(out, "\n    warning: {warning}");
            }
        }
        for entry in data["skipped"].as_array().into_iter().flatten() {
            let item = crate::escape_controls(entry["item"].as_str().unwrap_or("workspace"));
            let reason =
                crate::escape_controls(entry["error"]["message"].as_str().unwrap_or("blocked"));
            let _ = write!(out, "\n  [skipped] {item}: {reason}");
        }
        if let Some(digest) = data["digest"].as_str() {
            let _ = write!(out, "\n\nDigest: {digest}");
        }
        return (out, 0);
    }
    let total = data["total"].as_u64().unwrap_or(0);
    let succeeded = data["succeeded"].as_u64().unwrap_or(0);
    let failed = data["failed"].as_u64().unwrap_or(0);
    let mut out = format!("Batch completed: {succeeded}/{total} succeeded");
    if failed > 0 {
        let _ = write!(out, ", {failed} failed");
    }
    for entry in data["results"].as_array().into_iter().flatten() {
        let item = crate::escape_controls(entry["item"].as_str().unwrap_or("item"));
        if entry["ok"] == true {
            let detail = entry["data"]["workspace"]["address"]
                .as_str()
                .or_else(|| entry["data"]["address"].as_str())
                .or_else(|| entry["data"]["operation"]["phase"].as_str())
                .unwrap_or("ok");
            let _ = write!(out, "\n  [ok] {item}: {detail}");
            for note in crate::checkout::preparation::view::notes(&entry["data"]["workspace"]) {
                let _ = write!(out, "\n       {note}");
            }
        } else {
            let code = entry["error"]["code"]
                .as_str()
                .or_else(|| entry["data"]["operation"]["detail"].as_str())
                .unwrap_or("failed");
            let message = entry["error"]["message"]
                .as_str()
                .or_else(|| entry["data"]["operation"]["message"].as_str())
                .or_else(|| entry["data"]["operation"]["detail"].as_str())
                .unwrap_or("failed");
            let _ = write!(
                out,
                "\n  [failed] {item}: {code}: {}",
                crate::escape_controls(message)
            );
        }
    }
    (out, u8::from(failed > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::cli::{Cli, Command, OperationCommand, ProcessCommand, WorkspaceCommand};
    use clap::Parser;
    use std::sync::atomic::AtomicUsize;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("hub").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn cli_parses_multi_item_positionals_and_repeatable_flags() {
        let create = parse(&["workspace", "create", "alpha", "beta", "gamma"]);
        let Command::Workspace {
            command: WorkspaceCommand::Create { names, .. },
        } = create.command
        else {
            panic!("expected workspace create");
        };
        assert_eq!(names, ["alpha", "beta", "gamma"]);

        let remove_pos = parse(&["workspace", "remove", "alpha", "beta"]);
        let Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    ..
                },
        } = remove_pos.command
        else {
            panic!("expected workspace remove");
        };
        assert_eq!(
            combine_selectors(&workspace, &workspaces),
            ["alpha", "beta"]
        );

        let remove_flags = parse(&["workspace", "remove", "-w", "alpha", "-w", "beta"]);
        let Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    ..
                },
        } = remove_flags.command
        else {
            panic!("expected workspace remove");
        };
        assert_eq!(
            combine_selectors(&workspace, &workspaces),
            ["alpha", "beta"]
        );

        let stop = parse(&["process", "stop", "-w", "a", "-w", "b"]);
        let Command::Process {
            command: ProcessCommand::Stop { workspace, .. },
        } = stop.command
        else {
            panic!("expected process stop");
        };
        assert_eq!(workspace, ["a", "b"]);

        let ops = parse(&["operation", "show", "op1", "op2"]);
        let Command::Operation {
            command: OperationCommand::Show { ids },
        } = ops.command
        else {
            panic!("expected operation show");
        };
        assert_eq!(ids, ["op1", "op2"]);
    }

    #[test]
    fn validate_items_rejects_empty_duplicates_and_oversized_batches() {
        assert_eq!(validate_items(&[], "workspace").unwrap_err().exit_code(), 2);
        assert_eq!(
            validate_items(&["a".into(), "a".into()], "workspace")
                .unwrap_err()
                .exit_code(),
            2
        );
        let too_many: Vec<String> = (0..=MAX_ITEMS).map(|i| format!("ws-{i}")).collect();
        assert_eq!(
            validate_items(&too_many, "workspace")
                .unwrap_err()
                .exit_code(),
            2
        );
        validate_items(&["a".into(), "b".into()], "workspace").unwrap();
    }

    #[test]
    fn parallel_map_preserves_input_order_and_runs_concurrently() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let items: Vec<usize> = (0..6).collect();
        let results = parallel_map(None, items, |i| {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(25));
            active.fetch_sub(1, Ordering::SeqCst);
            i * 10
        });
        assert_eq!(results, vec![0, 10, 20, 30, 40, 50]);
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "expected parallel workers"
        );
    }

    #[test]
    fn an_item_is_recorded_as_soon_as_an_earlier_one_was() {
        let admissions = Admissions::new(1);
        let recorded = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let first = admissions.enter();
            scope.spawn(|| {
                let _second = admissions.enter();
                assert_eq!(recorded.load(Ordering::SeqCst), 1);
            });
            std::thread::sleep(std::time::Duration::from_millis(25));
            recorded.store(1, Ordering::SeqCst);
            drop(first);
        });
        assert_eq!(*admissions.free.lock().unwrap(), 1);
    }

    #[test]
    fn combined_digest_binds_every_item_and_envelope_reports_partial_failure() {
        let d1 = combined_digest(
            "workspace_remove",
            &[("id1".into(), "dig1".into()), ("id2".into(), "dig2".into())],
        );
        let d2 = combined_digest(
            "workspace_remove",
            &[
                ("id1".into(), "dig1".into()),
                ("id2".into(), "changed".into()),
            ],
        );
        assert_ne!(d1, d2);

        let data = envelope(vec![
            ItemOutcome::success("a".into(), json!({"address": "proj#a"})),
            ItemOutcome::failure("b".into(), "not_found", "missing", &json!({})),
        ]);
        assert_eq!(data["batch"], true);
        assert_eq!(data["total"], 2);
        assert_eq!(data["succeeded"], 1);
        assert_eq!(data["failed"], 1);
        let (text, code) = render(&data);
        assert_eq!(code, 1);
        assert!(text.contains("1/2 succeeded, 1 failed"));
        assert!(text.contains("[ok] a: proj#a"));
        assert!(text.contains("[failed] b: not_found: missing"));
    }

    #[test]
    fn settling_results_again_keeps_the_others_their_order_and_the_counts() {
        let failure = |item: &str, code: &str| {
            let context = json!({"code":code,"execution":item});
            ItemOutcome::failure(item.into(), code, "fixture refusal", &context)
        };
        let mut data = envelope(vec![
            failure("a", "owned"),
            failure("b", "other"),
            ItemOutcome::success("c".into(), json!({"stopped":true})),
            failure("d", "owned"),
        ]);
        let kept = (data["results"][1].clone(), data["results"][2].clone());

        settle_again(
            &mut data,
            |result| result["error"]["code"] == "owned",
            |context| {
                if context["execution"] == "a" {
                    json!({"ok":true,"data":{"stopped":"a"}})
                } else {
                    json!({"ok":false,"error":{"code":"late",
                        "context":{"code":"late","message":"fixture is gone"}}})
                }
            },
        );

        assert_eq!(
            data["results"][0],
            json!({"item":"a","ok":true,"data":{"stopped":"a"}})
        );
        assert_eq!(
            (&data["results"][1], &data["results"][2]),
            (&kept.0, &kept.1)
        );
        assert_eq!(data["results"][3]["item"], "d");
        assert_eq!(data["results"][3]["error"]["code"], "late");
        assert_eq!(data["results"][3]["error"]["message"], "fixture is gone");
        assert_eq!(data["total"], 4);
        assert_eq!(data["succeeded"], 2);
        assert_eq!(data["failed"], 2);
    }

    #[cfg(any(unix, windows))]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Table-driven test validates every multi-item MCP tool schema and conflict rule together"
    )]
    fn mcp_catalog_accepts_plural_arrays_and_rejects_conflicts() {
        let catalog = crate::interface::mcp::catalog::catalog().unwrap();
        for (name, valid, conflicting) in [
            (
                "workspace_create",
                json!({"names": ["alpha", "beta"]}),
                vec![
                    json!({"name": "alpha", "names": ["beta"]}),
                    json!({}),
                    json!({"names": ["alpha", "beta"], "path": "/tmp/x"}),
                    json!({"names": ["alpha", "beta"], "branch": "feat"}),
                    json!({"names": ["alpha", "beta"], "deferred": true}),
                ],
            ),
            (
                "workspace_remove",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![
                    json!({"workspace": "alpha", "workspaces": ["beta"]}),
                    json!({"workspaces": ["alpha", "beta"], "allow_self_stop": true}),
                ],
            ),
            (
                "workspace_remove_preview",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![json!({"workspace": "alpha", "workspaces": ["beta"]})],
            ),
            (
                "workspace_show",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![json!({"workspace": "alpha", "workspaces": ["beta"]})],
            ),
            (
                "workspace_prepare",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![
                    json!({"workspace": "alpha", "workspaces": ["beta"]}),
                    json!({"workspaces": ["alpha", "beta"], "operation": "a".repeat(32), "generation": "b".repeat(32)}),
                ],
            ),
            (
                "workspace_data_reset",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![
                    json!({"workspace": "alpha", "workspaces": ["beta"]}),
                    json!({"workspaces": ["alpha", "beta"], "request_id": "a".repeat(32)}),
                ],
            ),
            (
                "process_stop",
                json!({"workspaces": ["alpha", "beta"]}),
                vec![
                    json!({}),
                    json!({"workspace": "alpha", "workspaces": ["beta"]}),
                    json!({"workspaces": ["alpha", "beta"], "executions": ["e1"]}),
                    json!({"workspaces": ["alpha", "beta"], "allow_self_stop": true}),
                ],
            ),
            (
                "operation_show",
                json!({"ids": ["op1", "op2"]}),
                vec![
                    json!({}),
                    json!({"id": "op1", "ids": ["op2"]}),
                    json!({"ids": ["op1", "op2"], "wait_ms": 1000}),
                ],
            ),
            (
                "operation_cancel",
                json!({"ids": ["op1", "op2"]}),
                vec![
                    json!({}),
                    json!({"id": "op1", "ids": ["op2"]}),
                    json!({"ids": ["op1", "op2"], "generation": "g1"}),
                ],
            ),
            (
                "task_step_remove",
                json!({"ids": ["s1", "s2"], "if_revision": 0}),
                vec![
                    json!({"if_revision": 0}),
                    json!({"id": "s1", "ids": ["s2"], "if_revision": 0}),
                ],
            ),
            (
                "agent_show",
                json!({"agents": ["a1", "a2"]}),
                vec![json!({}), json!({"agent": "a1", "agents": ["a2"]})],
            ),
            (
                "agent_stop",
                json!({"agents": ["a1", "a2"]}),
                vec![
                    json!({}),
                    json!({"agent": "a1", "agents": ["a2"]}),
                    json!({"agents": ["a1", "a2"], "if_operation_sequence": 1}),
                ],
            ),
            (
                "plugin_show",
                json!({"plugins": ["speckit", "1password"]}),
                vec![
                    json!({}),
                    json!({"plugin": "speckit", "plugins": ["1password"]}),
                ],
            ),
        ] {
            let tool = catalog.get(name).expect(name);
            canonic_mcp_kit::schema::validate(&tool.input_schema, &valid).unwrap_or_else(|e| {
                panic!("{name} valid schema failed: {e}");
            });
            assert!(
                crate::interface::mcp::commands::conflict(name, &valid).is_none(),
                "{name} valid call unexpectedly conflicted"
            );
            for bad in conflicting {
                let schema_ok = canonic_mcp_kit::schema::validate(&tool.input_schema, &bad).is_ok();
                if schema_ok {
                    assert!(
                        crate::interface::mcp::commands::conflict(name, &bad).is_some(),
                        "{name} conflicting call {bad} was not rejected"
                    );
                }
            }
        }
    }

    #[test]
    fn batch_create_preflight_refuses_duplicates_and_single_item_modifiers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        for args in [
            vec!["--project", &root, "workspace", "create", "a", "a"],
            vec![
                "--project",
                &root,
                "workspace",
                "create",
                "a",
                "b",
                "--branch",
                "feat",
            ],
            vec![
                "--project",
                &root,
                "workspace",
                "create",
                "a",
                "b",
                "--path",
                "/tmp/out",
            ],
            vec!["--project", &root, "workspace", "remove", "a", "a"],
            vec![
                "--project",
                &root,
                "workspace",
                "remove",
                "a",
                "b",
                "--allow-self-stop",
            ],
            vec![
                "--project",
                &root,
                "operation",
                "cancel",
                "op1",
                "op2",
                "--generation",
                "g1",
            ],
        ] {
            let cli = parse(&args);
            let env = crate::envelope(&cli);
            assert_eq!(env["ok"], false, "expected refusal for {args:?}: {env}");
            assert_eq!(env["error"]["code"], "invocation", "args={args:?}: {env}");
        }
    }

    /// Confirmed removals of `alpha`, and of `alpha` with `beta` under the
    /// combined `digest`, whose call expired or was cancelled before admission.
    #[cfg(unix)]
    fn assert_unwaited_removals_delete_nothing(root: &str, digest: &str) {
        for names in [&["alpha"] as &[&str], &["alpha", "beta"]] {
            let confirmed = parse(
                &[
                    &["--project", root, "workspace", "remove"],
                    names,
                    &["--confirm", digest],
                ]
                .concat(),
            );
            for (limit, stopped, code) in [(0, false, "wait_expired"), (60, true, "cancelled")] {
                let stopped = || stopped;
                let wait = workspaces::Wait::new(std::time::Duration::from_secs(limit), &stopped);
                let refused = crate::envelope_waiting(&confirmed, &wait, None);
                assert_eq!(refused["error"]["code"], code, "{refused}");
            }
        }
        // A creation with no time left to return its handle records nothing.
        let items = ["gamma", "delta"].map(|name| {
            let cli = parse(&["--project", root, "workspace", "create", name]);
            (name.to_owned(), cli)
        });
        let stopped = || false;
        let wait = workspaces::Wait::new(std::time::Duration::ZERO, &stopped);
        let created = run_commands(None, items.to_vec(), Some(&wait));
        for item in 0..2 {
            let code = &created["results"][item]["error"]["code"];
            assert_eq!(code, "wait_expired", "{created}");
        }
        let listed = crate::envelope(&parse(&["--project", root, "workspace", "list"]));
        assert!(!listed.to_string().contains("gamma"), "{listed}");
        // Cancelling during the repeated review is seen before admission.
        let single = ["--project", root, "workspace", "remove", "alpha"];
        let review = crate::envelope(&parse(&single));
        let confirm = ["--confirm", review["data"]["digest"].as_str().unwrap()];
        let checks = AtomicUsize::new(0);
        let stopped = || checks.fetch_add(1, Ordering::Relaxed) > 0;
        let wait = workspaces::Wait::new(std::time::Duration::from_mins(1), &stopped);
        let confirmed = parse(&[&single[..], &confirm].concat());
        let refused = crate::envelope_waiting(&confirmed, &wait, None);
        assert_eq!(refused["error"]["code"], "cancelled", "{refused}");
        assert_eq!(checks.load(Ordering::Relaxed), 2);
    }

    #[cfg(unix)]
    #[test]
    fn batch_attach_show_and_remove_review_under_one_combined_digest() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root_str = project.to_string_lossy().into_owned();
        let dir_a = temp.path().join("ws-a");
        let dir_b = temp.path().join("ws-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        for (name, path) in [("alpha", &dir_a), ("beta", &dir_b)] {
            let cli = parse(&[
                "--project",
                &root_str,
                "workspace",
                "attach",
                name,
                &path.to_string_lossy(),
            ]);
            let env = crate::envelope(&cli);
            assert_eq!(env["ok"], true, "attach {name} failed: {env}");
        }

        // Preflight rejects unknown sibling before inspecting anything.
        let bad_show = crate::envelope(&parse(&[
            "--project",
            &root_str,
            "workspace",
            "show",
            "alpha",
            "does-not-exist",
        ]));
        assert_eq!(bad_show["ok"], false, "{bad_show}");

        // Parallel multi-workspace show preserves caller order.
        let show = crate::envelope(&parse(&[
            "--project",
            &root_str,
            "workspace",
            "show",
            "beta",
            "alpha",
        ]));
        assert_eq!(show["ok"], true, "{show}");
        assert_eq!(show["data"]["batch"], true);
        assert_eq!(show["data"]["total"], 2);
        assert_eq!(show["data"]["succeeded"], 2);
        assert_eq!(show["data"]["failed"], 0);
        assert_eq!(show["data"]["results"][0]["item"], "beta");
        assert_eq!(show["data"]["results"][1]["item"], "alpha");

        // Multi-workspace remove produces ONE combined review and ONE confirmation digest.
        let preview = crate::envelope(&parse(&[
            "--project",
            &root_str,
            "workspace",
            "remove",
            "alpha",
            "beta",
        ]));
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(preview["data"]["batch"], true);
        assert_eq!(preview["data"]["confirmation_required"], true);
        assert_eq!(preview["data"]["count"], 2);
        let digest = preview["data"]["digest"].as_str().expect("combined digest");

        // Wrong digest is refused before deleting either workspace.
        let stale = crate::envelope(&parse(&[
            "--project",
            &root_str,
            "workspace",
            "remove",
            "alpha",
            "beta",
            "--confirm",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ]));
        assert_eq!(stale["ok"], false, "{stale}");
        assert_eq!(stale["error"]["code"], "inventory_changed");

        // The confirmed removal needs a manager process, so the integration
        // test of terminal removals without a manager covers it.
        assert_unwaited_removals_delete_nothing(&root_str, digest);
    }

    #[test]
    fn single_item_handler_rejects_multi_selector_commands() {
        for args in [
            vec!["workspace", "create", "alpha", "beta"],
            vec!["workspace", "remove", "alpha", "beta"],
            vec!["workspace", "remove", "alpha", "beta", "--dry-run"],
            vec!["workspace", "show", "alpha", "beta"],
            vec!["workspace", "prepare", "alpha", "beta"],
            vec!["workspace", "data-reset", "alpha", "beta"],
            vec!["process", "stop", "-w", "alpha", "-w", "beta"],
            vec!["process", "stop", "--execution", "e1", "--execution", "e2"],
            vec!["operation", "show", "op1", "op2"],
            vec!["operation", "cancel", "op1", "op2"],
            vec!["agent", "show", "a1", "a2"],
            vec!["agent", "stop", "a1", "a2"],
        ] {
            let cli = parse(&args);
            let err = workspaces::command_waiting(&cli, None, None).unwrap_err();
            assert_eq!(err.code, "invocation", "args={args:?}: {err:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn dry_run_remove_and_show_batch_without_holding_writer_engine() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root_str = project.to_string_lossy().into_owned();
        let dir_a = temp.path().join("ws-a");
        let dir_b = temp.path().join("ws-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        for (name, path) in [("alpha", &dir_a), ("beta", &dir_b)] {
            let env = crate::envelope(&parse(&[
                "--project",
                &root_str,
                "workspace",
                "attach",
                name,
                &path.to_string_lossy(),
            ]));
            assert_eq!(env["ok"], true, "attach {name} failed: {env}");
        }

        // Multi-workspace `remove --dry-run` inspects all targets in one batch.
        let dry = crate::envelope(&parse(&[
            "--project",
            &root_str,
            "workspace",
            "remove",
            "alpha",
            "beta",
            "--dry-run",
        ]));
        assert_eq!(dry["ok"], true, "{dry}");
        assert_eq!(dry["data"]["batch"], true);
        assert_eq!(dry["data"]["total"], 2);
        assert_eq!(dry["data"]["succeeded"], 2);
        assert_eq!(dry["data"]["results"][0]["item"], "alpha");
        assert_eq!(dry["data"]["results"][1]["item"], "beta");

        // Pure read batch leaves no active local writer owner.
        assert!(!workspaces::manager::transport::local_active());
    }

    #[test]
    fn batch_removal_review_renders_unreadable_task_warning_for_affected_items() {
        let preview = serde_json::json!({
            "confirmation_required": true,
            "action": "remove",
            "count": 2,
            "digest": "0123456789abcdef0123456789abcdef",
            "workspaces": [
                {
                    "address": "acme#clean",
                    "workspace_id": "11111111111111111111111111111111",
                    "stops": []
                },
                {
                    "address": "acme#damaged",
                    "workspace_id": "22222222222222222222222222222222",
                    "stops": [],
                    "agent_usage": {
                        "observations": [{
                            "task_unreadable": true,
                            "uncertain": true,
                            "check": "digest",
                            "reason": "corrupt_state"
                        }],
                        "uncertain_use_requires_explicit_confirmation": true
                    }
                }
            ]
        });
        let (rendered, code) = render(&preview);
        assert_eq!(code, 0);
        assert!(rendered.contains("acme#clean"), "{rendered}");
        assert!(rendered.contains("acme#damaged"), "{rendered}");
        assert!(
            rendered.contains("warning: Committed task record could not be read (digest)"),
            "{rendered}"
        );
    }
}
