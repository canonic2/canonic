//! Enrolled project loading and noninteractive policy/status inspection.
use super::integrations;
use super::{Context, Error, model::State, storage::Store};
use crate::review;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
mod doctor;
mod outcome;
pub(super) use doctor::report as doctor;
pub(super) use outcome::{
    RECONNECT, describe, hub_notice, newer_shield, newer_shield_summary, outdated, project_action,
};

pub(super) fn metadata(state: &State) -> Value {
    state.operator.clone()
}

pub(super) fn load(context: &Context) -> Result<State, Error> {
    load_prepared(context).map(|(state, _)| state)
}

pub(super) fn load_prepared(
    context: &Context,
) -> Result<(State, crate::configuration::Evaluator), Error> {
    let (state, evaluator) =
        Store::open(Path::new(&context.project_root))?.read_current_evaluated()?;
    state.check(context)?;
    if state.candidates.len() != 1 {
        return Err(Error::Invalid(
            "operator workflow requires project-only policy",
        ));
    }
    Ok((state, evaluator))
}

/// Enrollment and authority metadata, brought up to the policy files as the
/// writer that later commits a review will see them; preparation is explicit.
/// Hooks read the checkpoint alone through the store.
pub(super) fn checkpoint(context: &Context) -> Result<State, Error> {
    let state = Store::open(Path::new(&context.project_root))?.read_following_files()?;
    state.check(context)?;
    Ok(state)
}

/// Current authorization and settings without following or preparing policy.
/// Exact native reviews must remain usable when those files need repair.
pub(super) fn authorization(context: &Context) -> Result<State, Error> {
    let state = Store::open(Path::new(&context.project_root))?.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    Ok(state)
}

/// Immutable record inspection retains source references. Consumers resolve
/// only selected fields against their canonical lock, without preparing policy.
pub(super) fn captured_inspection(context: &Context) -> Result<State, Error> {
    let store = Store::inspect(Path::new(&context.project_root))?;
    let state = store.read_inspection_following_files()?;
    state.check_inspection(context)?;
    Ok(state)
}

/// Project status for a receipt, with compact pack availability.
pub(super) fn status(context: &Context) -> Result<Value, Error> {
    status_with(context, |state| {
        super::pack_updates::inspect(context, state, None)
    })
}

/// Project status for the status command, whose sections page every list.
pub(super) fn paged_status(context: &Context) -> Result<Value, Error> {
    status_with(context, |state| {
        super::pack_updates::inspect_all(context, state)
    })
}

fn status_with(
    context: &Context,
    pack_updates: impl FnOnce(&State) -> Value,
) -> Result<Value, Error> {
    let (state, pending) =
        Store::inspect(Path::new(&context.project_root))?.read_diagnostic_checkpoint()?;
    state.check_inspection(context)?;
    let mut value = status_from(context, &state);
    value["pack_updates"] = pack_updates(&state);
    value["policy_files"] = policy_files(root(context).as_path(), &state.operator);
    value["checkpoint_upgrade_pending"] = json!(pending);
    describe(&mut value, false);
    Ok(value)
}

fn policy_files(root: &Path, metadata: &Value) -> Value {
    let cache = super::files::cache_for(metadata).ok();
    policy_files_report(super::files::check(root, cache.as_deref()).as_deref())
}

/// What status and doctor say about policy files, from their digest or error.
fn policy_files_report(checked: Result<&str, &Error>) -> Value {
    match checked {
        Ok(digest) => json!({"digest":digest}),
        Err(error) => {
            // This check loads only the policy files, so a bare mismatch is theirs.
            if let Some(mismatch) = error.engine_mismatch_in_files() {
                return json!({"error":mismatch.error.to_string(),"code":"engine_mismatch",
                    "pack":mismatch.pack,"required":mismatch.required,"running":mismatch.running,
                    "repair":mismatch.recovery()});
            }
            let code = match error {
                Error::PolicyFileConflict(_) => "conflict",
                Error::Policy(crate::policy::Error::Contract(message))
                    if *message == integrations::project_sources::MISSING_PACK =>
                {
                    "missing_pack"
                }
                Error::PolicyRule { pack: Some(_), .. } => "invalid_pack",
                Error::PolicyRule { rule: Some(_), .. } => "invalid_rule",
                Error::PolicyRule { .. } => "invalid_file",
                _ => "unreadable",
            };
            let mut value = json!({"error":error.to_string(),"code":code});
            if let Error::PolicyRule {
                file,
                layer,
                rule,
                pack,
                ..
            } = error
            {
                value["file"] = json!(file);
                value["layer"] = json!(layer);
                value["rule"] = json!(rule);
                value["pack"] = json!(pack);
                let immutable =
                    pack.is_some() && integrations::project_sources::digest_named(file).is_some();
                value["immutable_artifact"] = json!(immutable);
                value["repair"] = json!(if immutable {
                    format!(
                        "Update, re-add or remove pack {} through its configuration selection, then run shield doctor. Do not edit its cached artifact",
                        pack.as_deref().expect("pack artifact")
                    )
                } else {
                    format!("Repair {file} ({layer} layer), then run shield doctor")
                });
            }
            value
        }
    }
}

