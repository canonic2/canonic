//! Validates immutable proposals and applies registered host confirmation.
use super::{Checkpoint, Context, Error, confirmation};
use crate::review::publication::HostConfirmation;
use crate::{
    agents::review::{Confirmation, ReviewAdapter},
    review::model::{Proposal, State},
};
use serde_json::{Value, json};

pub(super) fn apply(
    context: &Context,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
    views: &super::views::Views,
) -> Result<Value, Error> {
    let _trace = crate::diagnostics::trace::span("apply");
    let (before, id, source) = validate_with_views(context, args, Some(views))?;
    let proposal = before
        .proposals
        .iter()
        .find(|p| p.id == id)
        .ok_or(Error::Missing)?;
    if proposal.status == "applied" {
        let mut value = json!({"proposal_id":id,"status":"applied","policy_revision":proposal.receipt["policy_revision"],"receipt":proposal.receipt,"operator":proposal.operator});
        // Policy file writes own their publication by revision; receipts from
        // earlier releases name the activation.
        if before.operator["integration_publication"]["proposal_id"] == id
            && let Some(owner) = proposal.receipt["activation_id"]
                .as_str()
                .or_else(|| proposal.receipt["policy_revision"].as_str())
        {
            crate::review::publication::resume_connections(
                context,
                Some(&id),
                owner,
                &mut value,
                checkpoint,
            )?;
        }
        return Ok(value);
    }
    let confirmation = crate::agents::review::for_context(context).confirmation();
    let connections_changed =
        crate::review::publication::mcp_changed(&proposal.base_candidate, &proposal.candidate)?;
    let mechanism = match confirmation {
        Confirmation::ToolPermission | Confirmation::Form if confirmed => {
            HostConfirmation::Elicitation
        }
        Confirmation::ToolPermission if connections_changed => return Err(Error::ApprovalRequired),
        Confirmation::ToolPermission => HostConfirmation::ToolPermission,
        Confirmation::Form | Confirmation::Terminal => return Err(Error::ApprovalRequired),
    };
    checkpoint()?;
    // A review prepared before proposals recorded their files is prepared again.
    let base = proposal
        .reviewed_paths
        .clone()
        .ok_or(Error::StaleSnapshot)?;
    let prepared = views.prepared(&source, &proposal.candidate_metadata);
    let receipt = crate::review::files::write::write_controlled(
        context,
        crate::review::files::write::Edit {
            before: &before,
            candidate: proposal.candidate.clone(),
            meta: proposal.candidate_metadata.clone(),
            base,
            evaluator: prepared
                .as_ref()
                .map(|capture| capture.evaluator())
                .transpose()?,
            reviewed: Some(&proposal.files),
            prefix_review: proposal.comparison["codex_prefix_review"].as_str(),
        },
        Some(&id),
        mechanism.mechanism(),
        checkpoint,
    )?;
    let mut result = json!({"proposal_id":id,"status":"applied","policy_revision":receipt["policy_revision"],"receipt":receipt,
        "operator":{"operator_id":null,"display_name":null,"mechanism":mechanism.mechanism()}});
    if connections_changed {
        result["connection_publication"] = receipt
            .get("connection_publication")
            .cloned()
            .unwrap_or_else(|| json!("not_required"));
        result["next_action"] = receipt.get("next_action").cloned().unwrap_or_else(|| {
            json!(if receipt.get("connection_publication").is_some() {
                "Connection configuration is active and its registered host bindings are published. Host loading remains subject to the agent's connection reload behavior."
            } else {
                "Connection configuration is active. No registered host entries needed publication; use mcp_setup to connect an agent if needed."
            })
        });
    }
    Ok(result)
}

pub(super) const ARGUMENTS_MISMATCH: &str = "approval arguments differ from the proposal. Retrieve it with policy_show using proposal_id, then copy apply_arguments unchanged to policy_apply";

pub(super) fn validate(context: &Context, args: &Value) -> Result<(State, String), Error> {
    validate_with_views(context, args, None).map(|(state, id, _)| (state, id))
}

