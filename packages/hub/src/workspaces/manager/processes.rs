//! Read-only view of the live native processes that recorded generations still
//! hold, from committed state and birth-checked native observations: what a
//! manager's unfinished executions wait for, and sessions left running in a
//! workspace whose checkout is missing or that is removed. Nothing here signals
//! a process, writes state or reaches a manager.

use crate::execution::process::model::{Native, Report, Run};
use crate::execution::process::native;
use crate::workspaces::model::Registry;
use serde_json::{Value, json};

/// Processes listed per generation; more are counted in `processes_total`.
const LISTED: usize = 32;
/// Unfinished executions listed; more are counted in `total`.
#[cfg(unix)]
const EXECUTIONS: usize = 64;

/// The generation's private report for `service`, which records members
/// newer than the registry observation; `None` when unreadable.
fn private_report(run: &Run, service: &str) -> Option<Report> {
    crate::execution::process::plan::verify_storage(&run.plan_path).ok()?;
    let path = run.plan_path.parent()?.join(service).join("report.json");
    let report: Report =
        crate::workspaces::storage::decode(&crate::workspaces::storage::read(&path).ok()?).ok()?;
    (report.generation_id == run.id).then_some(report)
}

/// Every saved birth of `run`: each service's guard, application and members,
/// and which of them are guards.
fn births(run: &Run) -> (Vec<Native>, Vec<Native>) {
    fn add(list: &mut Vec<Native>, birth: &Native) {
        if !list.contains(birth) {
            list.push(birth.clone());
        }
    }
    let mut births: Vec<Native> = Vec::new();
    let mut guards: Vec<Native> = Vec::new();
    for (name, observation) in &run.services {
        let reports = [private_report(run, name), observation.report.clone()];
        let reports = reports.iter().flatten();
        for guard in observation
            .guard
            .iter()
            .chain(reports.clone().map(|report| &report.guard))
        {
            add(&mut guards, guard);
            add(&mut births, guard);
        }
        for birth in reports.flat_map(|report| report.application.iter().chain(&report.members)) {
            add(&mut births, birth);
        }
    }
    (births, guards)
}

/// Forgetting a generation never signals it and refuses a surviving exact birth.
#[cfg(unix)]
pub(crate) fn require_inactive(run: &Run) -> crate::workspaces::Result<()> {
    for birth in births(run).0 {
        if native::running(&birth)? {
            return Err(crate::workspaces::Error::new(
                "runtime_active",
                format!(
                    "generation {} still has recorded PID {}. No override: end the leftover before confirming.",
                    run.id, birth.pid
                ),
            ));
        }
    }
    Ok(())
}

/// The live processes among `run`'s saved births and their direct children,
/// by PID, with parent, program, terminal and whether it is Hub's guard.
/// Exited processes, including unreaped `<defunct>` ones, are not listed.
/// Children are observed through a verified parent only.
pub(crate) fn live(run: &Run) -> Vec<Value> {
    let (births, guards) = births(run);
    let mut found: Vec<(Native, native::Seen)> = Vec::new();
    for birth in births {
        if let Ok(Some(seen)) = native::seen(&birth) {
            found.push((birth, seen));
        }
    }
    let parents: Vec<Native> = found.iter().map(|(birth, _)| birth.clone()).collect();
    for parent in parents {
        for child in native::children(&parent).unwrap_or_default() {
            if found.iter().all(|(known, _)| known.pid != child.pid)
                && let Ok(Some(seen)) = native::seen(&child)
            {
                found.push((child, seen));
            }
        }
    }
    found.sort_by_key(|(birth, _)| birth.pid);
    found
        .into_iter()
        .map(|(birth, seen)| {
            let mut entry = json!({"pid":birth.pid,"parent_pid":seen.parent,"command":seen.command,"terminal":seen.terminal});
            if guards.contains(&birth) {
                entry["guard"] = json!(true);
            }
            entry
        })
        .collect()
}

