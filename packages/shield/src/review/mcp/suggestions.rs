//! Bounded session review evidence, recurrence and non-authorizing deferral.
use super::{Context, Error};
use crate::{
    proposal_draft,
    review::{observations, storage::Store},
};
use serde_json::{Value, json};
use std::path::Path;
const MAX_REQUESTS: usize = 256;
const MAX_DISPLAY_VARIANTS: usize = 8;
const MAX_DISPLAY_VARIANT_BYTES: usize = 1024;
/// Review deferrals a project retains; deferrals survive reconnects.
pub(super) const MAX_DEFERRALS: usize = 1024;

/// Review rows from retained history, the evidence they came from and whether
/// the row limit dropped any.
fn grouped(
    context: &Context,
    session: Option<&str>,
) -> (Vec<Value>, observations::AskedRequests, bool) {
    let root = Path::new(&context.project_root);
    let collected = observations::asked_requests(root, session, MAX_REQUESTS);
    let mut rows: Vec<Value> = Vec::new();
    let mut capped = false;
    for request in &collected.requests {
        let guidance = &request.explanation["guidance"];
        let mut counted = Vec::new();
        for item in guidance.as_array().into_iter().flatten() {
            if let Some(observations::ReviewCommand {
                conditions,
                summary,
                web,
                family,
            }) = observations::review_command(
                &request.explanation,
                item,
                request.literal_cwd.is_some(),
            ) {
                let observed = observed(&conditions);
                if request.previous_policy && family.is_none() {
                    continue;
                }
                let identity = if let Some((family, matched)) = family {
                    json!([
                        request.session,
                        observed["executable"],
                        family["scope"],
                        matched["source"],
                        matched["rule_id"]
                    ])
                } else {
                    json!([request.session, web.as_ref().unwrap_or(&observed)])
                };
                if counted.contains(&identity) {
                    continue;
                }
                counted.push(identity.clone());
                let mut row = json!({"command":summary,"reason":item["message"],
                    "request":observed,"decided_as":if web.is_some(){"web_fetch"}else{"command"},
                    "pack_requests_rule":proposal_draft::invited(guidance, &item["operation_ref"])});
                if let Some((family, matched)) = family {
                    row["operation"] = family["operation"].clone();
                    row["related_rule"] = json!({"rule_ref":matched["rule_ref"],"rule_id":matched["rule_id"],"source":matched["source"]});
                    row["variants"] = json!([{"request":observed,"cwd":family["cwd"],
                        "source_entry_id":request.entry,"previous_policy":request.previous_policy}]);
                }
                if let Some(web) = web {
                    row["suggested_change"] = web;
                } else if proposal_draft::check_executable_setting(item)
                    && let Some(cwd) = &request.literal_cwd
                {
                    row["binding_cwd"] = json!(cwd);
                }
                capped |= !push(&mut rows, request, &identity, row, context);
            }
        }
        if !request.previous_policy && (counted.is_empty() || request.partial) {
            let identity = json!([
                request.session,
                request.operation,
                request.explanation["cwd"]
            ]);
            let source = request.operation["source"]
                .as_str()
                .unwrap_or("Unresolved recorded request");
            let row = json!({"command":source.chars().take(256).collect::<String>(),
                "reason":"Command analysis did not provide complete reviewable arguments. Inspect the retained request; do not infer a safe rule.",
                "source_truncated":source.chars().count() > 256,"decided_as":"unresolved","pack_requests_rule":false});
            capped |= !push(&mut rows, request, &identity, row, context);
        }
    }
    (rows, collected, capped)
}

fn collected(
    context: &Context,
    session: Option<&str>,
) -> (Value, Result<crate::review::model::State, Error>) {
    let (rows, collected, capped) = grouped(context, session);
    let state =
        Store::open(Path::new(&context.project_root)).and_then(|store| store.read_checkpoint());
    let data = json!({"session_id":session,"requests":rows,
        "coverage":{"complete":collected.complete && !capped && state.is_ok(),"available":collected.available && state.is_ok(),
            "scope":"retained history; earlier modeled variants require rechecking","collection_limit":MAX_REQUESTS,
            "reason":if !collected.available || state.is_err(){"history or review state unavailable"} else if capped {"review item limit reached"} else if !collected.complete {"history scan or retained request limit reached"} else {"complete retained window"}},
        "next_action":"Review eligible groups after the task. Listing or deferral grants no permission. Incomplete evidence is not an empty successful review.",
        "authoring_examples":super::schemas::proposal_examples(),
        "approval_guidance":crate::agents::review::for_context(context).guidance().ask});
    (data, state)
}

