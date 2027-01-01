//! `shield doctor`: status plus additional checks and repair routes.
//! Probes inspect retained authority without publishing upgrades or cache data.
use super::{Context, Error, outcome};
use crate::configuration::Evaluator;
use crate::review::{McpWorkerIssue, integrations, project as state, registries};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The status report with a `checks` list of the problems found.
pub(in crate::review) fn report(context: &Context) -> Result<Value, Error> {
    let store = crate::review::storage::Store::inspect(Path::new(&context.project_root))?;
    let (current, upgrade_pending) = store.read_diagnostic_checkpoint()?;
    current.check_inspection(context)?;
    let meta = state::metadata(&current);
    let mut checks = storage_checks(context);
    let policy =
        crate::review::files::inspected(Path::new(&context.project_root), &current.operator);
    let evaluator = policy.as_ref().ok().map(|policy| &policy.evaluator);
    let coverage = integrations::status_with(context, &current, evaluator);
    let mut value = state::status_covering(context, &current, coverage);
    value["checkpoint_upgrade_pending"] = json!(upgrade_pending);
    let mut problem = |check: &str, detail: String, repair: &str| {
        checks.push(json!({"check":check,"detail":detail,"repair":repair}));
    };

    if upgrade_pending {
        problem(
            "checkpoint_upgrade",
            "The historical checkpoint is validated in memory; conversion has not been saved."
                .into(),
            "The next Shield mutation or hook will save the conversion. If saving fails, check write access and free space in the project review directory.",
        );
    }

    if outcome::outdated(&value) {
        problem(
            "mcp_outdated",
            outcome::newer_shield_summary(&value["newer_shield"]),
            outcome::RECONNECT,
        );
    }

    // Requests are decided by the policy files; report whether they load.
    value["policy_files"] =
        state::policy_files_report(policy.as_ref().map(|policy| policy.digest.as_str()));
    let files = value["policy_files"].clone();
    if let Some(error) = files["error"].as_str() {
        let repair = state::policy_repair_route(&files).expect("policy error");
        problem("policy", error.into(), repair);
        value["repair_needed"] = json!(true);
        value["repair_route"] = json!(repair);
    }

    // Pack updates are verified against retained registry checkpoints and the
    // enrolled source each pack came from.
    if serde_json::from_value::<canonic_registry_kit::checkpoint::Checkpoints>(json!(
        current.registry_checkpoints
    ))
    .is_err()
    {
        problem(
            "sources",
            "the retained registry checkpoints are invalid".into(),
            "shield registry list",
        );
    }
    match registries::effective_from(&current.settings) {
        Ok(effective) => {
            for row in meta["installed"].as_array().into_iter().flatten() {
                let identity = row["source_identity"].as_str().unwrap_or_default();
                if row["source_alias"] != "project-files"
                    && effective.by_identity(identity).is_none()
                {
                    problem(
                        "sources",
                        format!(
                            "pack {} comes from a registry that is no longer enrolled",
                            row["id"].as_str().unwrap_or("?")
                        ),
                        "shield registry add",
                    );
                }
            }
        }
        Err(error) => problem(
            "sources",
            format!("registry registrations cannot be read: {error}"),
            "shield registry list",
        ),
    }

    checks.extend(evaluator.into_iter().flat_map(ignored_node_trust_checks));
    checks.extend(binary_check(&meta, &value["coverage"]));
    if let Some(issue) = &context.mcp_worker_issue {
        checks.push(mcp_worker_check(issue));
    }

    let probe = probe_state_write(Path::new(&context.project_root));
    report_storage(&mut value, &mut checks, probe);

    value["checks"] = json!(checks);
    state::inspection_location(context, &mut value);
    state::describe(&mut value, true);
    Ok(value)
}

/// The custom rules whose Node trust explicit policy ignores, with what
/// replaces it.
fn ignored_node_trust_checks(evaluator: &Evaluator) -> Vec<Value> {
    evaluator
        .ignored_node_trust()
        .iter()
        .map(|rule| {
            json!({"check":"ignored_node_trust",
                "detail":format!("Custom rule {rule} sets agents.codex.trust_project_node_scripts or trust_project_node_tests, which explicit policy ignores."),
                "repair":"Edit the rule with shield rule edit. Replace the setting with trust_execution: true, bound its arguments, such as kind: exact, and set conditions.cwd inside the project."})
        })
        .collect()
}