pub(super) fn restore_packs(
    root: &Path,
    fetcher: &canonic_registry_kit::acquisition::Fetcher,
    checkpoint: super::Checkpoint<'_>,
) -> Result<Value, Error> {
    let retained = Store::inspect(root).and_then(|store| store.read_diagnostic_checkpoint());
    let (settings, metadata) = match retained {
        Ok((state, _)) => (state.settings, state.operator),
        Err(Error::Missing) => (
            super::settings::current(root, &super::settings::Legacy::default()),
            Value::Null,
        ),
        Err(error) => return Err(error),
    };
    // A plan recorded under the files' key proves they read cleanly, so the
    // conflict check skips validation on the common, healthy path.
    let cache = super::files::cache_for(&metadata).ok();
    if let Err(error @ Error::PolicyFileConflict(_)) = super::files::check(root, cache.as_deref()) {
        return Err(error);
    }
    let restored = super::files::fetch_missing(root, &settings, fetcher, checkpoint)?;
    let failures: Vec<_> = restored
        .failures
        .into_iter()
        .map(|(release, error)| json!({"release":release,"error":error}))
        .collect();
    let mut value = json!({"project_root":root,"fetched":restored.releases,
        "fetch_failures":failures,"policy_files":policy_files(root, &metadata)});
    if value["policy_files"]["error"].is_string() {
        value["next"] = project_action(
            &value["project_root"],
            "shield",
            "doctor",
            &json!({}),
            &["doctor"],
        );
        value["next_action"] = json!("Run Shield doctor to inspect the remaining problems.");
    }
    Ok(value)
}

/// A policy checkout can be inspected before it creates private runtime state.
pub(super) fn source_status(root: &Path, doctor: bool) -> Value {
    let settings = super::settings::current(root, &super::settings::Legacy::default());
    let mut value = json!({"project_root":root,"configuration":configuration_selection(root),
        "project_id":null,"runtime_state":"absent","enforcement":settings.enforcement,"integration_state":"unchecked",
        "coverage":{"live_host_verification":"unchecked","tool_interception":"unchecked"},
        "history":{"available":false},"installed_packs":null,
        "policy_files":policy_files(root, &Value::Null),"checks":[]});
    if doctor && let Some(route) = policy_repair_route(&value["policy_files"]).map(str::to_owned) {
        value["repair_needed"] = json!(true);
        value["repair_route"] = json!(route);
        value["checks"] =
            json!([{"check":"policy","detail":value["policy_files"]["error"],"repair":route}]);
    }
    describe(&mut value, doctor);
    value
}

fn policy_repair_route(files: &Value) -> Option<&str> {
    files["error"].as_str()?;
    Some(files["repair"].as_str().unwrap_or_else(|| {
        if files["code"] == "missing_pack" {
            "shield pack restore"
        } else {
            "Resolve the reported policy file problem, then run shield doctor"
        }
    }))
}

/// Render a checked history capture.
pub(super) fn status_from(context: &Context, state: &State) -> Value {
    status_covering(context, state, integrations::status(context, state))
}

