//! One review for a destructive batch. Removal can leave individual targets
//! out of the review. A data reset still requires every preview to succeed.

use super::{Cli, Error, ItemOutcome, Result, envelope, parallel_map, run_reporting, targets};
use crate::interface::{cli::Command, cli::WorkspaceCommand, output};
use crate::workspaces::{self, Wait};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Write},
    path::Path,
    sync::Mutex,
};

type Single<'a> = &'a dyn Fn(&str, Option<String>, Option<Vec<String>>) -> Cli;
type Target = (String, Result<String>);

/// MCP retains the reviewed inventories through the prompt. A CLI caller
/// supplying only a combined digest must still match the whole review.
#[derive(Debug)]
pub(crate) struct Approval {
    digest: String,
    items: BTreeMap<String, String>,
}

impl Approval {
    pub(crate) fn new(plan: &Value, digest: &str) -> Self {
        let items = plan["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| Some((item["workspace_id"].as_str()?.to_owned(), binding(item))))
            .collect();
        Self {
            digest: digest.to_owned(),
            items,
        }
    }
}

fn binding(data: &Value) -> String {
    let digest = data["digest"].as_str().unwrap_or("none");
    if data["stops"]
        .as_array()
        .is_some_and(|stops| !stops.is_empty())
    {
        json!([digest, data["stops"]]).to_string()
    } else {
        digest.to_owned()
    }
}

#[derive(Default)]
struct Batch {
    work: Vec<(String, Cli)>,
    settled: Vec<ItemOutcome>,
}

impl Batch {
    fn finish(mut self, selected: &[String]) -> Value {
        let order: BTreeMap<_, _> = selected.iter().zip(0..).collect();
        self.settled.sort_by_key(|result| order[&result.item]);
        envelope(self.settled)
    }

