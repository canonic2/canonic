//! Shared native feedback, proposals and approval notes, independent of vendor JSON.
use super::{AgentAdapter, Decision, Reply};
use crate::enforcement::{nested_project, protocol::NativeApproval};
use serde_json::{Value, json};
use std::path::Path;
mod packs;
mod presentation;
// Agents change policy only by proposal; the user reviews and applies it.
const PROPOSE: &str = "policy_propose prepares a narrow rule or outside-folder access for review; policy_apply requires the returned apply_arguments unchanged and the user's approval. Optional rule-design workflow: skill://shield/custom-rules/SKILL.md.";
// The same route when the folder a request names is already approved.
const PROPOSE_RULE: &str = "policy_propose prepares a narrow rule for review; policy_apply requires the returned apply_arguments unchanged and the user's approval. Optional rule-design workflow: skill://shield/custom-rules/SKILL.md.";
// An outside path whose folder is too broad to offer as access.
const BROAD_FOLDER: &str = "Its folder would open far more than this request needs, so do not propose it. Use a narrower path or ask the user.";
// Stable marker for protected-access feedback across groups.
const PROTECTED_ACCESS: &str = "Shield: protected path.";
const SHIELD_MCP_RECOVERY: &str = "Shield MCP exposes rules through rule_list, proposals through policy_show and past decisions through history_list. policy_propose prepares a change; policy_apply requires its apply_arguments unchanged for user confirmation.";

pub(super) fn deny(code: &str) -> Reply {
    presentation::denial(raw_deny(code), &serde_json::json!({"code":code}))
}

/// A request Shield could not decide. `detail`, from the failure receipt,
/// names the failing stage, its cause and the step that resolves it; without
/// one the code's own recovery route applies.
pub(super) fn failure(code: &str, detail: Option<&str>) -> Reply {
    let Some(detail) = detail.and_then(presentation::plain_text) else {
        return deny(code);
    };
    let detail = detail.trim_end_matches('.');
    let display_code = presentation::display_code(code);
    let recovery = if code == "invalid-input" {
        "Correct the command before retrying."
    } else {
        // The diagnostic does not authorize changes to protected state.
        "Authorization could not be verified. The user must resolve this problem before a retry; do not change the .shield folder or delete files yourself."
    };
    Reply {
        decision: Decision::Deny,
        reason: format!("Shield: refused. {detail} ({display_code})."),
        agent_context: Some(format!("Shield: {detail} ({code}). {recovery}")),
    }
}

/// Some policy messages only name a rule. Identify the individual edit when
/// Codex displays that refusal for the entire patch.
pub(super) fn name_patch_target(
    root: &Path,
    operation: &Value,
    receipt: &Value,
    reply: &mut Reply,
) {
    if reply.decision == Decision::Allow
        || receipt["protected_path"].is_string()
        || receipt["outside_path"]["path"].is_string()
        || crate::agent_message::resource_failure(&receipt["diagnostics"]).is_some()
        || crate::agent_message::location_failure(&receipt["diagnostics"]).is_some()
    {
        return;
    }
    let Some(path) = operation["path"].as_str().map(Path::new) else {
        return;
    };
    let Some(path) = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_str()
        .filter(|path| {
            !path.is_empty()
                && path.len() <= 512
                && !path.chars().any(|c| c.is_control() || c == '`')
        })
    else {
        return;
    };
    let mut evidence = json!(path);
    crate::evidence::redact(&mut evidence);
    let path = evidence.as_str().unwrap_or(path);
    let action = if operation["action"] == "remove" {
        "removal of"
    } else {
        "write to"
    };
    let target = format!("Patch {action} `{path}`.");
    // The outcome opens what the person reads, so the edit follows it.
    if let Some((outcome, rest)) = reply.reason.split_once(". ") {
        reply.reason = format!("{outcome}. {target} {rest}");
    }
    if let Some(context) = &mut reply.agent_context {
        *context = format!("{target} {context}");
    }
}

fn raw_deny(code: &str) -> Reply {
    let reason = match code {
        "policy-deny" => format!("Shield: denied by active policy. Do not work around this; inspect the matching rule with rule_list if useful. {PROPOSE}"),
        // A rule cannot cover a tool Shield does not model, so no proposal helps.
        "unsupported-operation" => "Shield: unsupported tool; refused. Policy changes cannot add support for this tool.".to_owned(),
        "unsupported-shell" => "Shield: refused this shell dialect because its file effects cannot be verified. Use supported file tools or ask the user to run the command.".to_owned(),
        "operator-cli" => "Shield's operator CLI is unavailable to agents. For diagnostics use doctor or status; for command help use docs_search or docs_read. For registrations use mcp_setup with explicit agents and repair: true to review conflicts; project may name an explicit enrolled repair target without changing this connection's project. For policy changes use policy_propose and copy apply_arguments unchanged into policy_apply. Registration and policy changes each require the user's confirmation; policy rules and session grants cannot open the operator CLI.".to_owned(),
        "hub-shield-confirmation" => "Shield refused this Hub launch. Ask the user to run the command in their own terminal and answer Shield's confirmation there.".to_owned(),
        "protected-access" => format!("{PROTECTED_ACCESS} Changes to Shield's private state and cache are blocked. {SHIELD_MCP_RECOVERY}"),
        "cwd-unresolved" => "Shield: a redirect names a relative or unresolved path, and Shield could not resolve the shell's working folder at that point, for example after a `cd` into a missing folder (cwd-unresolved). Use an absolute literal path, or create the folder in an earlier command.".to_owned(),
        "project-read-denied" => "Shield: the project's read exclusions block this content. A narrower request is evaluated against the same exclusions.".to_owned(),
        "project-write-denied" => "Shield: the project's write exclusions block this change. A narrower request is evaluated against the same exclusions.".to_owned(),
        "codex-prefix-drift" => "Shield could not verify the generated Codex prefix rules file against active policy. Use doctor to review integration repair, then restart Codex to reload its rules.".to_owned(),
        "codex-prefix-project-policy-required" => "A Codex prefix rule covers this command, and the saved project policy refuses it. A session rule or mode does not change that. policy_propose prepares a change to the saved policy for user review; preparation grants no permission.".to_owned(),
        "git-stash-paths-unverified" => "Shield cannot bind the path list Git will read from a file or stdin. Use `git stash push --all -- <literal paths>` with the same selected paths. For worktree-root paths from a Git entry folder, use `:(top,literal)` pathspecs with shell quoting. Keep each command within the host's input limits and preserve the requested snapshot scope.".to_owned(),
        "git-stash-index-unverified" => "Git records the full index even with literal stash paths. Shield could not verify that protected entries are unchanged. Preserve the user's staging; this request was not authorized.".to_owned(),
        "sensitive-read" => "Shield: settings may contain credentials; this callback cannot request read approval.".to_owned(),
        "policy-file-unknown" => "Shield: this Git command can replace Shield's policy files or private state, or its writes to them cannot be determined. Use the exact in-session approval route when offered, or name paths that leave policy files out. Direct policy-file edits require policy_propose.".to_owned(),
        "invalid-host-input" | "invalid-host-event" | "invalid-input" => "Shield: invalid request. Correct the tool input before retrying.".to_owned(),
        "invalid-context" => "Shield: the working directory is unavailable or outside this project's permitted context. Use an existing project directory or an external directory approved for this tool. An external shell working directory requires write access. Additional folder access requires policy_propose and the user's policy_apply confirmation.".to_owned(),
        "runtime-busy" => "Shield: project state is briefly locked (runtime-busy), so retry the request.".to_owned(),
        "runtime-unavailable" => "Shield: could not load this project's runtime state (runtime-unavailable). The doctor MCP tool exposes diagnostics and available repair routes.".to_owned(),
        "policy-changed" => "Shield: policy changed or a rule expired while checking this request (policy-changed). Retry the identical request to evaluate current policy.".to_owned(),
        "handoff-failed" => "Shield: current authorization could not be verified (handoff-failed). The doctor MCP tool exposes diagnostics and available repair routes.".to_owned(),
        "project-changed" => "Shield: current authorization could not be verified (project-changed). Inspect the status tool and retry only after the user resolves any protection problem.".to_owned(),
        "compiled-cache-unavailable" => "Shield: its compiled policy folder is unusable (compiled-cache-unavailable). The doctor tool exposes diagnostics; shield mcp setup --cache-dir supports a user-reviewed replacement folder.".to_owned(),
        "protection-failure" => "Shield could not verify this hook's project state (protection-failure). Use the doctor or status MCP tool to diagnose it, then request any necessary integration repair with mcp_setup and in-session user confirmation. Do not edit protected runtime state.".to_owned(),
        _ => format!("Shield refused this tool ({code}). The doctor or status MCP tool exposes diagnostics and available in-session recovery routes."),
    };
    Reply {
        decision: Decision::Deny,
        reason,
        agent_context: None,
    }
}

