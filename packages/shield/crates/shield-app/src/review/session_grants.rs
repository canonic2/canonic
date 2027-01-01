//! Private reusable conversation authorization, distinct from policy and exact grants.
mod native;
mod policy;
mod reconsider;
mod registration;
mod scope;
#[cfg(test)]
mod tests;
mod time;
mod version;
mod view;
#[cfg(test)]
pub(crate) use tests::fixture as native_fixture;
#[cfg(test)]
pub(crate) use tests::fixture_for_agent as native_fixture_for_agent;

use super::{Context, Error, approvals::hash, model::State, storage::Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub(crate) use native::{capture_reference, handoff};
pub(crate) use policy::{Candidate as PolicyCandidate, HostSession, NativeSession};
pub(super) use policy::{
    ModeRecord, mode_record, reference as policy_reference, target as policy_target,
};
pub(crate) use reconsider::reconsider;
pub(super) use registration::preserve_integration;
pub(crate) use view::{confirmation, for_host, revoke_confirmation, show, terminal_approval};

/// How long a closed record and an idle conversation context stay readable.
/// A pending offer waits for its answer without a deadline.
const RETAIN: u64 = 86_400_000;
/// Refuses a call without `session_ref` from a host that names no conversation.
pub(super) const UNIDENTIFIED: &str = "session_unavailable: This host did not identify the conversation. Shield's hook reports it to the agent beside each session tool call, including a refused one, as \"Shield conversation reference: session-...\"; pass that value as session_ref. Gemini CLI and OpenCode agents see it only with a policy refusal. If none appears, doctor checks the hooks.";
/// Refuses an identified conversation Shield could not record.
const UNRECORDED: &str = "session_unavailable: Shield could not record this conversation. doctor checks whether this agent is connected.";
/// Refuses a `session_ref` that names no live conversation.
const UNKNOWN_REFERENCE: &str = "session_unavailable: This session_ref is unknown or has expired. Shield's hook reports the current one beside the agent's session tool calls as \"Shield conversation reference: session-...\"; use that value.";
use super::hook_approval::MAX_FORM;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    contexts: BTreeMap<String, Conversation>,
    records: BTreeMap<String, Record>,
    /// Only issued grants are indexed; inspection/preparation never uses this as authority.
    sessions: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "registration::Compatibility::is_empty")]
    compatibility: registration::Compatibility,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) modes: BTreeMap<String, policy::ModeRecord>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Conversation {
    pub(super) reference: String,
    pub(super) agent: String,
    pub(super) session_id: String,
    pub(super) registration: String,
    created: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reconsiders: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reconsiders_digest: Option<String>,
    session_key: String,
    session: Conversation,
    owner: String,
    key: String,
    created: u64,
    duration: u64,
    scope: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<policy::Candidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope_checks: Vec<Value>,
    overrides: Value,
    override_evidence: Value,
    reason: Option<String>,
    activation: Value,
    protection: Value,
    provenance: Value,
    digest: String,
    status: String,
    grant: Option<Grant>,
    terminal: Option<u64>,
    terminal_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    id: String,
    approval: String,
    issued: u64,
    expires: u64,
    clock: time::Stamp,
    mechanism: String,
    binding: String,
    revoked: Option<u64>,
}

pub(super) fn session_key(agent: &str, session: &str) -> String {
    hash(&json!([agent, session]))
}

/// Whether `reference` names a conversation Shield still retains.
fn is_live(state: &State, reference: &str, now: u64) -> bool {
    state.session_grants.contexts.values().any(|session| {
        session.reference == reference && now < session.created.saturating_add(RETAIN)
    })
}

pub(super) fn store(context: &Context) -> Result<Store, Error> {
    Store::open(Path::new(&context.project_root))
}

pub(super) fn registration(state: &State, agent: &str) -> Result<String, Error> {
    if crate::agents::find(agent).is_none() {
        return Err(Error::Invalid(
            "session_unavailable: registered native agent required",
        ));
    }
    let registration = super::integrations::registration(&state.operator)?.ok_or(
        Error::Invalid("session_unavailable: integration is not enrolled"),
    )?;
    if !registration.covers(agent) {
        return Err(Error::Invalid(
            "session_unavailable: integration is not enrolled",
        ));
    }
    registration::scoped(&registration, agent).ok_or(Error::Invalid(
        "session_unavailable: integration is not enrolled",
    ))
}

