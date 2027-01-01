//! Complete bounded human reviews and read-only session-grant inspection.
use super::{Context, Error, MAX_FORM, Record, State, Value, json, store};

pub(super) fn apply_fields(args: &Value) -> Result<(&str, &str), Error> {
    if args.as_object().is_none_or(|o| o.len() != 2) {
        return Err(Error::Invalid(
            "copy session grant apply_arguments unchanged",
        ));
    }
    Ok((
        args["proposal_id"]
            .as_str()
            .ok_or(Error::Invalid("proposal_id required"))?,
        args["candidate_digest"]
            .as_str()
            .ok_or(Error::Invalid("candidate_digest required"))?,
    ))
}

fn timestamp(ms: u64) -> String {
    crate::evidence::format_utc(ms / 1000)
}

pub(super) fn public(row: &Record, state: &State, now: u64) -> Value {
    public_with(row, state, &super::Authority::capture(state), now)
}

/// As [`public`], for a caller that already holds the authority. A row that
/// isn't stored yet needs this: capturing one from the state finds no open
/// batch to bind.
pub(super) fn public_with(
    row: &Record,
    state: &State,
    authority: &super::Authority,
    now: u64,
) -> Value {
    let status = row.effective_with(authority, now);
    let grant = row.grant.as_ref();
    let limited = row
        .scope_checks
        .iter()
        .any(|check| check["status"] != "clear_at_preparation");
    let ask_only = row.overrides.as_array().is_none_or(Vec::is_empty);
    let coverage = if row.policy.is_some() {
        "session_policy"
    } else if ask_only {
        "ask_only"
    } else {
        "named_deny_overrides"
    };
    let next_action = match status {
        "pending" if row.policy.is_some() => {
            "Pass apply_arguments unchanged to session_grant_approve for the user's review of the temporary policy batch."
        }
        "active" if row.policy.is_some() => {
            "The temporary policy applies to supported native requests in this conversation."
        }
        "pending" if limited => {
            "Inspect scope_checks and review before session_grant_approve: some exact Git alternatives have protected-file or context limitations that this grant cannot override."
        }
        "pending" if ask_only => {
            "This proposal covers Ask only. If that covers the intended batch, pass apply_arguments unchanged to session_grant_approve for the user's review. For Deny, follow the refusal's recovery guidance."
        }
        "pending" => {
            "This proposal explicitly overrides the named Deny rules within its scope. Pass apply_arguments unchanged to session_grant_approve for the user's review."
        }
        "active" => "Use covered native commands; project policy is unchanged.",
        "declined" if row.policy.is_some() => {
            "The person declined this batch. Keep the underlying policy and do not repeat the offer."
        }
        "declined" => {
            "Do not offer this scope again automatically. Only if the person explicitly asks to reconsider, call session_grant_reconsider with this proposal_id, candidate_digest and a fresh idempotency_key; then obtain fresh human confirmation."
        }
        "unavailable" => {
            "Shield could not read the policy files for this view. session_grant_approve rechecks them before asking; pass apply_arguments unchanged if the grant is still needed."
        }
        "withdrawn" => {
            "This proposal was withdrawn without a decision and issued nothing. If the grant is still needed, call session_grant_propose for a fresh proposal."
        }
        "stale" if row.policy.is_some() => {
            "The policy, the agent's registration or the installed Shield version changed after this batch was prepared, so hooks don't apply it. If the access is still needed, call session_grant_propose for a fresh review."
        }
        _ => {
            "This authorization is unavailable. Inspect current policy and obtain fresh confirmation only if still needed."
        }
    };
    json!({"proposal_id":row.id,"reconsiders_proposal_id":row.reconsiders,"reconsiders_candidate_digest":row.reconsiders_digest,"grant_id":grant.map(|g|&g.id),"session_ref":row.session.reference,
        "target":{"project":state.project_root,"agent":row.session.agent,"session_id":row.session.session_id},
        "candidate_digest":row.digest,"scope":row.scope,"scope_checks":row.scope_checks,"override_denies":row.overrides,"coverage":coverage,"duration_seconds":row.duration,
        "policy_changes":row.policy.as_ref().map(|policy|&policy.changes),
        "replaces_grant_id":row.policy.as_ref().and_then(super::policy::Candidate::replaces_grant_id),
        "provenance":row.provenance,"created_at_ms":row.created,
        "proposal_status":if grant.is_some(){"issued"}else{status},"grant_status":grant.map(|_|status),
        "issued_at_ms":grant.map(|g|g.issued),"expires_at_ms":grant.map(|g|g.expires),
        "created_at":timestamp(row.created),
        "issued_at":grant.map(|g|timestamp(g.issued)),"expires_at":grant.map(|g|timestamp(g.expires)),
        "proposal_terminal_at":grant.map(|g|g.issued).or(row.terminal).map(timestamp),
        "proposal_terminal_reason":if grant.is_some(){Some("issued")}else{row.terminal_reason.as_deref()},
        "grant_terminal_at":grant.and(row.terminal).map(timestamp),"grant_terminal_reason":grant.and(row.terminal_reason.as_deref()),
        "terminal_at_ms":row.terminal,"receipt":grant.map(|g|json!({"approval_id":g.approval,"mechanism":g.mechanism,"candidate_digest":row.digest})),
        "session_binding":"host-reported","mcp_session_association":if row.provenance["session_id"].is_null(){"unavailable"}else{"host-reported"},
        "review":message(row,&state.project_root,now).ok(),
        "apply_arguments":{"proposal_id":row.id,"candidate_digest":row.digest},
        "next_action":next_action})
}