/// Only the recorded review IDs select a group. A proposal never trusts an
/// agent's claim that the supplied examples are observed variants.
pub(in crate::review) fn linked_families(
    context: &Context,
    review_ids: &[String],
) -> Vec<Vec<Value>> {
    let (rows, ..) = grouped(context, context.session_id.as_deref());
    rows.into_iter()
        .filter(|row| {
            row["review_id"]
                .as_str()
                .is_some_and(|id| review_ids.iter().any(|selected| selected == id))
        })
        .filter_map(|mut row| match row["variants"].take() {
            Value::Array(variants) if variants.len() >= 2 => Some(variants),
            _ => None,
        })
        .collect()
}

pub(super) fn list_page(context: &Context, args: &Value) -> Result<Value, Error> {
    let session = super::text(args, "session_id")?.or(context.session_id.as_deref());
    let (data, state) = collected(context, session);
    let roots = crate::agents::machine_roots(Path::new(&context.project_root));
    let binding_lookup = super::super::packs::binding_advice::Lookup::default();
    let query = crate::review::page::query(context, "suggestion_list", args);
    crate::review::page::bounded_with("suggestion_list", &query, data, "requests", |mut row| {
        if let Some(variants) = row.get_mut("variants").and_then(Value::as_array_mut) {
            let total = variants.len();
            variants.retain(|variant| crate::json::fits(variant, MAX_DISPLAY_VARIANT_BYTES));
            variants.truncate(MAX_DISPLAY_VARIANTS);
            if variants.len() < total {
                row["variants_truncated"] = json!(true);
            }
        }
        let binding_cwd = row
            .as_object_mut()
            .and_then(|row| row.remove("binding_cwd"));
        let binding_action = binding_cwd
            .as_ref()
            .and_then(Value::as_str)
            .and_then(|cwd| binding_lookup.action(context, &row["request"], cwd));
        if binding_action.is_none() && row.get("request").is_some() {
            let portable = if row.get("suggested_change").is_some() {
                crate::policy::rules::portability::check(&row["suggested_change"]["rule"], &roots)
            } else {
                crate::policy::rules::portability::check_request(&row["request"], &roots)
            };
            if let Err(reason) = portable {
                row["not_portable"] = json!(reason);
            }
        }
        let mut page = [row];
        annotate(
            &mut page,
            &state,
            session,
            context.agent.as_deref(),
            binding_action.as_ref(),
        );
        let [row] = page;
        row
    })
}

