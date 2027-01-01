//! Canonical project MCP tools with connection-owned diagnostic and paging evidence.
mod apply;
mod confirmation;

/// Administrative commands with a non-applying inspection mode.
pub(crate) const PREVIEWS: &[&str] = &["mcp_setup"];
mod connection_review;
pub(in crate::review) mod diagnostics;
mod documentation;
mod elicitation;
mod inspection;
mod operator;
mod pack_info;
#[cfg(unix)]
mod patch_prepare;
mod schemas;
pub(in crate::review) mod suggestions;
#[cfg(test)]
mod tests;
mod views;
use super::{CapacityKind, Checkpoint, Context, Error, approvals, changes, history, project};
use super::{packs, registries};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub(crate) use elicitation::PackQuestion;
pub(crate) use elicitation::Question;
pub(crate) use packs::installation::Installation as PackUpdatePlan;

pub(crate) fn capture_pack_update(
    context: &Context,
    reference: Option<&str>,
) -> Result<PackUpdatePlan, Value> {
    PackUpdatePlan::update(context, reference).map_err(|error| question_error(context, &error))
}

pub(crate) fn pack_update_worker_unavailable(context: &Context, reason: &str) -> Value {
    refused(
        context,
        "worker_unavailable",
        &format!(
            "{reason} Retry pack_update in this connection to prepare it in the resident Shield server. Use Shield doctor for diagnostics."
        ),
        Some("doctor"),
    )
}
pub(super) use operator::list as operator_list;
pub(super) use operator::{Diagnostic, diagnostic as operator_diagnostic, docs as operator_docs};
pub(in crate::review) fn captured_summary(
    candidate: &Value,
    reviewed_files: bool,
    args: &Value,
) -> String {
    confirmation::captured_summary(candidate, reviewed_files, args)
}

pub(crate) fn question_error(context: &Context, error: &Error) -> Value {
    failure(context, error)
}

pub(crate) fn registry_input_discarded(context: &Context) -> Value {
    result_envelope(
        context,
        "registry_add",
        Ok(json!({"status":"discarded","committed":false})),
    )
}

pub(crate) fn registry_input_error(context: &Context, error: &Error) -> Value {
    if matches!(error, Error::Overloaded) {
        return refused(
            context,
            "overloaded",
            "Registry details are at capacity. Finish an open form or call registry_add with a retained review_ref and discard: true, then retry.",
            Some("registry_add"),
        );
    }
    question_error(context, error)
}

/// Validate exact retained review bytes before showing a host confirmation.
pub(crate) struct PolicyConfirmation {
    pub(crate) proposal_id: String,
    pub(crate) message: String,
    web_claim: Option<Context>,
}

impl PolicyConfirmation {
    pub(crate) fn claim_web_offer(&self) -> Result<(), Error> {
        if let Some(context) = &self.web_claim {
            super::web_reviews::claim(context, &self.proposal_id)?;
        }
        Ok(())
    }
}

/// How an approval reached Shield.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ReviewRoute {
    /// The caller sent the approval arguments, which the host shows.
    Arguments,
    /// Shield's own review opens its form even where the host would otherwise
    /// approve through its native tool permission.
    Guided,
    /// As [`Self::Guided`], for a proposal the caller named only by ID.
    Proposal,
}

pub(crate) fn prepare_policy_confirmation(
    context: &Context,
    connection: &Connection,
    args: &Value,
    route: ReviewRoute,
) -> Result<Option<PolicyConfirmation>, Error> {
    let force_form = route != ReviewRoute::Arguments;
    let normalized = runtime_context(context)?;
    let context = &normalized;
    let confirmation = crate::agents::review::for_context(context).confirmation();
    let tool_permission = confirmation == crate::agents::review::Confirmation::ToolPermission;
    if !force_form
        && tool_permission
        && connection
            .views
            .lock()
            .map_err(|_| Error::Locked)?
            .connection_review(args)
            == Some(false)
    {
        return Ok(None);
    }
    let (state, id) = apply::validate(context, args)?;
    let Some(proposal) = state
        .proposals
        .iter()
        .find(|p| p.id == id && p.status == "pending")
    else {
        return Ok(None);
    };
    let changed = super::publication::mcp_changed(&proposal.base_candidate, &proposal.candidate)?;
    if !force_form && !changed && confirmation != crate::agents::review::Confirmation::Form {
        return Ok(None);
    }
    let message = confirmation_form(context, proposal, changed, route)?;
    // A tool-permission host's own prompt carries the save offer, and its hook
    // claimed it before dispatch; this connection form must not claim it again.
    Ok(Some(PolicyConfirmation {
        proposal_id: id,
        message,
        web_claim: (force_form || !tool_permission).then_some(normalized),
    }))
}

/// The complete text a person approves, or a refusal when it or its linked
/// report exceeds what the host can show.
fn confirmation_form(
    context: &Context,
    proposal: &super::model::Proposal,
    mcp_changed: bool,
    route: ReviewRoute,
) -> Result<String, Error> {
    let canonical = proposal.apply_arguments();
    let mut message = confirmation::message(proposal, &canonical);
    let form = crate::agents::review::for_context(context).confirmation()
        == crate::agents::review::Confirmation::Form;
    // The form shortens long lists. Link the complete change when the call
    // names only a proposal, so nothing else shows it. Other forms carry no
    // proposal ID or digest.
    if proposal.operation == "pack_update" || (form && route == ReviewRoute::Proposal) {
        let uri = super::reports::changes_uri(context, proposal);
        if form {
            let report = super::reports::changes_report(context, proposal, &canonical["changes"]);
            if !crate::mcp::review_report_fits(&uri, &report) {
                return Err(apply::review_too_large(proposal));
            }
        }
        message.push_str("\n\nFull changes: ");
        message.push_str(&uri);
    }
    if mcp_changed {
        message.push('\n');
        message.push_str(super::integrations::HOST_PATH_WARNING);
        // Local settings are deliberately absent from public changes and tool
        // arguments. This human form compares the retained values privately,
        // then labels masked additions, edits and removals without exposing them.
        let review = connection_review::projection(&proposal.base_candidate, &proposal.candidate)?;
        message.push_str("\n\nMCP connection settings (before and after):\n");
        message.push_str(
            &serde_json::to_string_pretty(&review)
                .map_err(|_| Error::Invalid("connection review encoding"))?,
        );
        message.push_str("\nThis approves the connection configuration and publication of its owned connection entries for registered agents. Unrelated settings and native hooks are preserved. Interrupted publication resumes automatically; a conflicting owned edit requires a fresh in-session review.");
    }
    if message.len() > 48 * 1024 {
        return Err(apply::review_too_large(proposal));
    }
    Ok(message)
}

pub(crate) fn review_arguments(context: &Context, reference: &str) -> Result<Value, Error> {
    let store = super::storage::Store::open(std::path::Path::new(&context.project_root))?;
    let mut state = store.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    let proposal = state
        .proposals
        .iter_mut()
        .find(|proposal| proposal.id == reference)
        .ok_or(Error::Missing)?;
    if !super::proposal_lifecycle::owns(proposal, context) {
        return Err(Error::Invalid(
            "this review belongs to another interaction; prepare a fresh change",
        ));
    }
    store.hydrate_proposal(proposal)?;
    Ok(apply::arguments(
        crate::agents::review::for_context(context),
        proposal,
    ))
}

pub(crate) fn validate_registry_inputs(context: &Context, binding: &str) -> Result<(), Error> {
    if changes::prepared_binding(&project::checkpoint(context)?) != binding {
        return Err(Error::StaleSnapshot);
    }
    Ok(())
}

/// Tool-permission hosts show their review before dispatching MCP. Check the
/// retained proposal and claim its web save offer at that native boundary.
/// `true` is an exact replay of an already applied review, needing no new prompt.
pub(crate) fn claim_native_web_review(
    context: &Context,
    agent: &str,
    args: &Value,
    session: Option<&str>,
) -> Result<bool, Error> {
    let store = super::storage::Store::open(std::path::Path::new(&context.project_root))?;
    let state = store.read_checkpoint()?;
    let adapter = crate::agents::find(agent).ok_or(Error::Invalid("unknown agent"))?;
    let Some(row) = state
        .proposals
        .iter()
        .find(|p| adapter.review().identifies(args, &p.id))
    else {
        return Ok(false);
    };
    if state.web_reviews.is_empty() {
        return Ok(false);
    }
    let mut context = context.clone();
    context.surface = "mcp".into();
    context.agent = Some(agent.into());
    context.session_id = row.provenance["session_id"].as_str().map(str::to_owned);
    context.connection_id = row.provenance["connection_id"].as_str().map(str::to_owned);
    let (state, id) = apply::validate(&context, args)?;
    if let Some(applied) = state
        .proposals
        .iter()
        .find(|p| p.id == id && p.status == "applied")
    {
        return Ok(state
            .web_reviews
            .iter()
            .any(|entry| super::web_reviews::linked(entry, applied)));
    }
    let row = state
        .proposals
        .iter()
        .find(|row| row.id == id)
        .ok_or(Error::Missing)?;
    // Only the validated row carries its changes; a proposal without web
    // allowances or review links has no save offer to claim.
    if !super::web_reviews::concerns(row) {
        return Ok(false);
    }
    if let Some(session) = session {
        super::web_reviews::link_native(&context, session, &id, &row.apply_arguments()["changes"])?;
    }
    if adapter.review().confirmation() == crate::agents::review::Confirmation::ToolPermission {
        super::web_reviews::claim(&context, &id)?;
    }
    Ok(false)
}

/// Present the exact stored request(s) whose pending decision or unused grant is revoked.
pub(crate) fn deny_confirmation(context: &Context, args: &Value) -> Result<String, Error> {
    fields(args, &["request_id", "request_ids"])?;
    let (ids, plural) = super::batch::extract_targets(
        args,
        "request_id",
        "request_ids",
        super::batch::MAX_REQUEST_ITEMS,
    )?
    .ok_or(Error::Invalid("supply request_id or request_ids"))?;
    let mut views = Vec::with_capacity(ids.len());
    for id in &ids {
        let (_, request) = approvals::request_view(context, id)?;
        if request["terminal"] == true {
            return Err(Error::Invalid("request is terminal"));
        }
        views.push(request);
    }
    let message = if !plural && views.len() == 1 {
        format!(
            "Deny this pending request or revoke its unused grant?\n{}",
            serde_json::to_string_pretty(&views[0])
                .map_err(|_| Error::Invalid("request review encoding"))?
        )
    } else {
        format!(
            "Deny these {} pending requests or revoke their unused grants?\n{}",
            views.len(),
            serde_json::to_string_pretty(&views)
                .map_err(|_| Error::Invalid("request review encoding"))?
        )
    };
    if message.len() > 48 * 1024 {
        return Err(Error::Invalid(
            "request review exceeds the in-session form bound; reduce the reviewed group",
        ));
    }
    Ok(message)
}

