//! Native handoff uses current protected integration permission, never SDK grant state.
use super::{
    NativeApproval, NativeContext, Path, Refusal, Stage, Value, json, review_failure,
    state_unavailable,
};
use crate::review::{
    integrations::DefaultMode,
    path_access,
    runtime::consumer::{NativeAuthority, NativeSource},
    session_modes::Mode,
};
mod paths;
mod prefixes;
mod recovery;
pub(crate) use paths::git_scope_check;
pub(crate) use paths::read_allowed as mandatory_read_allowed;
pub(super) use recovery::inspect as recovery;
#[cfg(test)]
mod tests;

const PROJECT_PREFIX_AUTHORITY: &str = "codex-prefix-project-policy-required";

/// Retain the ordinary native path and operator checks without consulting the
/// project's policy, grants, default modes, or compiled cache. An empty policy
/// supplies only the existing shell analyzer's structural operation evidence;
/// none of its decisions authorize the request.
pub(crate) fn disabled(
    cwd: &Path,
    operation: &Value,
    disabled: &crate::review::mode::Disabled,
    working_files: Option<&crate::location::WorkingFiles>,
) -> Result<(), &'static str> {
    let root = disabled.root.as_path();
    let cwd = cwd.canonicalize().map_err(|_| "invalid-context")?;
    if !cwd.is_dir() {
        return Err("invalid-context");
    }
    if !super::owns_context(root, &cwd) && !approved_outside(root, &cwd, operation)? {
        return Err("invalid-context");
    }
    // The floor is the same wherever the request runs: an approval admits the
    // folder and changes no protection.
    let mut project_reads =
        paths::ProjectReads::approved(root, &cwd, crate::configuration::AccessPaths::default())
            .with_explicit_access(crate::review::uses_explicit_policy(root));
    // A batch can change another member's inputs before it runs.
    let standalone = if operation["kind"] == "shell" {
        let analysis = disabled_shell(root, &cwd, operation, working_files)?;
        project_reads = project_reads.with_shell(&analysis);
        Some(json!({"_shell_analysis":analysis}))
    } else {
        None
    };
    let guard = paths::Guard {
        cache: disabled.cache.as_deref(),
        working_files,
        project_reads: Some(&project_reads),
        wildcards_expanded: false,
    };
    if let Some(value) = standalone {
        floor(&value, root, &cwd, guard)
    } else {
        disabled_floor(root, &cwd, operation, guard)
    }
}

/// One admitted request, or each part of a batch, at the floor.
fn disabled_floor(
    root: &Path,
    cwd: &Path,
    operation: &Value,
    guard: paths::Guard<'_>,
) -> Result<(), &'static str> {
    let mut value = json!({});
    match operation["kind"].as_str() {
        Some("batch") => {
            let operations = operation["operations"]
                .as_array()
                .ok_or("invalid-host-input")?;
            for operation in operations {
                disabled_floor(root, cwd, operation, guard)?;
            }
            if operation["unmodeled"] == true {
                return Err("unsupported-operation");
            }
            return Ok(());
        }
        Some("shell") => {
            value["_shell_analysis"] = disabled_shell(root, cwd, operation, guard.working_files)?;
        }
        Some("file" | "read-text") => {
            let path = operation["path"].as_str().ok_or("invalid-host-input")?;
            let action = if operation["kind"] == "read-text" {
                "read"
            } else {
                operation["action"].as_str().ok_or("invalid-host-input")?
            };
            if !matches!(action, "read" | "write" | "remove") {
                return Err("invalid-host-input");
            }
            value["_file_targets"] = json!([path]);
            value["_file_access"] = json!(action);
            if operation["recursive"] == true {
                value["_file_search"] = operation
                    .get("search")
                    .filter(|search| search.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({"names_only":false,"globs":[],"types":[]}));
            }
        }
        Some("web" | "mcp") => return Ok(()),
        _ => return Err("unsupported-operation"),
    }
    floor(&value, root, cwd, guard)
}

/// Whether the project's folder approvals admit `cwd` outside the project, as
/// they do with enforcement on. A folder access confirmed while disabled takes
/// effect at once. Only this lookup reads the policy files, and nothing in
/// them authorizes the request. Shell commands need a write approval.
fn approved_outside(root: &Path, cwd: &Path, operation: &Value) -> Result<bool, &'static str> {
    let snapshot = crate::runtime::Project::open_without_maintenance(root)
        .and_then(|project| project.snapshot())
        // Outside the project the approvals are unknown, not absent, and
        // doctor names the repair. A nested enrollment is another project
        // whatever they say, unless an approval names it.
        .map_err(|_| {
            if cwd.starts_with(root) {
                "invalid-context"
            } else {
                "protection-failure"
            }
        })?;
    let shell = |operation: &Value| {
        operation["kind"] == "shell"
            || operation["operations"]
                .as_array()
                .is_some_and(|operations| operations.iter().any(|item| item["kind"] == "shell"))
    };
    Ok(snapshot.allows_external_cwd(cwd, !shell(operation)))
}

/// The protections no setting lifts: the operator CLI and Shield's protected
/// files. A disabled checkout and an `allow-all` session both keep exactly
/// these.
fn floor(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    guard: paths::Guard<'_>,
) -> Result<(), &'static str> {
    if let Some(route) = paths::operator_route(&value["_shell_analysis"], cwd, guard) {
        return Err(if route == "hub-shield-confirmation" {
            route
        } else {
            "operator-cli"
        });
    }
    if crate::shell::opaque_native(&value["_shell_analysis"])
        || protected_removal(value, cwd, owner, guard)
    {
        return Err("protected-access");
    }
    match footprint(value, owner, cwd, guard).finding.0 {
        paths::Protection::None => Ok(()),
        paths::Protection::CwdUnresolved => Err("cwd-unresolved"),
        _ => Err("protected-access"),
    }
}