fn protection(_state: &State) -> Value {
    super::path_access::recorded_access()
}

/// Shared authority is stable throughout one inspection/compaction pass.
pub(super) struct Authority {
    protection: Value,
    registrations: BTreeMap<String, String>,
    legacy_registration: Option<String>,
    compatibility: registration::Compatibility,
    base: Option<String>,
}
impl Authority {
    pub(super) fn capture(state: &State) -> Self {
        let base = state
            .session_grants
            .records
            .values()
            .any(|row| row.policy.is_some() && row.terminal.is_none())
            .then(|| super::files::plan_key(Path::new(&state.project_root)).ok())
            .flatten();
        Self::with_base(state, base)
    }

    pub(super) fn with_base(state: &State, base: Option<String>) -> Self {
        let registration = super::integrations::registration(&state.operator)
            .ok()
            .flatten();
        let fingerprint = registration.as_ref().map(|r| hash(&json!(r)));
        Self {
            protection: protection(state),
            legacy_registration: fingerprint,
            compatibility: state.session_grants.compatibility.clone(),
            base,
            registrations: crate::agents::ADAPTERS
                .iter()
                .filter_map(|adapter| {
                    let agent = adapter.spec().id;
                    registration
                        .as_ref()
                        .and_then(|r| registration::scoped(r, agent))
                        .map(|r| (agent.into(), r))
                })
                .collect(),
        }
    }

    fn context_matches(&self, key: &str, context: &Conversation) -> bool {
        self.direct(&context.agent, &context.registration)
            || self
                .compatibility
                .context_matches(key, context, &self.registrations)
    }

    fn direct(&self, agent: &str, binding: &str) -> bool {
        self.registrations.get(agent).is_some_and(|current| {
            current == binding || self.legacy_registration.as_deref() == Some(binding)
        })
    }

    fn matches(&self, row: &Record) -> bool {
        self.direct(&row.session.agent, &row.session.registration)
            || self.compatibility.record_matches(row, &self.registrations)
    }
}

impl Record {
    fn digest(&self) -> String {
        let mut original = json!([
            self.id,
            self.session_key,
            self.session,
            self.owner,
            self.key,
            self.created,
            self.duration,
            self.scope,
            self.overrides,
            self.override_evidence,
            self.reason,
            self.activation,
            self.protection,
            self.provenance
        ]);
        // Preserve the digest of historical records that have no preparation
        // evidence. New evidence is immutable and shown in the approved form.
        if !self.scope_checks.is_empty() {
            original = json!(["scope-checks-v1", original, self.scope_checks]);
        }
        if let Some(policy) = &self.policy {
            original = json!(["session-policy-v1", original, policy]);
        }
        if let Some(digest) = &self.reconsiders_digest {
            return hash(&json!([
                "reconsideration",
                original,
                self.reconsiders,
                digest
            ]));
        }
        self.reconsiders.as_ref().map_or_else(
            || hash(&original),
            |previous| hash(&json!(["reconsideration", original, previous])),
        )
    }
    /// A grant binds its approved scope and the protection choice, not a
    /// policy version: a change to the policy files does not revoke it.
    fn current_with(&self, authority: &Authority) -> bool {
        self.binding_current(authority)
            && self
                .policy
                .as_ref()
                .is_none_or(|policy| authority.base.as_deref() == Some(policy.base.as_str()))
    }
    fn binding_current(&self, authority: &Authority) -> bool {
        authority.protection == self.protection && authority.matches(self)
    }
    fn effective(&self, state: &State, now: u64) -> &'static str {
        self.effective_with(&Authority::capture(state), now)
    }
    /// Revoking an issued policy batch restores the underlying policy, which
    /// can remove restrictions the batch added, so the person confirms it.
    fn revocation_needs_review(&self, status: &str) -> bool {
        self.policy.is_some() && self.grant.is_some() && matches!(status, "active" | "suspended")
    }
    fn effective_with(&self, authority: &Authority, now: u64) -> &'static str {
        if let Some(reason) = &self.terminal_reason {
            return match reason.as_str() {
                "expired" | "session_ended" => "expired",
                "revoked" | "superseded" => "revoked",
                "declined" => "declined",
                "withdrawn" => "withdrawn",
                _ => "stale",
            };
        }
        // An unreadable policy cannot authorize a request, but it is not
        // evidence that the reviewed policy changed. Keep it until rechecked.
        let unavailable = self.policy.is_some() && authority.base.is_none();
        let stale = if unavailable {
            !self.binding_current(authority)
        } else {
            !self.current_with(authority)
        };
        if let Some(grant) = &self.grant {
            if grant.revoked.is_some() {
                "revoked"
            } else if stale {
                "stale"
            } else {
                match grant.clock.valid(self.duration * 1000) {
                    Err(_) => "suspended",
                    Ok(false) => "expired",
                    Ok(true) if now >= grant.expires => "expired",
                    Ok(true) if unavailable => "suspended",
                    Ok(true) => "active",
                }
            }
        } else if self.status != "pending" {
            match self.status.as_str() {
                "declined" => "declined",
                "withdrawn" => "withdrawn",
                _ => "stale",
            }
        } else if stale {
            "stale"
        } else if unavailable {
            "unavailable"
        } else {
            "pending"
        }
    }
}