fn annotate(
    rows: &mut [Value],
    state: &Result<crate::review::model::State, Error>,
    session: Option<&str>,
    agent: Option<&str>,
    binding_action: Option<&Value>,
) {
    let offered = state
        .as_ref()
        .ok()
        .map(|state| super::super::web_reviews::Offered::new(state, agent));
    for row in rows {
        let ids = row
            .as_object_mut()
            .and_then(|row| row.remove("invocations"))
            .unwrap_or_default();
        row["intentional_invocations"] = json!(ids.as_array().map_or(0, Vec::len));
        let web_offered = offered.as_ref().is_some_and(|offered| {
            row["session_id"]
                .as_str()
                .is_some_and(|session| offered.contains(session, &row["suggested_change"]))
        });
        let dismissed = web_offered
            || state.as_ref().is_ok_and(|state| {
                state
                    .dismissed_reviews
                    .iter()
                    .any(|id| row["review_id"] == *id)
            });
        let proposal = state.as_ref().ok().and_then(|state| {
            state.proposals.iter().find(|proposal| {
                proposal.links["review_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&row["review_id"]))
            })
        });
        let recurrent = row["recurrence_known"] == true
            && row["intentional_invocations"].as_u64().unwrap_or(0) >= 2;
        row["eligible_for_offer"] = json!(
            recurrent
                && state.is_ok()
                && session.is_some()
                && !dismissed
                && proposal.is_none()
                && row["session_id"].is_string()
                && row["decided_as"] != "unresolved"
                && (row.get("not_portable").is_none() || row.get("operation").is_some())
                && binding_action.is_none()
        );
        row["review_status"] = json!(if dismissed {
            "deferred"
        } else if proposal.is_some() {
            "proposed"
        } else if row["decided_as"] == "unresolved" {
            "unsupported"
        } else if row["previous_policy"] == true {
            "needs_recheck"
        } else {
            "needs_inspection"
        });
        row["next_action"] = if let Some(proposal) = proposal {
            json!({"tool":"policy_show","arguments":{"proposal_id":proposal.id},
                "instruction":"Inspect the existing outcome if needed. Do not repeat an unchanged offer or retry declined/cancelled approval."})
        } else if dismissed {
            json!({"instruction":if web_offered {"This domain's save review was already offered in this session. Do not repeat it; requests still follow active policy."} else {"Continue the task. This review is deferred for this session."}})
        } else if row["decided_as"] == "unresolved" {
            json!({"tool":"history_list","arguments":{"entry_id":row["source_entry_id"]},
                "instruction":"Inspect the recorded source and effects. Partial analysis is evidence, not an executable rule draft."})
        } else if let Some(action) = binding_action {
            action.clone()
        } else {
            json!({"instruction":format!("{} {}", crate::proposal_draft::COMMAND_OFFER, crate::proposal_draft::RECURRING_COMMAND_GUIDANCE),
                "proposal_context":{"source_entry_id":row["source_entry_id"],"review_ids":[row["review_id"]]},
                "defer":{"tool":"review_defer","arguments":{"session_id":row["session_id"],"review_ids":[row["review_id"]]}}})
        };
    }
}

fn push(
    rows: &mut Vec<Value>,
    request: &observations::AskedRequest,
    identity: &Value,
    mut row: Value,
    context: &Context,
) -> bool {
    let id =
        crate::policy::fingerprint(json!([context.project_id, identity]).to_string().as_bytes());
    if let Some(known) = rows.iter_mut().find(|known| known["review_id"] == id) {
        known["times_asked"] =
            json!(known["times_asked"].as_u64().unwrap_or(0) + request.count as u64);
        let mut ids: std::collections::BTreeSet<String> =
            serde_json::from_value(known["invocations"].clone()).unwrap_or_default();
        if !request.previous_policy {
            ids.extend(request.invocations.iter().cloned());
            known["recurrence_known"] =
                json!(known["recurrence_known"] == true && request.recurrence_known);
        }
        known["invocations"] = json!(ids);
        if let (Some(variants), Some(variant)) =
            (known["variants"].as_array_mut(), row["variants"].get(0))
            && !variants
                .iter()
                .any(|seen| seen["request"] == variant["request"] && seen["cwd"] == variant["cwd"])
        {
            variants.push(variant.clone());
        }
        return true;
    }
    if rows.len() == MAX_REQUESTS {
        return false;
    }
    row["review_id"] = json!(id);
    row["session_id"] = json!(request.session);
    row["times_asked"] = json!(request.count);
    row["source_entry_id"] = json!(request.entry);
    row["invocations"] = if request.previous_policy {
        json!([])
    } else {
        json!(request.invocations)
    };
    row["recurrence_known"] = json!(request.recurrence_known);
    row["previous_policy"] = json!(request.previous_policy);
    rows.push(row);
    true
}

/// Advisory deferral changes no policy and survives reconnect/history clearing.
pub(super) fn dismiss(
    context: &Context,
    session: Option<&str>,
    ids: &Value,
    checkpoint: super::Checkpoint<'_>,
) -> Result<(), Error> {
    let ids = ids
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= 16)
        .ok_or(Error::Invalid("dismiss requires 1-16 review IDs"))?;
    let (rows, ..) = grouped(context, session);
    if ids
        .iter()
        .any(|id| !rows.iter().any(|row| row["review_id"] == *id))
    {
        return Err(Error::Invalid(
            "review ID is unavailable in this session; list current reviews",
        ));
    }
    Store::open(Path::new(&context.project_root))?.update_checkpoint(
        context,
        checkpoint,
        |state| {
            for id in ids {
                let id = id.as_str().ok_or(Error::Invalid("invalid review ID"))?;
                if !state.dismissed_reviews.iter().any(|known| known == id) {
                    if state.dismissed_reviews.len() >= MAX_DEFERRALS {
                        return Err(Error::Overloaded);
                    }
                    state.dismissed_reviews.push(id.into());
                }
            }
            for proposal in &mut state.proposals {
                if crate::review::proposal_lifecycle::owns(proposal, context)
                    && proposal.links["review_ids"]
                        .as_array()
                        .is_some_and(|linked| ids.iter().any(|id| linked.contains(id)))
                {
                    crate::review::proposal_lifecycle::close(
                        proposal,
                        "withdrawn",
                        "explicitly_deferred",
                    );
                }
            }
            Ok(json!({}))
        },
    )?;
    Ok(())
}

fn observed(conditions: &Value) -> Value {
    let mut request = json!({"executable":conditions["executable"],"arguments":conditions["arguments"]["values"]});
    if let Some(cwd) = conditions.get("cwd") {
        request["cwd"] = cwd.clone();
    }
    request
}