fn disabled_shell(
    root: &Path,
    cwd: &Path,
    operation: &Value,
    working_files: Option<&crate::location::WorkingFiles>,
) -> Result<Value, &'static str> {
    let source = operation["source"].as_str().ok_or("invalid-host-input")?;
    let dialect =
        serde_json::from_value(operation["dialect"].clone()).map_err(|_| "invalid-host-input")?;
    let snapshot = crate::configuration::Candidate::from_yaml("schema_version: 1\npacks: []\n")
        .and_then(|candidate| candidate.capture(&[], None))
        .map_err(|_| "protection-failure")?;
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .map_err(|_| "protection-failure")?;
    let analysis = crate::shell::analyze_versioned_with_working_files(
        source,
        dialect,
        operation["dialect_version"].as_str(),
        cwd.to_str().ok_or("invalid-context")?,
        None,
        root.to_str().ok_or("invalid-context")?,
        &evaluator,
        &|| Ok(()),
        working_files,
    )
    .map_err(|_| "protection-failure")?;
    // Partial coverage of readable source is ordinary: an empty policy
    // vouches for no script or expansion. `floor` inspects what was read.
    if crate::shell::opaque_native(&analysis) {
        return Err("unsupported-shell");
    }
    Ok(analysis)
}

pub(super) fn resolve(
    root: &Path,
    native: NativeContext<'_>,
    source: Option<&NativeSource>,
    authority: Option<&NativeAuthority>,
    value: &mut Value,
) -> Result<(), Refusal> {
    let access_paths = source.map(NativeSource::access_paths);
    let explicit_access = source.is_some_and(NativeSource::explicit_access);
    let owner = value["identity"]["project_root"]
        .as_str()
        .map_or(root, Path::new)
        .to_path_buf();
    let cwd = value["_observation"]["request"]["cwd"]
        .as_str()
        .map_or(owner.as_path(), Path::new)
        .to_path_buf();
    let (owner, cwd) = (owner.as_path(), cwd.as_path());
    let cache =
        crate::review::compiled_cache_root(owner).map_err(|error| state_unavailable(&error))?;
    let project_id = value["identity"]["project_id"]
        .as_str()
        .ok_or_else(|| Refusal::caused("handoff-failed", Stage::Handoff, None))?;
    let mut settings = path_access::NativeSettings::open(owner, project_id)
        .map_err(|error| review_failure(Stage::NativeSettings, &error))?;
    let project_reads =
        paths::ProjectReads::approved(owner, cwd, access_paths.cloned().unwrap_or_default())
            .with_explicit_access(explicit_access)
            .with_shell(&value["_shell_analysis"]);
    let guard = paths::Guard {
        cache: cache.as_deref(),
        working_files: native.working_files,
        project_reads: Some(&project_reads),
        wildcards_expanded: false,
    };
    // Recovery always uses the exact Shield form, including on hosts with a
    // native Ask. No host fallback stands in for a review of unavailable policy.
    let native = if explicit_access {
        NativeContext {
            session_mode: source.map_or(Mode::Default, NativeSource::session_mode),
            ..native
        }
    } else if value["policy_unavailable"] == true {
        NativeContext {
            approval: NativeApproval::Fallback,
            ..native
        }
    } else {
        native
    };
    // History records the mode each decision was made under; a default
    // session on a host that cannot prompt records its agent's default mode.
    value["mode"] = if explicit_access && native.session_mode == Mode::Default {
        Value::Null
    } else {
        json!(native.session_mode.as_str())
    };
    // The session's own mode, which decides the routes the agent is offered.
    value["_session_mode"] = json!(native.session_mode.as_str());
    if explicit_access {
        value["integration"] = json!(native.integration);
        value["host_context_complete"] = json!(native.context_complete);
    }
    let result = gate(
        &mut settings,
        native,
        value,
        owner,
        cwd,
        guard,
        access_paths,
        source.zip(authority),
    );
    if result.is_ok() {
        attribute_session_policy(source, value);
    }
    // A refused request records whether it touches state no approval may open,
    // so in-session approval is offered only for the groups a person can open.
    if result.is_ok() && value["disposition"] != "allowed" {
        record_refusal_metadata(
            value,
            owner,
            cwd,
            guard,
            native,
            access_paths,
            explicit_access,
        );
    }
    result
}

