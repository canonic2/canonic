//! Read-only report projections from retained proposal evidence, never policy preparation.
use super::{Checkpoint, Context, Error, model, storage::Store};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) const TEMPLATE: &str =
    "shield-review://{project_id}/{proposal_id}/{candidate_digest}/{report}";

/// Add discoverable addresses without reopening authority or hydrating source.
pub(super) fn attach(context: &Context, tool: &str, data: &mut Value) {
    if !matches!(
        tool,
        "policy_propose"
            | "policy_show"
            | "policy_apply"
            | "policy_withdraw"
            | "policy_reject"
            | "rule_add"
            | "rule_edit"
            | "rule_remove"
            | "pack_add"
            | "pack_update"
            | "pack_remove"
            | "pack_configure"
    ) {
        return;
    }
    if let (Some(id), Some(digest)) = (
        data["proposal_id"].as_str(),
        data["candidate_digest"].as_str(),
    ) {
        let changes_available = data["operation"]
            .as_str()
            .is_some_and(|operation| links_changes(context, operation))
            && data["capture_availability"] != "historical_capture_unavailable"
            && !data["reasons"]["historical_capture"].is_object();
        let kinds = ["comparison", "evidence"]
            .into_iter()
            .chain(changes_available.then_some("changes"));
        data["report_resources"] = Value::Array(
            kinds
                .map(|kind| {
                    json!({"uri":report_uri(context, id, digest, kind),
                "name":format!("Policy review {kind}"),"mimeType":"application/json"})
                })
                .collect(),
        );
    }
    if let Some(rows) = data.get_mut("proposals").and_then(Value::as_array_mut) {
        for row in rows {
            attach(context, tool, row);
        }
    }
}

/// Form hosts may review any change without its inline arguments. Elsewhere only
/// pack updates link their changes, which keeps inline room for the arguments.
pub(super) fn links_changes(context: &Context, operation: &str) -> bool {
    operation == "pack_update"
        || crate::agents::review::for_context(context).confirmation()
            == crate::agents::review::Confirmation::Form
}

fn report_uri(context: &Context, id: &str, digest: &str, kind: &str) -> String {
    format!(
        "shield-review://{}/{id}/{digest}/{kind}",
        context.project_id
    )
}

pub(super) fn changes_uri(context: &Context, proposal: &model::Proposal) -> String {
    report_uri(context, &proposal.id, &proposal.candidate_digest, "changes")
}

pub(super) fn changes_report(
    context: &Context,
    proposal: &model::Proposal,
    changes: &Value,
) -> Value {
    report(context, proposal, "changes", json!({"changes":changes}))
}

#[cfg(test)]
mod tests;

/// Resolve only the selected enrollment and exact retained candidate identity.
pub(crate) fn read(
    context: &Context,
    uri: &str,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    checkpoint()?;
    let segments = uri.strip_prefix("shield-review://").ok_or(Error::Missing)?;
    let mut segments = segments.split('/');
    let project = segments.next().ok_or(Error::Missing)?;
    let id = segments.next().ok_or(Error::Missing)?;
    let digest = segments.next().ok_or(Error::Missing)?;
    let kind = segments.next().ok_or(Error::Missing)?;
    if project != context.project_id
        || !matches!(kind, "comparison" | "evidence" | "changes")
        || segments.next().is_some()
    {
        return Err(Error::Missing);
    }
    let store = Store::open(Path::new(&context.project_root))?;
    let mut state = store.read_checkpoint()?;
    state.check(context)?;
    checkpoint()?;
    let proposal = state
        .proposals
        .iter_mut()
        .find(|row| row.id == id)
        .ok_or(Error::Missing)?;
    if proposal.candidate_digest != digest {
        return Err(Error::Missing);
    }
    if kind == "changes" {
        if proposal.reasons["historical_capture"].is_object() {
            return Err(Error::Missing);
        }
        store
            .hydrate_proposal(proposal)
            .map_err(|error| match error {
                Error::CandidateUnavailable => Error::Missing,
                error => error,
            })?;
        checkpoint()?;
        let report = changes_report(context, proposal, &proposal.changes());
        checkpoint()?;
        return Ok(report);
    }
    let data = if kind == "comparison" {
        proposal.comparison.clone()
    } else {
        let mut value = proposal.summary();
        value["base_candidate_digest"] = json!(proposal.base_digest);
        value["receipt"] = proposal.receipt.clone();
        value["authorization_events"] = json!(
            state
                .authorization_events
                .iter()
                .filter(|event| event["links"]["proposal_id"] == id)
                .collect::<Vec<_>>()
        );
        value
    };
    let report = report(context, proposal, kind, data);
    checkpoint()?;
    Ok(report)
}

fn report(context: &Context, proposal: &model::Proposal, kind: &str, mut data: Value) -> Value {
    let private = model::redact_comparison(&mut data);
    let redacted = model::redact(&mut data) || private || data["redacted"] == true;
    json!({"schema_version":1,"project_id":context.project_id,"proposal_id":proposal.id,
        "candidate_digest":proposal.candidate_digest,"policy_revision":proposal.policy_revision,"report":kind,
        "data":data,"redacted":redacted,"authority":"Inspection only; no policy change or execution permission."})
}