impl Registry {
    pub(super) fn has_explicit_policy(&self) -> bool {
        !self.modes.is_empty() || self.records.values().any(|row| row.policy.is_some())
    }

    fn compact(&mut self, now: u64) {
        self.contexts
            .retain(|_, c| now < c.created.saturating_add(RETAIN));
        // A new context reserves room for its mode. Reclaim both together so
        // an abandoned conversation cannot fill the mode table indefinitely.
        self.modes.retain(|key, mode| {
            self.contexts
                .get(key)
                .is_some_and(|session| session.reference == mode.session.reference)
        });
        // An open offer has no end yet; it stays until it is answered or closed.
        self.records.retain(|_, r| {
            r.terminal
                .or_else(|| r.grant.as_ref().map(|g| g.revoked.unwrap_or(g.expires)))
                .is_none_or(|end| now < end.saturating_add(RETAIN))
        });
        self.sessions.clear();
        for row in self.records.values().filter(|r| {
            r.terminal_reason.is_none()
                && r.grant
                    .as_ref()
                    .is_some_and(|g| g.revoked.is_none() && now < g.expires)
        }) {
            self.sessions
                .entry(row.session_key.clone())
                .or_default()
                .push(row.id.clone());
        }
        self.compatibility.prune(&self.contexts, &self.records);
    }
}

