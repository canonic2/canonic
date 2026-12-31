//! Human refusal summaries; actionable diagnostics stay in the agent channel.
use super::{Reply, Value};

pub(super) fn denial(mut reply: Reply, receipt: &Value) -> Reply {
    let code = display_code(receipt["code"].as_str().unwrap_or_default());
    let diagnostics = &receipt["diagnostics"];
    let explanation = match code {
        _ if receipt["policy_unavailable"] == true && receipt["fixed_protection"] == false => {
            let detail = diagnostics["message"].as_str().and_then(plain_text);
            let cause = detail.map_or_else(String::new, |text| format!(" {}.", text.trim_end_matches('.')));
            format!("The policy files in .shield/ are invalid.{cause} Only an exact one-time review can authorize this request until they are repaired.")
        }
        "unsupported-shell" => "The selected shell uses a dialect Shield cannot inspect (unsupported-shell).".into(),
        _ if code == "request-rewrite" || crate::agent_message::rewrite_detail(diagnostics).is_some() =>
            crate::agent_message::cwd_failure(diagnostics)
                .unwrap_or_else(|| "The command cannot run in this form.".into()),
        "agent-review-deny" => agent_review_denial(receipt),
        "policy-deny" => {
            if let Some(detail) = crate::agent_message::location_failure(diagnostics) {
                detail
            } else if let Some(path) = receipt["outside_path"]["path"].as_str() {
                format!("`{path}` is outside the approved folders. Additional folder access requires your approval.")
            } else if let Some(detail) = crate::agent_message::resource_failure(diagnostics)
                .or_else(|| crate::agent_message::cwd_failure(diagnostics))
            {
                detail
            } else if let Some(check) = crate::agent_message::unverified(diagnostics) {
                let command = crate::agent_message::checked_command(diagnostics, check)
                    .map_or_else(String::new, |command| format!(" for {command}"));
                format!("A required check could not be completed{command}. This is a verification failure, not evidence that additional permission would resolve it.")
            } else if crate::agent_message::applied_checks(diagnostics).any(|check| check["status"] != "met") {
                format!("{} The request did not meet the required checks.", crate::agent_message::failure(diagnostics).unwrap_or_default())
            } else {
                crate::agent_message::denial_detail(diagnostics).unwrap_or_else(|| "The active policy does not allow this request. The matching rule is available through rule_list.".into())
            }
        }
        "approval-required" if receipt["_session_mode"] == "deny-asks" => {
            let location = crate::agent_message::location_failure(diagnostics);
            let detail = location.as_deref().or_else(|| super::ask_reason(receipt).and_then(plain_text));
            let cause = detail.map_or_else(String::new, |text| format!(" {}.", text.trim_end_matches('.')));
            format!("Policy asks about this request, and this session's deny-asks mode refuses Asks instead of prompting.{cause}")
        }
        "approval-required" if receipt["agent_review"].is_object() => {
            let detail = receipt["agent_review"]["reason"]
                .as_str()
                .and_then(plain_text)
                .unwrap_or("agent pre-evaluation requested human approval");
            format!("This command requires approval: {detail}")
        }
        "approval-required" => "This request requires approval. A reusable site allowance is available for separate review.".into(),
        "git-stash-paths-unverified" => "Git reads the stash path list when it runs. Shield could not verify a narrower scope than the whole worktree.".into(),
        "git-stash-index-unverified" => "Git records the full index in a stash. Shield could not verify that protected index entries are unchanged.".into(),
        "project-read-denied" => excluded("deny_read", "reading", receipt),
        "project-write-denied" => excluded("deny_write", "changes to", receipt),
        "cwd-unresolved" => "A redirect uses a relative path after a `cd` or other command left the working folder unknown.".into(),
        "codex-prefix-project-policy-required" => "A Codex prefix rule covers this request, and the saved project policy refuses it.".into(),
        "protected-access" if receipt["protected_path"].as_str().is_none() => "This request reaches protected files or directories.".into(),
        "protected-access" => {
            let path = receipt["protected_path"]
                .as_str()
                .unwrap_or("this path");
            let why = match receipt["protected_group"].as_str() {
                Some("state" | "folder" | "ignore") => "it protects Shield's review history and cache",
                Some("policy") => "it protects the active policy",
                Some("working-root") => "it is the root of an approved working folder",
                _ => "it is in the agent's own configuration folder, outside the approved folders",
            };
            format!("Access to `{path}` is restricted because {why}.")
        }
        "sensitive-read" if receipt["_session_mode"] == "deny-asks" => "These settings may contain credentials, and this session's deny-asks mode refuses Asks instead of prompting.".into(),
        "policy-file-unknown" if receipt["_session_mode"] == "deny-asks" => "This Git command can change Shield's policy files or private state, or Shield cannot tell whether it would, and this session's deny-asks mode refuses Asks instead of prompting.".into(),
        "unsupported-operation" if receipt["_session_mode"] == "deny-asks" => "This tool or request form is not supported, and this session's deny-asks mode refuses Asks instead of prompting.".into(),
        "sensitive-read" => "These settings may contain credentials. This host cannot request permission to read them here.".into(),
        "policy-file-unknown" => "This Git command can change Shield's policy files or private state, or Shield cannot tell whether it would, and this host cannot ask you here.".into(),
        "unsupported-operation" => "This tool or request form is not supported.".into(),
        "hub-shield-confirmation" | "operator-cli" if code == "hub-shield-confirmation" || receipt["operator_route"] == "hub-shield-confirmation" => "Run this Hub launch in your own terminal to confirm the Shield mode.".into(),
        "operator-cli" if receipt["operator_route"] == "registration" => "Registration changes use Shield's reviewed MCP setup, or Hub's publication review for Hub-managed hooks. The command was not executed.".into(),
        "operator-cli" => "Changes to Shield's settings use its reviewed MCP tools. This command was not executed; the agent has the corresponding recovery routes.".into(),
        "invalid-host-input" | "invalid-host-event" | "invalid-input" => "The tool input is invalid; no request was authorized.".into(),
        "invalid-context" => "The working directory is unavailable or outside this project's permitted context. External folder access requires your approval.".into(),
        "runtime-busy" => "Shield state was briefly locked by another update (runtime-busy). Retrying the request can succeed.".into(),
        "runtime-unavailable" => "Shield could not load the project's runtime state (runtime-unavailable). The agent can diagnose it with Shield doctor.".into(),
        "policy-changed" => "The policy changed or a rule expired during the check (policy-changed). The agent can retry the same request.".into(),
        "handoff-failed" => "The project's current authorization could not be verified (handoff-failed). The agent can diagnose it with Shield doctor.".into(),
        "project-changed" => "The project's current authorization could not be verified (project-changed). Check Shield's project status before retrying.".into(),
        "compiled-cache-unavailable" => "The policy cache is unavailable (compiled-cache-unavailable). The agent can rebuild it, or ask you to approve a new cache location in this session.".into(),
        "protection-failure" => "Project protection could not be verified (protection-failure). The agent can inspect it and request a repair in this session.".into(),
        _ => format!("Authorization could not be verified ({code}). The agent can diagnose it with Shield doctor."),
    };
    let context = reply.agent_context.take();
    reply.agent_context = Some(context.map_or_else(
        || reply.reason.clone(),
        |context| format!("{} {context}", reply.reason),
    ));
    reply.reason = format!("{} {explanation}", outcome(receipt));
    reply
}