/// [`status_from`] with coverage the caller inspected, as doctor does.
fn status_covering(context: &Context, state: &State, coverage: Value) -> Value {
    let mut value = review::runtime::status_from(state);
    // The one conversion from an earlier release's state, while recent.
    if let Some(notice) = super::storage::recent_upgrade(&state.operator) {
        value["upgrade"] = notice;
    }
    if let Some(installed) = &context.newer_shield {
        value["newer_shield"] = newer_shield(installed);
    }
    // A checkpoint read holds no policy; the files' digest identifies it.
    if !state.policy_revision.is_empty() {
        value["policy_revision"] = json!(state.policy_revision);
    }
    value["installed_packs"] = crate::review::packs::summaries(&metadata(state));
    super::page::preview(
        &mut value["installed_packs"],
        "packs",
        json!({"tool":"pack_list"}),
    );
    value["pending_configuration_total"] = json!(
        state
            .proposals
            .iter()
            .filter(|p| p.status == "pending")
            .count()
    );
    value["pending_configuration_list"] = json!({"tool":"policy_show","status":"pending"});
    value["pending_configuration"] = json!(
        state
            .proposals
            .iter()
            .filter(|p| p.status == "pending")
            .take(16)
            .map(crate::review::model::Proposal::summary)
            .collect::<Vec<_>>()
    );
    value["pending_capture_freshness"] = json!("unchecked; apply revalidates exact reviewed files");
    value["history"] = history_metadata(context, state);
    value["pending_approvals"] = json!(super::approvals::pending_count(state));
    let explicit = super::uses_explicit_policy(Path::new(&context.project_root));
    value["policy_contract"] = json!(if explicit { "explicit" } else { "legacy" });
    value["session_grants"] = super::session_grants::summary(state, explicit);
    value["session_mode"] = super::session_modes::summary(context, state, explicit);
    if !explicit {
        value["policy_migration"] = json!({"preview":"shield policy migrate --dry-run --json", "review":"shield policy migrate"});
    }
    let settings = &state.settings;
    let mut notices: Vec<_> = settings
        .retired_fallbacks
        .iter()
        .map(|agent| format!(
            "ask_fallback.{agent} is ignored. Remove the key from .shield/config.yml or config.local.yml."
        ))
        .chain(settings.renamed_fallbacks.iter().map(|agent| format!(
            "ask_fallback.{agent} is read as default_mode.{agent}: {}. Shield replaces the key when it next writes this agent's default mode; rename it in .shield/config.yml to keep the files current.",
            settings.default_mode(agent).as_str()
        )))
        .collect();
    if explicit && (!settings.default_mode.is_empty() || !notices.is_empty()) {
        notices = vec![
            "Explicit project policy ignores retained legacy default_mode and ask_fallback settings.".to_owned(),
        ];
    }
    if settings.retired_protection {
        notices.push("protection is ignored: access_paths decides agent settings files such as .mcp.json. Remove the key from .shield/config.yml or config.local.yml, and use access_paths exclusions or a Deny rule to keep agents out of a file.".to_owned());
    }
    if !notices.is_empty() {
        value["settings_notices"] = json!(notices);
    }
    value["coverage"] = coverage;
    if explicit {
        if let Some(host) = value["coverage"]["host_integration"].as_object_mut() {
            host.remove("default_mode");
        }
        if let Some(rows) = value["coverage"]["installed_integrations"].as_array_mut() {
            for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                row.remove("default_mode");
            }
        }
    }
    value["coverage"]["verification"] = json!({"state":"unchecked","basis":"record-only-inspection","history_available":value["history"]["available"],"agents":[],"inspect":"shield history list"});
    value["coverage"]["live_host_verification"] = json!("unchecked");
    // `enforcement` is the policy files' setting and nothing else; how far
    // agent integrations are set up is the separate `integration_state`.
    value["enforcement"] = json!(state.settings.enforcement);
    value["integration_state"] = json!(integrations::integration_state(&value["coverage"]));
    // Exact projection hashing belongs to explicit review/mutation. Even a
    // recorded digest does not make scanning all pack source a metadata probe.
    value["project_file_inspection"] = json!("unchecked");
    value["repair_needed"] = json!(value["coverage"]["repair_needed"] == true);
    value["repair_assessment"] = json!({"known_integration_repairs":value["repair_needed"],"project_files":"unchecked","complete":false});
    value["repair_route"] = json!(if value["coverage"]["repair_needed"] == true {
        integration_route(&value["coverage"])
    } else {
        "shield policy review".into()
    });
    inspection_location(context, &mut value);
    value
}

/// One known generation marker is a bounded probe; the journal is not opened,
/// listed or decoded to render status. Absence does not establish completeness.
fn history_metadata(context: &Context, state: &State) -> Value {
    let digest = state
        .history_generation
        .strip_prefix("journal-")
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let incomplete = digest.is_some_and(|digest| {
        let path = crate::layout::state(Path::new(&context.project_root))
            .join(format!("history-{digest}.error"));
        super::storage::objects::read_file(&path)
            .ok()
            .and_then(|file| file.metadata().ok())
            .is_some_and(|metadata| metadata.len() <= 1024 * 1024)
    });
    json!({"enabled":state.settings.history_enabled,"limit":state.settings.history_limit,
        "available":if incomplete {json!(false)}else{Value::Null},
        "integrity":if incomplete {"incomplete"}else{"unchecked"},"inspect":"shield history list"})
}

