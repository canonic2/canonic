//! Shared bounded hook orchestration; adapters alone interpret and encode vendors.
use super::{AgentAdapter, Decision, Event, Reply, Request, feedback, find};
#[cfg(test)]
use crate::runtime::Project;
use crate::{
    cli::NativeHook,
    enforcement::{nested_project, protocol},
};
use serde_json::{Value, json};
use std::{io::Read, path::Path, process::ExitCode, sync::Arc};

mod approval;
pub(super) mod missing_folder;
pub(super) use approval::OFFER;
#[cfg(test)]
mod tests;

pub(crate) fn run(input: &NativeHook, log: &crate::diagnostics::Log) -> ExitCode {
    let agent = super::canonical_id(&input.agent);
    let Some(adapter) = find(agent) else {
        return ExitCode::from(2);
    };
    let legacy = input.event.is_empty() && adapter.accepts_unpinned_hook_events();
    let pinned = adapter.event(&input.event);
    if pinned.is_none() && !legacy {
        return ExitCode::from(2);
    }
    log.event("hook_start", || json!({"agent":agent}));
    let (bytes, oversized) = read_input(&mut std::io::stdin().lock());
    let read_ok = bytes.is_ok();
    let bytes = bytes.unwrap_or_default();
    log.hook_input(agent, &bytes, read_ok, oversized.is_some());
    // Old launchers did not pin an event. Infer only from a complete, strictly
    // parsed vendor envelope. Unknown, duplicate, truncated and oversized input
    // always uses the authorization denial format, never completion silence.
    let expected = pinned.unwrap_or_else(|| {
        if read_ok && oversized.is_none() {
            legacy_event(adapter, &bytes)
        } else {
            Event::Before
        }
    });
    let value = if !read_ok || oversized.is_some() {
        if read_ok && expected.post() && oversized.as_ref().is_some_and(|o| !o.names_pre) {
            json!({})
        } else {
            adapter.reply(expected, &feedback::deny("protection-input-failure"))
        }
    } else {
        translate_hook(
            &input.project,
            adapter,
            &bytes,
            expected,
            &|name| std::env::var_os(name),
            log,
        )
    };
    log.hook_output(&value);
    println!("{value}");
    ExitCode::SUCCESS
}

fn legacy_event(adapter: &dyn AgentAdapter, bytes: &[u8]) -> Event {
    crate::json::parse(bytes)
        .ok()
        .and_then(|host| adapter.input_event(&host))
        .unwrap_or(Event::Before)
}

const MAX_HOOK_INPUT: usize = 8 * 1024 * 1024;
struct Oversized {
    names_pre: bool,
}

/// Drain overflow with bounded memory, retaining authorization-name evidence
/// even when an event name crosses the retained prefix or a read boundary.
fn read_input(source: &mut impl Read) -> (std::io::Result<Vec<u8>>, Option<Oversized>) {
    let overlap = authorization_event_names()
        .map(<[u8]>::len)
        .max()
        .unwrap_or(1)
        - 1;
    let contains = names_authorization_event;
    let mut bytes = Vec::new();
    if let Err(error) = source
        .take((MAX_HOOK_INPUT + 1) as u64)
        .read_to_end(&mut bytes)
    {
        return (Err(error), None);
    }
    if bytes.len() <= MAX_HOOK_INPUT {
        return (Ok(bytes), None);
    }
    let mut names_pre = contains(&bytes);
    let mut carry = bytes[bytes.len() - overlap..].to_vec();
    let mut chunk = vec![0; 65_536];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                carry.extend_from_slice(&chunk[..n]);
                names_pre |= contains(&carry);
                carry.drain(..carry.len() - overlap);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return (Err(error), None),
        }
    }
    bytes.truncate(MAX_HOOK_INPUT);
    (Ok(bytes), Some(Oversized { names_pre }))
}

/// Every adapter's authorization (non-completion) event name.
fn authorization_event_names() -> impl Iterator<Item = &'static [u8]> {
    super::ADAPTERS
        .iter()
        .flat_map(|a| a.spec().events.iter())
        .filter(|(_, event)| !event.post())
        .map(|(name, _)| name.as_bytes())
}