    fn apply(
        mut self,
        selected: &[String],
        state: Option<&Path>,
        wait: Option<&Wait<'_>>,
        live: bool,
    ) -> Value {
        let steps = Mutex::new(BTreeMap::new());
        let report = |label: &str, value: &Value| {
            let Some(step) = workspaces::removal_step(value) else {
                return;
            };
            let mut steps = steps
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if steps.insert(label.to_owned(), step) != Some(step) {
                let _ = writeln!(
                    io::stdout().lock(),
                    "  {}: {step}",
                    crate::escape_controls(label)
                );
            }
        };
        let work = std::mem::take(&mut self.work);
        let report: Option<super::Report<'_>> = live.then_some(&report);
        self.settled
            .extend(run_reporting(state, work, wait, report));
        self.finish(selected)
    }
}

/// Dry runs and registration-only removals need no confirmation.
pub(crate) fn unconfirmed(
    state: &Path,
    selected: &[String],
    dry_run: bool,
    wait: Option<&Wait<'_>>,
    single: Single<'_>,
) -> Result<Value> {
    let mut batch = Batch::default();
    for (label, target) in targets(state, selected)? {
        match target {
            Ok(id) => batch.work.push((label, single(&id, None, None))),
            Err(error) => batch
                .settled
                .push(ItemOutcome::from_workspace_result(label, Err(error))),
        }
    }
    Ok(batch.apply(selected, (!dry_run).then_some(state), wait, false))
}

fn preview(
    state: &Path,
    targets: &[Target],
    wait: Option<&Wait<'_>>,
    single: Single<'_>,
) -> Result<Vec<Result<Value>>> {
    let inputs = targets
        .iter()
        .map(|(_, target)| {
            target
                .as_ref()
                .map(|id| single(id, None, None))
                .map_err(Clone::clone)
        })
        .collect();
    #[cfg(unix)]
    let snapshot = std::sync::Arc::new(workspaces::engine::Engine::inspection(state)?);
    #[cfg(not(unix))]
    let _ = state;
    let inspect = |input: Result<Cli>| -> Result<Result<Value>> {
        wait.map_or(Ok(()), Wait::admit_deletion)?;
        #[cfg(unix)]
        let _shared = workspaces::manager::transport::Review::share(state, &snapshot)?;
        Ok(input.and_then(|cli| workspaces::command_waiting(&cli, None, wait)))
    };
    let mut outcomes = parallel_map(None, inputs, inspect)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    // A sibling recovering a missing checkout may have needed the entire
    // source. Probe busy previews once after our own scans have released it.
    // Older providers can queue, so never repeat their calls.
    for ((_, target), outcome) in targets.iter().zip(&mut outcomes) {
        if let (Ok(id), Err(error)) = (target, &*outcome)
            && error.code == crate::checkout::gate::SOURCE_BUSY
            && error.context.get("nonblocking").and_then(Value::as_bool) == Some(true)
        {
            *outcome = inspect(Ok(single(id, None, None)))?;
        }
    }
    Ok(outcomes)
}

fn review(
    state: &Path,
    targets: &[Target],
    removal: bool,
    approval: Option<&Approval>,
    wait: Option<&Wait<'_>>,
    single: Single<'_>,
) -> Result<(Value, Batch)> {
    let mut batch = Batch::default();
    let mut pairs = Vec::new();
    let mut entries = Vec::new();
    let mut ids = Vec::new();
    let mut all_stops = Vec::new();
    for ((label, target), outcome) in targets.iter().zip(preview(state, targets, wait, single)?) {
        let id = target.as_ref().unwrap_or(label);
        let data = match outcome {
            Ok(data) => data,
            Err(error)
                if removal && !matches!(error.code.as_str(), "cancelled" | "wait_expired") =>
            {
                // Bind the exclusion too. A previously blocked checkout becoming
                // available cannot expand an approval under the old digest.
                let marker = if target.is_ok() {
                    "skipped"
                } else {
                    "unresolved"
                };
                pairs.push((id.clone(), marker.to_owned()));
                batch.settled.push(ItemOutcome::from_workspace_result(
                    label.clone(),
                    Err(error),
                ));
                continue;
            }
            Err(error) => return Err(error),
        };
        let digest = data["digest"].as_str();
        if data["confirmation_required"] == true && digest.is_none() {
            return Err(Error::new(
                "internal",
                format!("preview for {label} requires a digest"),
            ));
        }
        let bound = binding(&data);
        if data["confirmation_required"] == true
            && approval.is_some_and(|review| review.items.get(id) != Some(&bound))
        {
            batch.settled.push(ItemOutcome::from_workspace_result(
                label.clone(),
                Err(Error::new(
                    "inventory_changed",
                    "workspace was skipped or changed since review; review it again",
                )),
            ));
            continue;
        }
        pairs.push((id.clone(), bound));
        if data["confirmation_required"] != true {
            batch
                .settled
                .push(ItemOutcome::success(label.clone(), data));
            continue;
        }
        let stops = data["stops"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        all_stops.extend(stops.iter().cloned());
        batch.work.push((
            label.clone(),
            single(id, digest.map(str::to_owned), Some(stops)),
        ));
        ids.push(id);
        entries.push(data);
    }
    let (kind, action) = if removal {
        ("workspace_remove", "remove")
    } else {
        ("workspace_data_reset", "data-reset")
    };
    let count = entries.len();
    let mut plan = json!({
        "batch": true, "action": action, "confirmation_required": count > 0,
        "digest": super::combined_digest(kind, &pairs), "count": count,
        "address": format!("{action} {}", super::workspace_count(count as u64)),
        "workspace_ids": ids, "workspaces": entries, "stops": all_stops,
    });
    if count != targets.len() {
        // MCP must replay the full selection even when only one item is eligible.
        plan["review_selectors"] = targets
            .iter()
            .map(|(label, target)| json!(target.as_ref().unwrap_or(label)))
            .collect();
        plan["skipped"] = batch
            .settled
            .iter()
            .filter(|item| !item.ok)
            .map(|item| {
                let error = item.error.clone().unwrap_or_else(|| {
                    let operation = &item.data.as_ref().unwrap_or(&Value::Null)["operation"];
                    json!({"code": operation["detail"], "message": operation["message"].as_str()
                        .or_else(|| operation["detail"].as_str()).unwrap_or("incomplete removal")})
                });
                json!({"item":item.item, "error":error})
            })
            .collect();
    }
    Ok((plan, batch))
}

pub(crate) fn run(
    cli: &Cli,
    state: &Path,
    selected: &[String],
    confirm: Option<&str>,
    wait: Option<&Wait<'_>>,
    single: Single<'_>,
) -> Result<Value> {
    let (removal, approval) = match &cli.command {
        Command::Workspace {
            command: WorkspaceCommand::Remove { removal, .. },
        } => (true, removal.reviewed_batch.as_deref()),
        _ => (false, None),
    };
    let targets = targets(state, selected)?;
    let interactive = confirm.is_none() && !cli.json && output::interactive();
    let say = |line: &str| {
        let _ = writeln!(io::stdout().lock(), "{line}");
    };
    loop {
        if interactive {
            say(&format!("Checking {} workspaces...", selected.len()));
        }
        let (plan, batch) = review(state, &targets, removal, approval, wait, single)?;
        if let Some(provided) = confirm {
            if approval.map_or_else(
                || plan["digest"] != provided,
                |review| review.digest != provided,
            ) {
                return Err(Error::new(
                    "inventory_changed",
                    "one or more workspaces changed since you reviewed the batch; review again",
                ));
            }
        } else if batch.work.is_empty() {
            return Ok(batch.finish(selected));
        } else if !interactive {
            return Ok(plan);
        } else {
            say(&super::render(&plan).0);
            if !output::confirm(&cli.command, &plan)
                .map_err(|error| Error::new("prompt", error.to_string()))?
            {
                return Ok(json!({"cancelled_by_user":true}));
            }
            say("Checking that nothing changed...");
            // Each removal rechecks its pinned inventory and running work at
            // admission. A new blocker affects only that workspace.
            if !removal
                && review(state, &targets, removal, None, wait, single)?.0["digest"]
                    != plan["digest"]
            {
                say("\nThis changed since you reviewed it. Review it again:\n");
                continue;
            }
        }
        // An in-process owner would hold the writer lease the manager needs.
        let shared = batch
            .work
            .iter()
            .all(|(_, item)| !workspaces::outlives_command(&item.command, wait))
            .then_some(state);
        return Ok(batch.apply(
            selected,
            shared,
            wait,
            !cli.json && io::stdout().is_terminal(),
        ));
    }
}