/// Agents run the binary setup registered; another one means hooks and this
/// command may disagree about the policy format.
fn binary_check(meta: &Value, coverage: &Value) -> Option<Value> {
    let binary = std::env::current_exe().ok()?;
    let registered = registered_binary(meta)?;
    (canonical(&registered) != canonical(&binary)).then(|| {
        json!({"check":"binary",
            "detail":format!(
                "Registered executable is {}; this CLI is {}. Content identity and compatibility were not inspected.",
                registered.display(),
                binary.display()
            ),
            "repair":state::agent_setup_route(coverage)})
    })
}

fn mcp_worker_check(issue: &McpWorkerIssue) -> Value {
    let (check, detail, repair) = match issue {
        McpWorkerIssue::Installation(detail) => (
            "mcp_installation",
            (*detail).to_owned(),
            "Finish or repeat the Shield installation, then reconnect the Shield MCP session.",
        ),
        // Hooks never use this worker, and the server answers without it.
        McpWorkerIssue::Startup(cause) => (
            "mcp_worker_startup",
            format!(
                "The Shield MCP inspection worker could not start for this connection: {cause}. This connection's tools still work without it, and hook enforcement does not depend on it."
            ),
            "Continue working, or reconnect the Shield MCP session to try again. If it repeats, repeat the Shield installation; the agent's MCP server log has the full error.",
        ),
        McpWorkerIssue::PackUpdateFallback => (
            "mcp_pack_update_worker",
            "Pack update preparation is using the resident Shield server after a worker exchange failed.".to_owned(),
            "Retry pack_update in this connection. Reconnect the Shield MCP session to use the worker again.",
        ),
    };
    json!({"check":check,"blocking":false,"detail":detail,"repair":repair})
}

/// Hooks write the project's state on every decision; without space or write
/// access each one is refused, so this outranks integration repair. It leads
/// `checks`, so section previews keep it ahead of advisory rows; an
/// integration repair keeps its own route. A sandbox around this command does
/// not apply to hooks, so its refusal leaves their access unknown.
fn report_storage(value: &mut Value, checks: &mut Vec<Value>, probe: std::io::Result<()>) {
    if probe.as_ref().is_err_and(crate::failure_cause::sandboxed) {
        value["state_storage"] = json!({"writable":null,
            "detail":"Shield could not check whether its project state is writable: the operating system did not permit it, as in a sandboxed command.",
            "repair":crate::failure_cause::OUTSIDE_SANDBOX});
    } else if let Some(check) = state_storage(probe) {
        if value["repair_needed"] != true {
            value["repair_route"] = check["repair"].clone();
        }
        value["repair_needed"] = json!(true);
        value["state_storage"] =
            json!({"writable":false,"detail":check["detail"],"repair":check["repair"]});
        checks.insert(0, check);
    }
}

/// The failing check for a write probe of the project's Shield state folder.
fn state_storage(probe: std::io::Result<()>) -> Option<Value> {
    let error = probe.err()?;
    let cause =
        crate::failure_cause::Cause::new(crate::failure_cause::Stage::StateWrite, Some(&error));
    Some(
        json!({"check":"state_storage","blocking":true,"detail":cause.summary,"repair":cause.recovery}),
    )
}

/// Create, fill and remove one small file in the state folder, the way a hook
/// decision writes there. Nothing is kept; an absent folder is not probed.
fn probe_state_write(root: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let folder = crate::layout::state(root);
    if !folder.is_dir() {
        return Ok(());
    }
    // `tempfile_in` would replace the error code that identifies a sandbox.
    tempfile::Builder::new()
        .prefix(".doctor-probe-")
        .make_in(folder, |path| std::fs::File::create_new(path))?
        .write_all(&[0; 4096])
}