fn validate_with_views(
    context: &Context,
    args: &Value,
    views: Option<&super::views::Views>,
) -> Result<(State, String, Value), Error> {
    let _trace = crate::diagnostics::trace::span("apply.validate");
    let adapter = crate::agents::review::for_context(context);
    // No model-supplied confirmation flag or human identity is accepted.
    if context.surface != "mcp" || adapter.confirmation() == Confirmation::Terminal {
        return Err(Error::ApprovalRequired);
    }
    let store = crate::review::storage::Store::open(std::path::Path::new(&context.project_root))?;
    let mut before = store.read_following_files()?;
    before.check(context)?;
    before.check_operations()?;
    if before.candidates.len() != 1 || !before.candidates.contains_key("project") {
        return Err(Error::Invalid(
            "operator workflow requires project-only policy",
        ));
    }
    // Applying needs the current policy and the selected review, never optional
    // history or other proposals. Verify bytes before reusing a plan.
    let prepared =
        views.and_then(|views| views.prepared(&before.candidates["project"], &before.operator));
    let owned;
    let evaluator = if let Some(capture) = &prepared {
        capture.evaluator()?
    } else {
        owned = crate::review::storage::Store::evaluator_for(&before)?;
        &owned
    };
    if evaluator.revision() != before.policy_revision {
        return Err(Error::Invalid(
            "review revision differs from retained policy",
        ));
    }
    // Selection reads only proposal IDs; the exact comparison below regenerates
    // the selected proposal alone and binds its candidate, changes and review.
    let mut matches = before
        .proposals
        .iter_mut()
        .filter(|p| adapter.identifies(args, &p.id));
    let proposal = matches.next().ok_or(Error::Missing)?;
    if matches.next().is_some() {
        return Err(Error::Invalid("approval identifies multiple proposals"));
    }
    let binding = argument_binding(context, proposal);
    // A review an earlier release prepared stores no files; it is prepared again.
    if proposal.files.is_empty() {
        return Err(Error::StaleSnapshot);
    }
    store.hydrate_proposal(proposal)?;
    let source = proposal.candidate.clone();
    let cached = views.and_then(|views| views.approval(&binding));
    let regenerated;
    let expected = if let Some(arguments) = cached {
        crate::diagnostics::trace::count("approval.presentation_hits", 1);
        arguments
    } else {
        regenerated = arguments(adapter, proposal);
        &regenerated
    };
    if args != expected {
        return Err(Error::Invalid(ARGUMENTS_MISMATCH));
    }
    if proposal.status == "applied" {
        let id = proposal.id.clone();
        return Ok((before, id, source));
    }
    validate_live(proposal, context, &before.policy_revision)?;
    crate::review::proposal_lifecycle::validate_capture(&context.project_root, proposal)?;
    crate::review::changes::historical::validate(&proposal.base_candidate, &proposal.candidate)?;
    let id = proposal.id.clone();
    Ok((before, id, source))
}

fn validate_live(proposal: &Proposal, context: &Context, revision: &str) -> Result<(), Error> {
    if proposal.status == "stale" {
        return Err(Error::StaleSnapshot);
    }
    if proposal.status != "pending" {
        // Why it cannot be applied and the one call that continues, so an
        // agent does not search for a workflow.
        return Err(match proposal.closed_reason.as_deref() {
            Some("superseded") => Error::Superseded {
                by: proposal.superseded_by().map(str::to_owned),
            },
            Some("approval_declined" | "rejected") => Error::Invalid(
                "the person declined this review; do not prepare it again unless they ask",
            ),
            _ => Error::Invalid(
                "this review closed before approval; if the user still wants the change, call the tool that prepared it again (for example pack_update) with a new idempotency_key",
            ),
        });
    }
    if proposal.policy_revision != revision {
        return Err(Error::StaleSnapshot);
    }
    if !crate::review::proposal_lifecycle::owns(proposal, context) {
        return Err(Error::Invalid(
            "this review belongs to another interaction; prepare a fresh change",
        ));
    }
    Ok(())
}

/// Every input to adapter presentation, except mutable status/receipt fields.
/// A cached rendering grants no authority: source integrity, current revision,
/// proposal status, exact arguments and locked publication checks remain required.
pub(super) fn argument_binding(context: &Context, proposal: &Proposal) -> String {
    crate::policy::fingerprint(
        json!([
            context.agent,
            proposal.id,
            proposal.base_digest,
            proposal.candidate_digest,
            proposal.base_metadata,
            proposal.candidate_metadata,
            proposal.comparison,
            proposal.reviewed_files,
        ])
        .to_string()
        .as_bytes(),
    )
}