/// Integrity checks run with the shared required authorization checkpoint.
pub(super) fn validate(state: &State) -> Result<(), Error> {
    let registry = &state.session_grants;
    registry
        .compatibility
        .validate(&registry.contexts, &registry.records)?;
    if registry.contexts.len() > 256
        || registry.records.len() > 1024
        || registry.sessions.len() > 64
    {
        return Err(Error::Invalid("session grant authorization exceeds bounds"));
    }
    for (key, session) in &registry.contexts {
        if key != &session_key(&session.agent, &session.session_id)
            || session.reference.len() > 128
            || session.reference.is_empty()
            || session.session_id.is_empty()
            || session.session_id.len() > 4096
        {
            return Err(Error::Invalid("session context binding differs"));
        }
    }
    for (id, row) in &registry.records {
        if id != &row.id
            || row.digest != row.digest()
            || row.reconsiders_digest.as_ref().is_some_and(|digest| {
                row.reconsiders.is_none()
                    || digest.len() != 64
                    || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || row
                .reconsiders
                .as_ref()
                .is_some_and(|id| id == &row.id || id.is_empty() || id.len() > 128)
            || !(60..=28_800).contains(&row.duration)
            || !["pending", "issued", "declined", "withdrawn"].contains(&row.status.as_str())
            || (row.status == "issued") != row.grant.is_some()
            || row.session_key != session_key(&row.session.agent, &row.session.session_id)
        {
            return Err(Error::Invalid("session grant candidate binding differs"));
        }
        if let Some(grant) = &row.grant
            && (grant.expires.checked_sub(grant.issued) != Some(row.duration * 1000)
                || !["host-elicitation", "operator-terminal"].contains(&grant.mechanism.as_str())
                || grant.binding
                    != hash(&json!([
                        row.digest,
                        grant.id,
                        grant.approval,
                        grant.issued,
                        grant.expires,
                        grant.clock,
                        grant.mechanism
                    ])))
        {
            return Err(Error::Invalid("session grant issuance binding differs"));
        }
    }
    for (key, ids) in &registry.sessions {
        if ids.len() > 16
            || ids.iter().any(|id| {
                registry
                    .records
                    .get(id)
                    .is_none_or(|r| r.session_key != *key || r.grant.is_none())
            })
        {
            return Err(Error::Invalid("session grant index differs"));
        }
    }
    policy::validate_registry(registry)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalInput {
    session_ref: String,
    idempotency_key: String,
    scope: Value,
    #[serde(default = "default_duration")]
    duration_seconds: u64,
    reason: Option<String>,
    #[serde(default = "empty_array")]
    override_denies: Value,
}
fn default_duration() -> u64 {
    7200
}
fn empty_array() -> Value {
    json!([])
}

/// Capture an immutable candidate. Neither persistence nor a reference is approval.
pub(crate) fn propose(context: &Context, args: &Value) -> Result<Value, Error> {
    if args.get("change").is_some() || args.get("changes").is_some() {
        return policy::propose(context, args);
    }
    let input = proposal_input(args)?;
    propose_input(context, &input)
}

fn proposal_input(args: &Value) -> Result<ProposalInput, Error> {
    let input: ProposalInput = serde_json::from_value(args.clone())
        .map_err(|_| Error::Invalid("invalid session grant arguments"))?;
    if input.idempotency_key.is_empty()
        || input.idempotency_key.len() > 128
        || !(60..=28_800).contains(&input.duration_seconds)
        || input
            .reason
            .as_ref()
            .is_some_and(|r| r.len() > 1024 || r.contains('\0'))
    {
        return Err(Error::Invalid(
            "invalid session grant lifetime, reason or idempotency key",
        ));
    }
    scope::prepare(&input.scope)?;
    Ok(input)
}

/// A live equivalent takes precedence over historical declines. Declines alone
/// still suppress ordinary new-key proposals and cannot reopen themselves.
fn equivalent_offer<'a>(
    state: &'a State,
    authority: &Authority,
    input: &ProposalInput,
    now: u64,
) -> Option<&'a Record> {
    state
        .session_grants
        .records
        .values()
        .filter(|r| {
            r.policy.is_none()
                && r.session.reference == input.session_ref
                && r.scope == input.scope
                && r.duration == input.duration_seconds
                && r.overrides == input.override_denies
                && r.current_with(authority)
                && ["pending", "active", "declined", "suspended"]
                    .contains(&r.effective_with(authority, now))
        })
        .max_by_key(|r| {
            (
                r.effective_with(authority, now) != "declined",
                r.created,
                &r.id,
            )
        })
}

fn prepare_scope(context: &Context, input: &ProposalInput) -> Result<(bool, Vec<Value>), Error> {
    let observed = super::clock::now_ms()?;
    let retry_owner = context.retry_owner();
    let reuse = store(context)?.inspect_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        super::session_modes::require_legacy(context)?;
        let authority = Authority::capture(state);
        let retained = |row: &Record| {
            ["pending", "active", "declined", "suspended"]
                .contains(&row.effective_with(&authority, observed))
                && row
                    .terminal
                    .is_none_or(|end| observed < end.saturating_add(RETAIN))
        };
        Ok(state.session_grants.records.values().any(|row| {
            row.policy.is_none()
                && row.reconsiders.is_none()
                && row.owner == retry_owner
                && row.session.reference == input.session_ref
                && row.key == input.idempotency_key
                && retained(row)
        }) || equivalent_offer(state, &authority, input, observed).is_some_and(retained))
    })?;
    let scope_checks = if reuse {
        Vec::new()
    } else {
        scope::check_git(context, &input.scope)
    };
    Ok((reuse, scope_checks))
}