/// The session's working folder was deleted, and this request depends on it.
pub(super) fn missing_folder(root: &Path) -> Reply {
    let root = root.display();
    Reply {
        decision: Decision::Deny,
        reason: "Shield: refused. The session's working directory no longer exists.".into(),
        agent_context: Some(format!(
            "Shield: the session's working directory no longer exists. Start the command with `cd` to an existing absolute folder, such as the project root {root}, and join the rest with `&&`. File tools with absolute paths, web tools and MCP tools still work."
        )),
    }
}

/// The working folder belongs to another Shield project inside this one.
pub(super) fn nested_project(root: &Path, nested: &Path) -> Reply {
    let summary = nested_project::summary(root, nested);
    Reply {
        decision: Decision::Deny,
        reason: format!("Shield: refused. {summary}"),
        agent_context: Some(format!(
            "Shield: {summary} (invalid-context) {}",
            nested_project::RECOVERY
        )),
    }
}

/// No policy decision is available. Only structurally checked requests can
/// receive exact approval; this message alone never opens a protected path.
pub(super) fn invalid_policy_files(_adapter: &dyn AgentAdapter, message: &str) -> Reply {
    Reply {
        decision: Decision::Deny,
        reason: format!(
            "Shield: refused. The policy files in .shield/ are invalid ({message}), so policy cannot authorize this request."
        ),
        agent_context: Some(format!(
            "{INVALID_POLICY_DIAGNOSIS} Use the exact in-session approval route when offered. Direct policy edits and fixed runtime paths remain protected."
        )),
    }
}

/// Shield's own MCP tools stay available while the policy files are invalid;
/// they name the failing file and rule.
const INVALID_POLICY_DIAGNOSIS: &str =
    "Shield's status or doctor tool identifies the failing policy file and rule.";

/// Another server's MCP tool while the policy files are invalid. Only native
/// shell, file and web requests have an exact review, so this one waits.
pub(super) fn invalid_policy_mcp(message: &str) -> Reply {
    Reply {
        decision: Decision::Deny,
        reason: format!(
            "Shield: refused. The policy files in .shield/ are invalid ({message}), so policy cannot authorize MCP tools until they are repaired."
        ),
        agent_context: Some(format!(
            "{INVALID_POLICY_DIAGNOSIS} Retry this tool only after the user repairs the policy files. Direct policy edits and fixed runtime paths remain protected."
        )),
    }
}

fn approval(action: &str) -> Reply {
    Reply {
        decision: Decision::Ask,
        agent_context: None,
        reason: format!("Shield: approval required. {action}"),
    }
}

/// The question a native prompt ends with. `OpenCode` 2 prompts, while its
/// adapter's own action explains that version 1 cannot.
fn question(adapter: &dyn AgentAdapter) -> &'static str {
    match adapter.approval(super::Event::Before) {
        NativeApproval::Fallback => "Allow this request?",
        _ => adapter.spec().approval_action,
    }
}

// An Ask explained only by source Shield cannot inspect goes back to the agent
// to rewrite; the revised request then reaches its actual decision.
fn rewrite(receipt: &Value) -> Option<Reply> {
    crate::agent_message::rewrite_detail(&receipt["diagnostics"]).map(|detail| Reply {
        decision: Decision::Deny,
        agent_context: None,
        reason: format!("Shield: rewrite this request before it can be decided. {detail}"),
    })
}

fn permitted(reason: &str) -> Reply {
    Reply {
        decision: Decision::Allow,
        reason: reason.into(),
        agent_context: None,
    }
}