/// The history entries `history_list` selects with `filters`, each in full as
/// `history_show` returns it.
#[cfg(test)]
pub(crate) fn shown_history(context: &Context, mut filters: Value) -> Vec<Value> {
    let connection = Connection::new("shown-history".into());
    filters["limit"] = json!(100);
    let listed = call(context, &connection, "history_list", &filters, &|| Ok(()));
    listed["data"]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("history entries: {listed}"))
        .iter()
        .map(|row| {
            let args = json!({"entry_id":row["entry_id"]});
            call(context, &connection, "history_show", &args, &|| Ok(()))["data"].clone()
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn initialize_fixture(
    root: &std::path::Path,
    bundle: &crate::configuration::Bundle,
) -> Context {
    let candidates = std::collections::BTreeMap::from([("project".into(), json!(bundle))]);
    let revision = crate::configuration::Evaluator::new(super::snapshots(&candidates).unwrap())
        .unwrap()
        .revision()
        .to_owned();
    super::storage::Store::initialize_active(
        root,
        candidates,
        &revision,
        json!({"sources":{},"default":null,"installed":[],"projection":null}),
    )
    .unwrap();
    super::open(root).unwrap()
}

#[cfg(test)]
pub(crate) fn register_fixture(context: &Context, source: &std::path::Path) {
    super::settings::registries_fixture(context, |registries| {
        registries.sources.insert(
            "fixture".into(),
            canonic_registry_kit::source::Source::local(source).unwrap(),
        );
    });
}

#[cfg(test)]
pub(crate) fn interrupted_setup_fixture(context: &Context, agent: &str) {
    let root = std::path::Path::new(&context.project_root);
    let metadata =
        super::project::metadata(&super::project::checkpoint(context).expect("fixture checkpoint"));
    let plan = super::integrations::setup::prepare(
        root,
        &metadata,
        super::integrations::IntegrationChoice::agent(agent),
    )
    .expect("fixture setup")
    .expect("setup plan");
    super::storage::Store::open(root)
        .expect("fixture store")
        .update_checkpoint(context, &|| Ok(()), |state| {
            state.operator["integration_pending"] = json!(plan);
            Ok(json!({}))
        })
        .expect("confirmed pending setup");
    super::integrations::publish(root, &plan).expect("partial shared publication");
}

/// An MCP refusal whose recovery differs from the shared review error's.
struct Refusal {
    code: &'static str,
    message: &'static str,
    route: Option<&'static str>,
}

/// Only the proposing connection may withdraw; review belongs to the operator.
const FOREIGN_WITHDRAWAL: Refusal = Refusal {
    code: "operator_review_required",
    message: "Only the proposing interaction can withdraw this live review. Inspect it with policy_show; if still needed, prepare a fresh change in this session. Do not send the user to a proposal queue",
    route: Some("policy_show"),
};

/// `request_approve` reached without the person's answer: the host showed no form.
const REQUEST_CONFIRMATION: Refusal = Refusal {
    code: "operator_review_required",
    message: "The user must accept Shield's confirmation form for this request, and this host did not show it. This session's host settings control prompts; request_approve accepts the same arguments when confirmation is available",
    route: None,
};

const SESSION_CONFIRMATION: Refusal = Refusal {
    code: "operator_review_required",
    message: "The user must accept Shield's session-grant confirmation form. This host cannot show the form under its current settings; retry requires confirmation support and a current candidate",
    route: None,
};

pub(crate) const SESSION_REVOCATION_UNAVAILABLE: &str = "Revocation confirmation is unavailable. The current grant terms still apply. The user can run shield session grant revoke with the grant or proposal ID in a terminal.";

const SESSION_REVOCATION_CONFIRMATION: Refusal = Refusal {
    code: "operator_review_required",
    message: SESSION_REVOCATION_UNAVAILABLE,
    route: None,
};

/// A loosening `session_mode_set` reached without the person's answer.
const MODE_CONFIRMATION: Refusal = Refusal {
    code: "operator_review_required",
    message: "The user must accept Shield's confirmation form to loosen this session's mode, and this host did not show it. The mode is unchanged. Host settings control prompts; `shield session mode set` with this session_ref provides a separate operator confirmation route",
    route: None,
};

/// A shared review error, or an MCP refusal with its own recovery.
enum Failure {
    Review(Error),
    SetupApprovalRequired(Value),
    Refused(&'static Refusal),
    /// Deferrals survive reconnects, so the bound refuses instead of forgetting one.
    DeferralsFull,
    Documentation(canonic_mcp_kit::docs::DocsError),
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Review(error)
    }
}
impl From<crate::policy::Error> for Failure {
    fn from(error: crate::policy::Error) -> Self {
        Self::Review(error.into())
    }
}

/// A retained administrative plan, kept until it is answered, discarded or its
/// connection ends; age never discards it.
type AdminReview = (String, super::admin::Prepared);

pub(crate) struct Connection {
    owner: Mutex<Option<super::proposal_lifecycle::Lease>>,
    views: Mutex<views::Views>,
    admin: Mutex<BTreeMap<u64, AdminReview>>,
    admin_sequence: std::sync::atomic::AtomicU64,
}
pub(crate) fn needs_runtime(name: &str, args: &Value) -> bool {
    schemas::writes_review_state(name)
        || name == "policy_evaluate" && args.get("candidate_id").is_none_or(Value::is_null)
}
/// A connection's context for a call that uses the project's runtime: the
/// folder's current review state, converted from an earlier format first. A
/// folder is its files, so the connection follows whatever state the folder
/// holds now rather than the one it found when it started.
pub(crate) fn runtime_context(context: &Context) -> Result<Context, Error> {
    let root = std::path::Path::new(&context.project_root);
    // Read-only when the state is current and is the one this connection has;
    // only a conversion or recreated state opens it for writing.
    let (state, pending) = super::storage::Store::inspect(root)?.read_diagnostic_checkpoint()?;
    if !pending && state.project_id == context.project_id {
        state.check(context)?;
        state.check_operations()?;
        return Ok(context.clone());
    }
    let opened = super::open(root)?;
    if opened.project_root != context.project_root {
        return Err(Error::Invalid("project folder changed; reconnect Shield"));
    }
    let mut current = context.clone();
    current.project_id = opened.project_id;
    Ok(current)
}

impl Connection {
    pub(crate) fn enrolled(context: &Context) -> Result<Self, Error> {
        let views = views::Views::new(
            context
                .connection_id
                .clone()
                .ok_or(Error::Invalid("connection identity required"))?,
        );
        let (state, _) =
            super::storage::Store::inspect(std::path::Path::new(&context.project_root))?
                .read_diagnostic_checkpoint()?;
        state.check(context)?;
        Ok(Self {
            owner: Mutex::new(None),
            views: Mutex::new(views),
            admin: Mutex::new(BTreeMap::default()),
            admin_sequence: std::sync::atomic::AtomicU64::new(0),
        })
    }
    #[cfg(test)]
    pub(crate) fn new(seed: String) -> Self {
        Self {
            owner: Mutex::new(None),
            views: Mutex::new(views::Views::new(seed)),
            admin: Mutex::new(BTreeMap::default()),
            admin_sequence: std::sync::atomic::AtomicU64::new(0),
        }
    }
    fn ensure_owner(&self, context: &Context) -> Result<(), Error> {
        let Some(id) = &context.connection_id else {
            return Ok(());
        };
        let mut owner = self.owner.lock().map_err(|_| Error::Locked)?;
        if let Some(owner) = owner.as_ref() {
            if owner.root != context.project_root || owner.connection != *id {
                return Err(Error::Invalid(
                    "connection ownership differs from registration",
                ));
            }
        } else {
            *owner = Some(super::proposal_lifecycle::Lease::new(context)?);
        }
        Ok(())
    }
}

fn admin_key(name: &str, args: &Value) -> String {
    crate::policy::fingerprint(json!([name, args]).to_string().as_bytes())
}

/// Mutating calls resume only a previously human-confirmed plan.
/// Explicit conflict review/cancellation must inspect that plan before writes.
#[cfg(test)]
pub(crate) fn resume_setup(context: &Context, name: &str, args: &Value) -> Result<bool, Error> {
    resume_setup_checked(context, name, args, &|| Ok(()))
}

pub(crate) fn resume_setup_checked(
    context: &Context,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Result<bool, Error> {
    if !schemas::writes_review_state(name)
        || (name == super::setup::TOOL && !setup_resume_only(name, args))
        || (name == "mcp_setup"
            && (!args["pending"].is_null()
                || args["dry_run"] == true
                || !args["project"].is_null()))
    {
        return Ok(false);
    }
    super::integrations::setup::resume_for_checked(
        context,
        setup_resume_only(name, args),
        checkpoint,
    )
}

pub(crate) fn setup_resume_only(name: &str, args: &Value) -> bool {
    matches!(name, "mcp_setup" | super::setup::TOOL) && args == &json!({})
}

pub(crate) fn setup_resume_status(
    context: &Context,
    connection: &Connection,
    name: &str,
    error: Option<&Error>,
    checkpoint: Checkpoint<'_>,
) -> Value {
    let mut value = call_with_bound_confirmation(
        context,
        connection,
        "status",
        &json!({}),
        checkpoint,
        false,
        None,
    );
    if let Some(error) = error {
        value["data"]["setup_error"] = json!(error.to_string());
        if name == super::setup::TOOL {
            value["data"]["next_action"] = json!(
                "Call mcp_setup with pending: review to inspect the conflict, or pending: cancel to review cancellation."
            );
            value["data"]["pending_setup"] = json!({"review":{"tool":"mcp_setup","arguments":{"pending":"review"}},"cancel":{"tool":"mcp_setup","arguments":{"pending":"cancel"}}});
        }
    } else if name == super::setup::TOOL && value["data"].is_object() {
        let status = value["data"].take();
        value["data"] = super::setup::receipt(
            std::path::Path::new(&context.project_root),
            status,
            "resumed",
        );
    }
    value
}

pub(crate) fn discard_admin(connection: &Connection, binding: u64) {
    if let Ok(mut pending) = connection.admin.lock() {
        pending.remove(&binding);
    }
}

#[derive(Debug)]
pub(crate) struct AdminConfirmationError {
    error: Box<Error>,
    setup_action: Option<Value>,
}

impl From<Error> for AdminConfirmationError {
    fn from(error: Error) -> Self {
        Self {
            error: Box::new(error),
            setup_action: None,
        }
    }
}

/// Retain the exact administrative plan while the host obtains the person's answer.
pub(crate) fn admin_confirmation(
    context: &Context,
    connection: &Connection,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Result<Option<(String, u64)>, AdminConfirmationError> {
    if !super::admin::supports(name) {
        return Ok(None);
    }
    let normalized = runtime_context(context)?;
    let context = &normalized;
    if (name == "mcp_setup" && args["dry_run"] == true)
        || crate::agents::review::for_context(context).confirmation()
            == crate::agents::review::Confirmation::Terminal
    {
        return Ok(None);
    }
    checkpoint().map_err(Error::from)?;
    {
        let pending = connection.admin.lock().map_err(|_| Error::Locked)?;
        if pending.len() >= 8 {
            return Err(Error::Overloaded.into());
        }
    }
    let prepared = super::admin::prepare(context, name, args, checkpoint)?;
    let reconciled = !prepared.needs_review();
    let message = if reconciled {
        String::new()
    } else {
        super::operator::administrative_review(prepared.review_ref(), &context.project_root)
            .form()
            .map_err(|error| AdminConfirmationError {
                error: Box::new(error),
                setup_action: prepared.setup_operator_action(),
            })?
    };
    checkpoint().map_err(Error::from)?;
    let key = admin_key(name, args);
    let mut pending = connection
        .admin
        .lock()
        .map_err(|_| Error::Invalid("administrative review state invalid"))?;
    if pending.len() >= 8 {
        return Err(Error::Overloaded.into());
    }
    let id = connection
        .admin_sequence
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    pending.insert(id, (key, prepared));
    Ok((!reconciled).then_some((message, id)))
}

fn admin_call(
    context: &Context,
    connection: &Connection,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
    binding: Option<u64>,
) -> Result<Value, Failure> {
    let approval_required = |prepared: &super::admin::Prepared| {
        prepared.setup_operator_action().map_or(
            Failure::Review(Error::ApprovalRequired),
            Failure::SetupApprovalRequired,
        )
    };
    let retained = if let Some(binding) = binding {
        connection
            .admin
            .lock()
            .map_err(|_| Error::Invalid("administrative review state invalid"))?
            .remove(&binding)
    } else {
        let mut pending = connection.admin.lock().map_err(|_| Error::Locked)?;
        let key = admin_key(name, args);
        let completed = pending.iter().find_map(|(id, (candidate, prepared))| {
            (candidate == &key && !prepared.needs_review()).then_some(*id)
        });
        completed.and_then(|id| pending.remove(&id))
    };
    if let Some((key, prepared)) = retained {
        if key != admin_key(name, args) {
            return Err(Error::StaleSnapshot.into());
        }
        if !confirmed && prepared.needs_review() {
            return Err(approval_required(&prepared));
        }
        return prepared.commit(context, checkpoint).map_err(Into::into);
    }
    if name == "mcp_setup" && args["dry_run"] == true {
        return Ok(super::admin::prepare(context, name, args, checkpoint)?.public_review());
    }
    if name == super::setup::TOOL && !confirmed {
        let prepared = super::admin::prepare(context, name, args, checkpoint)?;
        if !prepared.needs_review() {
            return prepared.commit(context, checkpoint).map_err(Into::into);
        }
        return Err(approval_required(&prepared));
    }
    Err(if confirmed {
        Error::StaleSnapshot.into()
    } else {
        Error::ApprovalRequired.into()
    })
}
#[cfg(test)]
pub(crate) fn call(
    context: &Context,
    connection: &Connection,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Value {
    call_with_confirmation(context, connection, name, args, checkpoint, false)
}

#[cfg(test)]
pub(crate) fn call_with_confirmation(
    context: &Context,
    connection: &Connection,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
) -> Value {
    call_with_bound_confirmation(context, connection, name, args, checkpoint, confirmed, None)
}

pub(crate) fn call_with_bound_confirmation(
    context: &Context,
    connection: &Connection,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
    binding: Option<u64>,
) -> Value {
    let target = match history_target(context, name, args) {
        Ok(target) => target,
        Err(error) => return failure(context, &error),
    };
    let context = target.as_ref().unwrap_or(context);
    let normalized = if documentation::handles(name) {
        None
    } else if needs_runtime(name, args) {
        match runtime_context(context) {
            Ok(context) => Some(context),
            Err(error) => return failure(context, &error),
        }
    } else {
        None
    };
    let context = normalized.as_ref().unwrap_or(context);
    let result = (|| -> Result<ToolData, Failure> {
        checkpoint()?;
        // Documentation never waits for connection state held by other calls.
        if documentation::handles(name) {
            return documentation::call(name, args, checkpoint)
                .map(ToolData::Raw)
                .map_err(Failure::Documentation);
        }
        #[cfg(unix)]
        if name == patch_prepare::TOOL {
            return Ok(ToolData::Raw(patch_prepare::call(
                context, args, checkpoint,
            )?));
        }
        if schemas::mutates(name) {
            connection.ensure_owner(context)?;
        }
        if super::admin::supports(name) {
            return Ok(ToolData::Raw(admin_call(
                context, connection, name, args, checkpoint, confirmed, binding,
            )?));
        }
        let mut views = connection
            .views
            .lock()
            .map_err(|_| Error::Invalid("connection state invalid"))?;
        if name == "policy_evaluate" {
            return Ok(ToolData::Projected(diagnostics::evaluate(
                context, &mut views, args, checkpoint,
            )?));
        }
        if name == "policy_compare" {
            return Ok(ToolData::Projected(diagnostics::compare(
                context, &mut views, args, checkpoint,
            )?));
        }
        let mut data = dispatch(context, &mut views, name, args, checkpoint, confirmed)?;
        if !matches!(
            name,
            "policy_propose"
                | "policy_show"
                | "pack_update"
                | "pack_remove"
                | "pack_configure"
                | "rule_add"
                | "rule_edit"
                | "rule_remove"
        ) && !name.starts_with("session_grant_")
            && !name.starts_with("session_mode_")
        {
            apply::present(context, &mut data)?;
        }
        Ok(ToolData::Raw(data))
    })();
    if name == "policy_apply"
        && let Err(Failure::Review(error)) = &result
        && let Some(outcome) = settle_apply_failure(context, args, error)
    {
        return outcome;
    }
    if let Err(Failure::Review(error)) = &result
        && super::admin::registration_conflict(error)
    {
        return registration_error(context, name, args, error);
    }
    result_envelope_data(context, name, result)
}

/// Pre-form failures and post-confirmation failures close through the same
/// writer-locked reconciliation, including a commit whose reply was lost.
pub(crate) fn settle_apply_failure(
    context: &Context,
    args: &Value,
    error: &Error,
) -> Option<Value> {
    let unsupported = crate::agents::review::for_context(context).confirmation()
        == crate::agents::review::Confirmation::Terminal;
    if matches!(
        error,
        Error::Missing
            | Error::Locked
            | Error::Io(_)
            | Error::WebReviewOffered
            | Error::Invalid(apply::ARGUMENTS_MISMATCH)
    ) || matches!(error, Error::ApprovalRequired) && !unsupported
    {
        return None;
    }
    let (status, reason) = match error {
        Error::StaleSnapshot => ("stale", "base_changed"),
        Error::ApprovalRequired => ("withdrawn", "unsupported_host"),
        Error::Cancelled | Error::Policy(crate::policy::Error::Interrupted) => {
            ("withdrawn", "cancelled")
        }
        _ => ("failed", "apply_failed"),
    };
    super::proposal_lifecycle::settle(context, args, status, reason)
        .ok()
        .filter(|outcome| {
            outcome["status"] == "applied"
                && !matches!(error, Error::Invalid(_) | Error::StateRecreated)
        })
        .map(|outcome| result_envelope(context, "policy_apply", Ok(outcome)))
}

pub(crate) fn policy_outcome(context: &Context, args: &Value, code: &str) -> Value {
    let status = if code == "approval_declined" {
        "rejected"
    } else {
        "withdrawn"
    };
    let outcome = super::proposal_lifecycle::settle(context, args, status, code);
    let mut value = result_envelope(context, "policy_apply", outcome.map_err(Failure::from));
    if value["error"].is_null() && value["data"]["status"] != "applied" {
        let message = if code == "approval_unavailable" {
            if matches!(context.agent.as_deref(), Some("gemini" | "agy")) {
                "This approval attempt is closed. This host did not provide Shield's confirmation form; in-session approval is unavailable."
            } else {
                "This approval attempt is closed. Host settings control confirmation prompts in this session (Codex: /permissions); a later authorized attempt requires fresh preparation and a new idempotency_key. Do not change host settings yourself."
            }
        } else if code == "approval_cancelled" {
            "The confirmation form closed without an answer; the host may not have shown it. Nothing was applied and this proposal is withdrawn. If the user still wants the change, propose it again with a new idempotency_key."
        } else {
            "This approval attempt is closed without applying. Active policy is unchanged; do not repeat a declined offer unless the user requests it."
        };
        value["error"] = json!({"code":code,"message":message,"operator_route":null});
    }
    value
}

enum ToolData {
    Raw(Value),
    Projected(diagnostics::Projected),
}

fn result_envelope(context: &Context, name: &str, result: Result<Value, Failure>) -> Value {
    result_envelope_data(context, name, result.map(ToolData::Raw))
}

fn result_envelope_data(context: &Context, name: &str, result: Result<ToolData, Failure>) -> Value {
    match result {
        Ok(data) => {
            let (mut data, projected) = match data {
                ToolData::Raw(data) => (data, None),
                ToolData::Projected(data) => {
                    let (value, redacted) = data.into_parts();
                    (value, Some(redacted))
                }
            };
            if name == "enable"
                && data["enforcement"] == "enabled"
                && (data["restart_required"] == true || data["repair_needed"] == true)
            {
                data["next"] = json!({"server":"shield","tool":"doctor","arguments":{},
                    "project":context.project_root,"command":"shield",
                    "argv":["--project",context.project_root,"doctor"]});
                data["next_action"] = json!(if data["restart_required"] == true {
                    "Native hooks already apply this setting. Reload the affected agents to refresh their cached permission rules, then use Shield doctor."
                } else {
                    "Use Shield doctor to check the affected integration."
                });
            } else if name == "disable"
                && data["enforcement"] == "disabled"
                && data["restart_required"] == true
            {
                data["next_action"] = json!(
                    "Native hooks already apply this setting. Reload the affected agents only to refresh their cached permission rules."
                );
            }
            super::reports::attach(context, name, &mut data);
            // Bundled public docs contain no runtime input. Redacting example
            // flags would corrupt their syntax and Markdown line structure.
            let redacted = if let Some(redacted) = projected {
                redacted
            } else if ["history_list", "history_show"].contains(&name) {
                super::history::redact_result(&mut data)
            } else {
                !documentation::handles(name) && super::model::redact(&mut data)
            };
            let redacted = redacted || data["redacted"] == true;
            // Report links are part of the response budget. Paged inspection
            // has its own bound and does not include the candidate digest here.
            if (prepares_review(name)
                || name == "policy_withdraw"
                || (name == "policy_show" && data["candidate_digest"].is_string()))
                && let Err(error) = bound_policy_result(&mut data)
            {
                return failure(context, &error);
            }
            // A reader that did not follow the files knows no revision.
            let revision = data
                .get("policy_revision")
                .filter(|revision| revision.as_str() != Some(""))
                .cloned()
                .unwrap_or(Value::Null);
            let missing = data.get("missing").cloned().unwrap_or_else(|| json!([]));
            let truncated = data
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut envelope = json!({"schema_version":1,"project_id":context.project_id,"policy_revision":revision,"data":null,"missing":missing,"truncated":truncated,"redacted":redacted,"error":null});
            envelope["data"] = data;
            envelope
        }
        Err(Failure::Review(error)) => {
            let mut value = admin_error(context, name, &error);
            if name.starts_with("session_grant_") && matches!(error, Error::StaleSnapshot) {
                value["error"]["operator_route"] = json!("session_grant_show");
                value["error"]["message"] = json!(
                    "This session candidate is no longer pending or current. Inspect session_grant_show; obtain fresh confirmation only while the task remains authorized. Do not retry a declined offer automatically. Only if the person explicitly asks to reconsider a still-current decline, use session_grant_reconsider and obtain fresh human confirmation."
                );
            }
            value
        }
        Err(Failure::SetupApprovalRequired(action)) => {
            let mut value = refused(
                context,
                "approval_unavailable",
                "The host could not present the Shield setup review. Ask the user to run the returned command in a terminal to review it.",
                Some("shield setup"),
            );
            value["error"]["operator_action"] = action;
            value
        }
        Err(Failure::Documentation(error)) => {
            let (code, message) = documentation::error_fields(&error);
            refused(context, code, &message, None)
        }
        Err(Failure::Refused(refusal)) => {
            refused(context, refusal.code, refusal.message, refusal.route)
        }
        Err(Failure::DeferralsFull) => refused(
            context,
            "capacity_reached",
            &format!(
                "Capacity reached for review deferrals: {max} retained, limit {max}. Deferral is advisory; no additional deferrals can be stored at this capacity",
                max = suggestions::MAX_DEFERRALS
            ),
            None,
        ),
    }
}

/// The error object of a cancelled call, for results built outside a call.
pub(crate) fn cancelled_error() -> Value {
    let (code, message) = error_fields(&Error::Cancelled);
    json!({"code":code,"message":message,"operator_route":null})
}

/// The evidence for arguments that do not match the tool's input schema,
/// naming where they differ so the agent can correct them.
pub(crate) fn invalid_arguments(context: &Context, tool: &str, path: &str, detail: &str) -> Value {
    let mut value = failure(
        context,
        &Error::Invalid("tool arguments do not match the input schema"),
    );
    let detail: String = detail
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect();
    let hint = if tool == "policy_propose" && path.ends_with(".cwd.exact") {
        ". cwd.exact takes a path-reference object. For project-root-only scope, use \"cwd\":{\"exact\":{\"root\":\"project\"}}. Preserve the intended path and exact operator; within also matches subdirectories."
    } else if tool == "request_approve" && path == "arguments" {
        ". Supply exactly one of request_id (one request) or request_ids (1-8 distinct requests)."
    } else if tool == "rule_list"
        && detail.contains("is not a supported field")
        && matches!(
            path,
            "arguments.limit"
                | "arguments.cursor"
                | "arguments.section"
                | "arguments.pack_selector"
                | "arguments.scope"
                | "arguments.query"
        )
    {
        ". Exact rule_ref lookups accept only rule_ref and optional candidate_id; omit paging (limit, cursor) and list filters."
    } else {
        ""
    };
    value["error"]["message"] = json!(format!(
        "Tool arguments do not match the input schema: {detail}{hint}"
    ));
    value
}

pub(crate) fn admin_route(name: &str) -> Option<&'static str> {
    Some(match name {
        "enable" => "shield enable",
        "disable" => "shield disable",
        "registry_add" => "shield registry add",
        "registry_remove" => "shield registry remove",
        "registry_default" => "shield registry default",
        "registry_trust" => "shield registry trust",
        "policy_reject" => "shield policy reject",
        "history_configure" => "shield history configure",
        "mcp_setup" => "shield mcp setup",
        super::setup::TOOL => "shield setup",
        _ => return None,
    })
}

pub(crate) fn admin_form_error(
    context: &Context,
    name: &str,
    args: &Value,
    refusal: &AdminConfirmationError,
) -> Value {
    let error = refusal.error.as_ref();
    let mut value = registration_error(context, name, args, error);
    if super::operator::administrative_form_refusal(error).is_some()
        && let Some(action) = refusal
            .setup_action
            .clone()
            .or_else(|| operator_action(context, name, args))
    {
        value["error"]["operator_route"] = json!(admin_route(name));
        value["error"]["operator_action"] = action;
    }
    value
}

fn operator_action(context: &Context, name: &str, arguments: &Value) -> Option<Value> {
    use std::path::Path;
    // Project setup must carry its resolved targets from the prepared plan.
    if name == super::setup::TOOL {
        return None;
    }
    let root = arguments["project"]
        .as_str()
        .unwrap_or(&context.project_root);
    let mut argv = vec![json!("--project"), json!(root)];
    argv.extend(
        admin_route(name)?
            .split_whitespace()
            .skip(1)
            .map(|word| json!(word)),
    );
    let mut action = json!({"command":"shield"});
    match name {
        "mcp_setup" => {
            for agent in arguments["agents"].as_array().into_iter().flatten() {
                argv.extend([json!("--agent"), agent.clone()]);
            }
            for flag in ["remove", "repair"] {
                if arguments[flag] == true {
                    argv.push(json!(format!("--{flag}")));
                }
            }
            if let Some(pending) = arguments.get("pending") {
                argv.extend([json!("--pending"), pending.clone()]);
            }
        }
        "registry_add" | "registry_remove" | "registry_default" | "registry_trust" => {
            if arguments["scope"] == "user" {
                argv.extend([json!("--scope"), json!("user")]);
            }
            argv.push(json!("--"));
            if let Some(names) = arguments["names"].as_array() {
                argv.extend(names.iter().cloned());
            } else {
                argv.push(arguments["name"].clone());
            }
            if let Some(location) = arguments["location"].as_str() {
                argv.push(if location.starts_with("https://") {
                    json!(location)
                } else {
                    json!(Path::new(root).join(location))
                });
            }
        }
        "history_configure" => {
            for field in ["enabled", "limit"] {
                if let Some(value) = arguments.get(field).filter(|value| !value.is_null()) {
                    argv.extend([json!(format!("--{field}")), json!(value.to_string())]);
                }
            }
            if arguments["purge"] == true {
                argv.push(json!("--purge"));
            }
        }
        "policy_reject" => {
            if let Some(reason) = arguments["reason"].as_str() {
                argv.push(json!(format!("--reason={reason}")));
            }
            argv.push(json!("--"));
            if let Some(ids) = arguments["proposal_ids"].as_array() {
                argv.extend(ids.iter().cloned());
            } else {
                argv.push(arguments["proposal_id"].clone());
            }
        }
        _ => {}
    }
    action["argv"] = json!(argv);
    Some(action)
}

fn registration_error(context: &Context, name: &str, args: &Value, error: &Error) -> Value {
    let mut value = admin_error(context, name, error);
    let inferred = if name == super::setup::TOOL
        && args.get("agents").is_none()
        && super::admin::registration_conflict(error)
    {
        project::checkpoint(context)
            .ok()
            .and_then(|state| {
                super::setup::agents(
                    std::path::Path::new(&context.project_root),
                    &project::metadata(&state),
                    &[],
                    context.agent.as_deref(),
                )
                .ok()
            })
            .map(|agents| json!(agents))
    } else {
        None
    };
    if matches!(name, "mcp_setup" | super::setup::TOOL)
        && super::admin::registration_conflict(error)
        && args["repair"] != true
        && args["remove"] != true
        && args["project"].is_null()
        && let Some([agent]) = args
            .get("agents")
            .or(inferred.as_ref())
            .and_then(Value::as_array)
            .map(Vec::as_slice)
        && matches!(agent.as_str(), Some("claude" | "codex"))
    {
        value["error"]["operator_route"] = json!("mcp_setup");
        value["error"]["retry_arguments"] = json!({"agents":[agent],"repair":true});
        value["error"]["message"] = json!(
            "Shield's native registration conflicts with the current files. Call mcp_setup with the returned retry_arguments to review an exact reconciliation in this session. The user must approve it; unrelated hooks and servers are preserved."
        );
    }
    value
}

pub(crate) fn admin_error(context: &Context, name: &str, error: &Error) -> Value {
    let mut value = failure(context, error);
    if admin_route(name).is_some() {
        if matches!(error, Error::ApprovalRequired) {
            if name == super::setup::TOOL {
                value["error"]["message"] = json!(
                    "This Shield setup change needs a human review. The host could not present it. Ask the user to review the returned command in a terminal."
                );
                return value;
            }
            value["error"]["operator_route"] = Value::Null;
            value["error"]["message"] = json!(
                "This administrative change requires supported in-session confirmation, which is unavailable. No change was applied."
            );
        } else if matches!(error, Error::StaleSnapshot) {
            value["error"]["operator_route"] = json!(name);
            value["error"]["message"] = json!(format!(
                "This administrative review expired or its inputs changed. Call {name} again to prepare a fresh review; the person must confirm it."
            ));
        }
    }
    value
}

pub(crate) fn session_mode_refusal(context: &Context, code: &str) -> Value {
    let mut result = failure(context, &Error::ApprovalRequired);
    let message = if code == "approval_declined" {
        "The mode change was declined. The session keeps its current mode. Ask again only if the user requests it."
    } else {
        "Mode confirmation is unavailable and the mode is unchanged. The user can run shield session mode set with this session_ref in a terminal."
    };
    result["error"] = json!({"code":code,"message":message,"operator_route":null});
    result
}

pub(super) fn failure(context: &Context, error: &Error) -> Value {
    let (code, mut message) = error_fields(error);
    let route = match error {
        Error::ApprovalRequired => {
            // The adapter's guidance is the recovery in both structured and text results.
            let adapter = crate::agents::review::for_context(context);
            message = adapter.guidance().required.into();
            if adapter.confirmation() == crate::agents::review::Confirmation::Terminal {
                None
            } else {
                Some("policy_apply")
            }
        }
        Error::StaleSnapshot => Some("policy_propose"),
        Error::StaleSetup => Some("mcp_setup"),
        // Its message names the replacing proposal; the next call is
        // policy_show, not corrected arguments.
        Error::Superseded { .. } => Some("policy_show"),
        Error::Io(_)
        | Error::PolicyFiles(_)
        | Error::PolicyFileConflict(_)
        | Error::PolicyRule { .. } => Some("doctor"),
        Error::Capacity { kind, .. } => kind.operator_route(),
        Error::CacheUnavailable => {
            message = "Shield cannot use its compiled policy folder. Call doctor and ask the user to fix the folder or choose another with shield mcp setup --cache-dir, then retry the original request.".into();
            Some("doctor")
        }
        Error::Dependency(canonic_registry_kit::resolution::Error::Unenrolled(_)) => {
            Some("registry_add")
        }
        _ => None,
    };
    let mut value = refused(context, code, &message, route);
    match error {
        Error::ApprovalFormTooLong { retry, remaining } => {
            value["error"]["retry_arguments"] = json!({"request_ids":retry});
            value["error"]["remaining_request_ids"] = json!(remaining);
        }
        Error::Ambiguous {
            alternatives,
            total,
            ..
        } => {
            value["error"]["alternatives"] = json!(alternatives);
            value["error"]["alternatives_total"] = json!(total);
        }
        Error::RequiredPack { pack, dependents } => {
            value["error"]["pack"] = json!(pack);
            value["error"]["dependents"] = json!(
                dependents
                    .iter()
                    .take(super::MAX_ALTERNATIVES)
                    .collect::<Vec<_>>()
            );
            value["error"]["dependents_total"] = json!(dependents.len());
        }
        _ => {}
    }
    value
}

fn refused(context: &Context, code: &str, message: &str, route: Option<&str>) -> Value {
    json!({"schema_version":1,"project_id":context.project_id,"policy_revision":null,"data":null,"missing":[],"truncated":false,"error":{"code":code,"message":message,"operator_route":route}})
}
const INLINE_POLICY_BYTES: usize = 16 * 1024;

fn bound_policy_result(data: &mut Value) -> Result<(), Error> {
    bound_policy_result_at(data, INLINE_POLICY_BYTES)
}

fn bound_policy_result_at(data: &mut Value, limit: usize) -> Result<(), Error> {
    // Hosts may truncate structuredContent too, even when the compatibility
    // text is compact. Keep the approval route inline; reports retain detail.
    if crate::json::fits(data, limit) {
        return Ok(());
    }
    for field in [
        "rules",
        "comparison",
        "authorization_events",
        "project_rules",
    ] {
        if data
            .as_object_mut()
            .is_some_and(|fields| fields.remove(field).is_some())
        {
            if !data["missing"].is_array() {
                data["missing"] = json!([]);
            }
            data["missing"]
                .as_array_mut()
                .ok_or(Error::Invalid("missing evidence metadata"))?
                .push(json!(field));
            data["truncated"] = json!(true);
            if crate::json::fits(data, limit) {
                return Ok(());
            }
        }
    }
    Err(crate::policy::Error::Limit.into())
}
/// The code and recovery-bearing message of a shared review error.
fn error_fields(error: &Error) -> (&'static str, String) {
    if let Error::PageItemTooLarge(_) = error {
        return ("item_too_large", error.to_string());
    }
    if let Error::Invalid(message) = error {
        for code in [
            "invalid_cursor",
            "session_unavailable",
            "unsupported_scope",
            "idempotency_conflict",
            "capacity_exceeded",
            "operator_review_required",
            "authorization_unavailable",
            "confirmation_review_too_large",
            "confirmation_review_requires_details",
            "proposal_review_too_large",
        ] {
            if let Some(detail) = message
                .strip_prefix(code)
                .and_then(|m| m.strip_prefix(": "))
            {
                return (code, detail.into());
            }
        }
    }
    if let Some((code, message)) = static_fields(error) {
        return (code, message.to_owned());
    }
    if let Some(mismatch) = error.engine_mismatch() {
        return (
            "policy_unavailable",
            format!(
                "Shield could not load the saved policy: {}. The user must act: {}. Retry after that",
                mismatch.error,
                mismatch.recovery()
            ),
        );
    }
    match error {
        Error::PolicyFiles(cause) => policy_unavailable(match cause.downcast_ref::<Error>() {
            Some(Error::Policy(error)) => error.to_string(),
            // A path inside the project, a validated rule ID and a static reason.
            Some(error @ Error::PolicyRule { .. }) => error.to_string(),
            Some(Error::Invalid(reason)) => (*reason).to_owned(),
            Some(Error::Io(error)) => format!("file access failed ({})", error.kind()),
            // Other causes, including a runtime error flattened to text, may
            // contain local paths or unfiltered details. Doctor owns diagnosis.
            _ => "policy files could not be read".into(),
        }),
        Error::PolicyFileConflict(files) => {
            policy_unavailable(format_args!("unresolved Git conflict markers in {files}"))
        }
        // A path inside the project, a validated rule ID and a static reason.
        Error::PolicyRule { .. } => policy_unavailable(error),
        Error::RequiredPack { pack, dependents } => (
            "dependency_required",
            format!(
                "Pack {pack} is required by {}. Keep it, or first remove the packs that depend on it; inspect them with pack_list",
                if dependents.is_empty() {
                    "other installed packs".into()
                } else {
                    let shown = &dependents[..dependents.len().min(super::MAX_ALTERNATIVES)];
                    super::alternatives_text(shown, dependents.len())
                }
            ),
        ),
        Error::Capacity {
            kind,
            pending,
            retained,
            limit,
        } => (
            "capacity_reached",
            capacity_message(*kind, *pending, *retained, *limit),
        ),
        // A registry or proposed pack artifact, not the saved policy.
        Error::Policy(engine @ crate::policy::Error::Engine { required, .. }) => (
            "unsupported_version",
            format!(
                "Shield: {engine}. Ask the user to install a Shield that satisfies {required} before retrying; do not retry with another reference to the same release"
            ),
        ),
        Error::RegistryRead(problem) => ("io_failure", registry_read_message(problem)),
        Error::ProjectMissing { .. } => ("project_not_found", project_missing_message(error)),
        Error::UnsupportedReleases(pack) => (
            "unsupported_version",
            format!(
                "No release of {pack} that this request allows supports this Shield version. Do not repeat this request until the user updates Shield; if it named an exact version, pack_info lists other releases"
            ),
        ),
        Error::Dependency(canonic_registry_kit::resolution::Error::Unenrolled(source)) => (
            "invalid_input",
            format!(
                "A dependency needs registry {}, which this project has not added. Call registry_add with its alias and source location to obtain the person's trust confirmation in this session, then retry the original pack request. Ask for the location if it is unknown; discovery does not grant trust",
                source.chars().take(256).collect::<String>()
            ),
        ),
        Error::Ambiguous { .. } => (
            "ambiguous_reference",
            format!("Ambiguous reference: {error}"),
        ),
        // Its recovery is in the message; it names no submitted text.
        Error::Grouped { .. } | Error::ApprovalFormTooLong { .. } => {
            ("invalid_input", format!("Shield: {error}"))
        }
        _ => ("invalid_input", invalid_input_message(error)),
    }
}

fn policy_unavailable(problem: impl std::fmt::Display) -> (&'static str, String) {
    (
        "policy_unavailable",
        format!(
            "Shield could not load the saved policy ({problem}). Use doctor to inspect the problem. Retry after it is resolved"
        ),
    )
}

/// The folder is the caller's own selector, which it can correct without the user.
fn project_missing_message(error: &Error) -> String {
    format!(
        "Shield: {error}. Check the worktree's location and that Shield is set up there, then retry with its current path, or omit project to read this connection's history"
    )
}

fn registry_read_message(problem: &str) -> String {
    format!(
        "Shield could not read the registry: {problem}. The policy files are unchanged. Retry the request; if it keeps failing, ask the user to check the connection, the registry's address and its host"
    )
}

fn capacity_message(kind: CapacityKind, pending: usize, retained: usize, limit: usize) -> String {
    let next = match kind {
        CapacityKind::Proposals => {
            "withdraw your own pending proposals you no longer need with policy_withdraw, or wait for other interactions to finish or expire"
        }
        CapacityKind::RetainedProposals => {
            "the retained outcome recovery window is full. Capacity returns as older closed outcomes leave their 24-hour recovery window"
        }
        CapacityKind::ReadRequests | CapacityKind::RunRequests => {
            "ask the user to review them with shield request list (or deny with shield request deny), then retry"
        }
    };
    format!(
        "Capacity reached for {}s: {pending} pending, {retained} retained, limit {limit}; {next}",
        kind.noun()
    )
}

/// Invalid-input messages; each names what to correct without submitted values.
fn invalid_input_message(error: &Error) -> String {
    match error {
        Error::HookOwnership(reason) => (*reason).to_owned(),
        Error::McpAliasConflict { .. } => format!(
            "{error}. Ask the user to restore an edited Shield entry, rename a different server, or remove only an obsolete entry. Then retry setup."
        ),
        Error::McpBinding { problem, .. } => format!("{error}. {}", problem.recovery()),
        Error::McpConfiguration { .. } => {
            format!("{error}. Ask the user to restore access to the file, then retry.")
        }
        // A Shield-issued proposal ID and a fixed next step.
        Error::Superseded { .. } => format!("Invalid input: {error}"),
        Error::CommandCoverage { .. } | Error::StateFormat { .. } | Error::StateCorrupt { .. } | Error::RuleLayer { .. } => {
            error.to_string()
        }
        Error::Policy(error @ (crate::policy::Error::McpDefaults { .. } | crate::policy::Error::Resolution { .. })) => {
            format!("Invalid input: {error}")
        }
        // Static reasons name what to correct; they carry no submitted text.
        Error::Invalid("invalid pack reference") => {
            "Invalid pack reference: use name, publisher/name or alias/publisher/name, optionally followed by @version (for example main/canonic/node); inspect installed pack:<uuid> selectors with pack_show".into()
        }
        Error::Invalid(reason) | Error::Policy(crate::policy::Error::Contract(reason)) => {
            format!("Invalid input: {reason}")
        }
        // Names from the schema. A position in the submitted rules means
        // nothing to the caller, because Shield renders them again.
        Error::Policy(crate::policy::Error::Schema(mismatch)) => {
            format!("Invalid input: {}", mismatch.clone().unplaced())
        }
        Error::Policy(crate::policy::Error::Capabilities(message)) => {
            format!("Invalid capability declarations: {message}")
        }
        Error::Policy(crate::policy::Error::DirectoryOptionConflict(message)) => {
            format!("Invalid input: {message}")
        }
        // Bounded selection and setting identifiers and a static reason; never a value.
        Error::Policy(crate::policy::Error::Binding {
            selection,
            setting,
            reason,
        }) => {
            let pack = if selection.is_empty() {
                String::new()
            } else {
                format!("pack {selection} ")
            };
            format!("Invalid input: {pack}setting {setting}: {reason}")
        }
        Error::Dependency(_) => "Pack dependencies could not be resolved under the requested versions and enrolled registries. Check them with pack_info and pack_list".into(),
        _ => "Request or retained state is invalid".into(),
    }
}

/// Errors whose message is fixed. Each carries the recovery, since hosts may
/// show the model only the structured result.
fn static_fields(error: &Error) -> Option<(&'static str, &'static str)> {
    Some(match error {
        Error::Policy(crate::policy::Error::ArtifactMismatch) => (
            "candidate_error",
            "Shield could not build a consistent pack candidate. The policy files were not changed; changing tool arguments is not a recovery for this error",
        ),
        Error::CandidateUnavailable => (
            "candidate_unavailable",
            "This handle is unavailable in this connection. Call status for current context, then request a fresh view",
        ),
        Error::InvalidCursor => (
            "invalid_cursor",
            "Invalid cursor. Restart the list without a cursor; keep the same tool and filters when following next_cursor",
        ),
        Error::Overloaded | Error::Locked => (
            "overloaded",
            "Shield is busy or at capacity. Wait for the current operation to finish, then retry or reconnect",
        ),
        Error::Missing => (
            "not_found",
            "The requested record is unavailable. List current records before selecting another ID",
        ),
        Error::AgentNotConnected => ("agent_not_connected", super::hook_approval::NOT_CONNECTED),
        Error::WebReviewOffered => (
            "web_review_offered",
            "This domain's save review was already offered in this session. Do not open another save prompt, including a narrower rule for this domain. Keep following active policy; exact one-time approval remains available, and the user can add a rule with `shield rule add`",
        ),
        // Replaced by the resolved adapter's guidance in `failure`.
        Error::ApprovalRequired => (
            "operator_review_required",
            "User approval is required to apply this proposal",
        ),
        Error::StaleSnapshot => (
            "stale_revision",
            "Policy or review context changed. Call status for fresh handles and reassess. Re-propose any still-needed change for fresh review, with a new idempotency_key if the original call set one. For a preparation task, submit the original concrete changes instead of the old preparation_task_id",
        ),
        Error::StaleSetup => (
            "stale_revision",
            "The interrupted setup no longer matches this project. Call mcp_setup with pending: cancel for human review. After cancellation, request the intended setup again under the current policy.",
        ),
        Error::StateRecreated => (
            "state_recreated",
            "This project's Shield state was recreated after this connection started. Ask the user to restart this agent session so Shield reconnects, then retry",
        ),
        Error::Cancelled | Error::Policy(crate::policy::Error::Interrupted) => (
            "cancelled",
            "The request was cancelled. Inspect current state before retrying a proposal or mutation",
        ),
        Error::Policy(crate::policy::Error::Limit)
        | Error::Dependency(canonic_registry_kit::resolution::Error::Limit) => (
            "budget_exceeded",
            "This request exceeded Shield's limits. Narrow the query or input before retrying",
        ),
        Error::Policy(crate::policy::Error::Contract(
            reason @ super::integrations::project_sources::UNSAVED_PACK,
        )) => ("io_failure", reason),
        Error::Io(_) => (
            "io_failure",
            "Project or registry I/O failed. Inspect doctor and ask the user to resolve the reported problem before retrying",
        ),
        Error::CacheUnavailable => (
            "cache_unavailable",
            "Compiled policy folder unusable; inspect doctor and ask the user to fix the folder, then retry",
        ),
        _ => return None,
    })
}
/// Status, bound to the active captured policy, or the doctor report.
fn status(context: &Context, views: &mut views::Views, doctor: bool) -> Result<Value, Error> {
    if doctor {
        let mut data = project::doctor(context)?;
        integration_recovery(context, &mut data);
        project::describe(&mut data, true);
        return Ok(data);
    }
    let mut data = project::paged_status(context)?;
    integration_recovery(context, &mut data);
    if let Some(session) = &context.session_project {
        data["session_project"] = json!({
            "project_root": session,
            "detail": "This server serves the project its --project names, not the project that holds the agent's session folder.",
            "next_action": "Restart the server without an absolute --project, or with --project naming the session's project, to review that project.",
        });
    }
    if data["checkpoint_upgrade_pending"] == true {
        data["policy_candidate_id"] = Value::Null;
        return Ok(data);
    }
    let id = match views.active_reference(context) {
        Ok(id) => id,
        Err(error) => {
            data["policy_candidate_id"] = Value::Null;
            data["diagnostic_snapshot"] = json!({"status":"unavailable","detail":error.to_string(),"next_action":"Retry an explicit policy inspection or evaluation to capture the active policy."});
            return Ok(data);
        }
    };
    // The handle is the policy the files hold, which requests follow.
    let captured = views.get(&id)?;
    data["policy_revision"] = json!(captured.revision());
    data["policy_candidate_id"] = json!(id);
    Ok(data)
}

fn integration_recovery(context: &Context, data: &mut Value) {
    if crate::agents::review::for_context(context).confirmation()
        == crate::agents::review::Confirmation::Terminal
        || !data["repair_route"]
            .as_str()
            .is_some_and(|route| route.starts_with("shield mcp setup"))
    {
        return;
    }
    let resume = super::integrations::setup_pending(&data["coverage"]);
    if !resume
        && data["coverage"]["host_integration"]["agent"]
            == super::integrations::host_definition::BOX.id
    {
        // The project outcome owns the retired publisher migration/removal action.
        return;
    }
    let args = if resume {
        json!({"pending":"review"})
    } else {
        let mut affected = ["installed_integrations", "registered_integrations"]
            .into_iter()
            .flat_map(|key| data["coverage"][key].as_array().into_iter().flatten())
            .filter(|row| row["status"] == "degraded")
            .filter_map(|row| row["agent"].as_str())
            .filter(|agent| {
                crate::agents::find(agent).is_some() || canonic_agent_kit::surface(agent).is_some()
            })
            .collect::<std::collections::BTreeSet<_>>();
        let host = &data["coverage"]["host_integration"];
        let host_status = host["status"].as_str();
        let hub = crate::review::integrations::host_definition::HUB.id;
        if let Some(id) = host["agent"].as_str().filter(|id| {
            *id == hub
                && (matches!(host_status, Some("degraded" | "missing" | "changed"))
                    || data["coverage"]["diagnostics"]
                        .as_array()
                        .is_some_and(|rows| {
                            rows.iter()
                                .any(|row| row.as_str().is_some_and(|text| text.contains("Hub ")))
                        }))
        }) {
            affected.insert(id);
        }
        if data["coverage"]["legacy_interceptor"]["status"] == "degraded" {
            affected.insert("claude");
        }
        if affected.is_empty() {
            return;
        }
        let conflict = data["coverage"]["hook_ownership_conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|agent| affected.contains(agent));
        if conflict
            && affected
                .iter()
                .all(|agent| matches!(*agent, "claude" | "codex"))
        {
            json!({"agents":affected,"repair":true})
        } else {
            json!({"agents":affected})
        }
    };
    data["repair_route"] = json!("mcp_setup");
    data["repair_arguments"] = args;
    if resume {
        data["pending_setup"] = json!({"review":{"tool":"mcp_setup","arguments":{"pending":"review"}},"cancel":{"tool":"mcp_setup","arguments":{"pending":"cancel"}},"authority":"Both actions require a fresh human confirmation; unrelated settings are preserved."});
    }
}

/// Tools with MCP-specific refusals first, then the shared review tools.
#[expect(
    clippy::too_many_lines,
    reason = "Top-level MCP tool dispatch keeps refusal and routing order together"
)]
fn dispatch(
    context: &Context,
    views: &mut views::Views,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
) -> Result<Value, Failure> {
    match name {
        "policy_defer" => {
            fields(
                args,
                &["intent", "constraints", "proposal_id", "idempotency_key"],
            )?;
            Ok(super::proposal_lifecycle::drafts::save(context, args)?)
        }
        "policy_draft_remove" => {
            fields(args, &["draft_id", "draft_ids"])?;
            let (ids, plural) = super::batch::extract_targets(
                args,
                "draft_id",
                "draft_ids",
                super::batch::MAX_ITEMS,
            )?
            .ok_or(Error::Invalid("supply draft_id or draft_ids"))?;
            if !plural && ids.len() == 1 {
                Ok(super::proposal_lifecycle::drafts::remove(context, &ids[0])?)
            } else {
                Ok(super::proposal_lifecycle::drafts::remove_many(
                    context, &ids,
                )?)
            }
        }
        "session_grant_show" | "session_grant_list" => {
            let shown = super::session_grants::show(context, args)?;
            Ok(super::session_grants::for_host(context, shown))
        }
        "session_grant_propose" => {
            let proposed = super::session_grants::propose(context, args)?;
            Ok(super::session_grants::for_host(context, proposed))
        }
        "session_grant_reconsider" => {
            let proposed = super::session_grants::reconsider(context, args)?;
            Ok(super::session_grants::for_host(context, proposed))
        }
        "session_grant_revoke" => {
            super::session_grants::revoke(context, args, confirmed).map_err(|error| match error {
                Error::ApprovalRequired => Failure::Refused(&SESSION_REVOCATION_CONFIRMATION),
                error => error.into(),
            })
        }
        "session_grant_approve" => {
            super::session_grants::apply(context, args, confirmed).map_err(|error| match error {
                Error::ApprovalRequired => Failure::Refused(&SESSION_CONFIRMATION),
                error => error.into(),
            })
        }
        "session_mode_show" => Ok(super::session_modes::show(context, args)?),
        "session_mode_set" => {
            super::session_modes::set(context, args, confirmed).map_err(|error| match error {
                Error::ApprovalRequired => Failure::Refused(&MODE_CONFIRMATION),
                error => error.into(),
            })
        }
        "policy_withdraw" => {
            fields(args, &["proposal_id", "proposal_ids"])?;
            let (ids, plural) = super::batch::extract_targets(
                args,
                "proposal_id",
                "proposal_ids",
                super::batch::MAX_REVIEW_ITEMS,
            )?
            .ok_or(Error::Invalid("supply proposal_id or proposal_ids"))?;
            if !plural && ids.len() == 1 {
                return inspection::withdraw(context, &ids[0], checkpoint);
            }
            // Preflight all proposal IDs exist and are owned before withdrawing any.
            let state = super::storage::Store::open(std::path::Path::new(&context.project_root))?
                .read_checkpoint()?;
            state.check(context)?;
            state.check_operations()?;
            for id in &ids {
                let row = state
                    .proposals
                    .iter()
                    .find(|p| p.id == *id)
                    .ok_or(Error::Missing)?;
                if !super::proposal_lifecycle::owns(row, context) {
                    return Err(Failure::Refused(&FOREIGN_WITHDRAWAL));
                }
            }
            let revision = state.policy_revision.clone();
            drop(state);
            let mut outcomes = Vec::with_capacity(ids.len());
            for id in ids {
                let result = match inspection::withdraw(context, &id, checkpoint) {
                    Ok(value) => Ok(value),
                    Err(Failure::Review(error)) => Err(error),
                    Err(Failure::Refused(_)) => Err(Error::ApprovalRequired),
                    Err(_) => Err(Error::Invalid("withdrawal failed")),
                };
                outcomes.push(super::batch::ItemOutcome { item: id, result });
            }
            Ok(super::batch::envelope(outcomes, Some(json!(revision))))
        }
        "review_defer" => {
            fields(args, &["session_id", "review_ids"])?;
            // Only the retained-deferral bound reports Overloaded here.
            suggestions::dismiss(
                context,
                Some(required(args, "session_id")?),
                &args["review_ids"],
                checkpoint,
            )
            .map_err(|error| match error {
                Error::Overloaded => Failure::DeferralsFull,
                error => error.into(),
            })?;
            Ok(json!({"status":"deferred","policy_changed":false,"review_ids":args["review_ids"]}))
        }
        "request_approve" => super::approvals::approve(context, args, confirmed, checkpoint)
            .map_err(|error| match error {
                Error::ApprovalRequired => Failure::Refused(&REQUEST_CONFIRMATION),
                error => error.into(),
            }),
        "request_deny" => {
            fields(args, &["request_id", "request_ids"])?;
            let (ids, plural) = super::batch::extract_targets(
                args,
                "request_id",
                "request_ids",
                super::batch::MAX_REQUEST_ITEMS,
            )?
            .ok_or(Error::Invalid("supply request_id or request_ids"))?;
            if !plural && ids.len() == 1 {
                return Ok(approvals::deny(context, &ids[0], confirmed)?);
            }
            // Preflight all IDs before denying any.
            for id in &ids {
                let (_, view) = approvals::request_view(context, id)?;
                if view["terminal"] == true {
                    return Err(Error::Invalid("request is terminal").into());
                }
            }
            let outcomes = ids
                .into_iter()
                .map(|id| super::batch::ItemOutcome {
                    result: approvals::deny(context, &id, confirmed),
                    item: id,
                })
                .collect();
            Ok(super::batch::envelope(outcomes, None))
        }
        _ => Ok(review_tool(
            context, views, name, args, checkpoint, confirmed,
        )?),
    }
}

/// Whether the tool only prepares a review for the user to apply, saved under
/// its arguments, so repeating an identical call returns that review.
pub(crate) fn prepares_review(name: &str) -> bool {
    matches!(
        name,
        "policy_propose"
            | "rule_add"
            | "rule_edit"
            | "rule_remove"
            | "pack_add"
            | "pack_update"
            | "pack_remove"
            | "pack_configure"
    )
}

/// Whether a tool asks for Shield's own approval or input form whenever its
/// call changes something. Configured approvals cannot turn those off.
pub(crate) fn confirms_itself(name: &str) -> bool {
    admin_route(name).is_some()
        || supports_guided_review(name)
        || prepares_review(name)
        || matches!(
            name,
            "policy_apply"
                | "policy_review"
                | "request_approve"
                | "request_deny"
                | "session_grant_approve"
                | "session_grant_revoke"
                | "session_mode_set"
        )
}

pub(crate) fn supports_guided_review(name: &str) -> bool {
    name == "registry_add" || (name != "policy_propose" && prepares_review(name))
}

#[expect(
    clippy::too_many_lines,
    reason = "Mutating review tools share one dispatch table and confirmation context"
)]
fn review_tool(
    context: &Context,
    views: &mut views::Views,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
    confirmed: bool,
) -> Result<Value, Error> {
    match name {
        "policy_apply" => apply::apply(context, args, checkpoint, confirmed, views),
        "pack_restore" => {
            fields(args, &[])?;
            project::restore_packs(&project::root(context), &context.fetcher, checkpoint)
        }
        "policy_propose" => propose(context, views, args, checkpoint),
        "pack_update" | "pack_remove" | "pack_configure" | "rule_add" | "rule_edit"
        | "rule_remove" => {
            fields(
                args,
                if name == "rule_remove" {
                    &[
                        "rule_id",
                        "rule_ids",
                        "layer",
                        "idempotency_key",
                        "agent_reason",
                    ]
                } else if name.starts_with("rule_") {
                    &[
                        "rule",
                        "rule_id",
                        "layer",
                        "idempotency_key",
                        "agent_reason",
                    ]
                } else if name == "pack_configure" {
                    &[
                        "reference",
                        "set",
                        "unset",
                        "override",
                        "clear_override",
                        "layer",
                        "idempotency_key",
                        "agent_reason",
                    ]
                } else if name == "pack_remove" {
                    &[
                        "reference",
                        "references",
                        "layer",
                        "idempotency_key",
                        "agent_reason",
                    ]
                } else {
                    &["reference", "references", "idempotency_key", "agent_reason"]
                },
            )?;
            let mut proposal = json!({});
            for key in ["idempotency_key", "agent_reason"] {
                if let Some(value) = args.get(key) {
                    proposal[key] = value.clone();
                }
            }
            if name == "pack_remove" {
                let (refs, _) = super::batch::extract_targets(
                    args,
                    "reference",
                    "references",
                    super::batch::MAX_REVIEW_ITEMS,
                )?
                .ok_or(Error::Invalid("supply reference or references"))?;
                if refs.len() == 1 {
                    let mut change = json!({"kind":"pack_remove","reference":refs[0]});
                    if let Some(layer) = args.get("layer") {
                        change["layer"] = layer.clone();
                    }
                    proposal["change"] = change;
                } else {
                    let changes: Vec<Value> = refs
                        .into_iter()
                        .map(|reference| {
                            let mut change = json!({"kind":"pack_remove","reference":reference});
                            if let Some(layer) = args.get("layer") {
                                change["layer"] = layer.clone();
                            }
                            change
                        })
                        .collect();
                    proposal["changes"] = json!(changes);
                }
                return propose(context, views, &proposal, checkpoint);
            }
            if name == "rule_remove" {
                let (ids, _) = super::batch::extract_targets(
                    args,
                    "rule_id",
                    "rule_ids",
                    super::batch::MAX_REVIEW_ITEMS,
                )?
                .ok_or(Error::Invalid("supply rule_id or rule_ids"))?;
                if ids.len() == 1 {
                    let mut change = json!({"kind":"rule_remove","rule_id":ids[0]});
                    if let Some(layer) = args.get("layer") {
                        change["layer"] = layer.clone();
                    }
                    proposal["change"] = change;
                } else {
                    let changes: Vec<Value> = ids
                        .into_iter()
                        .map(|rule_id| {
                            let mut change = json!({"kind":"rule_remove","rule_id":rule_id});
                            if let Some(layer) = args.get("layer") {
                                change["layer"] = layer.clone();
                            }
                            change
                        })
                        .collect();
                    proposal["changes"] = json!(changes);
                }
                return propose(context, views, &proposal, checkpoint);
            }
            if name == "pack_update" {
                if let Some((refs, _)) = super::batch::extract_targets(
                    args,
                    "reference",
                    "references",
                    super::batch::MAX_REVIEW_ITEMS,
                )? {
                    if refs.len() == 1 {
                        proposal["change"] = json!({"kind":"pack_update","reference":refs[0]});
                    } else {
                        let changes: Vec<Value> = refs
                            .into_iter()
                            .map(|reference| json!({"kind":"pack_update","reference":reference}))
                            .collect();
                        proposal["changes"] = json!(changes);
                    }
                } else {
                    proposal["change"] = json!({"kind":"pack_update"});
                }
                return propose(context, views, &proposal, checkpoint);
            }
            if !name.starts_with("rule_") {
                required(args, "reference")?;
            }
            if name == "pack_configure"
                && !["set", "unset", "override", "clear_override"]
                    .iter()
                    .any(|key| args.get(key).is_some())
            {
                return Err(Error::Invalid(
                    "supply settings for a settings form, or set, unset, override or clear_override",
                ));
            }
            let mut change = args.clone();
            for key in ["idempotency_key", "agent_reason"] {
                change.as_object_mut().and_then(|fields| fields.remove(key));
            }
            change["kind"] = json!(name);
            proposal["change"] = change;
            propose(context, views, &proposal, checkpoint)
        }
        "pack_search" | "pack_info" => discovery(context, name, args),
        _ => inspection_tool(context, views, name, args),
    }
}

/// Read-only listing and inspection tools.
#[expect(
    clippy::too_many_lines,
    reason = "Read-only inspection tools share pagination validation and dispatch"
)]
fn inspection_tool(
    context: &Context,
    views: &mut views::Views,
    name: &str,
    args: &Value,
) -> Result<Value, Error> {
    super::page::validate(context, name, args)?;
    match name {
        "policy_draft_list" => {
            fields(args, &["draft_id", "cursor", "limit"])?;
            if let Some(id) = text(args, "draft_id")? {
                return super::proposal_lifecycle::drafts::list(context, Some(id));
            }
            super::proposal_lifecycle::drafts::list_page(context, args)
        }
        "status" if args.get("readiness_agent").is_some() => readiness_status(context, views, args),
        "status" | "doctor" => {
            if args["compact"] == true {
                return compact_status(context, views, name, args);
            }
            fields(args, &["section", "cursor", "limit", "compact"])?;
            let data = status(context, views, name == "doctor")?;
            super::page::sections(context, name, args, data)
        }
        "pack_list" => {
            fields(args, &["reference", "cursor", "limit"])?;
            selector(args, "reference")?;
            let data = match text(args, "reference")? {
                Some(reference) => packs::show(context, reference)?,
                None => packs::list(context)?,
            };
            views::Views::page(context, name, args, data, "packs")
        }
        "pack_show" => {
            fields(args, &["reference", "references"])?;
            let (refs, plural) = super::batch::extract_targets(
                args,
                "reference",
                "references",
                super::batch::MAX_ITEMS,
            )?
            .ok_or(Error::Invalid("supply reference or references"))?;
            if !plural && refs.len() == 1 {
                packs::show(context, &refs[0])
            } else {
                let outcomes =
                    super::batch::parallel_map(&refs, |reference| packs::show(context, reference));
                Ok(super::batch::envelope(outcomes, None))
            }
        }
        "registry_list" => {
            fields(args, &["scope", "cursor", "limit"])?;
            registries::list_page(
                match text(args, "scope")? {
                    None | Some("project") => Some(context),
                    Some("user") => None,
                    Some(_) => return Err(Error::Invalid("scope must be project or user")),
                },
                args,
            )
        }
        "rule_list" => rules_tool(context, views, args),
        "policy_show" => {
            fields(
                args,
                &[
                    "proposal_id",
                    "section",
                    "agent",
                    "session_id",
                    "status",
                    "cursor",
                    "limit",
                ],
            )?;
            if args.get("proposal_id").is_some()
                && ["agent", "session_id", "status"]
                    .iter()
                    .any(|field| args.get(field).is_some())
            {
                return Err(Error::Invalid("proposal selection cannot include filters"));
            }
            inspection::policy(context, views, args)
        }
        "request_list" | "request_show" => {
            if name == "request_show" {
                fields(args, &["request_id", "request_ids"])?;
                let (ids, plural) = super::batch::extract_targets(
                    args,
                    "request_id",
                    "request_ids",
                    super::batch::MAX_ITEMS,
                )?
                .ok_or(Error::Invalid("supply request_id or request_ids"))?;
                if !plural && ids.len() == 1 {
                    let data = approvals::inspect(context, Some(&ids[0]))?;
                    return views::Views::page(context, name, args, data, "requests");
                }
                let outcomes =
                    super::batch::parallel_map(&ids, |id| approvals::inspect(context, Some(id)));
                return Ok(super::batch::envelope(outcomes, None));
            }
            fields(
                args,
                &[
                    "request_id",
                    "cursor",
                    "limit",
                    "session_id",
                    "approvable_only",
                ],
            )?;
            selector(args, "request_id")?;
            if args.get("request_id").is_none() {
                return approvals::list_page(context, args);
            }
            let data = approvals::inspect(context, text(args, "request_id")?)?;
            views::Views::page(context, name, args, data, "requests")
        }
        "history_list" | "history_show" => history_tool(context, name, args),
        "suggestion_list" => {
            fields(args, &["session_id", "cursor", "limit"])?;
            suggestions::list_page(context, args)
        }
        _ => Err(Error::Invalid("unknown tool")),
    }
}