/// The folder being inspected, as discovered now. Checkpoints record no
/// location, so a moved, renamed or copied project needs no follow-up.
pub(super) fn inspection_location(context: &Context, value: &mut Value) {
    value["project_root"] = json!(context.project_root);
    value["configuration"] = configuration_selection(Path::new(&context.project_root));
}

/// The selected shared configuration file, where it came from and the default
/// files it shadows, relative to the project when inside it.
pub(crate) fn configuration_selection(root: &Path) -> Value {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let shown = |path: &Path| {
        crate::layout::inside(&canonical, path)
            .or_else(|| crate::layout::inside(root, path))
            .unwrap_or_else(|| path.display().to_string())
    };
    match crate::layout::select(root) {
        Ok(selection) => json!({"file":shown(&selection.file),"source":selection.source.label(),
            "shadowed":selection.shadowed.iter().map(|path| shown(path)).collect::<Vec<_>>()}),
        Err(error) => json!({"source":"explicit","error":error.to_string()}),
    }
}

/// The command that repairs integration coverage diagnostics. `shield mcp
/// setup` resumes a confirmed plan; any other drift, such as agent prefix
/// rules, a changed binary, version, MCP entry or hooks, needs the agent set
/// up again, which also resynchronizes its prefix rules.
fn integration_route(coverage: &Value) -> String {
    if super::integrations::setup_pending(coverage) {
        "shield mcp setup".into()
    } else {
        agent_setup_route(coverage)
    }
}

/// Setting up the installed agent again, or guided setup for several or none.
pub(super) fn agent_setup_route(coverage: &Value) -> String {
    if coverage["host_integration"]["agent"] == integrations::host_definition::BOX.id {
        return format!(
            "shield mcp setup --remove --agent {}",
            integrations::host_definition::BOX.id
        );
    }
    let agents: Vec<_> = coverage["host_integration"]["agent"]
        .as_str()
        .into_iter()
        .chain(
            coverage["installed_integrations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["managed_by"].is_null())
                .filter_map(|row| row["agent"].as_str()),
        )
        .chain(
            coverage["mcp_only_integrations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["owned"] == true)
                .filter_map(|row| row["agent"].as_str()),
        )
        .collect();
    match agents.as_slice() {
        [agent] => format!("shield mcp setup --agent {agent}"),
        _ => "shield mcp setup".into(),
    }
}

pub(super) fn policy_prepared(
    state: &State,
    evaluator: &crate::configuration::Evaluator,
) -> Result<Value, Error> {
    let mut value = review::inspect_prepared(state, evaluator)?;
    value["pending_configuration"] = json!(
        state
            .proposals
            .iter()
            .filter(|row| row.status == "pending")
            .map(crate::review::model::Proposal::summary)
            .collect::<Vec<_>>()
    );
    Ok(value)
}
pub(super) fn root(context: &Context) -> PathBuf {
    PathBuf::from(&context.project_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage(agents: &[&str], diagnostics: &[&str]) -> Value {
        json!({"installed_integrations":agents.iter().map(|agent| json!({"agent":agent})).collect::<Vec<_>>(),
            "diagnostics":diagnostics,"repair_needed":!diagnostics.is_empty()})
    }

    #[test]
    fn integration_repairs_route_to_the_command_that_changes_them() {
        let prefix = "agent prefix rules differ from the active policy; run shield mcp setup";
        let pending = "confirmed setup requires repair";
        let cases: [(&[&str], &[&str], &str); 8] = [
            (&["codex"], &[prefix], "shield mcp setup --agent codex"),
            (
                &["codex"],
                &["agent prefix rules file is unreadable"],
                "shield mcp setup --agent codex",
            ),
            (
                &["claude"],
                &[pending, "owned MCP entry missing or changed"],
                "shield mcp setup",
            ),
            (
                &["claude"],
                &["registered binary missing or changed"],
                "shield mcp setup --agent claude",
            ),
            (
                &["codex"],
                &[prefix, "registered binary version differs from this CLI"],
                "shield mcp setup --agent codex",
            ),
            (
                &["claude"],
                &["owned native hook configuration is missing"],
                "shield mcp setup --agent claude",
            ),
            (
                &["claude", "codex"],
                &["owned MCP entry missing or changed"],
                "shield mcp setup",
            ),
            (
                &[],
                &["shield MCP entry is not owned by this enrollment"],
                "shield mcp setup",
            ),
        ];
        for (agents, diagnostics, route) in cases {
            assert_eq!(
                integration_route(&coverage(agents, diagnostics)),
                route,
                "{diagnostics:?}"
            );
        }
    }
}