/// The command with which the user reviews and approves a pending proposal
/// outside the agent's session.
pub(crate) fn terminal_approval(proposal_id: &str) -> String {
    format!("shield session grant approve {proposal_id}")
}

/// Adds the terminal route to an open proposal's next step for an MCP host
/// that can't show its form: `session_grant_approve` would only refuse there.
/// A proposal of another contract, or one the installed Shield would not
/// apply, has nothing to approve.
pub(crate) fn for_host(context: &Context, mut value: Value) -> Value {
    if matches!(
        value["proposal_status"].as_str(),
        Some("pending" | "unavailable")
    ) && value["apply_arguments"].is_object()
        && value["newer_shield"].is_null()
        && crate::agents::review::forms_unavailable(context)
        && let (Some(id), Some(next)) =
            (value["proposal_id"].as_str(), value["next_action"].as_str())
    {
        value["next_action"] = json!(format!(
            "{next} This host cannot show that form: instead of calling session_grant_approve, ask the user to run `{}` in a terminal in this project.",
            terminal_approval(id)
        ));
    }
    value
}

pub(super) fn message(row: &Record, project_root: &str, now: u64) -> Result<String, Error> {
    if let Some(policy) = &row.policy {
        return super::policy::message(row, policy, project_root);
    }
    let mut lines=vec!["Allow repeated operations for one conversation?".into(),
        format!("Project: {}",quote(project_root)),
        format!("Agent: {}; recorded conversation: {}",quote(&row.session.agent),quote(&row.session.session_id)),
        "MCP conversation association may be unavailable. This approval targets the recorded conversation shown above.".into(),
        format!("Duration: {} seconds from acceptance; proposed expiry: {}.",row.duration,timestamp(now.saturating_add(row.duration*1000))),
        "Unlimited matching uses until expiry, revoke or a policy/protection/integration change. Resume of this same conversation can reuse it.".into(),
        "Project policy stays unchanged. Other conversations receive no permission. This does not prove review, passing checks or execution.".into()];
    if let Some(previous) = &row.reconsiders {
        // Replace boilerplate rather than adding a paragraph: a scope that fit
        // the original form must still fit when explicitly reconsidered.
        lines[0] = format!("Fresh review of declined proposal {}?", quote(previous));
        lines[3] = "MCP association may be unavailable; this review targets the recorded conversation above.".into();
        lines[6] = "Policy unchanged. Other conversations get no permission. Permission proves no review, checks or execution.".into();
    }
    if row.overrides.as_array().is_none_or(Vec::is_empty) {
        lines.push("Covers Ask only; Deny and protected-state checks remain effective.".into());
    } else {
        lines.push("OVERRIDES DENY: this temporarily overrides the following current policy Deny rules within the scope below.".into());
        for rule in row.override_evidence.as_array().into_iter().flatten() {
            lines.push(format!(
                "Deny rule {} from {}. Reason: {}. Body digest: {}.",
                quote(&rule["rule_ref"].to_string()),
                quote(rule["source"].as_str().unwrap_or_default()),
                quote(&rule["reason"].to_string()),
                quote(rule["rule_digest"].as_str().unwrap_or_default())
            ));
        }
    }
    for (i, selector) in row.scope.as_array().into_iter().flatten().enumerate() {
        lines.push(format!("Alternative {} (every constraint applies):", i + 1));
        if let Some(check) = row
            .scope_checks
            .iter()
            .find(|check| check["alternative"] == i + 1)
        {
            lines.push(if check["status"] == "one_time_approval_required" {
                "This exact Git command currently fails the protected-file check. This grant cannot cover it while that check fails; use the native request_approve route for separate one-time approval.".into()
            } else if check["status"] == "protected_access_refused" {
                "This exact Git command reaches protected files. This grant cannot override that protection; use the supported workflow for those files.".into()
            } else if check["status"] == "context_unavailable" {
                "The exact cwd was unavailable during preparation. This grant does not establish that context; native checks still apply.".into()
            } else {
                "Git protected-file check was clear at preparation. Every use checks again; changed or unavailable evidence can still require one-time approval.".into()
            });
        }
        describe("", selector, false, &mut lines);
    }
    if let Some(reason) = &row.reason {
        lines.push(format!("Agent's reason (untrusted): {}", quote(reason)));
    }
    lines.push("Revoke with session_grant_revoke or shield session grant revoke ID. Rejecting issues nothing.".into());
    let message = lines.join("\n\n");
    if message.len() > MAX_FORM {
        return Err(Error::Invalid(
            "unsupported_scope: review exceeds 12000 bytes; split the scope without broadening it",
        ));
    }
    Ok(message)
}

