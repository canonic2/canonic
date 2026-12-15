//! Shared inspection and dispatch for stored action requests.
use super::{Context, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
mod confirmation;
pub(crate) use confirmation::{approve, confirmation};
#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) mod tests;

/// Native resource grants keep terminal compatibility; host-issued grants also
/// require the issuing MCP agent and session to match the captured consumer.
pub(super) fn issued_by_operator(
    event: &Value,
    agent: Option<&str>,
    session: Option<&str>,
) -> bool {
    event["operator"]["mechanism"] == "operator-cli"
        || (event["operator"]["mechanism"] == "host-elicitation"
            && mcp_origin(&event["provenance"], agent, session))
}

/// The SDK read consumer uses the registered Claude human form channel. This
/// bridge does not give an SDK label native agent authority.
pub(super) fn read_operator_agent(agent: Option<&str>) -> Option<&str> {
    if agent == Some("claude-sdk") {
        Some("claude")
    } else {
        agent
    }
}

pub(super) fn mcp_origin(provenance: &Value, agent: Option<&str>, session: Option<&str>) -> bool {
    agent.is_some()
        && provenance["surface"] == "mcp"
        && provenance["agent"].as_str() == agent
        && provenance["session_id"] == json!(session)
}

/// Digest of a request, grant or resource binding.
pub(super) fn hash(value: &Value) -> String {
    crate::policy::fingerprint(value.to_string().as_bytes())
}

/// The outcome a read or run consumer receives.
pub(super) fn result(
    code: &str,
    allowed: bool,
    request: Option<&str>,
    status: &str,
    approval: Option<&str>,
) -> Value {
    json!({"code":code,"allowed":allowed,"approval":{"request_id":request,"status":status,"approval_id":approval}})
}

pub(super) fn operator_identity(context: &Context) -> Value {
    json!({"operator_id":null,"display_name":null,"mechanism":if context.surface == "cli" {"operator-cli"} else {"host-elicitation"}})
}

/// An authorization event for an operator's read or run decision.
pub(super) fn operator_event(
    state: &mut super::model::State,
    context: &Context,
    kind: &str,
    id: &str,
    approval: Option<&str>,
    reason: Option<&str>,
    details: Value,
) -> Value {
    let mut event = state.event(
        kind,
        context,
        json!({"request_id":id,"approval_id":approval}),
        json!({"operator_reason":reason}),
        details,
    );
    event["operator"] = operator_identity(context);
    event
}

/// The retained answer for a repeated operator decision, if there is one.
pub(super) fn replay_operator(
    context: &Context,
    id: &str,
    decision: super::authorization_receipts::Decision,
    ttl_seconds: Option<u64>,
    reason: Option<&str>,
    at: u64,
) -> Result<Option<Value>, Error> {
    let state = super::project::checkpoint(context)?;
    state.check_operations()?;
    state
        .terminal_receipts
        .replay_operator(super::authorization_receipts::OperatorReplay {
            context,
            id,
            decision,
            ttl_seconds,
            reason,
            at,
        })
}

/// A pending request holds no authority, and repeating its call stores it
/// again, so a full store replaces the oldest unanswered one: this session's
/// own first. Another session's goes only when this one has none, since a
/// session that ended without notice leaves its open.
pub(super) fn make_room<T>(
    rows: &mut Vec<T>,
    limit: usize,
    kind: super::CapacityKind,
    pending: impl Fn(&T) -> bool,
    own: impl Fn(&T) -> bool,
) -> Result<(), Error> {
    if rows.len() < limit {
        return Ok(());
    }
    let Some(oldest) = rows
        .iter()
        .position(|row| pending(row) && own(row))
        .or_else(|| rows.iter().position(&pending))
    else {
        return Err(Error::Capacity {
            kind,
            pending: 0,
            retained: rows.len(),
            limit,
        });
    };
    rows.remove(oldest);
    Ok(())
}

/// A request is consumed or revoked exactly when the matching event is
/// retained. `kinds` names the consumed and revoked events; a consumed one
/// also binds `grant`'s approval ID and binding.
pub(super) fn terminal_evidence_matches(
    state: &super::model::State,
    kinds: [&str; 2],
    status: &str,
    id: &str,
    binding: &str,
    grant: Option<(&str, &str)>,
) -> bool {
    ["consumed", "revoked"]
        .into_iter()
        .zip(kinds)
        .all(|(terminal, kind)| {
            let retained = state.authorization_events.iter().any(|event| {
                event["kind"] == kind
                    && event["links"]["request_id"] == id
                    && event["details"]["request_binding"] == binding
                    && (terminal != "consumed"
                        || grant.is_some_and(|(approval, grant_binding)| {
                            event["links"]["approval_id"] == approval
                                && event["details"]["grant_binding"] == grant_binding
                        }))
            });
            (status == terminal) == retained
        })
}

/// The policy decision a request was captured under, for operator review only:
/// the decision, the resolver's reason code and up to three decisive rules.
/// It holds no request operands and is not part of any grant binding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicyBasis {
    decision: String,
    reason: String,
    rules: Vec<BasisRule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BasisRule {
    source: String,
    rule_id: String,
    reason: String,
}

fn bounded(value: &Value, limit: usize) -> String {
    let text = value.as_str().unwrap_or_default();
    let mut short: String = text.chars().take(limit).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

impl PolicyBasis {
    pub(super) fn of(evaluation: &crate::configuration::CandidateEvaluation) -> Self {
        // Serialize only the resolver's evaluation, not the effective policy.
        let value = serde_json::to_value(evaluation.evaluation()).unwrap_or_default();
        let value = &value;
        let applied = || {
            value["matches"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["applied"] == true)
        };
        // Rules that produced the decision come first; other applied matches follow.
        let rules = applied()
            .filter(|m| m["decision"] == value["decision"])
            .chain(applied().filter(|m| m["decision"] != value["decision"]))
            .take(3)
            .map(|m| BasisRule {
                source: bounded(&m["source"], 128),
                rule_id: bounded(&m["rule_id"], 128),
                reason: bounded(&m["reason"], 256),
            })
            .collect();
        Self {
            decision: bounded(&value["decision"], 16),
            reason: bounded(&value["reason"], 64),
            rules,
        }
    }
}

pub(super) fn inspect(context: &Context, id: Option<&str>) -> Result<Value, Error> {
    if let Some(request) = id {
        return request_view(context, request).map(|(_, v)| v);
    }
    let state = super::project::authorization(context)?;
    let time = super::clock::now_ms()?;
    let mut requests = Vec::new();
    for (kind, mut value) in [
        (
            "read",
            super::read_approval::inspect_from(&state, None, time)?,
        ),
        (
            "execution",
            super::run_approval::inspect_from(&state, None, time)?,
        ),
        (
            "hook",
            super::hook_approval::inspect_from(&state, context, None, time)?,
        ),
    ] {
        let Value::Array(rows) = value["requests"].take() else {
            continue;
        };
        for mut row in rows {
            let live = match row["status"].as_str() {
                Some("pending") => true,
                Some("approved") => row["grant_expires_at_ms"]
                    .as_u64()
                    .is_some_and(|expiry| time < expiry),
                _ => false,
            };
            if live {
                row["type"] = json!(kind);
                requests.push(row);
            }
        }
    }
    Ok(json!({"schema_version":1,"project_id":context.project_id,"requests":requests}))
}

/// Read one bounded checkpoint and build public views only for the page.
pub(super) fn list_page(context: &Context, args: &Value) -> Result<Value, Error> {
    let state = super::project::authorization(context)?;
    let time = super::clock::now_ms()?;
    let session = super::mcp::text(args, "session_id")?;
    let approvable = super::mcp::boolean(args, "approvable_only")?;
    let mut query = super::page::query(context, "request_list", args);
    query["ordering"] = json!("recent");
    if approvable {
        query["owner"] = json!([context.agent, context.session_id]);
    }
    let key = |created: u64, id: &str| {
        super::page::key(&json!([format!("{:020}", u64::MAX - created), id]))
    };
    let request =
        canonic_mcp_kit::page::Request::from_mcp(args, canonic_mcp_kit::page::Limits::STANDARD)
            .map_err(super::page::error)?;
    let after = super::page::after(&super::page::scope("request_list", &query), &request)?;
    let mut records = Vec::new();
    for row in &state.read_requests {
        if let Some(id) = row.live_id(time)
            && session.is_none_or(|s| row.session_id() == Some(s))
            && (!approvable || row.approvable(context))
        {
            records.push((key(row.created_at_ms, id), "read", id));
        }
    }
    for row in &state.run_requests {
        if let Some(id) = row.live_id(time)
            && session.is_none_or(|s| row.session_id() == Some(s))
            && (!approvable || row.approvable(context))
        {
            records.push((key(row.created_at_ms, id), "execution", id));
        }
    }
    for row in &state.hook_requests {
        if let Some(id) = row.listed_id(&state, time)
            && session.is_none_or(|s| row.session_id() == s)
            && (!approvable || row.approvable(context))
        {
            records.push((key(row.created_at_ms, id), "hook", id));
        }
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    let total = records.len();
    let redacted = std::cell::Cell::new(false);
    let rows = records
        .into_iter()
        .filter(|(key, _, _)| after.as_ref().is_none_or(|last| key > last))
        .map(|(key, kind, id)| {
            let mut row = match kind {
                "read" => state
                    .read_requests
                    .iter()
                    .find(|row| row.id() == id)
                    .expect("selected retained read")
                    .list_view(),
                "execution" => state
                    .run_requests
                    .iter()
                    .find(|row| row.id() == id)
                    .expect("selected retained execution")
                    .list_view(),
                _ => super::hook_approval::inspect_from(&state, context, Some(id), time)?,
            };
            if super::model::redact(&mut row) || row["redacted"] == true {
                redacted.set(true);
            }
            row["type"] = json!(kind);
            Ok((key, row))
        });
    let page = super::page::collect_results("request_list", &query, rows, "request_show")?;
    Ok(
        json!({"schema_version":1,"project_id":context.project_id,"requests":page.items,"next_cursor":page.next_cursor,"total":total,"redacted":redacted.get()}),
    )
}

/// Count requests that wait for an operator decision.
pub(super) fn pending_count(state: &super::model::State) -> usize {
    state
        .read_requests
        .iter()
        .filter(|r| r.awaits_decision())
        .count()
        + state
            .run_requests
            .iter()
            .filter(|r| r.awaits_decision())
            .count()
        + super::hook_approval::pending_count(state)
}

pub(super) enum RequestKind {
    Read,
    Execution,
    Hook,
}

pub(super) fn request_view(context: &Context, id: &str) -> Result<(RequestKind, Value), Error> {
    let state = super::project::authorization(context)?;
    let time = super::clock::now_ms()?;
    if let Some((kind, value)) =
        super::hook_approval::terminal_registry(&state, time).inspect(context, id, time)
    {
        let kind = match kind {
            super::authorization_receipts::Kind::Read => RequestKind::Read,
            super::authorization_receipts::Kind::Execution => RequestKind::Execution,
            super::authorization_receipts::Kind::Hook => RequestKind::Hook,
        };
        return Ok((kind, value));
    }
    match super::read_approval::inspect_from(&state, Some(id), time) {
        Ok(value) => Ok((RequestKind::Read, value)),
        Err(Error::Missing) => match super::run_approval::inspect_from(&state, Some(id), time) {
            Ok(value) => Ok((RequestKind::Execution, value)),
            Err(Error::Missing) => {
                super::hook_approval::inspect_from(&state, context, Some(id), time)
                    .map(|v| (RequestKind::Hook, v))
            }
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    }
}

/// The terminal has confirmed this exact request; native issuance still needs
/// its host's explicit refusal/override review rather than the Ask-only CLI.
pub(super) fn authorize(context: &Context, id: &str, deny: bool) -> Result<Value, Error> {
    let (kind, view) = request_view(context, id)?;
    if !deny && view["terminal"] == true {
        super::project::authorization(context)?.check_operations()?;
        return super::hook_approval::terminal_registry(
            &super::project::authorization(context)?,
            super::clock::now_ms()?,
        )
        .replay_operator(super::authorization_receipts::OperatorReplay {
            context,
            id,
            decision: super::authorization_receipts::Decision::Approve,
            ttl_seconds: Some(300),
            reason: None,
            at: super::clock::now_ms()?,
        })?
        .ok_or(Error::Missing);
    }
    match kind {
        RequestKind::Read => super::read_approval::authorize(context, id, 300, None, deny),
        RequestKind::Execution => super::run_approval::authorize(context, id, 300, None, deny),
        RequestKind::Hook if deny => super::hook_approval::deny(context, id, true),
        RequestKind::Hook => Err(Error::Invalid(
            "request host confirmation through request_approve",
        )),
    }
}

/// Human-confirmed MCP revocation never issues or broadens an approval.
pub(super) fn deny(context: &Context, id: &str, confirmed: bool) -> Result<Value, Error> {
    match request_view(context, id)?.0 {
        RequestKind::Read => super::read_approval::deny(context, id, confirmed),
        RequestKind::Execution => super::run_approval::deny(context, id, confirmed),
        RequestKind::Hook => super::hook_approval::deny(context, id, confirmed),
    }
}

pub(super) fn owns_request(context: &Context, agent: Option<&str>, session: Option<&str>) -> bool {
    context.surface == "cli"
        || (context.surface == "mcp"
            && agent.is_some()
            && context.agent.as_deref() == agent
            && session.is_none_or(|session| context.session_id.as_deref() == Some(session)))
}