/// Whether raw input bytes name any authorization event, independent of parsing.
fn names_authorization_event(bytes: &[u8]) -> bool {
    authorization_event_names().any(|name| bytes.windows(name.len()).any(|w| w == name))
}

#[cfg(test)]
fn translate(root: &Path, agent: &str, bytes: &[u8]) -> Value {
    translate_logged(root, agent, bytes, &crate::diagnostics::Log::disabled())
}
#[cfg(test)]
fn translate_logged(
    root: &Path,
    agent: &str,
    bytes: &[u8],
    log: &crate::diagnostics::Log,
) -> Value {
    translate_event(
        root,
        find(agent).expect("test adapter"),
        bytes,
        Event::Before,
        log,
    )
}

#[cfg(test)]
pub(crate) fn translate_event(
    root: &Path,
    adapter: &dyn AgentAdapter,
    bytes: &[u8],
    event: Event,
    log: &crate::diagnostics::Log,
) -> Value {
    translate_hook(root, adapter, bytes, event, &|_| None, log)
}

fn resolve_launch_root(
    root: &Path,
    adapter: &dyn AgentAdapter,
    host: &Value,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<std::path::PathBuf, Reply> {
    let launch = std::path::absolute(root).map_err(|_| feedback::deny("runtime-unavailable"))?;
    let launch = adapter
        .hook_launch_dir(root, launch)
        .map_err(|detail| feedback::failure("protection-failure", Some(detail)))?;
    // Like Git, the folder the host started the session in finds its project,
    // so a moved checkout or a worktree that inherited the hook's absolute
    // `--project` keeps working. The agent cannot change that folder.
    // Cwd supplies context, not policy authority.
    if adapter.spec().id == "codex"
        && crate::layout::is_project(&launch)
        && crate::review::configuration_version(&launch) != Some(1)
    {
        // Newer Bash callbacks put the tool cwd in the envelope. Their cwd
        // supplies request evidence and cannot select another project's policy,
        // including when the launch project's policy cannot be loaded.
        Ok(launch)
    } else {
        Ok(adapter
            .session_dir(host, env)
            .and_then(|session| crate::mcp_io::session_project(&session))
            .unwrap_or(launch))
    }
}

/// `env` reads the hook's environment, which locates the host's session folder.
fn translate_hook(
    root: &Path,
    adapter: &dyn AgentAdapter,
    bytes: &[u8],
    event: Event,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    log: &crate::diagnostics::Log,
) -> Value {
    let host = crate::json::parse(bytes);
    let deny = |code| adapter.reply(event, &feedback::deny(code));
    // A completion has no denial format; invalid completion input stays quiet
    // unless it names an authorization event.
    let Ok(host) = host else {
        return if event.post() && !names_authorization_event(bytes) {
            json!({})
        } else {
            deny("invalid-host-input")
        };
    };
    let launch = match resolve_launch_root(root, adapter, &host, env) {
        Ok(launch) => launch,
        Err(reply) => {
            return if event.post() {
                json!({})
            } else {
                adapter.reply(event, &reply)
            };
        }
    };
    let root = launch.as_path();
    let actual = adapter.input_event_for(&host, event);
    if actual != Some(event) {
        return match actual {
            // The host awaits a reply in the supplied authorization event's format.
            Some(supplied) if !supplied.post() => {
                adapter.reply(supplied, &feedback::deny("invalid-host-event"))
            }
            // Like unparsable input, a completion stays quiet only when its
            // bytes name no authorization event the host could be awaiting.
            _ if event.post() && !names_authorization_event(bytes) => json!({}),
            _ => deny("invalid-host-event"),
        };
    }
    if event == Event::Ended {
        // A turn ending (`Stop`, `Interrupt`) leaves its questions open: the
        // person often answers in the next turn. Only the session ending
        // closes them.
        if host["hook_event_name"] == "SessionEnd"
            && let Some(session) = host["session_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096)
        {
            let _ =
                crate::review::proposal_lifecycle::end_session(root, adapter.spec().id, session);
            crate::review::session_modes::end(adapter.spec().id, session);
        }
        return json!({});
    }
    let Some(mut request) = adapter.request_for_project(&host, event, root) else {
        return if event.post() {
            json!({})
        } else {
            let mut reply = feedback::deny("invalid-host-input");
            if let Some(guidance) = adapter.invalid_input_guidance() {
                reply.agent_context = Some(guidance.into());
            }
            adapter.reply(event, &reply)
        };
    };
    // These calls belong to the host once the adapter validates the envelope.
    // Shield MCP, encoded MCP and explicit permission replies still need state.
    if request.shield_tool.is_none()
        && !request.tool.starts_with("mcp__")
        && !(request.harmless && event == Event::Permission)
        && request
            .operation
            .as_ref()
            .is_none_or(|operation| operation["kind"] == "unsupported")
    {
        log.event(
            "hook_internal_bypass",
            || json!({"tool_name":request.tool,"post":event.post()}),
        );
        return adapter.abstain(event);
    }
    if !request.event.post() {
        request.working_files = Some(crate::location::WorkingFiles {
            shell_folder: crate::location::WorkingFiles::linked_folder(&request.cwd),
            ..adapter.working_files(&host, root)
        });
    }
    let token = (!request.event.post())
        .then(|| env(crate::review::session_modes::TOKEN_ENV))
        .flatten();
    handle(root, adapter, &mut request, token.as_deref(), log).unwrap_or_else(|| {
        if event.post() {
            json!({"systemMessage":"Shield could not record the tool completion in history."})
        } else {
            deny("protection-failure")
        }
    })
}

/// An Allow reply with no added context for the agent.
fn allow(adapter: &dyn AgentAdapter, event: Event, reason: String) -> Value {
    adapter.reply(
        event,
        &Reply {
            decision: Decision::Allow,
            agent_context: None,
            reason,
        },
    )
}

fn handle(
    root: &Path,
    adapter: &dyn AgentAdapter,
    request: &mut Request<'_>,
    token: Option<&std::ffi::OsStr>,
    log: &crate::diagnostics::Log,
) -> Option<Value> {
    log.event("hook_stage", || json!({"stage":"project_open_start"}));
    let (context, disabled) = match crate::review::open_native(root, !request.event.post()) {
        Ok(opened) => opened,
        // A recognized name keeps inspection/recovery reachable, but the alias
        // alone cannot justify granting permission without project authority.
        Err(_) if request.shield_tool.is_some() => return Some(adapter.abstain(request.event)),
        Err(_) if request.event.post() => return None,
        Err(error) => {
            // No verified context is available to write a history entry.
            log.event("hook_history", || json!({"status":"failed"}));
            let refusal = protocol::project_open_failure(error);
            return Some(adapter.reply(
                request.event,
                &feedback::failure(refusal.code, refusal.feedback_detail().as_str()),
            ));
        }
    };
    log.event("hook_stage", || json!({"stage":"project_open_ready"}));
    let reported_cwd = missing_folder::settle(&context.project_root, request);
    // Disabled enforcement applies neither policy nor the session's mode,
    // only the protection floor.
    if let Some(disabled) = disabled {
        return Some(disabled_reply(adapter, request, &disabled));
    }
    if let Some(name) = request.shield_tool {
        let mode_notice = legacy_mode(root, adapter, request, token, None, log);
        let reference = conversation_reference(root, &context, adapter, request, name);
        let notice = match (mode_notice, reference) {
            (Some(notice), Some(reference)) => Some(format!("{notice} {reference}")),
            (notice, reference) => notice.or(reference),
        };
        return Some(shield_tool_reply(
            &context,
            adapter,
            request,
            name,
            notice.as_deref(),
            log,
        ));
    }
    log.event("hook_stage", || json!({"stage":"registration_ready"}));
    if request.operation.is_none() && request.harmless && request.event == Event::Permission {
        return Some(allow(adapter, request.event, String::new()));
    }
    let operation = request.operation.as_ref()?;
    let prepared = if !request.event.post() && operation["kind"] == "mcp" {
        // Without the host's full MCP context, no file can identify the server.
        if !request.context_complete {
            return Some(adapter.abstain(request.event));
        }
        let call = (
            operation["alias"].as_str()?,
            operation["tool"].as_str().unwrap_or_default(),
        );
        match prepare_mcp(root, adapter, request, call, log) {
            Ok(Some(prepared)) => Some(Ok(prepared)),
            Ok(None) => return Some(adapter.abstain(request.event)),
            Err(error) => Some(Err(error)),
        }
    } else {
        (!request.event.post()).then(|| {
            protocol::Prepared::load(root, &|stage| {
                log.event("hook_stage", || json!({"stage":stage}));
            })
        })
    };
    let operations = if operation["kind"] == "batch" {
        operation["operations"].as_array()?.clone()
    } else {
        vec![operation.clone()]
    };
    let unmodeled = operation["unmodeled"] == true;
    let snapshot = prepared.as_ref().and_then(|result| result.as_ref().ok());
    let notice = legacy_mode(root, adapter, request, token, snapshot, log);
    decide_operations(
        adapter,
        SettledRequest {
            request,
            reported_cwd: reported_cwd.as_deref(),
        },
        &context,
        operations,
        prepared,
        log,
        unmodeled,
        notice.as_deref(),
    )
}

/// Shield tools that accept the conversation's `session_ref`.
const SESSION_TOOLS: [&str; 5] = [
    "session_grant_list",
    "session_grant_show",
    "session_grant_propose",
    "session_mode_show",
    "session_mode_set",
];

/// The conversation's reference, reported beside each call that can use it.
/// Most MCP hosts don't identify the conversation to the server, so a call
/// refused for that reason can be repeated with this value.
fn conversation_reference(
    root: &Path,
    context: &crate::review::Context,
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    tool: &str,
) -> Option<String> {
    let usable = SESSION_TOOLS.contains(&tool)
        || tool == "status" && crate::review::uses_explicit_policy(root);
    if request.event.post() || !usable {
        return None;
    }
    let mut bound = context.clone();
    bound.surface = "hook".into();
    bound.agent = Some(adapter.spec().id.into());
    bound.session_id = Some(request.session.into());
    let reference = crate::review::session_grants::capture_reference(&bound).ok()??;
    Some(feedback::conversation_reference(&reference))
}

/// Resolve old modes using the same contract that will decide the request.
fn legacy_mode(
    root: &Path,
    adapter: &dyn AgentAdapter,
    request: &mut Request<'_>,
    token: Option<&std::ffi::OsStr>,
    prepared: Option<&protocol::Prepared>,
    log: &crate::diagnostics::Log,
) -> Option<String> {
    if request.event.post()
        || prepared.map_or_else(
            || crate::review::uses_explicit_policy(root),
            protocol::Prepared::explicit_access,
        )
    {
        return None;
    }
    let effective =
        crate::review::session_modes::resolve(adapter.spec().id, request.session, token);
    log.event(
        "hook_session_mode",
        || json!({"mode":effective.mode.as_str(),"notice":effective.notice.is_some()}),
    );
    request.session_mode = effective.mode;
    effective.notice
}

#[derive(Clone, Copy)]
struct SettledRequest<'a, 'b> {
    request: &'a Request<'b>,
    /// The host-reported working folder before [`missing_folder::settle`]
    /// replaced it, kept for history provenance so completions still join.
    reported_cwd: Option<&'a str>,
}

/// One native batch retains a single exact source authority through every
/// override and the final vendor callback. Individual observations are optional.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one batch decision carries the request, its authority and the session notice together"
)]
fn decide_operations(
    adapter: &dyn AgentAdapter,
    settled: SettledRequest<'_, '_>,
    context: &crate::review::Context,
    operations: Vec<Value>,
    mut prepared: Option<protocol::PreparedResult>,
    log: &crate::diagnostics::Log,
    mut unmodeled: bool,
    notice: Option<&str>,
) -> Option<Value> {
    let request = settled.request;
    let root = Path::new(&context.project_root);
    let local_id = observation_id(request);
    let mut strictest: Option<(Reply, Option<Arc<protocol::PreparedMcp>>)> = None;
    let mut left_to_agent = false;
    let mut approves_prompt = true;
    let mut refusals = Vec::new();
    let mut authorities: Vec<crate::review::runtime::consumer::NativeAuthority> = Vec::new();
    let mut pending = Vec::new();
    // Keep batched decisions on the one-shot path, including mixed outcomes.
    let wait_for_history = operations.len() == 1;
    for (index, operation) in operations.into_iter().enumerate() {
        if request.event.post()
            && !["read-text", "shell", "file", "web", "mcp"]
                .contains(&operation["kind"].as_str().unwrap_or_default())
        {
            unmodeled = true;
            continue;
        }
        let id = if index == 0 {
            local_id.clone()
        } else {
            format!("{local_id}:{index}")
        };
        let Some(NativeDecision {
            reply,
            left_to_agent: left,
            approves_prompt: approves,
            mcp_allow_binding,
            refusal,
            authority,
            pending_history,
        }) = decide(
            adapter,
            settled,
            context,
            &id,
            operation,
            prepared.take(),
            log,
        )
        else {
            drop(authorities);
            record_native_history(
                root,
                pending,
                Some(&"protection-failure".into()),
                wait_for_history,
                log,
            );
            return None;
        };
        pending.extend(pending_history);
        left_to_agent |= left;
        approves_prompt &= approves;
        if let Some(authority) = authority {
            if let Some(current) = authorities.first() {
                if !current.same_source(&authority) {
                    let response = finalize_native(authorities, |_| {
                        adapter.reply(request.event, &feedback::deny("policy-changed"))
                    });
                    drop(authority);
                    record_native_history(
                        root,
                        pending,
                        Some(&"policy-changed".into()),
                        wait_for_history,
                        log,
                    );
                    return Some(response);
                }
                // One exact source guard covers the whole batch. Do not
                // multiply retained head/file ownership per operation.
            } else {
                authorities.push(authority);
            }
        }
        if reply.decision != Decision::Allow {
            refusals.push(refusal);
        }
        if strictest
            .as_ref()
            .is_none_or(|(current, _)| reply.decision > current.decision)
        {
            strictest = Some((reply, mcp_allow_binding));
        }
    }
    let mut blocked = None;
    let response = finalize_native(authorities, |authority| {
        if request.event.post() {
            Some(completion_reply(root, adapter, request, unmodeled))
        } else {
            let (mut reply, mcp_allow_binding) = strictest?;
            #[cfg(test)]
            protocol::reach_native_boundary(protocol::NativeBoundaryPoint::BeforeDisposition);
            if blocks(request.approval, &reply)
                && let Some(allowed) =
                    approval::in_session(root, adapter, request, &refusals, &mut reply, authority)
            {
                reply = allowed;
            }
            if blocks(request.approval, &reply) {
                blocked = Some("native-batch-blocked".into());
            }
            if let Some(notice) = notice {
                reply.agent_context = Some(match reply.agent_context.take() {
                    Some(context) if !context.is_empty() => format!("{notice} {context}"),
                    _ => notice.to_owned(),
                });
            }
            let mut disposition = || {
                if reply.decision == Decision::Allow {
                    // The reply authorizes the whole call.
                    if unmodeled || left_to_agent {
                        return adapter.abstain(request.event);
                    }
                    if authority
                        .is_some_and(crate::review::runtime::consumer::NativeAuthority::is_passive)
                    {
                        if mcp_allow_binding.is_none() && !approves_prompt {
                            return adapter.abstain(request.event);
                        }
                        // Configuration can drift independently of Shield's policy.
                        if let Some(binding) = &mcp_allow_binding
                            && let Err(error) = binding.verify_binding(
                                root,
                                Path::new(request.cwd.as_ref()),
                                adapter.spec().id,
                            )
                        {
                            let refusal = protocol::mcp_binding_failure(&error);
                            let response = adapter.reply(
                                request.event,
                                &feedback::failure(
                                    refusal.code,
                                    refusal.feedback_detail().as_str(),
                                ),
                            );
                            blocked = Some(refusal);
                            return response;
                        }
                    }
                }
                adapter.reply(request.event, &reply)
            };
            Some(match authority {
                Some(authority) => authority.with_current(disposition).unwrap_or_else(|error| {
                    let refusal = protocol::native_authority_failure(error);
                    let response = adapter.reply(
                        request.event,
                        &feedback::failure(refusal.code, refusal.feedback_detail().as_str()),
                    );
                    blocked = Some(refusal);
                    response
                }),
                None => disposition(),
            })
        }
    });
    record_native_history(root, pending, blocked.as_ref(), wait_for_history, log);
    response
}