pub(super) fn quote(text: &str) -> String {
    let text=text.chars().map(|c|if matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {c.escape_unicode().to_string()}else{c.to_string()}).collect::<String>();
    serde_json::to_string(&text).unwrap_or_default()
}

// Render every predicate leaf without abbreviation. The path preserves all
// conjunctions and array positions while labels give operators readable text;
// literal environment variable names under `command_environment` stay verbatim.
fn describe(path: &str, value: &Value, literal_keys: bool, lines: &mut Vec<String>) {
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, value) in fields {
                let label = if literal_keys {
                    key.clone()
                } else {
                    key.replace('_', " ")
                };
                describe(
                    &if path.is_empty() {
                        label
                    } else {
                        format!("{path} / {label}")
                    },
                    value,
                    !literal_keys && key == "command_environment",
                    lines,
                );
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (i, value) in items.iter().enumerate() {
                describe(&format!("{path} [{}]", i + 1), value, false, lines);
            }
        }
        Value::String(text) => lines.push(format!("{path}: {}", quote(text))),
        _ => lines.push(format!("{path}: {value}")),
    }
}

pub(crate) fn confirmation(context: &Context, args: &Value) -> Result<Option<String>, Error> {
    let (id, digest) = apply_fields(args)?;
    let now = super::super::clock::now_ms()?;
    store(context)?.inspect_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        let row = state.session_grants.records.get(id).ok_or(Error::Missing)?;
        let authority = super::Authority::capture(state);
        if row.policy.is_some() {
            super::policy::check_target(state, context, &authority, row)?;
        } else {
            super::super::session_modes::require_legacy(context)?;
        }
        if row.digest != digest {
            return Err(Error::Invalid("candidate digest differs"));
        }
        if row.status == "issued" {
            return Ok(None);
        }
        if row.effective_with(&authority, now) != "pending" {
            return Err(Error::StaleSnapshot);
        }
        if let Some(candidate) = &row.policy {
            super::policy::check_slot(
                state,
                &authority,
                &row.session_key,
                now,
                candidate.replaces_grant_id(),
            )?;
        }
        let message = message(row, &context.project_root, now)?;
        Ok(Some(super::version::form(context, row, message)))
    })
}