pub(super) fn arguments(adapter: &dyn ReviewAdapter, proposal: &Proposal) -> Value {
    let _trace = crate::diagnostics::trace::span("approval.arguments");
    let canonical = proposal.apply_arguments();
    present_arguments(adapter, proposal, &canonical)
}

fn present_arguments(adapter: &dyn ReviewAdapter, proposal: &Proposal, canonical: &Value) -> Value {
    present_captured_arguments(
        adapter,
        canonical,
        &confirmation::summary(proposal, canonical),
    )
}
fn present_captured_arguments(
    adapter: &dyn ReviewAdapter,
    canonical: &Value,
    summary: &str,
) -> Value {
    let mut value = adapter.apply_arguments(canonical, summary);
    // Full installed inventories can duplicate dozens of unchanged packs.
    // Leave room for review metadata while retaining every material change.
    if !crate::json::fits(&value, super::INLINE_POLICY_BYTES - 3 * 1024)
        && let Some(packs) = value
            .get_mut("review")
            .and_then(|review| review.get_mut("packs"))
            .and_then(Value::as_object_mut)
    {
        let affected: std::collections::BTreeSet<_> = canonical["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|change| change["kind"] == "pack")
            .filter_map(|change| change["id"].as_str())
            .collect();
        for (side, total) in [("before", "before_total"), ("after", "after_total")] {
            if let Some(rows) = packs.get_mut(side).and_then(Value::as_array_mut) {
                let count = rows.len();
                rows.retain(|row| row["id"].as_str().is_some_and(|id| affected.contains(id)));
                if rows.len() < count {
                    packs.insert(total.into(), json!(count));
                }
            }
        }
    }
    crate::review::model::redact(&mut value);
    value
}
pub(super) fn present_cached_proposal(
    context: &Context,
    proposal: &Proposal,
    data: &mut Value,
    canonical: &Value,
    summary: &str,
) -> Result<(), Error> {
    if proposal.status == "pending" && crate::review::proposal_lifecycle::owns(proposal, context) {
        let adapter = crate::agents::review::for_context(context);
        data["apply_arguments"] = present_captured_arguments(adapter, canonical, summary);
        if adapter.confirmation() == Confirmation::Form {
            proposal_guidance(adapter, canonical, data);
            // The caller cuts the rules to a preview before its own final
            // bound, so the complete list must not count here.
            let rules = data
                .as_object_mut()
                .and_then(|object| object.remove("rules"));
            bound_proposal_result(context, proposal, data)?;
            if let Some(rules) = rules {
                data["rules"] = rules;
            }
        }
    }
    Ok(())
}

/// Build the response from the exact row already prepared by the workflow.
/// Formatting before persistence avoids a full project reload after saving it.
pub(super) fn proposal_result(context: &Context, proposal: &Proposal) -> Result<Value, Error> {
    let mut data = proposal.public();
    if proposal.status != "pending" || !crate::review::proposal_lifecycle::owns(proposal, context) {
        data.as_object_mut()
            .map(|object| object.remove("apply_arguments"));
        data["next_action"] = json!(
            "This review is closed or belongs to another interaction. Inspect its outcome; if still authorized, prepare fresh with a new idempotency_key or supersedes_proposal_id. Never retry a declined offer without the user's request."
        );
        return Ok(data);
    }
    let canonical = data["apply_arguments"].take();
    let adapter = crate::agents::review::for_context(context);
    data["apply_arguments"] = present_arguments(adapter, proposal, &canonical);
    proposal_guidance(adapter, &canonical, &mut data);
    bound_proposal_result(context, proposal, &mut data)?;
    // Refuse here, before anything is saved or superseded, when the form could
    // never open. Inline arguments don't bound it: it also shows private
    // connection settings.
    if adapter.confirmation() == Confirmation::Form {
        let changed =
            crate::review::publication::mcp_changed(&proposal.base_candidate, &proposal.candidate)?;
        super::confirmation_form(context, proposal, changed, super::ReviewRoute::Proposal)?;
    }
    Ok(data)
}

fn proposal_guidance(adapter: &dyn ReviewAdapter, canonical: &Value, data: &mut Value) {
    if let Some(headline) = confirmation::headline(&canonical["changes"]) {
        data["change_summary"] = json!(headline);
    }
    // Hosts may show the model only structured data; it carries the activation route.
    data["next_action"] = json!(adapter.guidance().proposed);
}

/// Route a change whose arguments don't fit inline to Shield's own form. Hosts
/// that approve the tool call itself need those arguments, so they get no route.
pub(super) fn offer_form_review(context: &Context, proposal: &Proposal, data: &mut Value) -> bool {
    if crate::agents::review::for_context(context).confirmation() != Confirmation::Form
        || proposal.status != "pending"
        || !crate::review::proposal_lifecycle::owns(proposal, context)
    {
        return false;
    }
    // The form route reconstructs and validates the exact retained arguments.
    data.as_object_mut()
        .map(|object| object.remove("apply_arguments"));
    data["review_action"] = json!({"tool":"policy_review","arguments":{"proposal_id":proposal.id}});
    data["next_action"] = json!(
        "Inactive change prepared. Call policy_review with the proposal_id for human confirmation."
    );
    true
}

fn bound_proposal_result(
    context: &Context,
    proposal: &Proposal,
    data: &mut Value,
) -> Result<(), Error> {
    // Leave room for candidate handles and policy_show's inspection links. Form
    // hosts also link the changes report and can route a larger review instead.
    let form = crate::agents::review::for_context(context).confirmation() == Confirmation::Form;
    let limit = super::INLINE_POLICY_BYTES - if form { 2048 } else { 1024 };
    // An approval payload that alone exceeds the budget cannot be made to fit
    // by dropping optional evidence. Select the form route before bounding it.
    if form
        && !crate::json::fits(&data["apply_arguments"], limit)
        && offer_form_review(context, proposal, data)
    {
        return super::bound_policy_result_at(data, limit);
    }
    let result = super::bound_policy_result_at(data, limit);
    if !matches!(result, Err(Error::Policy(crate::policy::Error::Limit))) {
        return result;
    }
    if offer_form_review(context, proposal, data) {
        return super::bound_policy_result_at(data, limit);
    }
    Err(review_too_large(proposal))
}

/// Refuse a review that exceeds a size limit, with a route that can work: one
/// pack's change can't be split, so only the terminal can show it.
pub(super) fn review_too_large(proposal: &Proposal) -> Error {
    Error::Invalid(match proposal.operation.as_str() {
        "pack_add" => {
            "proposal_review_too_large: The pack's complete approval review exceeds this host's limit. A single pack cannot be split. The user can review it in the operator terminal with shield pack add."
        }
        "pack_update" if updated_direct_packs(proposal) > 1 => {
            "proposal_review_too_large: The approval review of these pack updates exceeds this host's limit. Call pack_update with one reference at a time and review each update separately."
        }
        "pack_update" => {
            "proposal_review_too_large: The pack update's complete approval review exceeds this host's limit. A single pack cannot be split. The user can review it in the operator terminal with shield pack update followed by this pack's reference, which status lists under pack_updates; without a reference that command updates every direct pack."
        }
        _ => {
            "proposal_review_too_large: The approval review exceeds this host's limit. Split the changes into smaller proposals and review each separately."
        }
    })
}

/// Direct packs whose version the proposal changes; dependencies follow them.
fn updated_direct_packs(proposal: &Proposal) -> usize {
    let before = proposal.base_metadata["installed"]
        .as_array()
        .map_or_default(Vec::as_slice);
    proposal.candidate_metadata["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["direct"] != false
                && before.iter().any(|old| {
                    old["selector"] == row["selector"] && old["version"] != row["version"]
                })
        })
        .count()
}

/// Project canonical operator results onto the requesting adapter's wire view.
/// The persisted proposal and CLI output remain independent of host presentation.
pub(super) fn present(context: &Context, data: &mut Value) -> Result<(), Error> {
    let adapter = crate::agents::review::for_context(context);
    if !adapter.readable_arguments() {
        return Ok(());
    }
    if data.get("apply_arguments").is_none() {
        return Ok(());
    }
    // Presentation is read-only: check enrollment and hydrate only the selected
    // retained proposal. Activation still uses validate's full policy checks.
    let store =
        crate::review::storage::Store::inspect(std::path::Path::new(&context.project_root))?;
    let (mut state, _) = store.read_diagnostic_checkpoint()?;
    state.check_inspection(context)?;
    let proposal = state
        .proposals
        .iter_mut()
        .find(|p| data["proposal_id"] == p.id)
        .ok_or(Error::Missing)?;
    store.hydrate_proposal(proposal)?;
    data["apply_arguments"] = arguments(adapter, proposal);
    Ok(())
}