fn record_native_history(
    root: &Path,
    pending: Vec<protocol::PendingNativeHistory>,
    blocked: Option<&protocol::Refusal>,
    wait_for_history: bool,
    log: &crate::diagnostics::Log,
) {
    for history in pending {
        if let Some(receipt) = history.record(root, blocked, wait_for_history, &|stage| {
            log.event("hook_stage", || json!({"stage":stage}));
        }) {
            log.event("hook_history", || json!({"status":receipt["status"]}));
        }
    }
}

/// Exact source trust stays stable through override consumption and the final
/// vendor-disposition callback, never through external host execution.
pub(crate) fn finalize_native<T>(
    authorities: Vec<crate::review::runtime::consumer::NativeAuthority>,
    disposition: impl FnOnce(Option<&crate::review::runtime::consumer::NativeAuthority>) -> T,
) -> T {
    let response = disposition(authorities.first());
    drop(authorities);
    response
}

fn completion_reply(
    root: &Path,
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    unmodeled: bool,
) -> Value {
    let note = if unmodeled {
        None
    } else {
        request
            .tool_id
            .and_then(|id| feedback::approval_note(root, adapter, request.session, id))
    };
    adapter.completion(request.event_name, note.as_deref())
}

fn disabled_reply(
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    disabled: &crate::review::mode::Disabled,
) -> Value {
    if request.event.post()
        || request.shield_tool.is_some()
        || (request.operation.is_none() && request.harmless)
    {
        return adapter.abstain(request.event);
    }
    let result = request
        .operation
        .as_ref()
        .ok_or("unsupported-operation")
        .and_then(|operation| {
            protocol::disabled_protection(
                Path::new(request.cwd.as_ref()),
                operation,
                disabled,
                request.working_files.as_ref(),
            )
        });
    match result {
        Ok(()) => adapter.abstain(request.event),
        Err("invalid-context") => adapter.reply(
            request.event,
            &unusable_folder(&disabled.root, &request.cwd),
        ),
        Err(code) => adapter.reply(request.event, &feedback::deny(code)),
    }
}