/// The checked arguments and the conversation they select.
fn selection(args: &Value) -> Result<(&serde_json::Map<String, Value>, Option<&str>), Error> {
    let args = args
        .as_object()
        .ok_or(Error::Invalid("invalid session grant selection"))?;
    if args.keys().any(|k| {
        !["session_ref", "proposal_id", "grant_id", "cursor", "limit"].contains(&k.as_str())
    }) || ["proposal_id", "grant_id"]
        .iter()
        .filter(|k| args.contains_key(**k))
        .count()
        > 1
    {
        return Err(Error::Invalid("select at most one proposal_id or grant_id"));
    }
    let selection = args.get("session_ref").and_then(Value::as_str);
    if args.get("session_ref").is_some() && selection.is_none() {
        return Err(Error::Invalid("session_ref must be a string"));
    }
    Ok((args, selection))
}

/// Why the caller may see no records, when it is not that there are none.
fn unbound(
    state: &State,
    context: &Context,
    selection: Option<&str>,
    version: Option<u64>,
    now: u64,
) -> Option<&'static str> {
    match selection {
        Some(reference) => {
            (!super::is_live(state, reference, now)).then_some(super::UNKNOWN_REFERENCE)
        }
        None => (context.session_id.is_none() && context.surface != "cli" && version != Some(1))
            .then_some(super::UNIDENTIFIED),
    }
}

pub(crate) fn show(context: &Context, args: &Value) -> Result<Value, Error> {
    let (args, selection) = selection(args)?;
    let now = super::super::clock::now_ms()?;
    let version = super::super::configuration_version(std::path::Path::new(&context.project_root));
    let explicit = version == Some(2);
    store(context)?.inspect_checkpoint(context, &|| Ok(()), |state| {
        let authority = super::Authority::capture(state);
        let unbound = unbound(state, context, selection, version, now);
        let visible = |row: &Record| {
            // A fallback reference names a conversation and is only shown to
            // its operator, a bound host, or a caller who already has it.
            selection.is_none_or(|reference| row.session.reference == reference)
                && (context.surface == "cli"
                    || version == Some(1) && row.policy.is_none()
                    || (selection.is_some() || context.session_id.is_some())
                        && super::check_binding(
                            &authority,
                            context,
                            &row.session_key,
                            &row.session,
                        )
                        .is_ok())
        };
        let render = |row| {
            let record = public_with(row, state, &authority, now);
            let mut record = super::version::annotate(context, row, record);
            if row.policy.is_some() != explicit {
                record["apply_arguments"] = Value::Null;
                record["review"] = Value::Null;
                record["active_in_policy"] = json!(false);
                record["next_action"] = json!("This grant belongs to a different policy contract.");
            }
            record
        };
        if let Some(id) = args.get("proposal_id").or_else(|| args.get("grant_id")) {
            if args.contains_key("limit") || args.contains_key("cursor") || !id.is_string() {
                return Err(Error::Invalid("ID selection cannot include pagination"));
            }
            let row = state
                .session_grants
                .records
                .values()
                .filter(|r| visible(r))
                .find(|r| {
                    json!(r.id) == *id || r.grant.as_ref().is_some_and(|g| json!(g.id) == *id)
                })
                .ok_or_else(|| unbound.map_or(Error::Missing, Error::Invalid))?;
            return Ok(render(row));
        }
        let mut query = Value::Object(args.clone());
        query["project_id"] = json!(state.project_id);
        if context.surface != "cli" && version != Some(1) {
            query["viewer"] = json!([context.agent, context.session_id]);
        }
        let rows: Vec<_> = state
            .session_grants
            .records
            .values()
            .filter(|r| visible(r))
            .collect();
        let total = rows.len();
        let request = canonic_mcp_kit::page::Request::from_mcp(
            &query,
            canonic_mcp_kit::page::Limits::STANDARD,
        )
        .map_err(crate::review::page::error)?;
        let scope = crate::review::page::scope("session_grant_list", &query);
        let after = crate::review::page::after(&scope, &request)?;
        let page = crate::review::page::collect(
            "session_grant_list",
            &query,
            rows.into_iter()
                .filter(|r| {
                    after
                        .as_ref()
                        .is_none_or(|last| r.id.as_bytes() > last.as_slice())
                })
                .map(|r| (r.id.as_bytes().to_vec(), render(r))),
            "session_grant_show",
        )?;
        let supported = context.surface == "cli"
            || context
                .agent
                .as_deref()
                .is_some_and(|a| super::registration(state, a).is_ok());
        let reason = (!supported).then_some("A registered native integration is required.");
        // Finished records outlive the conversation that a reference names.
        let unbound = unbound.filter(|_| total == 0);
        let binding = match (selection, &context.session_id) {
            (Some(_), _) if unbound.is_none() => "session_ref",
            (None, Some(_)) => "host-reported",
            _ => "unavailable",
        };
        let next_action = unbound.map(|text| text.trim_start_matches("session_unavailable: "));
        Ok(
            json!({"supported":supported,"consumer":context.agent,"session_binding":binding,
            "confirmation_available":Value::Null,"reason":reason,"next_action":next_action,
            "records":page.items,"total":total,
            "next_cursor":page.next_cursor}),
        )
    })
}