fn compact_status(
    context: &Context,
    views: &mut views::Views,
    name: &str,
    args: &Value,
) -> Result<Value, Error> {
    fields(args, &["compact"])?;
    let data = if name == "doctor" {
        status(context, views, true)?
    } else {
        // No diagnostic handle or retained evaluator for a readiness check.
        project::paged_status(context)?
    };
    if data["state"] == "configured"
        && data["pending_approvals"] == 0
        && data["pending_configuration_total"] == 0
        && data["checkpoint_upgrade_pending"] != true
        && data["history"]["integrity"] != "incomplete"
        && data["settings_notices"].is_null()
        && data["coverage"]["advisories"].is_null()
    {
        return Ok(json!({"state":"configured","live_host_verification":"unchecked"}));
    }
    super::page::sections(context, name, &json!({}), data)
}

fn readiness_status(
    context: &Context,
    views: &mut views::Views,
    args: &Value,
) -> Result<Value, Error> {
    fields(args, &["readiness_agent"])?;
    let agent = required(args, "readiness_agent")?;
    if crate::agents::find(agent).is_none() {
        return Err(Error::Invalid("unknown readiness agent"));
    }
    let data = status(context, views, false)?;
    let installed = data["coverage"]["installed_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["agent"] == agent && row["surface"] == "native-hooks");
    let evidence = installed.map_or("missing", |row| {
        row["status"].as_str().unwrap_or("unchecked")
    });
    let policy = &data["enforcement_evidence"]["saved_policy"];
    let mut result = json!({"agent":agent,"enforcement":policy,
        "hooks":evidence,"live_host_verification":"unchecked"});
    if data["newer_shield"].is_object() {
        result["newer_shield"] = data["newer_shield"].clone();
    }
    if project::outdated(&data) {
        // A terminal doctor runs the installed Shield, so it cannot show this.
        result["next_action"] = json!(format!(
            "{} {}",
            data["summary"].as_str().unwrap_or_default(),
            data["next_action"].as_str().unwrap_or_default()
        ));
    } else if policy != "enabled"
        || evidence != "installed"
        || data["repair_needed"] == true
        || data["checkpoint_upgrade_pending"] == true
    {
        result["next"] = if data["next"].is_object() {
            data["next"].clone()
        } else {
            json!({"actor":"operator","project":context.project_root,
                "argv":["shield","--project",context.project_root,"doctor"]})
        };
    }
    Ok(result)
}

fn rules_tool(context: &Context, views: &mut views::Views, args: &Value) -> Result<Value, Error> {
    fields(
        args,
        &[
            "rule_ref",
            "candidate_id",
            "section",
            "pack_selector",
            "scope",
            "query",
            "cursor",
            "limit",
        ],
    )?;
    if args.get("rule_ref").is_some() {
        fields(args, &["rule_ref", "candidate_id"])?;
    } else {
        return inspection::rules_page(context, views, args);
    }
    let data = inspection::rules(
        context,
        views,
        args.get("rule_ref"),
        text(args, "candidate_id")?,
    )?;
    views::Views::page(context, "rule_list", args, data, "rules")
}

fn history_tool(context: &Context, name: &str, args: &Value) -> Result<Value, Error> {
    if name == "history_show" {
        fields(
            args,
            &[
                "project",
                "entry_id",
                "entry_ids",
                "section",
                "cursor",
                "limit",
            ],
        )?;
        let (ids, plural) =
            super::batch::extract_targets(args, "entry_id", "entry_ids", super::batch::MAX_ITEMS)?
                .ok_or(Error::Invalid("supply entry_id or entry_ids"))?;
        if !plural && ids.len() == 1 {
            return Ok(history_selection(
                context,
                args,
                history::page(context, name, args)?,
            ));
        }
        if args.get("section").is_some()
            || args.get("cursor").is_some()
            || args.get("limit").is_some()
        {
            return Err(Error::Invalid(
                "section, cursor and limit apply only to a single history entry",
            ));
        }
        let mut outcomes = history::show_many(context, name, &ids, args)?;
        for outcome in &mut outcomes {
            if let Ok(data) = &mut outcome.result {
                *data = history_selection(context, args, data.take());
            }
        }
        return Ok(super::batch::envelope(outcomes, None));
    }
    fields(
        args,
        &[
            "entry_id",
            "project",
            "denied",
            "approved",
            "decision",
            "agent",
            "session_id",
            "authorization_kind",
            "grant_id",
            "cursor",
            "limit",
        ],
    )?;
    selector(args, "entry_id")?;
    Ok(history_selection(
        context,
        args,
        history::page(context, name, args)?,
    ))
}

fn history_selection(context: &Context, args: &Value, mut data: Value) -> Value {
    if args.get("project").is_some() {
        data["project"] = json!(context.project_root);
        if let Some(route) = data["observations_list"].as_object_mut() {
            route.insert("project".into(), json!(context.project_root));
        }
        for row in data["entries"].as_array_mut().into_iter().flatten() {
            if let Some(route) = row["details"].as_object_mut() {
                route.insert("project".into(), json!(context.project_root));
            }
        }
    }
    data
}

/// Explicit, read-only history selection does not retarget this connection's
/// policy, approvals, administrative operations or subsequent calls.
fn history_target(context: &Context, name: &str, args: &Value) -> Result<Option<Context>, Error> {
    if !["history_list", "history_show"].contains(&name) {
        return Ok(None);
    }
    let Some(path) = text(args, "project")? else {
        return Ok(None);
    };
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return Err(Error::Invalid(
            "project must be an absolute enrolled project root",
        ));
    }
    let root = super::selected_folder(path)?;
    if !root.starts_with(std::path::Path::new(&context.project_root)) {
        return Err(Error::Invalid(
            "history project must be inside this connection's project; connect Shield in the target project to inspect history outside that scope",
        ));
    }
    let selected = super::open_diagnostics(&root).map_err(|error| {
        // Without saved state there is no entry, or project problem, to report.
        let unrecorded = match &error {
            Error::Missing => true,
            Error::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        };
        if !unrecorded {
            return error;
        }
        Error::Invalid(if crate::layout::configured(&root) {
            "the selected project has no recorded history yet; Shield records it when an agent works there. Omit project to read this connection's history"
        } else {
            "the selected project is not set up with Shield; check the worktree location and its enrollment, or omit project to read this connection's history"
        })
    })?;
    if std::path::Path::new(&selected.project_root) != root {
        return Err(Error::Invalid(
            "project must name the enrolled project root exactly",
        ));
    }
    let mut target = context.clone();
    target.project_root = selected.project_root;
    target.project_id = selected.project_id;
    Ok(Some(target))
}
fn discovery(context: &Context, name: &str, args: &Value) -> Result<Value, Error> {
    super::page::validate(context, name, args)?;
    if name == "pack_info" {
        return pack_info::inspect(context, args);
    }
    fields(args, &["query", "cursor", "limit"])?;
    let data = packs::search(context, required(args, "query")?)?;
    views::Views::page(context, name, args, data, "packs")
}
fn propose(
    context: &Context,
    views: &mut views::Views,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    if args.get("preparation_task_id").is_some() {
        fields(args, &["preparation_task_id"])?;
        let input = super::preparation_tasks::review_input(
            context,
            required(args, "preparation_task_id")?,
        )?;
        return propose_input(context, views, &input, checkpoint);
    }
    let input: changes::Input = serde_json::from_value(args.clone())
        .map_err(|_| Error::Invalid("invalid proposal arguments"))?;
    propose_input(context, views, &input, checkpoint)
}