/// Why the reported working folder cannot be used, with the route that works.
fn unusable_folder(root: &Path, cwd: &str) -> Reply {
    if missing_folder::is_gone(cwd) {
        return feedback::missing_folder(root);
    }
    Path::new(cwd)
        .canonicalize()
        .ok()
        .as_deref()
        .and_then(|cwd| nested_project::find(root, cwd))
        .map_or_else(
            || feedback::deny("invalid-context"),
            |nested| feedback::nested_project(root, nested),
        )
}

/// Whether the host stops the request rather than asking the user itself.
fn blocks(approval: protocol::NativeApproval, reply: &Reply) -> bool {
    match reply.decision {
        Decision::Allow => false,
        Decision::Deny => true,
        Decision::Ask => approval == protocol::NativeApproval::Fallback,
    }
}

fn shield_tool_reply(
    context: &crate::review::Context,
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    name: &str,
    notice: Option<&str>,
    log: &crate::diagnostics::Log,
) -> Value {
    log.event(
        "hook_mcp_bypass",
        || json!({"tool_name":request.tool,"post":request.event.post()}),
    );
    if request.event.post() {
        return adapter.completion(request.event_name, None);
    }
    if name == "policy_apply" {
        if request.event == Event::Before {
            match crate::review::mcp::claim_native_web_review(context, adapter.spec().id, request.input, Some(request.session)) {
                Ok(true) => return allow(adapter, request.event, "Shield: this exact saved-site review is already applied.".into()),
                Err(crate::review::Error::WebReviewOffered) => return adapter.reply(request.event, &Reply {
                decision: Decision::Deny,
                reason: "Shield: this saved-site review cannot be opened again.".into(),
                agent_context: Some("Inspect the existing proposal outcome. Do not repeat a save offer for this domain in this session. Requests still follow active policy and may use exact one-time approval.".into()),
                }),
                // Other failures reach the MCP server, which validates again and reports them.
                Ok(false) | Err(_) => {},
            }
        }
        // A tool-permission review needs the host's own prompt at either hook
        // event. Form review remains owned by the MCP server.
        return if adapter.review().confirmation() == super::review::Confirmation::ToolPermission {
            adapter.abstain(request.event)
        } else {
            allow(adapter, request.event, String::new())
        };
    }
    // The session's launch-token notice was recorded as delivered when the
    // token was claimed, so a session whose first call is a Shield tool gets
    // it here or never.
    adapter.reply(
        request.event,
        &Reply {
            decision: Decision::Allow,
            agent_context: notice.map(str::to_owned),
            reason: adapter.allow_reason(super::AllowNotice::ShieldTool).into(),
        },
    )
}