/// The bounded list and total for one generation's live processes.
fn listed(mut processes: Vec<Value>) -> (Vec<Value>, usize) {
    let total = processes.len();
    processes.truncate(LISTED);
    (processes, total)
}

/// How the user ends `processes`: hanging up a terminal shell, as closing its
/// terminal does, or terminating the others. Only top-level processes are
/// named; their descendants end with them. Hub's guards are not what the user
/// ends: a guard's children count as top-level, and a guard is named only
/// when nothing else is left.
pub(crate) fn end_action(processes: &[Value]) -> Option<String> {
    let guard = |process: &&Value| process["guard"] == true;
    let pids: Vec<_> = processes
        .iter()
        .filter(|process| !guard(process))
        .map(|process| &process["pid"])
        .collect();
    let mut roots: Vec<_> = processes
        .iter()
        .filter(|process| !guard(process) && !pids.contains(&&process["parent_pid"]))
        .collect();
    if roots.is_empty() {
        roots = processes.iter().filter(guard).collect();
    }
    let mut steps = Vec::new();
    for process in &roots {
        if let Some(terminal) = process["terminal"].as_str() {
            steps.push(format!(
                "exit {} on {terminal} or run kill -HUP {}",
                process["command"].as_str().unwrap_or("the shell"),
                process["pid"]
            ));
        }
    }
    let others: Vec<_> = roots
        .iter()
        .filter(|process| process["terminal"].is_null())
        .map(|process| process["pid"].to_string())
        .collect();
    if !others.is_empty() {
        steps.push(format!("run kill {}", others.join(" ")));
    }
    (!steps.is_empty()).then(|| format!("End these processes: {}", steps.join("; ")))
}