fn record_refusal_metadata(
    value: &mut Value,
    owner: &Path,
    cwd: &Path,
    guard: paths::Guard<'_>,
    native: NativeContext<'_>,
    access_paths: Option<&crate::configuration::AccessPaths>,
    explicit_access: bool,
) {
    value["fixed_protection"] = json!(
        exclusion(value).is_some()
            || value["code"] == "agent-review-deny"
            || explicit_access && value["code"] == "policy-deny"
            || matches!(
                value["code"].as_str(),
                Some("codex-prefix-drift" | PROJECT_PREFIX_AUTHORITY)
            )
            || fixed(value, owner, cwd, guard, native.session_mode)
    );
    value["deny_rules"] = deny_rules(value);
    if value["code"] == "approval-required" {
        let mut reason = value["agent_review"]["reason"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(
                || json!(crate::agent_message::ask_reason(explanation(value))),
                |detail| json!(detail),
            );
        crate::evidence::redact(&mut reason);
        value["ask_reason"] = reason;
    }
    if value["code"] == "policy-deny"
        && let Some(access_paths) = access_paths
        && let Some(found) =
            unapproved_outside(value, owner, cwd, guard.working_files, access_paths)
    {
        value["outside_path"] =
            json!({"path":found.path,"access":found.access,"folder":found.folder});
    }
    if value["code"] == "policy-deny"
        && value["outside_path"].is_null()
        && let Some(access_paths) = access_paths
        && let Some(folder) =
            named_write_root(value, owner, cwd, native.working_files, access_paths)
    {
        // Only an unclassified form can pass from that folder; an explicit
        // Deny decides the same command there too.
        let run_there = fallback_only(value);
        value["approved_folder"] = json!({"path":folder,"run_there":run_there});
    }
}

fn attribute_session_policy(source: Option<&NativeSource>, value: &mut Value) {
    // A fixed native refusal takes precedence even when evaluation found a
    // session rule. Attribute only the policy decisions that actually changed.
    if value["_project_policy_decision"].is_string()
        && value["_project_policy_decision"] != value["decision"]
        && matches!(
            value["code"].as_str(),
            Some(
                "policy-allow"
                    | "policy-deny"
                    | "approval-required"
                    | "host-policy"
                    | "project-read-denied"
                    | "project-write-denied"
            )
        )
        && let Some(evidence) = source.and_then(NativeSource::session_evidence)
    {
        value["authorization"] = evidence.clone();
    }
}

/// Whether every applied Deny came from a fallback rule, which refuses forms
/// no other rule classified, such as `git -C DIR` when no rule covers it.
fn fallback_only(value: &Value) -> bool {
    let mut denies = explanation(value)["matches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|found| found["decision"] == "deny" && found["applied"] != false)
        .peekable();
    denies.peek().is_some() && denies.all(|found| found["fallback"] == true)
}

/// An approved write root or verified Hub workspace checkout outside the
/// project that the refused request names but does not work in, such as
/// `git -C <root>`. That folder is already approved, so proposing access to it
/// is no recovery.
fn named_write_root(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    working_files: Option<&crate::location::WorkingFiles>,
    paths: &crate::configuration::AccessPaths,
) -> Option<String> {
    let managed = std::cell::OnceCell::new();
    let roots = crate::location::CommandRoots::new(owner, paths, working_files, &managed)?;
    let root = |folder: &Path| roots.holding(&folder.canonicalize().ok()?);
    let mut named = Vec::new();
    for operation in value["_shell_analysis"]["operations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let base = operation["cwd"].as_str().map_or(cwd, Path::new);
        let words = operation["request"]["arguments"].as_array();
        named.push((base, words));
    }
    if named.is_empty() {
        named.push((
            cwd,
            value["_observation"]["request"]["arguments"].as_array(),
        ));
    }
    named.into_iter().find_map(|(base, words)| {
        let working = root(base);
        words
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|word| {
                // `--prefix=<root>` names the folder after its option.
                let path = word.rsplit_once('=').map_or(word, |(_, path)| path);
                let path = base.join(path);
                let folder = if path.is_dir() {
                    path
                } else {
                    path.parent()?.to_path_buf()
                };
                root(&folder)
            })
            .find(|found| working.as_ref() != Some(found))
            .and_then(|found| found.to_str().map(str::to_owned))
    })
}

/// The IDs of the applied rules that denied the request, which a person
/// overriding the denial is shown.
fn deny_rules(value: &Value) -> Value {
    let evaluation = &value["_observation"]["evaluation"];
    let explanation = evaluation
        .get("explanation")
        .unwrap_or(&evaluation["evaluation"]);
    let mut rules: Vec<&str> = Vec::new();
    for found in explanation["matches"].as_array().into_iter().flatten() {
        if found["decision"] == "deny"
            && found["applied"].as_bool().unwrap_or(true)
            && let Some(id) = found["rule_id"].as_str()
            && !rules.contains(&id)
        {
            rules.push(id);
        }
    }
    json!(rules)
}

/// Opaque shell grammar has no verified footprint, so it may reach any path.
/// Only `allow-all`, which keeps just the floor, also runs a native command
/// that was read but not fully analyzed, such as a script launch.
fn unsupported_shell(value: &Value, mode: Mode) -> bool {
    let shell = &value["_shell_analysis"];
    if mode.allows_denies() {
        crate::shell::opaque_native(shell)
    } else {
        crate::shell::unsupported_native(shell)
    }
}

fn file_access(value: &Value) -> paths::Access {
    if value["_file_access"] == "read" {
        if value["_file_search"]["names_only"] == true {
            paths::Access::Metadata
        } else {
            paths::Access::Read
        }
    } else {
        paths::Access::Write
    }
}

/// The strictest protection the request's shell, file and search footprints reach.
fn footprint(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    guard: paths::Guard<'_>,
) -> paths::Inspection {
    let mut result = paths::inspected(
        &value["_shell_analysis"],
        owner,
        cwd,
        guard,
        paths::Access::Write,
    );
    result.finding = [
        result.finding,
        paths::protection(
            &value["_file_targets"],
            owner,
            cwd,
            guard,
            file_access(value),
        ),
        match (
            value["_file_targets"][0].as_str(),
            value.get("_file_search"),
        ) {
            (Some(path), Some(search)) => paths::recursive_read(path, cwd, guard, search),
            _ => (paths::Protection::None, None),
        },
    ]
    .into_iter()
    .max_by_key(|finding| finding.0)
    .expect("three findings");
    result
}

/// Whether the request reaches protected state no approval opens: review
/// state, caches, the `.shield` folder or its ignore file, a working-folder
/// root or the operator CLI. A change to the agent's own configuration folder
/// can be approved once, so it is checked with that folder open.
fn fixed(value: &Value, owner: &Path, cwd: &Path, guard: paths::Guard<'_>, mode: Mode) -> bool {
    unsupported_shell(value, mode)
        || paths::operator_cli(&value["_shell_analysis"], cwd, guard)
        || with_agent_home_open(guard, |open| {
            protected_removal(value, cwd, owner, open)
                || footprint(value, owner, cwd, open).finding.0 >= paths::Protection::CwdUnresolved
        })
}

/// Run `check` with the agent's own configuration folder open, the one
/// protected path a person can approve an agent changing once.
fn with_agent_home_open<T>(
    guard: paths::Guard<'_>,
    check: impl FnOnce(paths::Guard<'_>) -> T,
) -> T {
    let scope = guard
        .working_files
        .map(|scope| crate::location::WorkingFiles {
            protected: Vec::new(),
            ..scope.clone()
        });
    check(paths::Guard {
        working_files: scope.as_ref(),
        ..guard
    })
}

/// A refusal no approval opens, with the receipt field that explains it.
struct Blocked {
    code: &'static str,
    evidence: Option<(&'static str, Value)>,
}

fn blocked(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    guard: paths::Guard<'_>,
    protection: paths::Protection,
) -> Option<Blocked> {
    use paths::Protection as P;
    // The operator CLI and a separately launched MCP server can activate policy;
    // agents use the registered MCP connection instead of starting either here.
    if let Some(route) = paths::operator_route(&value["_shell_analysis"], cwd, guard) {
        return Some(Blocked {
            code: "operator-cli",
            evidence: Some(("operator_route", json!(route))),
        });
    }
    if let Some((code, evidence)) = exclusion(value) {
        return Some(Blocked {
            code,
            evidence: Some(("path_exclusion", evidence.clone())),
        });
    }
    let code = match protection {
        P::UnverifiedStashPaths => "git-stash-paths-unverified",
        P::UnverifiedStashIndex => "git-stash-index-unverified",
        P::DeniedRead => "project-read-denied",
        P::DeniedWrite => "project-write-denied",
        P::Blocked => "protected-access",
        _ if protected_removal(value, cwd, owner, guard) => "protected-access",
        P::CwdUnresolved => "cwd-unresolved",
        P::None | P::Sensitive | P::Undetermined => return None,
    };
    Some(Blocked {
        code,
        evidence: None,
    })
}

/// The code of a protection that only a person's approval opens.
fn approval_code(protection: paths::Protection) -> Option<&'static str> {
    match protection {
        paths::Protection::Undetermined => Some("policy-file-unknown"),
        paths::Protection::Sensitive => Some("sensitive-read"),
        _ => None,
    }
}

/// The fixed protection a hook would apply to a previewed request, whatever
/// its rules decide.
#[derive(serde::Serialize)]
pub(crate) struct Protected {
    pub(crate) code: &'static str,
    pub(crate) decision: crate::policy::Decision,
    /// What kind of path it guards. The path itself can come from a private
    /// argument, so a preview leaves it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<&'static str>,
}

/// Inspect a previewed request as `gate` does in a default-mode session,
/// without reading settings or recording anything. `value` holds the receipt
/// fields the request would have.
pub(crate) fn preview(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    access: &crate::configuration::Effective,
    working_files: Option<&crate::location::WorkingFiles>,
) -> Result<Option<Protected>, crate::review::Error> {
    use crate::policy::Decision;
    if unsupported_shell(value, Mode::Default) {
        return Ok(Some(Protected {
            code: "unsupported-shell",
            decision: Decision::Deny,
            group: None,
        }));
    }
    let cache = crate::review::compiled_cache_root(owner)?;
    let project_reads = paths::ProjectReads::approved(owner, cwd, access.access_paths().clone())
        .with_explicit_access(access.explicit_access())
        .with_shell(&value["_shell_analysis"]);
    let guard = paths::Guard {
        cache: cache.as_deref(),
        working_files,
        project_reads: Some(&project_reads),
        wildcards_expanded: false,
    };
    let (protection, path) = footprint(value, owner, cwd, guard).finding;
    let found = blocked(value, owner, cwd, guard, protection)
        .map(|found| (found.code, Decision::Deny))
        .or_else(|| approval_code(protection).map(|code| (code, Decision::Ask)));
    Ok(found.map(|(code, decision)| Protected {
        code,
        decision,
        group: path
            .filter(|_| protection != paths::Protection::None)
            .map(|path| paths::group(&path, cwd, guard)),
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "native gate evaluates path guards, reviewer pre-evaluation and session modes together"
)]
fn gate(
    settings: &mut path_access::NativeSettings,
    native: NativeContext<'_>,
    value: &mut Value,
    owner: &Path,
    cwd: &Path,
    guard: paths::Guard<'_>,
    access_paths: Option<&crate::configuration::AccessPaths>,
    source: Option<(&NativeSource, &NativeAuthority)>,
) -> Result<(), Refusal> {
    // No native resource protection can be inferred from an opaque grammar.
    // A standing Ask fallback must not allow that grammar to edit protected
    // state without a verified footprint.
    if unsupported_shell(value, native.session_mode) {
        block(value, "unsupported-shell");
        return Ok(());
    }
    let inspection = footprint(value, owner, cwd, guard);
    let (protection, path) = inspection.finding;
    if !inspection.restorations.worktrees.is_empty() {
        value["git_restoration"] = json!(inspection.restorations);
    }
    // Preserve this consequence even when a policy Deny takes precedence, so
    // an in-session override cannot hide that Git may replace enforced policy.
    // A change to the agent's own configuration folder in the same request
    // can hide it; with that folder open it is the strictest finding left.
    if value["git_restoration"]["policy_change"] == true
        || protection == paths::Protection::Undetermined
        || protection > paths::Protection::Undetermined
            && with_agent_home_open(guard, |open| {
                footprint(value, owner, cwd, open).finding.0 == paths::Protection::Undetermined
            })
    {
        value["policy_change"] = json!(true);
    }
    let blocked = blocked(value, owner, cwd, guard, protection);
    if protection != paths::Protection::None
        && let Some(path) = path
    {
        // Lets the agent message name what tripped the check and why.
        value["protected_group"] = json!(paths::group(&path, cwd, guard));
        value["protected_path"] = json!(path);
    }
    if let Some(Blocked { code, evidence }) = blocked {
        if let Some((field, evidence)) = evidence {
            value[field] = evidence;
        }
        block(value, code);
        return Ok(());
    }
    // Preserve the existing session-grant boundary independently of the
    // more specific folder recovery shown to the agent.
    if value["decision"] == "deny"
        && outside(value, owner, cwd, &|_, _| true).is_some_and(|found| {
            !within_working_files(&found.path, found.access == "read", native.working_files)
        })
    {
        value["_outside_grant_boundary"] = json!(true);
    }
    // Policy Deny stands. Otherwise, uncertain policy writes and sensitive
    // reads require human approval regardless of policy Allow or Ask fallback.
    let approval = approval_code(protection).filter(|_| value["decision"] != "deny");
    let covered = match explicit_codex_prefix(
        native,
        value,
        owner,
        source.filter(|_| guard.explicit_access()),
        approval.is_some(),
    ) {
        Ok(covered) => covered,
        Err(code) => {
            block(value, code);
            return Ok(());
        }
    };
    if let Some(code) = approval {
        value["decision"] = json!("ask");
        value["code"] = json!(code);
        // A deny-asks session refuses these prompts as a host that cannot
        // prompt does. No mode allows them: they guard credentials and
        // Shield's own policy files, so the allow modes still prompt.
        value["disposition"] = json!(if native.approval == NativeApproval::Prompt
            && native.session_mode != Mode::DenyAsks
        {
            "approval_required"
        } else {
            "blocked"
        });
        return Ok(());
    }
    // Run agent pre-evaluation only after all fixed protections, exclusions,
    // sensitive reads and explicit Denies have settled. No store lock is held.
    if apply_agent_review(owner, cwd, native, access_paths, value) {
        return Ok(());
    }
    // The allow modes never reach past the floor a disabled checkout keeps.
    let floored = native.session_mode.loosens() && floor(value, owner, cwd, guard).is_err();
    let native = auto_mode_approval(settings, native, floored, value)?;
    if guard.explicit_access() {
        resolve_explicit(native, value, covered, floored);
        value["_approves_host_prompt"] = json!(approves_host_prompt(native, value));
        return Ok(());
    }
    resolve_mode(settings, native, floored, value)
}

/// Whether a shell Ask is eligible for agent pre-evaluation: at least one
/// top-level operation matched an `agent_review: true` rule, and every other
/// non-Allow operation is inside a child source unit of one of those
/// operations without an explicit non-fallback Ask rule.
fn agent_review_eligible(value: &Value) -> bool {
    if value["decision"] != "ask"
        || value["code"] != "approval-required"
        || value["policy_unavailable"] == true
        || value["policy_change"] == true
    {
        return false;
    }
    let shell = &value["_shell_analysis"];
    let Some(operations) = shell["operations"].as_array() else {
        return false;
    };
    let source_units = shell["source_units"].as_array();
    let mut reviewed_spans: Vec<(u64, u64, u64)> = Vec::new();
    for op in operations {
        if op["agent_review"] == true
            && let (Some(unit), Some(start), Some(end)) = (
                op["source_unit"].as_u64(),
                op["span"]["start"].as_u64(),
                op["span"]["end"].as_u64(),
            )
        {
            reviewed_spans.push((unit, start, end));
        }
    }
    if reviewed_spans.is_empty() {
        return false;
    }
    let inside_reviewed_unit = |unit: u64| -> bool {
        let Some(units) = source_units else {
            return false;
        };
        let mut current = usize::try_from(unit).ok();
        let mut hops = 0usize;
        while let Some(index) = current {
            if hops > 32 {
                return false;
            }
            hops += 1;
            let Some(parent) = units.get(index).and_then(|u| u.get("parent")) else {
                return false;
            };
            if parent.is_null() {
                return false;
            }
            let (Some(p_unit), Some(p_start), Some(p_end)) = (
                parent["source_unit"].as_u64(),
                parent["span"]["start"].as_u64(),
                parent["span"]["end"].as_u64(),
            ) else {
                return false;
            };
            if reviewed_spans
                .iter()
                .any(|&(u, s, e)| u == p_unit && s == p_start && e == p_end)
            {
                return true;
            }
            current = usize::try_from(p_unit).ok();
        }
        false
    };
    for op in operations {
        if op["decision"] == "allow" || op["agent_review"] == true {
            continue;
        }
        let Some(unit) = op["source_unit"].as_u64() else {
            return false;
        };
        if !inside_reviewed_unit(unit) {
            return false;
        }
        let explicit_ask = op["evaluation"]["evaluation"]["matches"]
            .as_array()
            .or_else(|| op["evaluation"]["matches"].as_array())
            .into_iter()
            .flatten()
            .any(|m| m["applied"] == true && m["decision"] == "ask" && m["fallback"] != true);
        if explicit_ask {
            return false;
        }
    }
    true
}

/// Run the configured reviewer agent when `value` is an eligible `agent_review`
/// shell Ask. Returns `true` when the verdict is `Deny` and disposition is final.
fn apply_agent_review(
    owner: &Path,
    cwd: &Path,
    native: NativeContext<'_>,
    access_paths: Option<&crate::configuration::AccessPaths>,
    value: &mut Value,
) -> bool {
    if !agent_review_eligible(value) {
        return false;
    }
    let default_paths = crate::configuration::AccessPaths::default();
    let shell_source = value["_shell_analysis"]["source"]
        .as_str()
        .unwrap_or_default();
    let outcome = crate::reviewer::evaluate(&crate::reviewer::Request {
        project_root: owner,
        cwd,
        shell_source,
        shell_analysis: &value["_shell_analysis"],
        access_paths: access_paths.unwrap_or(&default_paths),
        working_files: native.working_files,
    });
    match outcome {
        crate::reviewer::Evaluation::Decided(result) => {
            let mut meta = result.metadata();
            match result.verdict.decision {
                crate::reviewer::Decision::Allow => {
                    meta["outcome"] = json!("allowed");
                    value["agent_review"] = meta;
                    value["decision"] = json!("allow");
                    value["code"] = json!("policy-allow");
                    value["_project_policy_decision"] = json!("allow");
                    value["_observation"]["evaluation"]["decision"] = json!("allow");
                    false
                }
                crate::reviewer::Decision::Ask => {
                    meta["outcome"] = json!("ask");
                    value["agent_review"] = meta;
                    false
                }
                crate::reviewer::Decision::Deny => {
                    meta["outcome"] = json!("denied");
                    value["agent_review"] = meta;
                    value["decision"] = json!("deny");
                    value["code"] = json!("agent-review-deny");
                    value["disposition"] = json!("blocked");
                    true
                }
            }
        }
        crate::reviewer::Evaluation::Unconfigured => {
            value["agent_review"] = json!({
                "outcome": "unconfigured",
                "reason": "No Shield reviewer agent is configured. Run `shield reviewer set --agent claude` (or codex/gemini) to enable pre-evaluation.",
            });
            false
        }
        crate::reviewer::Evaluation::Failed {
            reason,
            agent,
            model,
            source,
        } => {
            value["agent_review"] = json!({
                "outcome": "failed",
                "reason": reason,
                "agent": agent,
                "model": model,
                "source": source.map(crate::reviewer::config::Source::as_str),
            });
            false
        }
    }
}

/// Claude Code auto mode decides an ordinary policy Ask unless the project
/// opts into Shield review. Shield's own protections keep Shield review
/// whatever the setting says: the sensitive reads and uncertain policy writes
/// `gate` returns earlier, Git that may replace the policy files, and requests
/// past a disabled checkout's floor. Without this exception auto mode could
/// approve a change to Shield's own policy. Only auto-mode requests read the
/// setting, under the same protection-checked read as the default mode.
fn auto_mode_approval<'a>(
    settings: &mut path_access::NativeSettings,
    native: NativeContext<'a>,
    floored: bool,
    value: &mut Value,
) -> Result<NativeContext<'a>, Refusal> {
    if native.approval != NativeApproval::ShieldReview
        || floored
        || value["policy_change"] == true
        || settings
            .claude_auto_mode_review()
            .map_err(|error| review_failure(Stage::NativeSettings, &error))?
    {
        return Ok(native);
    }
    // The hook answers this request as a host that prompts.
    value["_host_asks"] = json!(true);
    Ok(NativeContext {
        approval: NativeApproval::Prompt,
        ..native
    })
}

/// Whether a Codex prefix may cover the request, so only the project's complete
/// Allow or a one-time approval can release it. An Allow on a partly analyzed
/// command, or one only a session rule gives, becomes an Ask here.
fn explicit_codex_prefix(
    native: NativeContext<'_>,
    value: &mut Value,
    owner: &Path,
    source: Option<(&NativeSource, &NativeAuthority)>,
    early_approval: bool,
) -> Result<bool, &'static str> {
    let Some((source, authority)) = source.filter(|(source, _)| {
        native.integration == "codex"
            && value["_shell_analysis"].is_object()
            && (value["decision"] != "deny" || native.session_mode.allows_denies())
            && (!early_approval || source.session_evidence().is_some())
    }) else {
        return Ok(false);
    };
    if !prefixes::covered(value, owner, source, authority.retained_prefixes())? {
        return Ok(false);
    }
    // A session rule was not reviewed as host access, so it never stands in for
    // the project's own Allow. A project Ask keeps its one-time approval, and
    // nothing in a session reopens a project Deny.
    let session_only = source.session_evidence().is_some()
        && match value["_project_policy_decision"].as_str() {
            Some("allow") => false,
            Some("ask") => true,
            _ => return Err(PROJECT_PREFIX_AUTHORITY),
        };
    let gap = if session_only {
        "A session rule allows this command, but the project policy does not, and a Codex prefix would let it run outside the sandbox without asking. Request one-time approval if it is needed."
    } else if prefixes::incomplete(value) {
        "A rule allows this command, but Shield cannot check everything it runs, and a Codex prefix would let it run outside the sandbox without asking. Request one-time approval if it is needed."
    } else {
        return Ok(true);
    };
    if value["decision"] == "allow" {
        value["decision"] = json!("ask");
        value["code"] = json!("approval-required");
        // The gap applies to the project's policy too, so history does not
        // attribute this Ask to a session rule.
        value["_project_policy_decision"] = json!("ask");
        // A rule already allows this, so the Ask must not suggest another one.
        let evaluation = &mut value["_observation"]["evaluation"];
        let key = if evaluation.get("explanation").is_some() {
            "explanation"
        } else {
            "evaluation"
        };
        evaluation[key]["guidance"] = json!([{"source":"shell-analysis","message":gap}]);
    }
    Ok(true)
}

fn defers_to_host(value: &Value) -> bool {
    // An MCP call the evaluation already left to the host.
    if value["code"] == "host-policy" {
        return true;
    }
    let explanation = explanation(value);
    value["decision"] == "ask"
        && value["code"] == "approval-required"
        // Hub's Ask is a decision, not a call that nothing covers.
        && explanation["reason"] != crate::agents::hub_tool_decisions::REASON
        && !explanation["matches"]
            .as_array()
            .is_some_and(|matches| matches.iter().any(|item| item["applied"] != false))
}

/// Whether a policy Allow may answer the host's own prompt, for an agent whose
/// adapter does that. The access lists have already decided which files the
/// call's own commands may change.
fn approves_host_prompt(native: NativeContext<'_>, value: &Value) -> bool {
    crate::agents::find(native.integration)
        .is_some_and(crate::agents::AgentAdapter::approves_policy_allow)
        && value["code"] == "policy-allow"
        && value["disposition"] == "allowed"
        && !launches_untrusted_program(value)
}

/// Whether a command starts another program, as `docker exec` does, without a
/// rule that trusts it. Policy checks that program's
/// arguments, but not the files it names or the code it runs.
fn launches_untrusted_program(value: &Value) -> bool {
    value["_shell_analysis"]["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|operation| operation["evaluation_model"] == "cwd-independent-restriction-bound")
}

fn resolve_explicit(native: NativeContext<'_>, value: &mut Value, covered: bool, floored: bool) {
    // Codex would run a covered command unasked, so it is never left to Codex.
    let defer = !covered && defers_to_host(value);
    let overrides_deny = native.session_mode.allows_denies() && value["code"] == "policy-deny";
    let mode_can_allow = || {
        native.approval != NativeApproval::ExistingPrompt
            && !covered
            && !floored
            && value["policy_change"] != true
            && requirement_checks(value)
                .iter()
                .all(|check| check["status"] == "met" || check["applied"] == false)
            && crate::agent_message::rewrite_detail(explanation(value)).is_none()
    };
    let disposition = match value["decision"].as_str() {
        Some("allow") => "allowed",
        Some("ask") if defer => {
            value["code"] = json!("host-policy");
            "allowed"
        }
        Some("ask")
            if native.session_mode == Mode::DenyAsks
                && native.approval != NativeApproval::ExistingPrompt =>
        {
            "blocked"
        }
        Some("ask")
            if native.session_mode.allows_asks()
                && value["code"] == "approval-required"
                && mode_can_allow() =>
        {
            value["mode_reason"] = json!(if native.session_mode.allows_denies() {
                "session-allow-all"
            } else {
                "session-allow-asks"
            });
            "allowed"
        }
        Some("deny") if overrides_deny && mode_can_allow() => {
            value["mode_reason"] = json!("session-allow-all");
            "allowed"
        }
        Some("ask")
            if !covered
                && matches!(
                    native.approval,
                    NativeApproval::Prompt | NativeApproval::ExistingPrompt
                ) =>
        {
            "approval_required"
        }
        _ => "blocked",
    };
    value["disposition"] = json!(disposition);
}

fn resolve_mode(
    settings: &mut path_access::NativeSettings,
    native: NativeContext<'_>,
    floored: bool,
    value: &mut Value,
) -> Result<(), Refusal> {
    let agent = native.integration;
    // Only a valid policy Ask can use fallback. Unsupported tools/resource checks
    // and failures are not Ask, even when the host cannot present a prompt.
    let asked = value["code"] == "approval-required"
        && value["_observation"]["evaluation"]["decision"] == "ask";
    // A command a Shield-written Codex prefix covers would run unsandboxed
    // without a prompt, so its Ask is refused whatever the mode.
    let prefixed = value["_codex_covered"] == true
        && crate::agents::find(agent).is_some_and(|a| a.spec().prefix_rules_path.is_some());
    let mode = native.session_mode;
    // No mode opens Git that may replace the policy files or a protected path.
    let protected = value["policy_change"] == true || floored;
    settings
        .with_default_mode(agent, |configured| {
            // A session mode overrides the host's own Ask handling; otherwise
            // a host that cannot prompt applies its agent's default mode.
            let applied = match native.approval {
                NativeApproval::ExistingPrompt => None,
                _ if mode == Mode::DenyAsks => Some(DefaultMode::DenyAsks),
                NativeApproval::Fallback if prefixed => Some(DefaultMode::DenyAsks),
                _ if mode.allows_asks() && !protected => Some(DefaultMode::AllowAsks),
                NativeApproval::Fallback => Some(configured.unwrap_or_default()),
                NativeApproval::ShieldReview => Some(DefaultMode::DenyAsks),
                NativeApproval::Prompt => None,
            };
            // The agent is told why an allowing mode did not apply.
            if asked
                && prefixed
                && mode != Mode::DenyAsks
                && (configured == Some(DefaultMode::AllowAsks) || mode.allows_asks())
            {
                value["mode_reason"] = json!("codex-prefix-rules");
            }
            if mode == Mode::Default
                && native.approval == NativeApproval::Fallback
                && let Some(configured) = configured
            {
                value["mode"] = json!(configured.as_str());
            }
            value["integration"] = json!(agent);
            value["host_context_complete"] = json!(native.context_complete);
            value["disposition"] = json!(disposition(value, native, applied, asked));
            // allow-all runs what policy denies; fixed protections returned
            // earlier as refusals and never reach this point.
            if mode.allows_denies()
                && !protected
                && native.approval != NativeApproval::ExistingPrompt
                && value["code"] == "policy-deny"
                && value["decision"] == "deny"
            {
                value["disposition"] = json!("allowed");
            }
        })
        .map_err(|error| review_failure(Stage::NativeSettings, &error))
}

fn block(value: &mut Value, code: &str) {
    value["decision"] = json!("deny");
    value["code"] = json!(code);
    value["disposition"] = json!("blocked");
}

fn protected_removal(value: &Value, cwd: &Path, owner: &Path, guard: paths::Guard<'_>) -> bool {
    value["_file_access"] == "remove"
        && value["_file_targets"].as_array().is_some_and(|targets| {
            targets
                .iter()
                .filter_map(Value::as_str)
                .any(|path| paths::removal(&cwd.join(path), owner, guard))
        })
}

fn unapproved_outside(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    working_files: Option<&crate::location::WorkingFiles>,
    paths: &crate::configuration::AccessPaths,
) -> Option<paths::Outside> {
    let checks = requirement_checks(value);
    let location_mismatch = checks
        .iter()
        .any(|check| check["code"] == "location_outside");
    if checks
        .iter()
        .any(|check| check["code"] == "evidence_unavailable")
        || (!location_mismatch && checks.iter().any(|check| check["status"] != "met"))
    {
        return None;
    }
    let readable = std::cell::OnceCell::new();
    let writable = std::cell::OnceCell::new();
    let unapproved = |path: &Path, access: &str| {
        let read = access == "read";
        let roots = if read { &readable } else { &writable };
        roots
            .get_or_init(|| crate::location::Observer::approved_roots(owner, cwd, paths, read))
            .as_ref()
            .is_some_and(|roots| !roots.iter().any(|root| path.starts_with(root)))
            && !within_working_files(path, read, working_files)
    };
    let found = if location_mismatch {
        let check = crate::agent_message::location_check(explanation(value))?;
        let location = &check["evidence"]["location"];
        let path = Path::new(location["path"].as_str()?);
        let access = match location["folder_access"].as_str()? {
            "read" => "read",
            "write" => "write",
            _ => return None,
        };
        (path.is_absolute() && unapproved(path, access))
            .then(|| paths::Outside::new(path.to_path_buf(), owner, access))
    } else {
        outside(value, owner, cwd, &unapproved)
    }?;
    (!found.overlaps_protected_folder(working_files)).then_some(found)
}

fn within_working_files(
    path: &Path,
    read: bool,
    working_files: Option<&crate::location::WorkingFiles>,
) -> bool {
    working_files.is_some_and(|scope| scope.roots(read).any(|root| path.starts_with(root)))
}

fn disposition(
    value: &mut Value,
    native: NativeContext<'_>,
    applied: Option<DefaultMode>,
    asked: bool,
) -> &'static str {
    // A host that can prompt asks the user about a tool Shield cannot model,
    // so history records the prompt rather than a block.
    if value["code"] == "unsupported-operation" && native.approval == NativeApproval::Prompt {
        return if native.session_mode == Mode::DenyAsks {
            "blocked"
        } else {
            "approval_required"
        };
    }
    if asked {
        value["decision"] = json!("ask");
        match applied {
            None => "approval_required",
            Some(DefaultMode::AllowAsks) => "allowed",
            Some(DefaultMode::DenyAsks) => "blocked",
        }
    } else if value["decision"] == "allow" || value["code"] == "host-policy" {
        // Native hooks decide submitted requests using available host context.
        // Missing vendor fields are evidence limits, not another approval policy.
        "allowed"
    } else {
        "blocked"
    }
}

/// Outside operands used by the existing session-grant boundary and the
/// recovery for unclassified reads. This check uses the operation, independently
/// of which facts can be displayed or which folder a failed rule can use.
fn outside(
    value: &Value,
    owner: &Path,
    cwd: &Path,
    unapproved: &dyn Fn(&Path, &str) -> bool,
) -> Option<paths::Outside> {
    let explanation = explanation(value);
    let checks = requirement_checks(value);
    let check = checks
        .iter()
        .find(|check| check["code"] == "location_outside");
    if check.is_some()
        && let Some(path) = value["_file_targets"][0].as_str()
    {
        let reader = if value["_file_access"] == "read" {
            "cat"
        } else {
            "tee"
        };
        return paths::outside(
            &json!({"request":{"executable":reader,"arguments":[path]}}),
            owner,
            cwd,
            unapproved,
        );
    }
    // Missing evidence is not proof that a folder permission is absent.
    if check.is_none()
        && checks
            .iter()
            .any(|check| check["code"] == "evidence_unavailable")
    {
        return None;
    }
    // Without a location check, a rule that denies a read, such as a catch-all
    // for `cat`, is explained by the outside path it was given.
    let (reference, reads_only) = match check {
        Some(check) => (check["operation_ref"].as_str()?.to_owned(), false),
        None => (
            explanation["guidance"][0]["operation_ref"]
                .as_str()?
                .to_owned(),
            true,
        ),
    };
    value["_shell_analysis"]["operations"]
        .as_array()?
        .iter()
        .filter(|operation| {
            format!(
                "shell:{}:{}-{}",
                operation["source_unit"], operation["span"]["start"], operation["span"]["end"]
            ) == reference
        })
        .filter_map(|operation| match file_effect(operation) {
            Some(file) => paths::outside(&file, owner, cwd, unapproved),
            None => paths::outside(operation, owner, cwd, unapproved),
        })
        .find(|found| !reads_only || found.access == "read")
}

fn explanation(value: &Value) -> &Value {
    let evaluation = &value["_observation"]["evaluation"];
    evaluation
        .get("explanation")
        .unwrap_or(&evaluation["evaluation"])
}

fn exclusion(value: &Value) -> Option<(&'static str, &Value)> {
    requirement_checks(value).iter().find_map(|check| {
        let code = check["code"].as_str()?;
        let code = crate::location::EXCLUSION_CODES
            .into_iter()
            .find(|known| *known == code)?;
        Some((code, check))
    })
}

fn requirement_checks(value: &Value) -> &[Value] {
    explanation(value)["requirement_checks"]
        .as_array()
        .map_or_default(Vec::as_slice)
}

/// A redirection or retained typed file effect as the write or read it performs.
/// Use the recognized download destination, never guess from its raw options.
fn file_effect(operation: &Value) -> Option<Value> {
    let request = if operation["coverage"] == "file-redirection" {
        &operation["normalized_request"]
    } else if operation["policy_request"]["kind"] == "file" {
        &operation["policy_request"]
    } else {
        return None;
    };
    let (reader, path) = match request["destination"].as_str() {
        Some(path) => ("tee", path),
        None => ("cat", request["sources"][0].as_str()?),
    };
    Some(json!({"cwd":operation["cwd"],"request":{"executable":reader,"arguments":[path]}}))
}