fn prepare_mcp(
    root: &Path,
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    (alias, tool): (&str, &str),
    log: &crate::diagnostics::Log,
) -> Result<Option<protocol::Prepared>, protocol::PreparationError> {
    use protocol::PreparationError::Refused;
    let mut prepared = protocol::Prepared::load(root, &|stage| {
        log.event("hook_stage", || json!({"stage":stage}));
    })?;
    prepared
        .apply_native_session(adapter.spec().id, request.session)
        .map_err(|error| Refused(protocol::session_preparation_failure(error)))?;
    match prepared.prepare_mcp(
        root,
        Path::new(request.cwd.as_ref()),
        adapter.spec().id,
        alias,
        tool,
    ) {
        Ok(true) => Ok(Some(prepared)),
        Ok(false) => {
            log.event(
                "hook_mcp_external",
                || json!({"alias":alias,"reason":"no matching MCP policy, Hub tool decision or project rule"}),
            );
            Ok(None)
        }
        Err(error) => Err(Refused(protocol::mcp_binding_failure(&error))),
    }
}

fn observation_id(request: &Request<'_>) -> String {
    // Bound the derived delivery ID before adding batch and event suffixes.
    // Provenance retains the original ID for exact completion correlation.
    if request.event.post()
        && let Some(id) = request.tool_id
    {
        return format!("completion-{}", crate::policy::fingerprint(id.as_bytes()));
    }
    invocation_id()
}