/// Whether the workspace's checkout folder is gone.
fn checkout_missing(workspace: &crate::workspaces::model::Workspace) -> bool {
    std::fs::symlink_metadata(&workspace.checkout.path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// The unfinished executions in `state`, each with its workspace address,
/// whether its checkout is missing, and its generations' live processes.
#[cfg(unix)]
pub(crate) fn waiting(state: &Registry) -> Value {
    let unfinished: Vec<_> = state
        .executions
        .executions
        .live()
        .map(|(_, execution)| execution)
        .filter(|execution| !execution.phase.terminal())
        .collect();
    let items: Vec<Value> = unfinished
        .iter()
        .take(EXECUTIONS)
        .map(|execution| {
            let workspace = state.workspaces.get(&execution.workspace_id);
            let (processes, total) = listed(
                execution
                    .nodes
                    .iter()
                    .filter_map(|generation| state.runs.get(generation))
                    .flat_map(live)
                    .collect(),
            );
            json!({
                "execution_id": execution.id,
                "kind": execution.command_kind,
                "phase": execution.phase,
                "workspace": workspace.map(|workspace| state.address(workspace)),
                "checkout_missing": workspace.is_some_and(checkout_missing),
                "processes": processes,
                "processes_total": total,
                "next_action": end_action(&processes),
            })
        })
        .collect();
    json!({"items": items, "total": unfinished.len()})
}

/// Generations not yet stopped whose workspace is removed or whose checkout
/// is missing and that still hold live processes, such as a shell left open
/// after its checkout folder was deleted.
pub(crate) fn leftovers(state: &Registry) -> Vec<Value> {
    state
        .runs
        .live()
        .filter_map(|(_, run)| {
            let workspace = state.workspaces.get(&run.workspace_id)?;
            let reason = if workspace.removal.is_some() {
                "workspace_removed"
            } else if checkout_missing(workspace) {
                "checkout_missing"
            } else {
                return None;
            };
            let (processes, total) = listed(live(run));
            if processes.is_empty() {
                return None;
            }
            Some(json!({
                "workspace": state.address(workspace),
                "reason": reason,
                "generation_id": run.id,
                "execution_id": state.executions.instances.get(&run.id).map(|instance| &instance.creator_execution),
                "processes": processes,
                "processes_total": total,
                "next_action": end_action(&processes),
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::end_action;
    use serde_json::json;

    /// A generation whose guard is gone and whose saved application is `application`.
    #[cfg(target_os = "macos")]
    fn orphaned(
        application: &crate::execution::process::model::Native,
    ) -> crate::execution::process::model::Run {
        let gone = json!({"pid":0,"birth_seconds":0,"birth_micros":0});
        serde_json::from_value(json!({
            "id":"g1","workspace_id":"w1","operation_id":"o1","manager_id":"m1",
            "plan_path":"/nonexistent/acme/plan.json","plan_digest":"d","inputs_digest":"d",
            "environment_digest":"d","environment_keys":[],"state":"running","stop_requested":false,
            "services":{"shell":{"phase":"running","guard":gone,"report":{
                "generation_id":"g1","service":"shell","guard":gone,"phase":"running",
                "application":application,"members":[],"exit_code":null,"signal":null,
                "healthy":null,"cleaned":false,"issues":[]}}},
            "failure":null,"cleanup_errors":[],"storage":null,
        }))
        .unwrap()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn leftovers_name_live_sessions_of_missing_checkouts_and_removed_workspaces_only() {
        use crate::execution::process::native;
        use crate::workspaces::model::Registry;
        let temp = assert_fs::TempDir::new_in("/tmp").unwrap();
        let mut session = std::process::Command::new("/bin/sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let application = native::identity(session.id()).unwrap().unwrap();
        let mut state = Registry::default();
        for (workspace, checkout, removed) in [
            ("missing", temp.path().join("deleted"), false),
            ("removed", temp.path().to_owned(), true),
            ("present", temp.path().to_owned(), false),
        ] {
            let mut record = json!({"id":workspace,"project_id":"p1","name":workspace,
                "checkout":{"path":checkout},"provider":"git","state":"running",
                "operation_id":"registration","data_id":workspace,"data_receipt":null,"created_at":0});
            if removed {
                record["removal"] =
                    json!({"operation_id":"removal","removed_at":1,"checkout":"retained"});
            }
            state
                .workspaces
                .insert(workspace.into(), serde_json::from_value(record).unwrap());
            let mut run = orphaned(&application);
            run.id = format!("{workspace}-generation");
            run.workspace_id = workspace.into();
            run.operation_id = format!("{workspace}-operation");
            state.runs.insert(run.id.clone(), run);
        }
        let found = super::leftovers(&state);
        session.kill().unwrap();
        session.wait().unwrap();
        let reasons: Vec<_> = found
            .iter()
            .map(|leftover| (&leftover["generation_id"], &leftover["reason"]))
            .collect();
        assert_eq!(
            reasons,
            [
                (&json!("missing-generation"), &json!("checkout_missing")),
                (&json!("removed-generation"), &json!("workspace_removed")),
            ],
            "{found:?}"
        );
        assert_eq!(found[0]["processes"][0]["pid"], application.pid);
        assert_eq!(found[0]["processes"][0]["command"], "sleep");
        assert_eq!(
            found[0]["next_action"],
            format!("End these processes: run kill {}", application.pid)
        );
        // Ending them is the only step; the next Hub command settles the rest.
        assert!(found[0].get("recovery_command").is_none(), "{found:?}");
        // Once the session ends there is nothing left to report.
        assert_eq!(super::leftovers(&state), [] as [serde_json::Value; 0]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_lists_a_saved_application_and_its_children_until_they_exit() {
        use crate::execution::process::native;
        use std::time::{Duration, Instant};
        // The trailing command keeps the shell from replacing itself with sleep.
        let mut shell = std::process::Command::new("/bin/sh")
            .args(["-c", "/bin/sleep 30; :"])
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let application = native::identity(shell.id()).unwrap().unwrap();
        let run = orphaned(&application);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut listed = super::live(&run);
        while listed.len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            listed = super::live(&run);
        }
        let child = native::children(&application).unwrap();
        for process in &child {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(process.pid).unwrap()),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        shell.kill().unwrap();
        shell.wait().unwrap();
        assert_eq!(listed.len(), 2, "{listed:?}");
        let shell_entry = listed.iter().find(|p| p["pid"] == application.pid).unwrap();
        // /bin/sh runs another shell's binary on macOS; the program name is its own.
        assert!(
            ["sh", "bash", "zsh", "dash"].contains(&shell_entry["command"].as_str().unwrap()),
            "{shell_entry}"
        );
        assert_eq!(shell_entry["parent_pid"], std::process::id());
        let sleep_entry = listed.iter().find(|p| p["pid"] != application.pid).unwrap();
        assert_eq!(sleep_entry["command"], "sleep");
        assert_eq!(sleep_entry["parent_pid"], application.pid);
        // Its child is named through the shell, which `kill` ends with it.
        assert_eq!(
            end_action(&listed).as_deref(),
            Some(format!("End these processes: run kill {}", application.pid).as_str())
        );
        assert_eq!(super::live(&run), [] as [serde_json::Value; 0]);
    }

    #[test]
    fn the_end_action_names_only_top_level_processes() {
        let processes = [
            json!({"pid":40,"parent_pid":1,"command":"zsh","terminal":"ttys004"}),
            json!({"pid":41,"parent_pid":40,"command":"claude","terminal":"ttys004"}),
            json!({"pid":50,"parent_pid":1,"command":"node","terminal":null}),
            json!({"pid":51,"parent_pid":50,"command":"node","terminal":null}),
        ];
        assert_eq!(
            end_action(&processes).as_deref(),
            Some("End these processes: exit zsh on ttys004 or run kill -HUP 40; run kill 50")
        );
        assert_eq!(end_action(&[]), None);
    }

    #[test]
    fn a_live_guard_is_not_what_the_end_action_names() {
        // The guard's parent is the manager, which is not listed; its shell
        // holds the PTY the guard opened.
        let shell = [
            json!({"pid":30,"parent_pid":20,"command":"hub","terminal":null,"guard":true}),
            json!({"pid":40,"parent_pid":30,"command":"zsh","terminal":"ttys004"}),
            json!({"pid":41,"parent_pid":40,"command":"claude","terminal":"ttys004"}),
        ];
        assert_eq!(
            end_action(&shell).as_deref(),
            Some("End these processes: exit zsh on ttys004 or run kill -HUP 40")
        );
        // A guard is named only when nothing else is left.
        assert_eq!(
            end_action(&shell[..1]).as_deref(),
            Some("End these processes: run kill 30")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_marks_a_running_guard_and_names_its_child() {
        use crate::execution::process::native;
        // This test process stands in for the live guard; its child is the session.
        let mut session = std::process::Command::new("/bin/sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let guard = native::identity(std::process::id()).unwrap().unwrap();
        let application = native::identity(session.id()).unwrap().unwrap();
        let mut run = orphaned(&application);
        let service = run.services.get_mut("shell").unwrap();
        service.guard = Some(guard.clone());
        service.report.as_mut().unwrap().guard = guard.clone();
        let listed = super::live(&run);
        session.kill().unwrap();
        session.wait().unwrap();
        let guard_entry = listed.iter().find(|p| p["pid"] == guard.pid).unwrap();
        assert_eq!(guard_entry["guard"], true, "{listed:?}");
        let session_entry = listed.iter().find(|p| p["pid"] == application.pid).unwrap();
        assert!(session_entry["guard"].is_null(), "{listed:?}");
        assert_eq!(
            end_action(&listed).as_deref(),
            Some(format!("End these processes: run kill {}", application.pid).as_str()),
            "{listed:?}"
        );
    }
}