fn propose_input(context: &Context, input: &ProposalInput) -> Result<Value, Error> {
    let (reuse, scope_checks) = prepare_scope(context, input)?;
    let rules = super::inspection::rules(context, None)?;
    let override_evidence = scope::overrides(&input.override_denies, &rules)?;
    let now = super::clock::now_ms()?;
    store(context)?.update_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        super::session_modes::require_legacy(context)?;
        let authority = Authority::capture(state);
        if rules["policy_revision"] != state.policy_revision {
            return Err(Error::StaleSnapshot);
        }
        state.session_grants.compact(now);
        let (session_key, mut session) = state
            .session_grants
            .contexts
            .iter()
            .find(|(_, s)| s.reference == input.session_ref)
            .map(|(k, s)| (k.clone(), s.clone()))
            .ok_or(Error::Invalid(UNKNOWN_REFERENCE))?;
        check_binding(&authority, context, &session_key, &session)?;
        let owner = context.retry_owner();
        if let Some(row) = state.session_grants.records.values().find(|r| {
            r.policy.is_none()
                && r.reconsiders.is_none()
                && r.owner == owner
                && r.session.reference == input.session_ref
                && r.key == input.idempotency_key
        }) {
            if row.scope != input.scope
                || row.duration != input.duration_seconds
                || row.overrides != input.override_denies
                || row.reason != input.reason
            {
                return Err(Error::Invalid(
                    "idempotency_conflict: use a new key for a changed candidate",
                ));
            }
            return Ok(view::public(row, state, now));
        }
        // A new retry key must not create duplicate forms or reopen a declined
        // offer. Changed scope or a new policy/session requires a new review.
        if let Some(row) = equivalent_offer(state, &authority, input, now) {
            return Ok(view::public(row, state, now));
        }
        // A concurrent reclamation must not create a fresh proposal without
        // preparation evidence. Retry against the current metadata instead.
        if reuse {
            return Err(Error::StaleSnapshot);
        }
        make_room(state, &authority, &session, now)?;
        session.registration = registration(state, &session.agent)?;
        let mut row = Record {
            id: state.id("session-proposal"),
            reconsiders: None,
            reconsiders_digest: None,
            session_key,
            session,
            owner,
            key: input.idempotency_key.clone(),
            created: now,
            duration: input.duration_seconds,
            scope: input.scope.clone(),
            policy: None,
            scope_checks: scope_checks.clone(),
            overrides: input.override_denies.clone(),
            override_evidence: override_evidence.clone(),
            reason: input.reason.clone(),
            // Earlier grants recorded the activation they were approved
            // under; it stays in their digest but no longer binds them.
            activation: Value::Null,
            protection: protection(state),
            provenance: context.provenance(),
            digest: String::new(),
            status: "pending".into(),
            grant: None,
            terminal: None,
            terminal_reason: None,
        };
        row.digest = row.digest();
        view::message(&row, &context.project_root, now)?;
        let result = view::public(&row, state, now);
        event(state, context, "session_grant_proposed", &row);
        state.session_grants.records.insert(row.id.clone(), row);
        Ok(result)
    })
}

/// Make room for one more offer. An open offer holds no authority, and
/// proposing it again is idempotent, so 64 open offers withdraw the oldest:
/// this session's own first, another session's only when it has none, since a
/// session that ended without `SessionEnd` leaves its offers open.
fn make_room(
    state: &mut State,
    authority: &Authority,
    session: &Conversation,
    now: u64,
) -> Result<(), Error> {
    if state.session_grants.records.len() >= 1024 {
        return Err(Error::Invalid(
            "capacity_exceeded: inspect session_grant_show before proposing more",
        ));
    }
    let pending: Vec<&Record> = state
        .session_grants
        .records
        .values()
        .filter(|r| r.effective_with(authority, now) == "pending")
        .collect();
    if pending.len() < 64 {
        return Ok(());
    }
    let oldest = |own: bool| {
        pending
            .iter()
            .filter(|r| {
                !own || (r.session.agent == session.agent
                    && r.session.session_id == session.session_id)
            })
            .min_by_key(|r| (r.created, &r.id))
            .map(|r| r.id.clone())
    };
    if let Some(row) = oldest(true)
        .or_else(|| oldest(false))
        .and_then(|id| state.session_grants.records.get_mut(&id))
    {
        row.status = "withdrawn".into();
        row.terminal = Some(now);
        row.terminal_reason = Some("withdrawn".into());
    }
    Ok(())
}

fn event(state: &mut State, context: &Context, kind: &str, row: &Record) {
    let event = state.event(kind,context,json!({"proposal_id":row.id,"reconsiders_proposal_id":row.reconsiders,"approval_id":row.grant.as_ref().map(|g| &g.approval)}),
        json!({"agent_reason":row.reason}),json!({"grant_id":row.grant.as_ref().map(|g| &g.id),"scope_digest":row.digest,"status":row.status,"terminal_reason":row.terminal_reason}));
    state.record(event);
}

/// Commit only after a direct human answer, revalidating under the writer lock.
pub(crate) fn apply(context: &Context, args: &Value, confirmed: bool) -> Result<Value, Error> {
    transition(context, args, confirmed, None)
}