fn invocation_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "hook-{}-{time}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

struct NativeDecision {
    reply: Reply,
    /// No rule decided the request, so the host's own permissions do.
    left_to_agent: bool,
    /// The gate found that the policy Allow may answer the host's prompt.
    approves_prompt: bool,
    mcp_allow_binding: Option<Arc<protocol::PreparedMcp>>,
    refusal: Value,
    authority: Option<crate::review::runtime::consumer::NativeAuthority>,
    pending_history: Option<protocol::PendingNativeHistory>,
}

impl NativeDecision {
    /// A reply no policy evaluation stands behind: a completion or a failure.
    fn without_policy(
        reply: Reply,
        authority: Option<crate::review::runtime::consumer::NativeAuthority>,
        pending_history: Option<protocol::PendingNativeHistory>,
    ) -> Self {
        Self {
            reply,
            left_to_agent: false,
            approves_prompt: false,
            mcp_allow_binding: None,
            refusal: Value::Null,
            authority,
            pending_history,
        }
    }
}

/// Whether the policy Allow of a bound MCP call answers the host's prompt: in
/// Codex permission requests, in agents that approve policy Allows, and in any
/// agent for a tool that one of the project's own rules or the Hub definition
/// of its server allows.
fn answers_mcp_prompt(
    adapter: &dyn AgentAdapter,
    request: &Request<'_>,
    approves_prompt: bool,
    receipt: &Value,
) -> bool {
    if adapter.approves_policy_allow() {
        return approves_prompt;
    }
    request.event == Event::Permission && adapter.spec().id == "codex"
        || receipt["_answers_prompt"] == true
}