fn agent_review_denial(receipt: &Value) -> String {
    let agent = receipt["agent_review"]["agent"]
        .as_str()
        .and_then(plain_text)
        .unwrap_or("reviewer");
    let detail = receipt["agent_review"]["reason"]
        .as_str()
        .and_then(plain_text)
        .unwrap_or("the script was flagged as malicious");
    format!("Agent pre-evaluation ({agent}) denied this command: {detail}")
}

/// One of the project's own access lists refused the request, as configured:
/// name the list, what it covers and where a person changes it.
fn excluded(list: &str, effect: &str, receipt: &Value) -> String {
    use crate::agent_message::{LOCATION_PATH_BYTES, display_location_path};
    let shown = |path: &Value| {
        let path = display_location_path(path.as_str()?, LOCATION_PATH_BYTES)?;
        Some(format!("`{path}`"))
    };
    let evidence = &receipt["path_exclusion"]["evidence"];
    let cause = if let Some(target) = shown(&evidence["target"]) {
        let entry =
            shown(&evidence["entry"]).map_or_else(String::new, |entry| format!(" (entry {entry})"));
        format!("The project's `{list}` list blocks {effect} {target}{entry}.")
    } else if evidence.is_null()
        && let Some(path) = shown(&receipt["protected_path"])
    {
        // The native read check also refuses a command whose reads it can't
        // determine, naming one listed path the command could reach.
        format!("This request may reach {path}, which the project's `{list}` list blocks.")
    } else {
        format!("The project's `{list}` list blocks this request.")
    };
    format!(
        "{cause} To change the list, edit `access_paths.{list}` in the project's Shield `config.yml` or `config.local.yml`."
    )
}