/// Close a proposal the person explicitly declined; it is not offered again.
pub(crate) fn decline(context: &Context, args: &Value) -> Result<Value, Error> {
    transition(context, args, true, Some("declined"))
}

/// Close a proposal whose form was cancelled, dismissed or never shown. No
/// answer was given, so a fresh proposal may offer the same scope again.
pub(crate) fn withdraw(context: &Context, args: &Value) -> Result<Value, Error> {
    transition(context, args, true, Some("withdrawn"))
}

fn transition(
    context: &Context,
    args: &Value,
    confirmed: bool,
    close: Option<&'static str>,
) -> Result<Value, Error> {
    let closing = close.is_some();
    let (id, digest) = view::apply_fields(args)?;
    let store = store(context)?;
    let registry = if confirmed && !closing {
        let state = store.read_checkpoint()?;
        state.check(context)?;
        let row = proposal_with_digest(&state, id, digest)?;
        row.policy
            .as_ref()
            .filter(|_| row.status == "pending")
            .map(|candidate| candidate.check_for_approval(Path::new(&context.project_root)))
            .transpose()?
    } else {
        None
    };
    store.update_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        let now = super::clock::now_ms()?;
        let authority = Authority::capture(state);
        let row = proposal_with_digest(state, id, digest)?;
        if row.policy.is_some() {
            policy::check_target(state, context, &authority, row)?;
        } else if !closing {
            super::session_modes::require_legacy(context)?;
        }
        if row.status == "issued" {
            let value = view::public(row, state, now);
            return Ok(version::annotate(context, row, value));
        }
        if row.effective_with(&authority, now) != "pending" {
            return Err(Error::StaleSnapshot);
        }
        if !confirmed {
            return Err(Error::ApprovalRequired);
        }
        let previous = if let Some(candidate) = row.policy.as_ref().filter(|_| !closing) {
            if registry.is_none() {
                return Err(Error::StaleSnapshot);
            }
            policy::check_slot(
                state,
                &authority,
                &row.session_key,
                now,
                candidate.replaces_grant_id(),
            )?
            .cloned()
        } else {
            None
        };
        let mut row = row.clone();
        if let Some(reason) = close {
            row.status = reason.into();
            row.terminal = Some(now);
            row.terminal_reason = Some(reason.into());
        } else {
            let active = state.session_grants.records.values().filter(|r| {
                previous.as_ref().is_none_or(|prior| prior.id != r.id)
                    && matches!(r.effective_with(&authority, now), "active" | "suspended")
            });
            if active.clone().count() >= 64
                || active.filter(|r| r.session_key == row.session_key).count() >= 16
            {
                return Err(Error::Invalid(
                    "capacity_exceeded: revoke an unused session grant",
                ));
            }
            row.grant = Some(issue_grant(state, context, &row, now)?);
            row.status = "issued".into();
        }
        if let Some(mut prior) = previous {
            prior.terminal = Some(now);
            prior.terminal_reason = Some("superseded".into());
            prior.grant.as_mut().ok_or(Error::StaleSnapshot)?.revoked = Some(now);
            event(state, context, "session_grant_revoked", &prior);
            state.session_grants.records.insert(prior.id.clone(), prior);
        }
        event(
            state,
            context,
            match close {
                Some("declined") => "session_grant_declined",
                Some(_) => "session_grant_withdrawn",
                None => "session_grant_issued",
            },
            &row,
        );
        state
            .session_grants
            .records
            .insert(row.id.clone(), row.clone());
        state.session_grants.compact(now);
        let value = view::public(&row, state, now);
        Ok(version::annotate(context, &row, value))
    })
}

// Preparation and the locked transition both verify the exact reviewed batch.
fn proposal_with_digest<'a>(state: &'a State, id: &str, digest: &str) -> Result<&'a Record, Error> {
    let row = state.session_grants.records.get(id).ok_or(Error::Missing)?;
    if row.digest != digest {
        return Err(Error::Invalid(
            "candidate digest differs; inspect session_grant_show",
        ));
    }
    Ok(row)
}