/// Report preserved storage anomalies without blocking unrelated operations.
fn storage_checks(context: &Context) -> Vec<Value> {
    let mut checks = Vec::new();
    if crate::layout::split_state(Path::new(&context.project_root)) {
        checks.push(json!({"check":"state_folder","blocking":false,"path":".shield/review",
            "detail":"An earlier Shield recreated .shield/review after this folder's state moved to .shield/state; requests it records there are not used. Restart agent sessions still running the earlier version, then remove .shield/review."}));
    }
    let directories = [crate::layout::state(Path::new(&context.project_root)).join("sources")];
    for directory in directories {
        match crate::review::storage::objects::anomalies(&directory) {
            Ok(paths) => {
                for path in paths {
                    checks.push(json!({"check":"object_storage","blocking":false,"path":path,"detail":"Unsafe neighboring entry is preserved and counts toward capacity; unrelated objects remain usable."}));
                }
            }
            Err(error) => checks.push(
                json!({"check":"object_storage","path":directory,"detail":error.to_string()}),
            ),
        }
    }
    checks
}

/// The binary the project's agent integrations run, when any are registered.
fn registered_binary(meta: &Value) -> Option<PathBuf> {
    meta["integration"]["binary"].as_str().map(PathBuf::from)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_is_the_failing_check_with_its_recovery() {
        assert_eq!(state_storage(Ok(())), None);
        let full = std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "/srv/acme/.shield/state: No space left on device",
        );
        let check = state_storage(Err(full)).unwrap();
        assert_eq!(check["check"], "state_storage");
        assert_eq!(check["blocking"], true);
        assert_eq!(
            check["detail"],
            "Shield could not write its project state: the disk is full."
        );
        assert_eq!(check["repair"], "Free disk space, then retry.");
    }

    /// A process sandbox fails with `EPERM`, folder permissions with `EACCES`.
    #[cfg(unix)]
    #[test]
    fn a_sandboxed_probe_leaves_storage_unknown_without_a_repair() {
        for (code, sandbox) in [(1, true), (13, false)] {
            let mut value = json!({"repair_needed":false});
            let mut checks = Vec::new();
            let probe = Err(std::io::Error::from_raw_os_error(code));
            report_storage(&mut value, &mut checks, probe);
            assert_eq!(value["repair_needed"], !sandbox, "{value}");
            assert_eq!(value["state_storage"]["writable"].is_null(), sandbox);
            assert!(value["state_storage"]["detail"].is_string(), "{value}");
            assert_eq!(checks.is_empty(), sandbox, "{checks:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn doctor_reports_an_unwritable_state_folder_and_leaves_no_probe_behind() {
        use std::os::unix::fs::PermissionsExt;
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let folder = crate::layout::state(root.path());
        let healthy = report(&context).unwrap();
        assert!(healthy["state_storage"].is_null(), "{healthy}");
        let entries = || std::fs::read_dir(&folder).unwrap().count();
        let before = entries();
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        // A superuser can still write; there is nothing to observe then.
        let probe = probe_state_write(root.path());
        let doctor = probe.is_err().then(|| report(&context));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(entries(), before);
        let Some(doctor) = doctor else { return };
        let doctor = doctor.unwrap();
        assert_eq!(doctor["repair_needed"], true, "{doctor}");
        assert_eq!(doctor["state_storage"]["writable"], false, "{doctor}");
        // The blocking check leads, ahead of any advisory rows.
        let check = &doctor["checks"][0];
        assert_eq!(check["check"], "state_storage", "{doctor}");
        assert!(doctor["next"].is_null(), "{doctor}");
        assert_eq!(
            check["detail"],
            "Shield could not write its project state: permission was denied."
        );
        assert!(
            doctor["summary"]
                .as_str()
                .unwrap()
                .starts_with("Shield could not write its project state"),
            "{doctor}"
        );
        assert_eq!(doctor["next_action"], check["repair"], "{doctor}");
        assert_eq!(doctor["repair_route"], check["repair"], "{doctor}");
        assert_eq!(
            doctor["enforcement_evidence"]["published_hooks"],
            healthy["enforcement_evidence"]["published_hooks"],
            "{doctor}"
        );
        assert!(!doctor.to_string().contains(".doctor-probe"), "{doctor}");
    }
}