fn agent_review_deny(receipt: &Value) -> Reply {
    let review = &receipt["agent_review"];
    let agent = review["agent"].as_str().unwrap_or("reviewer");
    let detail = review["reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("the script was flagged as malicious");
    Reply {
        decision: Decision::Deny,
        reason: format!("Shield: denied by agent pre-evaluation ({agent}): {detail}"),
        agent_context: Some(format!(
            "Shield's configured reviewer ({agent}) denied this command as malicious: {detail} Do not attempt to bypass this review."
        )),
    }
}

fn agent_review_ask(
    adapter: &dyn AgentAdapter,
    approval: NativeApproval,
    receipt: &Value,
) -> Reply {
    let review = &receipt["agent_review"];
    let outcome = review["outcome"].as_str().unwrap_or("ask");
    let detail = match outcome {
        "unconfigured" => "This rule requires agent pre-evaluation, but no reviewer agent is configured. Run `shield reviewer set --agent claude` (or codex/gemini) to enable it.".to_owned(),
        "failed" => {
            let reason = review["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("reviewer unavailable");
            format!("Agent pre-evaluation could not complete ({reason}).")
        }
        _ => {
            let agent = review["agent"].as_str().unwrap_or("reviewer");
            let reason = review["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("human review is required");
            format!("Agent reviewer ({agent}) requested approval: {reason}")
        }
    };
    if approval == NativeApproval::Prompt && !held(receipt) {
        Reply {
            decision: Decision::Ask,
            reason: format!("Shield: approval required. {detail} {}", question(adapter)),
            agent_context: Some(format!("Shield: {detail}")),
        }
    } else {
        Reply {
            decision: Decision::Deny,
            reason: format!("Shield: refused. {detail}"),
            agent_context: Some(format!(
                "Shield: {detail} Request approval from the user if this command is needed."
            )),
        }
    }
}

/// Names the protected path, why the request was refused and
/// what the agent can do instead. Policy files and an agent's own
/// configuration folder are refused only for changes, since reading them is
/// ordinary policy or asks the user;
/// any command Shield cannot model counts as a change.
fn protected_access(path: &str, group: Option<&str>) -> String {
    let path = format!("`{path}`");
    match group {
        Some("working-root") => format!(
            "{PROTECTED_ACCESS} This request changes {path}, a working-folder root. Use files and subdirectories inside it instead."
        ),
        Some("state") => format!(
            "{PROTECTED_ACCESS} {path} is protected runtime state or cache. Changes are blocked. {SHIELD_MCP_RECOVERY}"
        ),
        Some("folder") => format!(
            "{PROTECTED_ACCESS} This request reaches {path}, which holds protected runtime state. {SHIELD_MCP_RECOVERY}"
        ),
        Some("ignore") => format!(
            "{PROTECTED_ACCESS} This request is treated as a change to {path}, which keeps runtime state out of Git; the change is blocked."
        ),
        Some("policy") => format!(
            "{PROTECTED_ACCESS} This command counts as a change to {path}, a policy file Shield protects. Propose policy changes with policy_propose."
        ),
        _ => format!(
            "{PROTECTED_ACCESS} This request is treated as an edit to {path}, in the agent's own configuration folder outside the approved folders."
        ),
    }
}

fn unsupported(adapter: &dyn AgentAdapter, approval: NativeApproval, operation: &Value) -> Reply {
    // Tool names are host data. Render only bounded identifiers, never inputs,
    // URLs or control/markup characters in routine permission messages.
    let tool = operation["name"].as_str().filter(|name| {
        !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:".contains(&byte))
    });
    let name = tool.map_or_else(|| "this tool".to_owned(), |name| format!("`{name}`"));
    if approval == NativeApproval::Prompt {
        return Reply {
            decision: Decision::Ask,
            agent_context: None,
            reason: format!(
                "Shield: approval required for {name}. Shield cannot check what this tool does. {}",
                question(adapter)
            ),
        };
    }
    let help = "Policy changes cannot add tool support.";
    Reply {
        decision: Decision::Deny,
        agent_context: None,
        reason: format!("Shield: refused {name}: unsupported request form. {help}"),
    }
}

/// Completion evidence is not proof of individual operator approval.
pub(super) fn approval_note(
    root: &Path,
    adapter: &dyn AgentAdapter,
    session: &str,
    id: &str,
) -> Option<String> {
    if !adapter.spec().approval_notes {
        return None;
    }
    let (code, explanation) = crate::review::observations::asked_decision(root, session, id)?;
    if let Some(note) = protection_note(&code, &explanation) {
        return Some(note);
    }
    if let Some(change) = web_change(&explanation["guidance"][0], &Value::Null)
        && crate::review::web_reviews::suppressed(root, adapter.spec().id, session, &change)
    {
        return Some(format!(
            "{COMPLETED_ASK} The saved-domain review was already offered in this session and is suppressed for this site/session. Policy is unchanged unless a review was applied."
        ));
    }
    Some(completed_ask_note(&explanation))
}

const COMPLETED_ASK: &str = "Shield: this Ask call completed through the host; that alone does not prove individual approval.";
/// The form of a `git pull` or chained fetch-and-move that Shield can check,
/// after a space. The commits a pull or earlier fetch brings are not in the
/// repository when Shield checks it. The fetch has to finish first: Shield
/// checks every command of one request before any runs.
fn fetch_first(operation: &Value) -> &'static str {
    let Some(source) = operation["source"].as_str() else {
        return "";
    };
    let mut saw_pull = false;
    let mut saw_fetch = false;
    let mut saw_move = false;
    for word in source.split(|c: char| c.is_whitespace() || ";&|()".contains(c)) {
        match word {
            "pull" => saw_pull = true,
            "fetch" => saw_fetch = true,
            "merge" | "rebase" | "reset" | "switch" | "checkout" => saw_move = true,
            _ => {}
        }
    }
    if saw_pull {
        " Instead of a pull, run `git fetch` on its own. When it finishes, run `git merge --ff-only` or `git rebase` as a separate command: Shield can then check the fetched commits, and this check passes unless they change its files."
    } else if saw_fetch && saw_move {
        " Run `git fetch` on its own, then run the other Git command separately: Shield checks every command of one request before any runs, so separating them lets it check the fetched commits."
    } else {
        ""
    }
}

/// What to say after an Ask from one of Shield's own checks. Those ask
/// whatever the rules decide, so the note offers no rule or pack.
fn protection_note(code: &Value, explanation: &Value) -> Option<String> {
    let cause = match code.as_str()? {
        "policy-file-unknown" => {
            "this Git command can replace Shield's policy files or private state, or its writes to them cannot be determined"
        }
        "sensitive-read" => "this reads agent settings that may hold credentials",
        _ => return None,
    };
    let allowed = if explanation["decision"] == "allow" {
        " Policy already allows this request."
    } else {
        ""
    };
    Some(format!(
        "{COMPLETED_ASK} Shield's own protection asked because {cause}.{allowed} No rule or pack removes this prompt, so do not propose one for it."
    ))
}

fn completed_ask_note(explanation: &Value) -> String {
    let mut note = COMPLETED_ASK.to_owned();
    if let Some(reason) = explanation["guidance"][0]["message"].as_str() {
        note.push_str(" It asked because ");
        note.push_str(reason.trim_end_matches('.'));
        note.push('.');
    }
    note.push_str(" The same request will ask again unless policy changes.");
    if let Some(offer) = web_offer(&explanation["guidance"][0], &Value::Null, None) {
        note.push(' ');
        note.push_str(&offer);
    } else {
        note.push(' ');
        note.push_str(crate::proposal_draft::RECURRING_COMMAND_GUIDANCE);
    }
    note
}

/// Web recovery stays a web rule, shared across query strings and command
/// spellings. The proposed scope is distinct from one-time approval.
fn web_offer(guidance: &Value, operation: &Value, entry: Option<&str>) -> Option<String> {
    use crate::proposal_draft;
    if operation["kind"] == "web" && operation["action"] == "search" {
        return Some(proposal_draft::offer(&proposal_draft::arguments(
            &proposal_draft::web_search(),
            entry,
        )));
    }
    let change = web_change(guidance, operation)?;
    Some(format!(
        "A reusable domain allowance covers the domain, all paths and queries, and any port; its scope is broader than this endpoint. rule_list and rule_edit expose existing allowances. Exact one-time approval is a separate route. If the user already declined this unchanged allowance, do not offer it again. Optional rule-design workflow: skill://shield/custom-rules/SKILL.md. {}",
        proposal_draft::offer(&proposal_draft::arguments(&change, entry))
    ))
}

fn web_change(guidance: &Value, operation: &Value) -> Option<Value> {
    if operation["kind"] == "web" && operation["action"] == "fetch" {
        operation["url"]
            .as_str()
            .and_then(crate::proposal_draft::host_web_fetch)
    } else {
        guidance["fetch_url"]
            .as_str()
            .and_then(crate::proposal_draft::web_fetch)
    }
}

/// Why policy asks, for the person who decides: the rule's authored guidance
/// or, without one, the reason the native gate recorded.
fn ask_reason(receipt: &Value) -> Option<&str> {
    receipt["diagnostics"]["guidance"][0]["message"]
        .as_str()
        .or_else(|| {
            receipt["ask_reason"]
                .as_str()
                .and_then(presentation::plain_text)
        })
}

/// The native question, after why policy asks when the receipt says.
fn explained_approval(adapter: &dyn AgentAdapter, receipt: &Value) -> Reply {
    let question = question(adapter);
    ask_reason(receipt).map_or_else(
        || approval(question),
        |detail| approval(&format!("{detail} {question}")),
    )
}

/// Native permission prompts address the user. Alternatives and proposal payloads
/// belong in agent feedback, including the post-approval note above.
fn approval_prompt(
    root: &Path,
    adapter: &dyn AgentAdapter,
    receipt: &Value,
    operation: &Value,
) -> Reply {
    let mut value = explained_approval(adapter, receipt);
    let guidance = &receipt["diagnostics"]["guidance"][0];
    let offer = draft(
        root,
        adapter,
        guidance,
        operation,
        None,
        receipt["history"]["request_id"].as_str(),
    );
    let detail = receipt["diagnostics"]["message"]
        .as_str()
        .unwrap_or_default();
    if !detail.is_empty() || offer.is_some() {
        let offer = offer.unwrap_or_default();
        value.agent_context = Some(format!(
            "Shield: policy asks for approval for this request. {detail} {offer}"
        ));
    }
    value
}

/// Return URL Asks to the agent before execution so the next interaction can
/// review reusable permission, rather than repeatedly approving one command.
fn web_review(
    root: &Path,
    adapter: &dyn AgentAdapter,
    native: NativeApproval,
    receipt: &Value,
    operation: &Value,
    session: &str,
) -> Option<Reply> {
    let guidance = &receipt["diagnostics"]["guidance"][0];
    if !(operation["kind"] == "web" && operation["action"] == "fetch"
        || guidance["fetch_url"].is_string())
    {
        return None;
    }
    let change = web_change(guidance, operation)?;
    // Suppressing a save offer, or failing to record one, never grants network
    // permission. Keep the normal host Ask (or exact one-time approval on a blocking host).
    let Ok(crate::review::web_reviews::Offer::Pending { id, proposal }) =
        crate::review::web_reviews::offer(root, adapter.spec().id, session, &change)
    else {
        return Some(if native == NativeApproval::Fallback {
            approval(adapter.spec().approval_action)
        } else {
            explained_approval(adapter, receipt)
        });
    };
    let mut offer = web_offer(
        guidance,
        operation,
        receipt["history"]["request_id"].as_str(),
    )?;
    if let Some(proposal) = proposal {
        offer = format!(
            "This domain already has pending proposal {proposal}. Inspect it with policy_show and copy its apply_arguments unchanged to policy_apply. Do not prepare another proposal for this domain."
        );
    } else {
        offer = format!(
            "{offer} Include review_ids [\"{id}\"] in policy_propose so Shield tracks this domain's save review for this session."
        );
    }
    Some(Reply {
        decision: Decision::Deny,
        reason: "Shield: a reusable site allowance needs your review before this request runs."
            .into(),
        agent_context: Some(offer),
    })
}

/// Starts every refusal in a deny-asks session, so that no part of it reads as
/// a pending approval the agent should wait for.
const REFUSED_PREFIX: &str = "Shield: refused; this session's Shield mode is deny-asks, which refuses Asks instead of prompting. Only the person can change the mode (session_mode_show explains it).";
/// What a deny-asks agent does next. Nobody is attached to answer a
/// confirmation form, so this names no apply, approve or pack-setup route.
const REFUSED_ASK: &str = "No prompt was shown, and nobody can confirm a change now. Revised requests receive a new policy evaluation. policy_propose can prepare an inactive narrow rule for later review; preparation does not authorize execution.";

/// Whether the session's deny-asks mode refused this request instead of
/// letting the host prompt or offering an approval route. A host's default
/// mode keeps its approval routes; only a session switched to deny-asks
/// loses them.
fn held(receipt: &Value) -> bool {
    receipt["_session_mode"] == "deny-asks" && receipt["disposition"] == "blocked"
}

/// The refusal of an Ask for an agent held to policy. It keeps the rule's
/// message and the proposal route, and leaves out every route that opens a
/// confirmation form: proposal application, pack setup and session grants.
/// The hook adds no one-time approval route to it either.
fn refused(receipt: &Value) -> Reply {
    let diagnostics = &receipt["diagnostics"];
    let mut parts = vec![REFUSED_PREFIX.to_owned()];
    let message = diagnostics["message"].as_str().filter(|m| !m.is_empty());
    let rule = diagnostics["guidance"][0]["message"]
        .as_str()
        .filter(|r| !r.is_empty());
    parts.extend(message.map(str::to_owned));
    if let Some(rule) = rule
        && !message.is_some_and(|m| m.contains(rule.trim_end_matches('.')))
    {
        parts.push(rule.to_owned());
    }
    parts.push(REFUSED_ASK.to_owned());
    if let Some(id) = receipt["history"]["request_id"].as_str() {
        parts.push(format!("Link that proposal with source_entry_id {id}."));
    }
    Reply {
        decision: Decision::Deny,
        reason: parts.join(" "),
        agent_context: None,
    }
}

/// Sensitive-read and undetermined policy-file approvals for an agent held to
/// policy: refused like a host that cannot prompt, without its approval route.
fn refused_approval(receipt: &Value, operation: &Value, path: &str) -> String {
    let next = if receipt["code"] == "sensitive-read" {
        printed_settings(receipt, operation).unwrap_or_else(|| {
            format!("This reads .mcp.json or agent hook settings{path}, which may hold credentials; this request has no read approval.")
        })
    } else {
        format!(
            "This Git command can replace Shield's policy files or private state, or its writes to them cannot be determined. Explicit paths excluding policy files avoid that replacement.{}",
            fetch_first(operation)
        )
    };
    format!("{REFUSED_PREFIX} {next}")
}

/// Agent-facing Ask feedback when the host does not open a permission prompt.
/// `action` says what to do next instead.
fn asked(
    root: &Path,
    adapter: &dyn AgentAdapter,
    receipt: &Value,
    operation: &Value,
    action: &str,
) -> Reply {
    let guidance = &receipt["diagnostics"]["guidance"][0];
    let entry = receipt["history"]["request_id"].as_str();
    let mut value = approval(action);
    // The same review route is available to native agents on the initial Ask.
    let offer = draft(root, adapter, guidance, operation, None, entry);
    let mut detail = receipt["diagnostics"]["message"].as_str();
    // The offer replaces generic advice to propose a change.
    let generic = guidance["alternatives"].as_array().is_none_or(|items| {
        items
            .iter()
            .all(|item| item.as_str().is_some_and(|s| s.contains("policy_propose")))
    });
    if offer.is_some() && generic {
        detail = ask_reason(receipt);
    }
    if guidance["source"] == "shell-analysis"
        && let Some(detail) = detail
    {
        let host = if adapter.spec().id == "opencode" {
            " OpenCode 1 cannot prompt from its tool hook."
        } else {
            ""
        };
        value.reason = format!("Shield: approval required. {detail}{host}");
    } else if detail.is_some() || offer.is_some() {
        let action = offer.map_or_else(|| action.to_owned(), |offer| format!("{action} {offer}"));
        let detail = detail.map_or_else(String::new, |detail| format!("{detail} "));
        value.reason = format!("Shield: approval required. {detail}{action}");
    }
    if receipt["mode_reason"] == "codex-prefix-rules" {
        value.reason = value.reason.replacen(
            "Shield: approval required. ",
            "Shield: approval required. Codex may run this outside its sandbox without asking, so the allow-asks mode does not apply. ",
            1,
        );
    }
    value
}

/// A candidate change for operator review: a folder, web request, relevant
/// registry pack, or guidance for drafting a reusable command rule.
/// Pack relevance is not permission.
fn draft(
    root: &Path,
    adapter: &dyn AgentAdapter,
    guidance: &Value,
    operation: &Value,
    outside: Option<&Value>,
    entry: Option<&str>,
) -> Option<String> {
    use crate::proposal_draft;
    if outside.is_none()
        && let Some(offer) = packs::offer(root, adapter, guidance, entry)
    {
        return Some(offer);
    }
    if outside.is_none() {
        // Neither is settled by a new rule.
        if guidance["source"] == "shell-analysis"
            || guidance["source"] == super::hub_tool_decisions::REASON
        {
            return None;
        }
        // Blocked web access retains its immediate operator-review route.
        // Fallback-allowed requests use the later recurrence queue instead.
        if let Some(offer) = web_offer(guidance, operation, entry) {
            return Some(offer);
        }
        let source = entry.map_or_else(String::new, |id| {
            format!(" Link this request with policy_propose and source_entry_id {id}.")
        });
        return Some(format!(
            "{}{} See skill://shield/custom-rules/SKILL.md and suggestion_list for the reviewed workflow.",
            proposal_draft::RECURRING_COMMAND_GUIDANCE,
            source
        ));
    }
    let outside = outside?;
    let change = proposal_draft::folder(
        outside["access"].as_str()?,
        Path::new(outside["folder"].as_str()?),
    )?;
    Some(proposal_draft::offer(&proposal_draft::arguments(
        &change, entry,
    )))
}

/// The label session tools tell an agent to look for.
pub(super) fn conversation_reference(reference: &str) -> String {
    format!("Shield conversation reference: {reference}.")
}

// Map a completed evaluation receipt to the host's permission response.
pub(super) fn respond(
    root: &Path,
    adapter: &dyn AgentAdapter,
    approval: NativeApproval,
    receipt: &Value,
    operation: &Value,
    session: &str,
) -> Option<Reply> {
    if receipt["code"] == "host-policy" && receipt["disposition"] == "allowed" {
        return Some(permitted(""));
    }
    if receipt["code"] == "approval-required"
        && receipt["decision"] == "ask"
        && receipt["disposition"] == "allowed"
        && (receipt["authorization"].is_null()
            || receipt["authorization"]["coverage"] == "session_policy")
    {
        return Some(permitted(match receipt["mode_reason"].as_str() {
            Some("session-allow-asks") => "Shield: allowed by this conversation's allow-asks mode.",
            Some("session-allow-all") => "Shield: allowed by this conversation's allow-all mode.",
            _ => "",
        }));
    }
    if receipt["code"] == "policy-deny"
        && receipt["disposition"] == "allowed"
        && receipt["_session_mode"] == "allow-all"
        && (receipt["authorization"].is_null()
            || receipt["authorization"]["coverage"] == "session_policy")
    {
        return Some(permitted(
            "Shield: allowed by this session's allow-all mode; active policy denies this request.",
        ));
    }
    let mut reply = if receipt["authorization"]["kind"] == "session_grant"
        && receipt["disposition"] == "allowed"
    {
        permitted("Shield: allowed by the active session grant; project policy is unchanged.")
    } else {
        response(root, adapter, approval, receipt, operation, session)?
    };
    if receipt["session_context"]["policy_grant"] == true
        && receipt["disposition"] != "allowed"
        && !held(receipt)
        && let Some(reference) = receipt["session_context"]["session_ref"].as_str()
    {
        let folder = receipt["outside_path"]["folder"]
            .as_str()
            .filter(|_| receipt["protected_path"].is_null())
            .and_then(|folder| {
                crate::proposal_draft::folder(
                    receipt["outside_path"]["access"].as_str()?,
                    Path::new(folder),
                )
            });
        let args = folder.map(|change| json!({"change": change, "session_ref":reference}));
        let hint = args.map_or_else(
            || conversation_reference(reference),
            |args| format!("For temporary folder access, call session_grant_propose with {args} and pass its apply_arguments to session_grant_approve for the user's review."),
        );
        reply.agent_context = Some(match reply.agent_context {
            Some(text) => format!("{text} {hint}"),
            None => hint,
        });
    }
    // A deny-asks session has no form routes, so it is offered no session grant.
    if receipt["session_context"]["offer_hint"] == true
        && receipt["_session_mode"] != "deny-asks"
        && receipt["fixed_protection"] != true
        && matches!(
            receipt["code"].as_str(),
            Some("policy-allow" | "approval-required")
        )
        && receipt["authorization"]["kind"] != "session_grant"
        && !(operation["kind"] == "web" && operation["action"] == "fetch"
            || receipt["diagnostics"]["guidance"][0]["fetch_url"].is_string())
        && let Some(reference) = receipt["session_context"]["session_ref"].as_str()
    {
        let hint = format!(
            "{} session_grant_show exposes grants; session_grant_propose prepares a bounded batch and session_grant_approve presents the user's form. An ordinary grant covers Ask only. Do not repeat a declined offer or broaden it to avoid a refusal. Reconsider only at the person's explicit request with fresh confirmation.",
            conversation_reference(reference)
        );
        reply.agent_context = Some(
            reply
                .agent_context
                .map_or_else(|| hint.clone(), |s| format!("{s} {hint}")),
        );
    }
    Some(match reply.decision {
        Decision::Ask => {
            if let Some(reason) = refused_ask(approval, receipt) {
                reply.decision = Decision::Deny;
                reply.reason = reason;
            }
            reply
        }
        Decision::Deny => presentation::denial(reply, receipt),
        Decision::Allow => reply,
    })
}

fn refused_ask(approval: NativeApproval, receipt: &Value) -> Option<String> {
    match approval {
        // A covered Codex command can run without a host prompt. Keep a
        // blocked Ask on the exact follow-up path instead of abstaining.
        NativeApproval::ExistingPrompt if receipt["disposition"] == "blocked" => {
            Some("Shield: this command requires a matching one-time approval. A new attempt needs a fresh review.".into())
        }
        NativeApproval::ShieldReview => {
            let mut reason =
                "Shield: refused. Project policy requires approval in Claude Code auto mode."
                    .to_owned();
            if let Some(detail) = ask_reason(receipt) {
                reason.push(' ');
                reason.push_str(detail);
            }
            Some(reason)
        }
        _ => None,
    }
}

fn response(
    root: &Path,
    adapter: &dyn AgentAdapter,
    approval: NativeApproval,
    receipt: &Value,
    operation: &Value,
    session: &str,
) -> Option<Reply> {
    if receipt["code"] == "request-rewrite" {
        return rewrite(receipt);
    }
    if receipt["code"] == "agent-review-deny" {
        return Some(agent_review_deny(receipt));
    }
    if let Some(reply) = existing_prompt(approval, receipt) {
        return Some(reply);
    }
    if receipt["code"] == "policy-allow" && receipt["agent_review"]["outcome"] == "allowed" {
        return Some(permitted("Shield: allowed after agent pre-evaluation."));
    }
    if receipt["code"] == "approval-required" && receipt["agent_review"].is_object() {
        return Some(agent_review_ask(adapter, approval, receipt));
    }
    if receipt["code"] == "unsupported-operation" {
        let mut reply = unsupported(adapter, approval, operation);
        if held(receipt) && reply.decision == Decision::Ask {
            reply.decision = Decision::Deny;
            reply.reason = format!(
                "{REFUSED_PREFIX} Shield cannot check what this tool does; policy changes cannot add support for it."
            );
        }
        return Some(reply);
    }
    if receipt["code"] == "operator-cli" {
        return Some(operator_denial(receipt));
    }
    if receipt["policy_unavailable"] == true && receipt["fixed_protection"] == false {
        return Some(invalid_policy_files(
            adapter,
            receipt["diagnostics"]["message"]
                .as_str()
                .unwrap_or_default(),
        ));
    }
    let path = receipt["protected_path"]
        .as_str()
        .map_or_else(String::new, |path| format!(" (`{path}`)"));
    if let Some(reply) = sensitive_prompt(adapter, approval, receipt, operation, &path) {
        return Some(reply);
    }
    if let Some(
        code @ ("cwd-unresolved"
        | "project-read-denied"
        | "project-write-denied"
        | "codex-prefix-drift"
        | "codex-prefix-project-policy-required"),
    ) = receipt["code"].as_str()
    {
        return Some(raw_deny(code));
    }
    if [
        "sensitive-read",
        "policy-file-unknown",
        "protected-access",
        "git-stash-paths-unverified",
        "git-stash-index-unverified",
    ]
    .contains(&receipt["code"].as_str()?)
    {
        return protection_denial(receipt, operation, &path);
    }
    if receipt["decision"] == "ask" || receipt["code"] == "approval-required" {
        // A deny-asks session refuses the Ask without a prompt.
        let held = held(receipt);
        if !held
            && let Some(reply) = web_review(root, adapter, approval, receipt, operation, session)
        {
            return Some(reply);
        }
        return rewrite(receipt).or_else(|| {
            Some(if held {
                refused(receipt)
            } else if matches!(
                approval,
                NativeApproval::Prompt | NativeApproval::ShieldReview
            ) {
                approval_prompt(root, adapter, receipt, operation)
            } else {
                asked(
                    root,
                    adapter,
                    receipt,
                    operation,
                    adapter.spec().approval_action,
                )
            })
        });
    }
    if receipt["decision"] != "allow" {
        return policy_denial(root, adapter, receipt, operation);
    }
    Some(permitted(adapter.allow_reason(super::AllowNotice::Runtime)))
}

/// A refusal from one of Shield's own checks, naming the path when it is known.
fn protection_denial(receipt: &Value, operation: &Value, path: &str) -> Option<Reply> {
    let mut value = raw_deny(receipt["code"].as_str()?);
    if receipt["code"] == "protected-access"
        && let Some(path) = receipt["protected_path"].as_str()
    {
        value.reason = protected_access(path, receipt["protected_group"].as_str());
    } else if held(receipt) {
        value.reason = refused_approval(receipt, operation, path);
    } else if let Some(reason) = printed_settings(receipt, operation) {
        value.reason = format!("Shield: {reason}");
    } else if let Some(reason) =
        Some(value.reason.as_str()).and_then(|reason| reason.strip_prefix("Shield: "))
        && !path.is_empty()
    {
        value.reason = format!("Shield: refused by a protected path{path}. {reason}");
    } else if receipt["code"] == "policy-file-unknown" {
        value.reason.push_str(fetch_first(operation));
    }
    Some(value)
}

fn policy_denial(
    root: &Path,
    adapter: &dyn AgentAdapter,
    receipt: &Value,
    operation: &Value,
) -> Option<Reply> {
    let diagnostics = &receipt["diagnostics"];
    let guidance = &diagnostics["guidance"][0];
    let entry = receipt["history"]["request_id"].as_str();
    if receipt["code"] == "policy-deny"
        && let Some(value) = rewrite(receipt)
    {
        return Some(value);
    }
    let mut value = raw_deny(receipt["code"].as_str()?);
    if receipt["code"] == "policy-deny"
        && let Some(detail) = diagnostics["message"].as_str()
    {
        // An unmet requirement is fixed in the request, not by a new rule.
        let unmet =
            crate::agent_message::applied_checks(diagnostics).any(|check| check["status"] != "met");
        let unavailable = crate::agent_message::unverified(diagnostics);
        // A path outside the approved folders is named; when its folder is
        // narrow, adding that folder is offered as a complete proposal.
        let outside = receipt["outside_path"]["path"].as_str();
        let folder = outside.and_then(|_| {
            draft(
                root,
                adapter,
                guidance,
                operation,
                Some(&receipt["outside_path"]),
                entry,
            )
        });
        if crate::agent_message::location_check(diagnostics).is_some() {
            value.reason = match folder.or_else(|| outside.map(|_| BROAD_FOLDER.into())) {
                Some(next) => format!("Shield: denied. {detail} {next}"),
                None => format!("Shield: denied. {detail}"),
            };
            return Some(value);
        }
        value.reason = match (outside, folder, unavailable) {
            (Some(path), Some(offer), _) => format!(
                "Shield: denied because `{path}` is outside the folders agents may use. {offer}"
            ),
            (Some(path), None, _) => format!(
                "Shield: denied because `{path}` is outside the folders agents may use. {}{BROAD_FOLDER}",
                guidance["message"]
                    .as_str()
                    .map_or_else(String::new, |message| format!("{message} "))
            ),
            (None, _, Some(check)) => {
                let detail = crate::agent_message::resource_failure(diagnostics)
                    .or_else(|| crate::agent_message::cwd_failure(diagnostics))
                    .unwrap_or_else(|| {
                        let predicate = check["predicate_path"]
                            .as_str()
                            .unwrap_or("unknown requirement");
                        let operation = check["operation_ref"].as_str().unwrap_or("this operation");
                        let command = crate::agent_message::checked_command(diagnostics, check)
                            .map_or_else(String::new, |command| format!(", {command}"));
                        let advice = crate::agent_message::check_guidance(diagnostics, check)
                            .and_then(|guidance| guidance["message"].as_str())
                            .map_or_else(String::new, |message| format!(" {message}"));
                        format!(
                            "Shield could not verify {predicate} for {operation}{command}.{advice}"
                        )
                    });
                let inspect = entry.map_or_else(
                    || "This decision was not recorded in history, so use the check named here to correct the request".into(),
                    |id| {
                        format!(
                            "Inspect the failed requirement with history_show and entry_id {id}"
                        )
                    },
                );
                format!(
                    "{detail} {inspect} before retrying. Another folder approval cannot resolve missing evidence."
                )
            }
            (None, _, _) if unmet => {
                format!("Shield: denied in this form; a revised request can pass. {detail}")
            }
            (None, _, _) => {
                let rule = crate::agent_message::denial_detail(diagnostics).unwrap_or_default();
                let posix = matches!(operation["dialect"].as_str(), None | Some("bash" | "posix"));
                approved_folder_denial(adapter, &receipt["approved_folder"], detail, &rule, posix)
                    .unwrap_or_else(|| format!("Shield: denied. {detail} {rule} {PROPOSE}"))
            }
        };
    }
    Some(value)
}

/// A Deny whose request names an approved write folder, which proposing
/// folder access cannot resolve, whether or not the folder can be shown.
fn approved_folder_denial(
    adapter: &dyn AgentAdapter,
    approved: &Value,
    detail: &str,
    rule: &str,
    posix: bool,
) -> Option<String> {
    let folder = approved["path"].as_str()?;
    // Name only folders a message and a quoted `cd` can carry.
    if folder.len() > 512
        || folder
            .chars()
            .any(|c| c.is_control() || c == '`' || c == '\'')
    {
        return Some(format!(
            "Shield: denied. {detail} {rule} The folder this command names is already an approved write folder, so do not propose access to it. {PROPOSE_RULE}"
        ));
    }
    Some(if approved["run_there"] == true {
        let recovery = adapter.approved_folder_recovery(folder, posix);
        format!(
            "Shield: denied. {detail} {rule} `{folder}` is already an approved write folder, so do not propose access to it. {recovery} {PROPOSE_RULE}"
        )
    } else {
        format!(
            "Shield: denied. {detail} {rule} `{folder}` is already an approved write folder, so do not propose access to it. {PROPOSE_RULE}"
        )
    })
}

fn operator_denial(receipt: &Value) -> Reply {
    let route = match receipt["operator_route"].as_str() {
        Some("hub-shield-confirmation") => return raw_deny("hub-shield-confirmation"),
        Some("registration") => {
            "Use mcp_setup_preview with explicit agents and repair: true to inspect conflicting registrations, then mcp_setup for the user's exact confirmation. An absolute project can select another enrolled registration-repair target. Hub-managed hooks use hub setup --repair-hooks in the same project."
        }
        Some("policy") => {
            "Inspect with rule_list or policy_show. Use policy_propose for a change and copy apply_arguments unchanged into policy_apply for the user's confirmation."
        }
        _ => return raw_deny("operator-cli"),
    };
    Reply {
        decision: Decision::Deny,
        reason: format!(
            "Shield's operator CLI was not executed. {route} Policy rules and session grants cannot open this boundary."
        ),
        agent_context: None,
    }
}

/// A settings read the command reaches only through its output, as an unscoped
/// patch or recursive search does, asks the agent to narrow the command.
fn printed_settings(receipt: &Value, operation: &Value) -> Option<String> {
    if receipt["code"] != "sensitive-read" {
        return None;
    }
    let path = receipt["protected_path"].as_str()?;
    let name = Path::new(path).file_name()?.to_str()?;
    (!operation["source"].as_str()?.contains(name)).then(|| {
        format!(
            "This command can print `{path}`, which may hold credentials. Explicit paths excluding the agent's configuration folder avoid this sensitive read."
        )
    })
}

fn existing_prompt(approval: NativeApproval, receipt: &Value) -> Option<Reply> {
    // PermissionRequest has no agent channel to deliver a new proposal.
    // Keep an ordinary Ask with the host. A blocked Ask goes to refused_ask.
    (approval == NativeApproval::ExistingPrompt
        && receipt["code"] == "approval-required"
        && !held(receipt)
        && matches!(
            receipt["disposition"].as_str(),
            Some("approval_required" | "blocked")
        ))
    .then(|| Reply {
        decision: Decision::Ask,
        reason: String::new(),
        agent_context: None,
    })
}

fn sensitive_prompt(
    adapter: &dyn AgentAdapter,
    approval: NativeApproval,
    receipt: &Value,
    operation: &Value,
    path: &str,
) -> Option<Reply> {
    // A deny-asks session is refused instead; see `refused_approval`.
    if held(receipt) || approval != NativeApproval::Prompt {
        return None;
    }
    if receipt["code"] == "sensitive-read" {
        return Some(Reply {
            decision: Decision::Ask,
            agent_context: None,
            reason: format!(
                "Shield: approval required. This reads the agent's own configuration folder{path}, which may hold credentials. {}",
                question(adapter)
            ),
        });
    }
    if receipt["code"] == "policy-file-unknown" {
        let settings = if receipt["git_restoration"]["settings_change"] == true {
            " It also changes the agent's own configuration folder, which can turn off Shield's protection or its confirmation."
        } else {
            ""
        };
        let targets = receipt["git_restoration"]["worktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(crate::review::hook_approval::one_line)
            .collect::<Vec<_>>();
        let target = if targets.is_empty() {
            String::new()
        } else {
            format!(
                " Target worktrees: {}. Restoration arguments, working folders and targets: {}.",
                targets.join(", "),
                receipt["git_restoration"]["calls"]
            )
        };
        let advice = fetch_first(operation);
        return Some(Reply {
            decision: Decision::Ask,
            agent_context: (!advice.is_empty()).then(|| format!("Shield:{advice}")),
            reason: format!(
                "Shield: approval required. This Git command can replace Shield's policy files or private state, or its writes to them cannot be determined.{settings}{target} {}",
                question(adapter)
            ),
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Event;

    #[test]
    fn codex_permission_asks_do_not_offer_a_site_rule_on_the_prompt() {
        let root = assert_fs::TempDir::new().unwrap();
        let adapter = crate::agents::find("codex").unwrap();
        for (disposition, expected) in [
            ("blocked", Decision::Deny),
            ("approval_required", Decision::Ask),
        ] {
            let receipt = json!({"decision":"ask","code":"approval-required",
                "disposition":disposition,"diagnostics":{"guidance":[{
                    "fetch_url":"https://example.com/guide"}]}});
            let reply = respond(
                root.path(),
                adapter,
                NativeApproval::ExistingPrompt,
                &receipt,
                &json!({"kind":"shell"}),
                "acme-session",
            )
            .unwrap();
            assert!(reply.decision == expected);
            assert!(reply.agent_context.is_none());
            assert!(!reply.reason.contains("site"));
        }
    }

    #[test]
    fn web_approval_exposes_permanent_review_without_granting_it() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let adapter = crate::agents::find("claude").unwrap();
        let receipt = json!({"decision":"ask","code":"approval-required",
            "diagnostics":{"guidance":[{"message":"Fetch requires approval.",
                "fetch_url":"http://acme.workspace.localhost:51075/"}]}});
        let reply = respond(
            root.path(),
            adapter,
            NativeApproval::Prompt,
            &receipt,
            &json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        assert!(reply.decision == Decision::Deny);
        assert!(reply.reason.contains("review"));
        let context = reply.agent_context.unwrap();
        assert!(context.contains("Exact one-time approval is a separate route"));
        assert!(context.contains("policy_propose") && context.contains("policy_apply"));
        assert!(context.contains("localhost") && !context.contains("acme.workspace.localhost"));
    }

    #[test]
    fn completed_web_asks_offer_reusable_project_scope_for_human_review() {
        let note = completed_ask_note(&json!({"guidance":[{
            "message":"Fetch requires approval.",
            "fetch_url":"http://prometheus.workspace.localhost:3000/api/v1/query?query=x"
        }]}));
        for expected in [
            "rule_list",
            "rule_edit",
            "skill://shield/custom-rules/SKILL.md",
            "policy_apply",
            "\"domain\":\"web\"",
            "localhost",
        ] {
            assert!(note.contains(expected), "{expected}: {note}");
        }
        assert!(!note.contains("query=x"), "{note}");
        let command =
            completed_ask_note(&json!({"guidance":[{"message":"Command requires approval."}]}));
        assert!(!command.contains("\"domain\":\"web\""));
        assert!(command.contains("command_checks"));
    }

    #[test]
    fn a_patch_refusal_opens_with_its_outcome_and_names_the_edit() {
        let mut reply = deny("policy-deny");
        name_patch_target(
            Path::new("/srv/acme"),
            &json!({"path":"/srv/acme/src/note.txt","action":"write"}),
            &Value::Null,
            &mut reply,
        );
        assert!(
            reply
                .reason
                .starts_with("Shield: denied. Patch write to `src/note.txt`. "),
            "{}",
            reply.reason
        );
        let context = reply.agent_context.unwrap();
        assert!(
            context.contains("Patch write to `src/note.txt`."),
            "{context}"
        );
    }

    #[test]
    fn an_ask_from_shields_own_checks_offers_no_policy_change() {
        for (code, cause) in [
            ("policy-file-unknown", "this Git command"),
            ("sensitive-read", "credentials"),
        ] {
            let note =
                |decision: &str| protection_note(&json!(code), &json!({"decision":decision}));
            let allowed = note("allow").unwrap();
            assert!(
                allowed.contains("Policy already allows this request."),
                "{allowed}"
            );
            assert!(allowed.contains(cause), "{allowed}");
            for wrong in ["policy_propose", "unless policy changes"] {
                assert!(!allowed.contains(wrong), "{wrong}: {allowed}");
            }
            let asked = note("ask").unwrap();
            assert!(!asked.contains("already allows"), "{asked}");
        }
        assert!(protection_note(&json!("approval-required"), &Value::Null).is_none());
    }

    #[test]
    fn unavailable_evidence_names_the_check_and_only_an_existing_history_entry() {
        let root = assert_fs::TempDir::new().unwrap();
        for (history, inspect) in [
            (
                json!({"status":"recorded","request_id":"request-acme"}),
                "history_show and entry_id request-acme",
            ),
            (
                json!({"status":"failed","request_id":null}),
                "This decision was not recorded in history",
            ),
        ] {
            let receipt = json!({
                "decision":"deny", "code":"policy-deny", "history":history,
                "diagnostics":{
                    "message":"Use approved paths.",
                    "guidance":[{"message":"Use approved paths."}],
                    "requirement_checks":[{"code":"evidence_unavailable","status":"unknown","predicate_path":"requirements.locations","operation_ref":"shell:0"}]
                }
            });
            let reply = respond(
                root.path(),
                crate::agents::find("codex").unwrap(),
                NativeApproval::Fallback,
                &receipt,
                &json!({"kind":"shell"}),
                "acme-session",
            )
            .unwrap();
            let context = reply.agent_context.unwrap();
            for expected in [
                "requirements.locations for shell:0",
                "Another folder approval cannot resolve missing evidence",
                inspect,
            ] {
                assert!(context.contains(expected), "{expected}: {context}");
            }
            // The hook can still offer an exact one-time approval.
            for wrong in [
                "access_path_add",
                "a revised request can pass",
                "No one-call approval",
            ] {
                assert!(!context.contains(wrong), "{wrong}: {context}");
            }
            assert_eq!(
                context.contains("history_show"),
                receipt["history"]["request_id"].is_string(),
                "{context}"
            );
        }
    }

    #[test]
    fn unavailable_evidence_gives_the_guidance_of_its_own_command() {
        let root = assert_fs::TempDir::new().unwrap();
        let explanation = json!({"decision":"deny",
            "matches":[
                {"executable":"cp","rule_id":"copy-cp","operation_ref":"shell:0:0-9","applied":true,"decision":"deny"},
                {"executable":"rg","rule_id":"read-rg","operation_ref":"shell:0:12-14","applied":true,"decision":"deny"}],
            "guidance":[
                {"message":"Copy named files.","operation_ref":"shell:0:0-9","rule_ref":{"rule_id":"copy-cp"}},
                {"message":"Search approved paths.","operation_ref":"shell:0:12-14","rule_ref":{"rule_id":"read-rg"}}],
            "requirement_checks":[
                {"code":"unknown_option","status":"failed","predicate_path":"/requirements/arguments",
                    "operation_ref":"shell:0:0-9","rule_ref":{"rule_id":"copy-cp"},"evidence":{"unknown_option":"-R"}},
                {"code":"evidence_unavailable","status":"unknown","predicate_path":"/requirements/targets",
                    "operation_ref":"shell:0:12-14","rule_ref":{"rule_id":"read-rg"},"evidence":{"stdin":"pipe"}}]});
        let receipt = json!({"decision":"deny","code":"policy-deny",
            "diagnostics":crate::agent_message::receipt_diagnostics(&explanation, false)});
        let reply = respond(
            root.path(),
            crate::agents::find("codex").unwrap(),
            NativeApproval::Fallback,
            &receipt,
            &json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        let context = reply.agent_context.unwrap();
        assert!(
            context.contains("shell:0:12-14, `rg` (reading piped input). Search approved paths."),
            "{context}"
        );
        assert!(!context.contains("`-R`"), "{context}");
    }

    #[test]
    fn a_fallback_deny_names_its_rule_as_denied_in_both_channels() {
        let root = assert_fs::TempDir::new().unwrap();
        // The only requirement check came from a rule that did not apply.
        let explanation = json!({"decision":"deny","guidance":[],
            "requirement_checks":[{"code":"unverified-path-effects","status":"failed",
                "applied":false,"predicate_path":"access_paths.scope"}],
            "matches":[{"rule_id":"unclassified-argv","decision":"deny","applied":true,
                "fallback":true,"executable":"corepack",
                "reason":"No installed rule classifies this command form."}]});
        let receipt = json!({"decision":"deny","code":"policy-deny","fixed_protection":false,
            "diagnostics":crate::agent_message::receipt_diagnostics(&explanation, false)});
        for agent in ["claude", "codex"] {
            let adapter = crate::agents::find(agent).unwrap();
            let reply = respond(
                root.path(),
                adapter,
                adapter.approval(Event::Before),
                &receipt,
                &json!({"kind":"shell"}),
                "acme-session",
            )
            .unwrap();
            let wire = adapter.reply(Event::Before, &reply);
            let output = &wire["hookSpecificOutput"];
            assert_eq!(output["permissionDecision"], "deny", "{wire}");
            for channel in ["permissionDecisionReason", "additionalContext"] {
                let text = output[channel].as_str().unwrap();
                assert!(text.starts_with("Shield: denied"), "{agent}: {text}");
                assert!(text.contains("`unclassified-argv`"), "{agent}: {text}");
                for wrong in ["refused", "requirement is unmet", "revise the request"] {
                    assert!(!text.contains(wrong), "{agent} {wrong}: {text}");
                }
            }
        }
        // A non-policy refusal keeps its own outcome word.
        let busy = respond(
            root.path(),
            crate::agents::find("claude").unwrap(),
            NativeApproval::Prompt,
            &json!({"decision":"deny","code":"runtime-busy"}),
            &json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        assert!(
            busy.reason.starts_with("Shield: refused."),
            "{}",
            busy.reason
        );
    }

    #[test]
    fn a_named_approved_write_folder_is_never_offered_as_folder_access() {
        let root = assert_fs::TempDir::new().unwrap();
        let context = |agent: &str, approved: Value, operation: Value| {
            let receipt = json!({
                "decision":"deny", "code":"policy-deny", "approved_folder":approved,
                "diagnostics":{"message":"No rule classifies this form.","requirement_checks":[]}
            });
            let reply = respond(
                root.path(),
                crate::agents::find(agent).unwrap(),
                NativeApproval::Fallback,
                &receipt,
                &operation,
                "acme-session",
            )
            .unwrap();
            format!(
                "{} {}",
                reply.reason,
                reply.agent_context.unwrap_or_default()
            )
        };
        let bash = json!({"kind":"shell","dialect":"bash"});
        let powershell = json!({"kind":"shell","dialect":"powershell"});
        // Only an unclassified form is told to run from the folder.
        let codex = context(
            "codex",
            json!({"path":"/srv/acme registry","run_there":true}),
            bash.clone(),
        );
        assert!(codex.contains("cd '/srv/acme registry' &&"), "{codex}");
        assert!(!codex.contains("after `cd"), "{codex}");
        let claude = context(
            "claude",
            json!({"path":"/srv/acme registry","run_there":true}),
            bash.clone(),
        );
        assert!(claude.contains("cd '/srv/acme registry' &&"), "{claude}");
        assert!(claude.contains("/add-dir"), "{claude}");
        assert!(claude.contains("working directory"), "{claude}");
        assert!(claude.contains("declared directory option"), "{claude}");
        assert!(!claude.contains("after `cd"), "{claude}");
        // PowerShell never suggests `cd ... && ...`, which Shield's PowerShell grammar rejects.
        let claude_ps = context(
            "claude",
            json!({"path":"/srv/acme registry","run_there":true}),
            powershell.clone(),
        );
        assert!(claude_ps.contains("/add-dir"), "{claude_ps}");
        assert!(claude_ps.contains("working directory"), "{claude_ps}");
        assert!(
            claude_ps.contains("declared directory option"),
            "{claude_ps}"
        );
        assert!(!claude_ps.contains("cd '"), "{claude_ps}");
        assert!(!claude_ps.contains("&&"), "{claude_ps}");
        let codex_ps = context(
            "codex",
            json!({"path":"/srv/acme registry","run_there":true}),
            powershell,
        );
        assert!(!codex_ps.contains("cd '"), "{codex_ps}");
        assert!(!codex_ps.contains("&&"), "{codex_ps}");
        let explicit = context(
            "codex",
            json!({"path":"/srv/acme-registry","run_there":false}),
            bash.clone(),
        );
        for text in [&codex, &claude, &claude_ps, &explicit] {
            assert!(text.contains("already an approved write folder"), "{text}");
            assert!(!text.contains("outside-folder access"), "{text}");
        }
        assert!(!explicit.contains("cd '"), "{explicit}");
        // A folder a quoted command cannot carry is still approved: it is
        // not shown or offered as a `cd`, and access to it is not proposed.
        let unsafe_folder = context(
            "claude",
            json!({"path":"/srv/acme'registry","run_there":true}),
            bash,
        );
        assert!(
            unsafe_folder.contains("already an approved write folder"),
            "{unsafe_folder}"
        );
        assert!(!unsafe_folder.contains("acme'registry"), "{unsafe_folder}");
        assert!(!unsafe_folder.contains("cd '"), "{unsafe_folder}");
        assert!(
            !unsafe_folder.contains("outside-folder access"),
            "{unsafe_folder}"
        );
    }

    #[test]
    fn unresolved_cd_denial_names_cd_and_absolute_paths_in_both_channels() {
        let root = assert_fs::TempDir::new().unwrap();
        let explanation = json!({
            "decision":"deny",
            "matches":[{"executable":"grep","rule_id":"read-grep","operation_ref":"shell:0:15-35","applied":true,"decision":"deny"}],
            "guidance":[{"message":"Search approved paths.","operation_ref":"shell:0:15-35","rule_ref":{"rule_id":"read-grep"}}],
            "requirement_checks":[{
                "code":"evidence_unavailable","status":"unknown","predicate_path":"/requirements/targets",
                "operation_ref":"shell:0:15-35","rule_ref":{"rule_id":"read-grep"},
                "evidence":{"cwd_unknown":true,"cwd_cause":"cd"}
            }]
        });
        let receipt = json!({
            "decision":"deny","code":"policy-deny",
            "diagnostics":crate::agent_message::receipt_diagnostics(&explanation, false)
        });
        let reply = respond(
            root.path(),
            crate::agents::find("claude").unwrap(),
            NativeApproval::Prompt,
            &receipt,
            &json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        for text in [&reply.reason, reply.agent_context.as_deref().unwrap()] {
            assert!(text.contains("`grep`"), "{text}");
            assert!(text.contains("earlier `cd`"), "{text}");
            assert!(text.contains("absolute paths"), "{text}");
            assert!(!text.contains("verification failure"), "{text}");
        }
    }

    #[test]
    fn protected_access_marker_survives_every_group_and_native_adapter() {
        let root = assert_fs::TempDir::new().unwrap();
        for agent in ["claude", "codex"] {
            let adapter = crate::agents::find(agent).unwrap();
            for group in [
                None,
                Some("state"),
                Some("folder"),
                Some("ignore"),
                Some("policy"),
                Some("settings"),
                Some("working-root"),
            ] {
                let mut receipt = json!({"decision":"deny","code":"protected-access"});
                if let Some(group) = group {
                    receipt["protected_path"] = json!("acme.txt");
                    receipt["protected_group"] = json!(group);
                }
                let reply = respond(
                    root.path(),
                    adapter,
                    adapter.approval(Event::Before),
                    &receipt,
                    &json!({}),
                    "acme-session",
                )
                .unwrap();
                let wire = adapter.reply(Event::Before, &reply);
                let output = &wire["hookSpecificOutput"];
                assert_eq!(output["permissionDecision"], "deny");
                let context = output["additionalContext"].as_str().unwrap();
                assert!(
                    context.starts_with("Shield: protected path."),
                    "{agent} {group:?}: {wire}"
                );
                if group.is_some() {
                    assert!(context.contains("`acme.txt`"), "{wire}");
                }
                // The marker identifies agent guidance, not the human summary.
                assert!(
                    !output["permissionDecisionReason"]
                        .as_str()
                        .unwrap()
                        .contains("Shield: protected path."),
                    "{wire}"
                );
            }
        }
    }

    #[test]
    fn approval_prompt_omits_agent_diagnostics_without_a_user_explanation() {
        let root = assert_fs::TempDir::new().unwrap();
        let adapter = crate::agents::find("claude").unwrap();
        let receipt = serde_json::json!({
            "decision":"ask", "code":"approval-required",
            "diagnostics":{"message":"Call policy_propose with agent_reason."}
        });
        let reply = respond(
            root.path(),
            adapter,
            NativeApproval::Prompt,
            &receipt,
            &serde_json::json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        let wire = adapter.reply(Event::Before, &reply);
        assert_eq!(wire["hookSpecificOutput"]["permissionDecision"], "ask");
        assert_eq!(
            wire["hookSpecificOutput"]["permissionDecisionReason"],
            "Shield: approval required. Allow this request?"
        );
        assert!(
            wire["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Call policy_propose with agent_reason.")
        );
    }

    #[test]
    fn a_rules_own_reason_explains_its_ask_on_every_route() {
        let root = assert_fs::TempDir::new().unwrap();
        for (agent, approval, mode) in [
            ("claude", NativeApproval::Prompt, "default"),
            ("claude", NativeApproval::ShieldReview, "default"),
            ("claude", NativeApproval::Prompt, "deny-asks"),
            ("codex", NativeApproval::Fallback, "default"),
        ] {
            let explain = |ask_reason: &str, guidance: Value| {
                let receipt = json!({"decision":"ask","code":"approval-required",
                    "disposition":"blocked","_session_mode":mode,"ask_reason":ask_reason,
                    "diagnostics":{"message":"Acme detail.","guidance":guidance}});
                respond(
                    root.path(),
                    crate::agents::find(agent).unwrap(),
                    approval,
                    &receipt,
                    &json!({"kind":"mcp"}),
                    "acme-session",
                )
                .unwrap()
                .reason
            };
            let reason = "Review the endpoint this tool contacts.";
            let shown = explain(reason, json!([]));
            assert!(shown.contains(reason), "{agent} {mode}: {shown}");
            // Authored guidance comes first, and unsafe text is never shown.
            let guided = explain(reason, json!([{"message":"Acme guidance."}]));
            assert!(
                guided.contains("Acme guidance."),
                "{agent} {mode}: {guided}"
            );
            assert!(!guided.contains(reason), "{agent} {mode}: {guided}");
            for disguise in ['\u{1b}', '\u{202e}'] {
                let hidden = explain(&format!("Acme{disguise} forgery."), json!([]));
                assert!(!hidden.contains("forgery"), "{agent} {mode}: {hidden}");
            }
        }
    }

    #[test]
    fn unsupported_feedback_does_not_echo_unsafe_tool_names_or_inputs() {
        let adapter = crate::agents::find("codex").unwrap();
        for name in ["Acme\nTool", "Acme`Tool", "https://example.com/private", ""] {
            let reply = unsupported(
                adapter,
                NativeApproval::Fallback,
                &serde_json::json!({"kind":"unsupported","name":name,"private":"ACME_PRIVATE_INPUT"}),
            );
            assert!(reply.reason.starts_with("Shield: refused this tool:"));
            assert!(!reply.reason.contains("ACME_PRIVATE_INPUT"));
            assert!(!reply.reason.contains("search_query"));
            assert!(!reply.reason.contains('\n'));
        }
    }

    #[test]
    fn deny_asks_refusals_name_no_route_that_needs_a_confirmation_form() {
        let root = assert_fs::TempDir::new().unwrap();
        for (agent, guidance) in [
            (
                "claude",
                json!({"message":"Acme explicit approval.","source":"decisive"}),
            ),
            (
                "claude",
                json!({"message":"Acme fetch approval.","fetch_url":"https://docs.example.com/"}),
            ),
            (
                "claude",
                json!({"message":"Acme dynamic command.","source":"shell-analysis"}),
            ),
            (
                "codex",
                json!({"message":"Acme explicit approval.","source":"decisive"}),
            ),
        ] {
            let adapter = crate::agents::find(agent).unwrap();
            let receipt = json!({"decision":"ask","code":"approval-required",
                "disposition":"blocked","mode":"deny-asks","_session_mode":"deny-asks",
                "history":{"request_id":"request-acme"},
                "diagnostics":{"message":"Acme detail.","guidance":[guidance]},
                "session_context":{"offer_hint":true,"session_ref":"acme-session-ref"}});
            let reply = respond(
                root.path(),
                adapter,
                adapter.approval(Event::Before),
                &receipt,
                &json!({"kind":"shell"}),
                "acme-session",
            )
            .unwrap();
            let wire = adapter.reply(Event::Before, &reply);
            let output = &wire["hookSpecificOutput"];
            assert_eq!(output["permissionDecision"], "deny", "{wire}");
            let context = output["additionalContext"].as_str().unwrap();
            assert!(context.starts_with(REFUSED_PREFIX), "{context}");
            assert!(context.contains(REFUSED_ASK), "{context}");
            assert!(
                context.contains(guidance["message"].as_str().unwrap()),
                "{context}"
            );
            for route in ["_approve", "policy_apply", "pack_add", "approval required"] {
                assert!(!context.contains(route), "{route}: {context}");
            }
            // Only the person can change the mode, so no part names a command.
            assert!(!wire.to_string().contains("session mode set"), "{wire}");
        }
    }

    #[test]
    fn an_ask_the_mode_allows_suppresses_diagnostics_and_grant_hints() {
        let root = assert_fs::TempDir::new().unwrap();
        let receipt = json!({"code":"approval-required","decision":"ask",
            "disposition":"allowed","mode":"allow-asks",
            "diagnostics":{"message":"Shield cannot inspect the code the interpreter runs."},
            "session_context":{"offer_hint":true,"session_ref":"acme-session-ref"}});
        let reply = respond(
            root.path(),
            crate::agents::find("codex").unwrap(),
            NativeApproval::Fallback,
            &receipt,
            &json!({"kind":"shell"}),
            "acme-session",
        )
        .unwrap();
        assert!(reply.decision == Decision::Allow);
        assert_eq!(reply.reason, "");
        assert!(reply.agent_context.is_none());
    }
}