fn issue_grant(
    state: &mut State,
    context: &Context,
    row: &Record,
    now: u64,
) -> Result<Grant, Error> {
    let mut grant = Grant {
        id: state.id("session-grant"),
        approval: state.id("approval"),
        issued: now,
        expires: now
            .checked_add(row.duration * 1000)
            .ok_or(Error::Invalid("clock out of range"))?,
        clock: time::Stamp::capture()?,
        mechanism: if context.surface == "cli" {
            "operator-terminal"
        } else {
            "host-elicitation"
        }
        .into(),
        binding: String::new(),
        revoked: None,
    };
    grant.binding = hash(&json!([
        row.digest,
        grant.id,
        grant.approval,
        grant.issued,
        grant.expires,
        grant.clock,
        grant.mechanism
    ]));
    Ok(grant)
}

/// A caller may reduce only its own authority; the operator can revoke any record.
fn revoke_ids(args: &Value) -> Result<(Vec<String>, bool), Error> {
    let fields = args
        .as_object()
        .ok_or(Error::Invalid("invalid session revoke arguments"))?;
    if fields.len() != 1 {
        return Err(Error::Invalid(
            "select exactly one of grant_id, proposal_id, grant_ids or proposal_ids",
        ));
    }
    if let Some(id) = fields
        .get("grant_id")
        .or_else(|| fields.get("proposal_id"))
        .and_then(Value::as_str)
    {
        return Ok((vec![id.to_owned()], false));
    }
    if let Some(list) = fields
        .get("grant_ids")
        .or_else(|| fields.get("proposal_ids"))
        .and_then(Value::as_array)
    {
        let mut raw = Vec::with_capacity(list.len());
        for value in list {
            let text = value
                .as_str()
                .ok_or(Error::Invalid("session grant IDs must be strings"))?;
            raw.push(text.to_owned());
        }
        let ids = super::batch::validate_items(&raw, super::batch::MAX_REVIEW_ITEMS)?;
        return Ok((ids, true));
    }
    Err(Error::Invalid(
        "select grant_id, proposal_id, grant_ids or proposal_ids",
    ))
}

fn revoke_target<'a>(state: &'a State, context: &Context, id: &str) -> Result<&'a Record, Error> {
    let row = state
        .session_grants
        .records
        .values()
        .find(|r| r.id == id || r.grant.as_ref().is_some_and(|g| g.id == id))
        .ok_or(Error::Missing)?;
    if context.surface != "cli"
        && row.owner != context.retry_owner()
        && !(context.agent.as_ref() == Some(&row.session.agent)
            && context.session_id.as_ref() == Some(&row.session.session_id))
    {
        return Err(Error::Invalid(
            "operator_review_required: ask the user to revoke this grant in their terminal",
        ));
    }
    Ok(row)
}

pub(crate) fn revoke(context: &Context, args: &Value, confirmed: bool) -> Result<Value, Error> {
    let (ids, plural) = revoke_ids(args)?;
    let now = super::clock::now_ms()?;
    store(context)?.update_checkpoint(context, &|| Ok(()), |state| {
        // Preflight all targets and confirmation requirements before mutating any record.
        let mut targets = Vec::with_capacity(ids.len());
        for id in &ids {
            let row = revoke_target(state, context, id)?.clone();
            let status = row.effective(state, now);
            if !confirmed && row.revocation_needs_review(status) {
                return Err(Error::ApprovalRequired);
            }
            targets.push((id.clone(), row, status));
        }
        let mut outcomes = Vec::with_capacity(targets.len());
        for (id, mut row, status) in targets {
            if !["active", "pending", "suspended"].contains(&status) {
                let value = view::public(&row, state, now);
                outcomes.push(super::batch::ItemOutcome {
                    item: id,
                    result: Ok(value),
                });
                continue;
            }
            row.terminal = Some(now);
            row.terminal_reason = Some(
                if row.grant.is_some() {
                    "revoked"
                } else {
                    "withdrawn"
                }
                .into(),
            );
            if let Some(g) = &mut row.grant {
                g.revoked = Some(now);
            } else {
                row.status = "withdrawn".into();
            }
            event(state, context, "session_grant_revoked", &row);
            state
                .session_grants
                .records
                .insert(row.id.clone(), row.clone());
            let value = view::public(&row, state, now);
            outcomes.push(super::batch::ItemOutcome {
                item: id,
                result: Ok(value),
            });
        }
        state.session_grants.compact(now);
        if !plural && outcomes.len() == 1 {
            return outcomes.pop().expect("single revoke outcome").result;
        }
        Ok(super::batch::envelope(outcomes, None))
    })
}