fn propose_input(
    context: &Context,
    views: &mut views::Views,
    input: &changes::Input,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    let old = views.clone();
    let mut handles = None;
    let presentation = std::cell::RefCell::new(None);
    let result = changes::propose(
        context,
        input,
        checkpoint,
        &mut |before, after, identities, plans| {
            handles = Some(views.retain_pair(context, before, after, identities, plans)?);
            Ok(())
        },
        &|proposal| {
            let data = apply::proposal_result(context, proposal)?;
            if data["apply_arguments"].is_object() {
                presentation.replace(Some((
                    apply::argument_binding(context, proposal),
                    data["apply_arguments"].clone(),
                    super::publication::mcp_changed(&proposal.base_candidate, &proposal.candidate)
                        .unwrap_or(true),
                )));
            }
            Ok(data)
        },
    );
    let mut data = match result {
        Ok(data) => data,
        Err(error) => {
            *views = old;
            return Err(error);
        }
    };
    // The reservation already captured these exact candidates before
    // persistence. Reopening the store here rehydrates every proposal
    // and pack after the write, risking a deadline without its receipt.
    let (before, after) = handles.ok_or(Error::CandidateUnavailable)?;
    if let Some((binding, arguments, connection_review)) = presentation.into_inner() {
        views.remember_approval(binding, arguments, connection_review);
    }
    data["before_candidate_id"] = json!(before);
    data["after_candidate_id"] = json!(after);
    Ok(data)
}
pub(super) fn fields(value: &Value, allowed: &[&str]) -> Result<(), Error> {
    if value
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        Err(Error::Invalid("unknown tool arguments"))
    } else {
        Ok(())
    }
}
pub(super) fn text<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, Error> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 4096 && !s.contains('\0') => {
            Ok(Some(s))
        }
        _ => Err(Error::Invalid("invalid text field")),
    }
}
pub(super) fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    text(value, key)?.ok_or(Error::Invalid("required field missing"))
}
pub(super) fn boolean(value: &Value, key: &str) -> Result<bool, Error> {
    match value.get(key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(Error::Invalid("invalid boolean")),
    }
}
fn selector(args: &Value, key: &str) -> Result<(), Error> {
    if args.get(key).is_some() && args.as_object().is_some_and(|o| o.len() != 1) {
        Err(Error::Invalid(
            "selector cannot coexist with filters or paging",
        ))
    } else {
        Ok(())
    }
}
#[cfg(test)]
pub(crate) fn tools() -> Value {
    tools_for(None)
}

pub(crate) fn tools_for(agent: Option<&str>) -> Value {
    crate::diagnostics::trace::count("mcp.schema_builds", 1);
    schemas::tools(agent)
}

pub(crate) fn is_tool(name: &str) -> bool {
    schemas::metadata().any(|(known, _)| known == name) || documentation::handles(name)
}

/// Each tool's name and description, for the setup permissions page.
pub(crate) fn tool_summaries() -> Vec<(String, String)> {
    schemas::metadata()
        .map(|(name, description)| (name.to_owned(), description.to_owned()))
        .chain(documentation::tools().iter().map(|tool| {
            (
                tool["name"].as_str().unwrap_or_default().to_owned(),
                tool["description"].as_str().unwrap_or_default().to_owned(),
            )
        }))
        .collect()
}

/// Tools agents may call without asking unless the operator chooses otherwise:
/// every tool except applying a policy change.
pub(crate) fn default_approved() -> Vec<String> {
    tool_summaries()
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "policy_apply")
        .collect()
}