/// A policy Deny reads "denied" in both channels: a rule decided it, and the
/// hook may offer the person a one-time override. A request Shield could not
/// check in its submitted form reads "rewrite needed", since a revised one can
/// pass. Every other refusal, which no policy rule decided, reads "refused".
fn outcome(receipt: &Value) -> &'static str {
    let code = &receipt["code"];
    if receipt["policy_unavailable"] == true && receipt["fixed_protection"] == false {
        "Shield: refused."
    } else if code == "request-rewrite"
        || code == "policy-deny"
            && crate::agent_message::rewrite_detail(&receipt["diagnostics"]).is_some()
    {
        "Shield: rewrite needed."
    } else if code == "policy-deny" || code == "agent-review-deny" {
        "Shield: denied."
    } else {
        "Shield: refused."
    }
}

/// `text` when it is nonempty, bounded plain text fit to show.
pub(super) fn plain_text(text: &str) -> Option<&str> {
    (!text.is_empty()
        && text.len() <= crate::agent_message::MAX_MESSAGE
        && !text.chars().any(crate::agent_message::disguises_text))
    .then_some(text)
}

/// Keep the human-facing refusal code bounded and safe to display.
pub(super) fn display_code(code: &str) -> &str {
    if !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        code
    } else {
        "protection-failure"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Decision, Event};
    use serde_json::json;

    #[test]
    fn denial_channels_keep_proposal_payloads_out_of_user_messages() {
        let receipt =
            json!({"code":"policy-deny", "outside_path":{"path":"/srv/acme/tasks/job.output"}});
        let instructions = "Call policy_propose with change {\"kind\":\"access_path_add\",\"path\":\"/srv/acme/tasks\"} and source_entry_id request-acme; submit apply_arguments to policy_apply.";
        for agent in ["claude", "codex"] {
            let reply = denial(
                Reply {
                    decision: Decision::Deny,
                    reason: instructions.into(),
                    agent_context: None,
                },
                &receipt,
            );
            let wire = crate::agents::find(agent)
                .unwrap()
                .reply(Event::Before, &reply);
            let user = wire["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            assert!(user.starts_with("Shield: denied."));
            assert!(user.contains("/srv/acme/tasks/job.output"));
            for private in [
                "{",
                "source_entry_id",
                "policy_propose",
                "policy_apply",
                "apply_arguments",
                "request-acme",
            ] {
                assert!(!user.contains(private), "{user}");
            }
            assert_eq!(
                wire["hookSpecificOutput"]["additionalContext"],
                instructions
            );
        }
    }

    #[test]
    fn native_failure_messages_keep_diagnostics_in_agent_context() {
        for code in [
            "policy-deny",
            "unsupported-operation",
            "operator-cli",
            "protected-access",
            "cwd-unresolved",
            "sensitive-read",
            "policy-file-unknown",
            "invalid-input",
            "handoff-failed",
            "compiled-cache-unavailable",
            "runtime-busy",
            "invalid-context",
            "protection-failure",
        ] {
            let reply = super::super::deny(code);
            let outcome = if code == "policy-deny" {
                "Shield: denied."
            } else {
                "Shield: refused."
            };
            assert!(reply.reason.starts_with(outcome), "{}", reply.reason);
            assert!(!reply.reason.contains("policy_propose"));
            assert!(!reply.reason.contains("policy_apply"));
            assert!(!reply.reason.contains("{\""));
            assert!(reply.agent_context.is_some());
        }
    }

    #[test]
    fn a_request_shield_could_not_check_reads_as_a_rewrite() {
        for code in ["policy-deny", "request-rewrite"] {
            let receipt = json!({"code":code,"diagnostics":{
                "message":"Quote the glob.","guidance":[{"source":"shield","message":"Quote the glob."}]}});
            let reply = denial(super::super::raw_deny(code), &receipt);
            assert!(matches!(reply.decision, Decision::Deny));
            assert!(
                reply.reason.starts_with("Shield: rewrite needed."),
                "{}",
                reply.reason
            );
            assert!(
                reply.reason.contains("cannot run in this form"),
                "{}",
                reply.reason
            );
        }
    }

    #[test]
    fn unresolved_directory_refusals_name_the_cause_and_rewrite() {
        let reply = super::super::deny("cwd-unresolved");
        assert!(reply.reason.contains("`cd`"), "{}", reply.reason);
        assert!(!reply.reason.contains("private state"), "{}", reply.reason);
        let context = reply.agent_context.unwrap();
        for recovery in ["cwd-unresolved", "earlier command", "absolute literal path"] {
            assert!(context.contains(recovery), "{context}");
        }
    }

    #[test]
    fn native_authorization_failures_name_the_code_and_recovery() {
        for (code, user_action, agent_action) in [
            ("runtime-busy", "Retrying", "retry the request"),
            ("runtime-unavailable", "Shield doctor", "doctor MCP tool"),
            ("compiled-cache-unavailable", "rebuild", "doctor tool"),
            (
                "policy-changed",
                "retry the same request",
                "Retry the identical request",
            ),
            ("handoff-failed", "Shield doctor", "doctor MCP tool"),
            ("project-changed", "project status", "status tool"),
            ("protection-failure", "inspect", "doctor or status MCP tool"),
            (
                "unclassified-failure",
                "Shield doctor",
                "doctor or status MCP tool",
            ),
        ] {
            let reply = super::super::deny(code);
            for agent in ["claude", "codex"] {
                let wire = crate::agents::find(agent)
                    .unwrap()
                    .reply(Event::Before, &reply);
                let output = &wire["hookSpecificOutput"];
                assert_eq!(output["permissionDecision"], "deny", "{wire}");
                let user = output["permissionDecisionReason"].as_str().unwrap();
                assert!(user.contains(code) && user.contains(user_action), "{user}");
                let context = output["additionalContext"].as_str().unwrap();
                assert!(
                    context.contains(code) && context.contains(agent_action),
                    "{context}"
                );
                assert!(!context.contains("request_approve"), "{context}");
            }
        }
    }

    #[test]
    fn exclusion_refusals_name_the_list_and_only_paths_fit_to_show() {
        let shown = |code: &str, fields: Value| {
            let mut receipt = fields;
            receipt["code"] = json!(code);
            let user = denial(super::super::raw_deny(code), &receipt).reason;
            assert!(!user.contains("could not be verified"), "{user}");
            assert!(!user.contains("doctor"), "{user}");
            user
        };
        assert_eq!(
            shown(
                "project-write-denied",
                json!({"path_exclusion":{"evidence":{"entry":"shared/","target":"/srv/acme/shared/a.txt"}},
                    "protected_path":"/srv/acme/other.txt"})
            ),
            "Shield: refused. The project's `deny_write` list blocks changes to `/srv/acme/shared/a.txt` (entry `shared/`). To change the list, edit `access_paths.deny_write` in the project's Shield `config.yml` or `config.local.yml`."
        );
        // The native read check records only a path the request could reach.
        let read = shown("project-read-denied", json!({"protected_path":".env"}));
        assert!(
            read.contains(
                "This request may reach `.env`, which the project's `deny_read` list blocks."
            ),
            "{read}"
        );
        for fields in [
            json!({}),
            // Another path is never named in place of one unfit to show.
            json!({"path_exclusion":{"evidence":{"target":"/srv/acme/a`b\n"}},
                "protected_path":"/srv/acme/other.txt"}),
        ] {
            let unnamed = shown("project-write-denied", fields);
            assert!(
                unnamed.contains("The project's `deny_write` list blocks this request."),
                "{unnamed}"
            );
        }
    }

    #[test]
    fn undecided_requests_name_the_failing_stage_and_cause_in_both_channels() {
        let full = std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "/srv/acme/.shield/state: No space left on device",
        );
        let detail = crate::failure_cause::Cause::new(
            crate::failure_cause::Stage::NativeSettings,
            Some(&full),
        )
        .message();
        for code in [
            "handoff-failed",
            "runtime-unavailable",
            "protection-failure",
        ] {
            let reply = super::super::failure(code, Some(&detail));
            for agent in ["claude", "codex"] {
                let wire = crate::agents::find(agent)
                    .unwrap()
                    .reply(Event::Before, &reply);
                let output = &wire["hookSpecificOutput"];
                assert_eq!(output["permissionDecision"], "deny", "{wire}");
                for text in [
                    output["permissionDecisionReason"].as_str().unwrap(),
                    output["additionalContext"].as_str().unwrap(),
                ] {
                    assert!(text.contains("read its agent mode settings"), "{text}");
                    assert!(text.contains("the disk is full"), "{text}");
                    assert!(text.contains("Free disk space"), "{text}");
                    assert!(text.contains(code), "{text}");
                    assert!(!text.contains("/srv/acme"), "{text}");
                    assert!(!text.contains("status"), "{text}");
                }
                // The diagnostic grants no authority to alter protected state.
                let context = output["additionalContext"].as_str().unwrap();
                assert!(
                    context.contains("Authorization could not be verified"),
                    "{context}"
                );
                assert!(
                    context.contains("do not change the .shield folder"),
                    "{context}"
                );
            }
        }
        // Without a usable detail the code's own recovery route applies.
        for detail in [None, Some(""), Some("line\nbreak")] {
            assert_eq!(
                super::super::failure("handoff-failed", detail).reason,
                super::super::deny("handoff-failed").reason
            );
        }
    }

    #[test]
    fn unavailable_evidence_names_verification_instead_of_missing_permission() {
        let receipt = json!({"code":"policy-deny","diagnostics":{
            "message":"Use approved folders.",
            "requirement_checks":[{"code":"evidence_unavailable","status":"unknown"}]
        }});
        let reply = denial(super::super::raw_deny("policy-deny"), &receipt);
        assert!(reply.reason.contains("check could not be completed"));
        assert!(!reply.reason.contains("outside the approved folders"));
        assert!(!reply.reason.contains("revise the request"));
    }

    #[test]
    fn transient_locks_retry_and_unusable_working_directories_name_the_folder() {
        let busy = super::super::deny("runtime-busy");
        let context = busy.agent_context.unwrap();
        assert!(context.contains("retry the request"), "{context}");
        assert!(!context.contains("doctor") && !busy.reason.contains("doctor"));
        let cwd = super::super::deny("invalid-context");
        let context = cwd.agent_context.unwrap();
        assert!(context.contains("working directory"), "{context}");
        assert!(!context.contains("tool input") && !cwd.reason.contains("tool input"));
    }

    #[test]
    fn claude_feedback_omits_empty_context_and_keeps_meaningful_guidance() {
        let adapter = crate::agents::find("claude").unwrap();
        for decision in [Decision::Allow, Decision::Ask, Decision::Deny] {
            for context in [None, Some(""), Some(" \n ")] {
                let wire = adapter.reply(
                    Event::Before,
                    &Reply {
                        decision,
                        reason: String::new(),
                        agent_context: context.map(str::to_owned),
                    },
                );
                assert!(
                    wire["hookSpecificOutput"]
                        .get("additionalContext")
                        .is_none()
                );
            }
        }
        let wire = adapter.reply(
            Event::Before,
            &Reply {
                decision: Decision::Allow,
                reason: String::new(),
                agent_context: Some("Inspect the script before proposing a rule.".into()),
            },
        );
        assert_eq!(
            wire["hookSpecificOutput"]["additionalContext"],
            "Inspect the script before proposing a rule."
        );
    }

    #[test]
    fn allowed_claude_feedback_keeps_automatic_proposal_guidance_in_context() {
        let instructions = "The allow-asks mode allows this request. Propose {\"kind\":\"pack_add\"} with source_entry_id request-acme.";
        let reply = Reply {
            decision: Decision::Allow,
            reason: instructions.into(),
            agent_context: None,
        };
        let wire = crate::agents::find("claude")
            .unwrap()
            .reply(Event::Before, &reply);
        assert_eq!(wire["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(
            wire["hookSpecificOutput"]["permissionDecisionReason"],
            "Shield: allowed."
        );
        assert_eq!(
            wire["hookSpecificOutput"]["additionalContext"],
            instructions
        );
    }
}