/// Every writer closes observed stale/expired authority irreversibly, even if
/// the operator later restores the same settings. Native reuse remains read-only.
pub(super) fn compact(state: &mut State, now: u64) {
    let authority = Authority::capture(state);
    let terminals: Vec<_> = state
        .session_grants
        .records
        .iter()
        .filter_map(|(id, row)| {
            let status = row.effective_with(&authority, now);
            (row.terminal.is_none() && ["stale", "expired"].contains(&status))
                .then(|| (id.clone(), status.to_owned()))
        })
        .collect();
    for (id, status) in terminals {
        if let Some(row) = state.session_grants.records.get_mut(&id) {
            row.terminal = Some(now);
            row.terminal_reason = Some(status);
        }
    }
    state.session_grants.compact(now);
    let mut index = BTreeMap::<String, Vec<String>>::new();
    for row in state
        .session_grants
        .records
        .values()
        .filter(|r| ["active", "suspended"].contains(&r.effective_with(&authority, now)))
    {
        index
            .entry(row.session_key.clone())
            .or_default()
            .push(row.id.clone());
    }
    state.session_grants.sessions = index;
}

/// The `[agent, session_id]` a hook-issued `session_ref` names, checked
/// against this connection like a grant proposal. The reference alone is not
/// authority: callers still apply their own confirmation.
pub(crate) fn conversation(context: &Context, reference: &str) -> Result<(String, String), Error> {
    let state = store(context)?.read_checkpoint()?;
    state.check(context)?;
    let now = super::clock::best_effort_ms();
    let authority = Authority::capture(&state);
    let (key, session) = state
        .session_grants
        .contexts
        .iter()
        .find(|(_, s)| s.reference == reference && now < s.created.saturating_add(RETAIN))
        .ok_or(Error::Invalid(UNKNOWN_REFERENCE))?;
    check_binding(&authority, context, key, session)?;
    Ok((session.agent.clone(), session.session_id.clone()))
}

/// Refuses a session context whose registration changed or, outside the CLI,
/// that belongs to another agent session than this connection's.
fn check_binding(
    authority: &Authority,
    context: &Context,
    key: &str,
    session: &Conversation,
) -> Result<(), Error> {
    if !authority.context_matches(key, session)
        || (context.surface != "cli"
            && (context.agent.as_deref().is_none_or(|a| a != session.agent)
                || context
                    .session_id
                    .as_ref()
                    .is_some_and(|s| *s != session.session_id)))
    {
        return Err(Error::Invalid(
            "session_unavailable: native session binding differs",
        ));
    }
    Ok(())
}

/// Withdraw unanswered offers and end explicit-policy authorization. Legacy
/// issued argv grants keep their existing resume behavior.
pub(super) fn end_session(
    state: &mut State,
    agent: &str,
    session: &str,
    explicit: bool,
    now: u64,
) -> bool {
    let key = session_key(agent, session);
    let mut changed = state.session_grants.modes.remove(&key).is_some();
    let context_has_policy = state
        .session_grants
        .contexts
        .get(&key)
        .is_some_and(|context| {
            state
                .session_grants
                .records
                .values()
                .any(|row| row.policy.is_some() && row.session.reference == context.reference)
        });
    if explicit || changed || context_has_policy {
        changed |= state.session_grants.contexts.remove(&key).is_some();
    }
    for row in state.session_grants.records.values_mut() {
        if (row.status == "pending" || row.policy.is_some() && row.status == "issued")
            && row.terminal.is_none()
            && row.session.agent == agent
            && row.session.session_id == session
        {
            if row.status == "pending" {
                row.status = "withdrawn".into();
            }
            row.terminal = Some(now);
            row.terminal_reason = Some(
                if row.policy.is_some() {
                    "session_ended"
                } else {
                    "withdrawn"
                }
                .into(),
            );
            changed = true;
        }
    }
    changed
}

pub(super) fn summary(state: &State, explicit: bool) -> Value {
    let now = super::clock::best_effort_ms();
    let authority = Authority::capture(state);
    let count = |status: &str| {
        state
            .session_grants
            .records
            .values()
            .filter(|r| {
                r.policy.is_some() == explicit && r.effective_with(&authority, now) == status
            })
            .count()
    };
    json!({"active":count("active"),"pending":count("pending"),"inspect":"session_grant_show"})
}