pub(crate) fn revoke_confirmation(
    context: &Context,
    args: &Value,
) -> Result<Option<String>, Error> {
    let (ids, plural) = super::revoke_ids(args)?;
    let now = super::super::clock::now_ms()?;
    store(context)?.inspect_checkpoint(context, &|| Ok(()), |state| {
        let mut lines = Vec::new();
        for id in &ids {
            let row = super::revoke_target(state, context, id)?;
            if row.revocation_needs_review(row.effective(state, now)) {
                lines.push(format!(
                    "{} ({} conversation {})",
                    quote(id),
                    quote(&row.session.agent),
                    quote(&row.session.session_id)
                ));
            }
        }
        if lines.is_empty() {
            return Ok(None);
        }
        if !plural && lines.len() == 1 {
            let id = &ids[0];
            let row = super::revoke_target(state, context, id)?;
            return Ok(Some(format!(
                "End the temporary Shield policy grant {} for {} conversation {}?\n\nThe underlying project policy will apply again, including where this grant added restrictions.",
                quote(id),
                quote(&row.session.agent),
                quote(&row.session.session_id),
            )));
        }
        Ok(Some(format!(
            "End these {} temporary Shield policy grants?\n- {}\n\nThe underlying project policy will apply again, including where these grants added restrictions.",
            lines.len(),
            lines.join("\n- "),
        )))
    })
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    #[test]
    fn session_grant_pages_are_stateless_and_refuse_changed_filters() {
        let (_root, context, reference) = crate::review::session_grants::tests::fixture();
        let offer = |index| {
            crate::review::session_grants::propose(&context,&json!({
            "session_ref":reference,"idempotency_key":format!("page-{index}"),
            "scope":[{"conditions":{"domain":"argv","executable":format!("acme-{index}"),
                "arguments":{"kind":"exact","values":["read"]},"cwd":{"within":{"root":"project"}}}}]
        })).unwrap()
        };
        for index in 0..3 {
            offer(index);
        }
        let first = show(&context, &json!({"session_ref":reference,"limit":1})).unwrap();
        let first_id = first["records"][0]["proposal_id"].as_str().unwrap();
        assert!(first["next_cursor"].is_string());
        offer(3);
        let mut cursor = first["next_cursor"].clone();
        let mut seen = std::collections::BTreeSet::from([first_id.to_owned()]);
        while cursor.is_string() {
            let page = show(
                &context,
                &json!({"session_ref":reference,"limit":2,"cursor":cursor}),
            )
            .unwrap();
            for row in page["records"].as_array().unwrap() {
                let id = row["proposal_id"].as_str().unwrap();
                assert!(id > first_id);
                assert!(seen.insert(id.to_owned()));
            }
            cursor = page["next_cursor"].clone();
        }
        assert!(seen.len() >= 3);
        assert!(matches!(
            show(
                &context,
                &json!({"session_ref":"foreign","cursor":first["next_cursor"]})
            ),
            Err(Error::InvalidCursor)
        ));
        assert!(matches!(
            show(&context, &json!({"cursor":"malformed"})),
            Err(Error::InvalidCursor)
        ));
        for limit in [0, 101] {
            assert!(show(&context, &json!({"limit":limit})).is_err());
        }
    }
}