fn decide(
    adapter: &dyn AgentAdapter,
    settled: SettledRequest<'_, '_>,
    context: &crate::review::Context,
    id: &str,
    mut operation: Value,
    prepared: Option<protocol::PreparedResult>,
    log: &crate::diagnostics::Log,
) -> Option<NativeDecision> {
    let request = settled.request;
    let root = Path::new(&context.project_root);
    let decided = operation.clone();
    if request.event.post() {
        operation = json!({"kind":"completion","delivery_id":format!("{id}-{}",request.event_name),"request_id":null,
            "status":if request.event==Event::Failed {"failed"} else {"completed"},"operation":operation});
    }
    let normalized = json!({"protocol_version":1,"request_id":id,"expected_project_id":context.project_id,"cwd":request.cwd,"operation":operation,
        "host":{"agent":adapter.spec().id,"session_id":request.session,"tool_use_id":request.tool_id,"event":request.event_name,"consumer_id":null},"approval_request_id":null});
    let native = protocol::NativeContext {
        integration: adapter.spec().id,
        event: request.event,
        approval: request.approval,
        session_mode: request.session_mode,
        context_complete: request.context_complete,
        working_files: request.working_files.as_ref(),
    };
    let mcp = prepared
        .as_ref()
        .and_then(|prepared| prepared.as_ref().ok())
        .and_then(protocol::Prepared::explicit_mcp_binding);
    let protocol::NativeOutcome {
        receipt,
        code: exit,
        authority,
        pending_history,
    } = protocol::evaluate_native_guarded(
        root,
        &serde_json::to_vec(&normalized).ok()?,
        request.input,
        native,
        prepared,
        settled.reported_cwd,
        &|stage| log.event("hook_stage", || json!({"stage":stage})),
    );
    log.event("hook_evaluation", || json!({"exit":exit,"decision":receipt["decision"],"disposition":receipt["disposition"],"code":receipt["code"],"mode":receipt["mode"],"policy_revision":receipt["identity"]["policy_revision"],"history_status":receipt["history"]["status"]}));
    if request.event.post() {
        return (exit == 0 && receipt["history"]["status"] != "failed").then(|| {
            let reply = Reply {
                decision: Decision::Allow,
                reason: String::new(),
                agent_context: None,
            };
            NativeDecision::without_policy(reply, authority, pending_history)
        });
    }
    if exit != 0 {
        let code = receipt["code"].as_str().unwrap_or("protection-failure");
        let detail = receipt["diagnostics"]["message"].as_str();
        let reply = match code {
            "invalid-context" => unusable_folder(root, &request.cwd),
            "policy-files-invalid" if decided["kind"] == "mcp" => {
                feedback::invalid_policy_mcp(detail.unwrap_or_default())
            }
            "policy-files-invalid" => {
                feedback::invalid_policy_files(adapter, detail.unwrap_or_default())
            }
            "policy-changed" | "runtime-busy" | "compiled-cache-unavailable" => {
                feedback::deny(code)
            }
            _ => feedback::failure(code, detail),
        };
        return Some(NativeDecision::without_policy(
            reply,
            authority,
            pending_history,
        ));
    }
    let refusal = approval::refusal(&receipt);
    // The gate returns an ordinary Claude Code auto-mode Ask to the host when
    // the project has not opted into Shield review; Shield's own protections
    // never carry this mark, so they keep Shield review.
    let approval = if receipt["_host_asks"] == true {
        protocol::NativeApproval::Prompt
    } else {
        request.approval
    };
    let mut reply =
        feedback::respond(root, adapter, approval, &receipt, &decided, request.session)?;
    if request.tool == "apply_patch" {
        feedback::name_patch_target(root, &decided, &receipt, &mut reply);
    }
    // An unmatched tool can produce an Allow reply that defers to host policy.
    // Only a policy Allow for a bound MCP call can answer the Codex prompt.
    let allowed = receipt["code"] == "policy-allow" && reply.decision == Decision::Allow;
    let approves_prompt = allowed && receipt["_approves_host_prompt"] == true;
    let mcp_allow_binding =
        mcp.filter(|_| allowed && answers_mcp_prompt(adapter, request, approves_prompt, &receipt));
    Some(NativeDecision {
        reply,
        left_to_agent: receipt["code"] == "host-policy",
        approves_prompt,
        mcp_allow_binding,
        refusal,
        authority,
        pending_history,
    })
}
