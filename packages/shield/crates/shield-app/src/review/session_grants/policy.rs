//! A reviewed replacement policy for one native conversation, never published.
use super::{Authority, Context, Conversation, Error, Record, Registry, State, hash, json, store};
use crate::{
    configuration::Evaluator,
    review::{changes, files, model::Texts, registry_trust, session_modes::Mode},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write as _, path::Path};

const MAX_CANDIDATE: usize = 256 * 1024;
const MAX_CANDIDATES: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub(super) base: String,
    digest: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, Texts>,
    metadata: Value,
    registry_revision: String,
    pub(super) changes: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replacement: Option<Replacement>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Replacement {
    pub(super) grant_id: String,
    changes: Value,
}

impl Candidate {
    pub(super) fn replaces_grant_id(&self) -> Option<&str> {
        self.replacement
            .as_ref()
            .map(|prior| prior.grant_id.as_str())
    }

    fn evaluator(&self, root: &Path) -> Result<Evaluator, Error> {
        let bundle = files::write::bundle(root, &self.files, true)?;
        if crate::review::candidate_identity(&bundle) != self.digest {
            return Err(Error::StaleSnapshot);
        }
        evaluator(bundle)
    }

    pub(in crate::review) fn guard(
        &self,
        evaluator: &Evaluator,
    ) -> Result<registry_trust::Guard, Error> {
        let guard =
            registry_trust::guard_effective(&self.metadata, evaluator.effective(), &|| Ok(()))?;
        if guard.revision != self.registry_revision {
            return Err(Error::StaleSnapshot);
        }
        Ok(guard)
    }

    pub(super) fn check_for_approval(&self, root: &Path) -> Result<registry_trust::Guard, Error> {
        self.guard(&self.evaluator(root)?)
    }
}

fn evaluator(bundle: Value) -> Result<Evaluator, Error> {
    let evaluator = Evaluator::new(crate::review::snapshots(&BTreeMap::from([(
        "project".into(),
        bundle,
    )]))?)?;
    if !evaluator.effective().explicit_access() {
        return Err(Error::Invalid(
            "temporary policy changes require explicit access policy",
        ));
    }
    Ok(evaluator)
}

pub(super) fn validate_registry(registry: &Registry) -> Result<(), Error> {
    registry
        .records
        .values()
        .filter_map(|row| row.policy.as_ref())
        .try_fold(0_usize, |total, policy| {
            let size = crate::json::encoded_len(policy)
                .map_err(|_| Error::Invalid("session policy could not be encoded"))?;
            if size > MAX_CANDIDATE || total + size > MAX_CANDIDATES {
                return Err(Error::Invalid(
                    "capacity_exceeded: temporary policy storage limit",
                ));
            }
            Ok(total + size)
        })?;
    if registry.modes.len() > 256
        || registry.modes.iter().any(|(key, row)| {
            *key != super::session_key(&row.session.agent, &row.session.session_id)
        })
    {
        return Err(Error::Invalid("invalid explicit session mode records"));
    }
    Ok(())
}

/// Accept a reference or capture one from trusted host context.
pub(in crate::review) fn reference(context: &Context, args: &Value) -> Result<String, Error> {
    match args.get("session_ref") {
        Some(Value::String(reference)) => Ok(reference.clone()),
        Some(_) => Err(Error::Invalid("session_ref must be a string")),
        None => super::capture_reference(context)?.ok_or(Error::Invalid(
            if context.session_id.is_some() {
                super::UNRECORDED
            } else {
                super::UNIDENTIFIED
            },
        )),
    }
}

pub(in crate::review) fn target(
    state: &State,
    context: &Context,
    authority: &Authority,
    reference: &str,
    now: u64,
) -> Result<(String, Conversation), Error> {
    let (key, session) = state
        .session_grants
        .contexts
        .iter()
        .find(|(_, session)| {
            session.reference == reference && now < session.created.saturating_add(super::RETAIN)
        })
        .ok_or(Error::Invalid(super::UNKNOWN_REFERENCE))?;
    super::check_binding(authority, context, key, session)?;
    Ok((key.clone(), session.clone()))
}

pub(super) fn check_target(
    state: &State,
    context: &Context,
    authority: &Authority,
    row: &Record,
) -> Result<(), Error> {
    super::check_binding(authority, context, &row.session_key, &row.session)?;
    if state
        .session_grants
        .contexts
        .get(&row.session_key)
        .is_none_or(|session| session.reference != row.session.reference)
    {
        return Err(Error::StaleSnapshot);
    }
    Ok(())
}

pub(super) fn check_slot<'a>(
    state: &'a State,
    authority: &Authority,
    key: &str,
    now: u64,
    replaces: Option<&str>,
) -> Result<Option<&'a Record>, Error> {
    let selected = selected(state, authority, key, now);
    match (selected.and_then(|row| row.grant.as_ref()), replaces) {
        (None, None) => Ok(None),
        (Some(grant), Some(id)) if grant.id == id => Ok(selected),
        (_, Some(_)) => Err(Error::StaleSnapshot),
        (Some(_), None) => Err(Error::Invalid(
            "a temporary policy batch is already active; pass its grant ID as replaces_grant_id and include all changes to keep",
        )),
    }
}

fn selected<'a>(
    state: &'a State,
    authority: &Authority,
    key: &str,
    now: u64,
) -> Option<&'a Record> {
    state
        .session_grants
        .sessions
        .get(key)?
        .iter()
        .filter_map(|id| state.session_grants.records.get(id))
        .find(|record| {
            record.policy.is_some()
                && matches!(
                    record.effective_with(authority, now),
                    "active" | "suspended"
                )
        })
}

struct ProposalInput {
    reference: String,
    replaces: Option<String>,
    duration: u64,
    reason: Option<String>,
    changes: changes::Input,
}

fn proposal_input(context: &Context, args: &Value) -> Result<ProposalInput, Error> {
    let mut fields = args
        .as_object()
        .cloned()
        .ok_or(Error::Invalid("invalid temporary policy arguments"))?;
    if !fields.keys().all(|key| {
        [
            "change",
            "changes",
            "session_ref",
            "duration_seconds",
            "reason",
            "idempotency_key",
            "replaces_grant_id",
        ]
        .contains(&key.as_str())
    }) {
        return Err(Error::Invalid(
            "temporary policy requires change or changes without an argv scope or Deny overrides",
        ));
    }
    let reference = reference(context, args)?;
    fields.remove("session_ref");
    let replaces = match fields.remove("replaces_grant_id") {
        Some(Value::String(id)) => Some(id),
        Some(_) => return Err(Error::Invalid("replaces_grant_id must be a grant ID")),
        None => None,
    };
    let duration = fields
        .remove("duration_seconds")
        .map_or(Some(super::default_duration()), |value| value.as_u64())
        .filter(|duration| (60..=28_800).contains(duration))
        .ok_or(Error::Invalid("invalid session grant duration"))?;
    let reason: Option<String> =
        serde_json::from_value(fields.remove("reason").unwrap_or(Value::Null))
            .map_err(|_| Error::Invalid("invalid session grant reason"))?;
    if reason
        .as_ref()
        .is_some_and(|r| r.len() > 1024 || r.contains('\0'))
    {
        return Err(Error::Invalid("invalid session grant reason"));
    }
    let changes: changes::Input = serde_json::from_value(Value::Object(fields))
        .map_err(|_| Error::Invalid("invalid temporary policy change"))?;
    changes::validate_input(&changes)?;
    Ok(ProposalInput {
        reference,
        replaces,
        duration,
        reason,
        changes,
    })
}

fn prepare_candidate(
    context: &Context,
    before: &mut State,
    changes: &[&changes::Change],
    base: &str,
    replacement: Option<Replacement>,
) -> Result<(Candidate, registry_trust::Guard), Error> {
    let (candidate, metadata, _) =
        changes::prepare_all(context, before, changes, &|| Ok(()), None)?;
    let mut texts = files::write::texts(context, before, &candidate, &metadata)?;
    let rebuilt = files::write::bundle(Path::new(&context.project_root), &texts, true)?;
    changes::historical::validate(&before.candidates["project"], &rebuilt)?;
    let diff = changes::diff::between(
        &before.operator,
        &before.candidates["project"],
        &metadata,
        &rebuilt,
    );
    if diff.as_array().is_none_or(Vec::is_empty) {
        return Err(Error::Invalid("temporary policy batch has no changes"));
    }
    for text in texts.values_mut() {
        text.before = None;
    }
    let digest = crate::review::candidate_identity(&rebuilt);
    let evaluator = evaluator(rebuilt)?;
    let metadata =
        json!({"installed":metadata["installed"],"registry_trust":metadata["registry_trust"]});
    let registry = registry_trust::guard_effective(&metadata, evaluator.effective(), &|| Ok(()))?;
    let policy = Candidate {
        base: base.into(),
        digest,
        files: texts,
        metadata,
        registry_revision: registry.revision.clone(),
        changes: diff,
        replacement,
    };
    Ok((policy, registry))
}

pub(super) fn propose(context: &Context, args: &Value) -> Result<Value, Error> {
    let input = proposal_input(context, args)?;
    let changes = input.changes.changes()?;
    changes::validate_changes(&changes)?;
    let root = Path::new(&context.project_root);
    let store = store(context)?;
    let mut before = store.read_following_files()?;
    before.check(context)?;
    before.check_operations()?;
    if !crate::review::uses_explicit_policy(root) {
        return Err(Error::Invalid(
            "temporary policy changes require explicit access policy",
        ));
    }
    let base = files::captured_plan_key(root, before.followed_files.as_deref())?;
    let now = crate::review::clock::now_ms()?;
    let authority = Authority::with_base(&before, Some(base.clone()));
    let (session_key, session) = target(&before, context, &authority, &input.reference, now)?;
    let scope = json!(changes);
    let owner = context.retry_owner();
    let key = input.changes.idempotency_key.clone().unwrap_or_else(|| {
        hash(&json!([
            base,
            scope,
            input.duration,
            input.reason,
            input.replaces
        ]))
    });
    let existing = |state: &State, authority: &Authority| {
        input.existing(context, state, authority, &scope, (&owner, &key), now)
    };
    if let Some(row) = existing(&before, &authority)? {
        return Ok(row);
    }
    let replacement = check_slot(
        &before,
        &authority,
        &session_key,
        now,
        input.replaces.as_deref(),
    )?
    .and_then(|row| row.policy.as_ref().zip(row.grant.as_ref()))
    .map(|(policy, grant)| Replacement {
        grant_id: grant.id.clone(),
        changes: policy.changes.clone(),
    });
    let (policy, _registry) =
        prepare_candidate(context, &mut before, &changes, &base, replacement)?;
    store.update_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        if files::plan_key(root)? != base {
            return Err(Error::StaleSnapshot);
        }
        let authority = Authority::with_base(state, Some(base));
        let (_, mut current) = target(state, context, &authority, &input.reference, now)?;
        if session.registration != current.registration {
            return Err(Error::StaleSnapshot);
        }
        state.session_grants.compact(now);
        if let Some(row) = existing(state, &authority)? {
            return Ok(row);
        }
        check_slot(
            state,
            &authority,
            &session_key,
            now,
            input.replaces.as_deref(),
        )?;
        super::make_room(state, &authority, &current, now)?;
        current.registration = super::registration(state, &current.agent)?;
        let row = Record {
            id: state.id("session-proposal"),
            reconsiders: None,
            reconsiders_digest: None,
            session_key,
            session: current,
            owner: owner.clone(),
            key: key.clone(),
            created: now,
            duration: input.duration,
            scope: scope.clone(),
            policy: Some(policy),
            scope_checks: Vec::new(),
            overrides: json!([]),
            override_evidence: json!([]),
            reason: input.reason.clone(),
            activation: Value::Null,
            protection: super::protection(state),
            provenance: context.provenance(),
            digest: String::new(),
            status: "pending".into(),
            grant: None,
            terminal: None,
            terminal_reason: None,
        };
        retain_proposal(context, state, &authority, row, now)
    })
}

impl ProposalInput {
    fn existing(
        &self,
        context: &Context,
        state: &State,
        authority: &Authority,
        scope: &Value,
        (owner, key): (&str, &str),
        now: u64,
    ) -> Result<Option<Value>, Error> {
        let rendered = |row: &Record| {
            let value = super::view::public_with(row, state, authority, now);
            super::version::annotate(context, row, value)
        };
        for row in state
            .session_grants
            .records
            .values()
            .filter(|row| row.policy.is_some() && row.session.reference == self.reference)
        {
            let same = row.scope == *scope
                && row.duration == self.duration
                && row.reason == self.reason
                && row.policy.as_ref().and_then(Candidate::replaces_grant_id)
                    == self.replaces.as_deref();
            if self.changes.idempotency_key.is_some() && row.owner == owner && row.key == key {
                if !same {
                    return Err(Error::Invalid(
                        "idempotency_conflict: use a new key for a changed candidate",
                    ));
                }
                return Ok(Some(rendered(row)));
            }
            if same
                && matches!(
                    row.effective_with(authority, now),
                    "pending" | "active" | "declined" | "suspended"
                )
            {
                return Ok(Some(rendered(row)));
            }
        }
        Ok(None)
    }
}

fn retain_proposal(
    context: &Context,
    state: &mut State,
    authority: &Authority,
    mut row: Record,
    now: u64,
) -> Result<Value, Error> {
    row.digest = row.digest();
    super::view::message(&row, &context.project_root, now)?;
    let result = super::view::public_with(&row, state, authority, now);
    let result = super::version::annotate(context, &row, result);
    super::event(state, context, "session_grant_proposed", &row);
    state.session_grants.records.insert(row.id.clone(), row);
    validate_registry(&state.session_grants)?;
    Ok(result)
}

pub(super) fn message(row: &Record, policy: &Candidate, root: &str) -> Result<String, Error> {
    let quote = super::view::quote;
    let mut message = format!(
        "Apply temporary Shield policy for one conversation?\n\nProject: {}\nAgent: {}\nConversation: {}\nSession reference: {}\n\nAccept the whole batch for {} seconds, until the conversation ends, the grant is revoked, or the reviewed policy changes. Shield's fixed protections and the host sandbox still apply.\n\nChanges below can widen permission, including removing or narrowing rules and exclusions or changing what a pack classifies. Review every before/after entry and selected pack.\n\n",
        quote(root),
        quote(&row.session.agent),
        quote(&row.session.session_id),
        quote(&row.session.reference),
        row.duration,
    );
    if let Some(prior) = &policy.replacement {
        let _ = write!(
            message,
            "This replaces grant {} on acceptance and starts a new duration. Only the changes in the proposed batch will continue.\n\nCurrent batch:\n",
            quote(&prior.grant_id),
        );
        for change in prior.changes.as_array().into_iter().flatten() {
            message.push_str(&quote(&change.to_string()));
            message.push('\n');
        }
        message.push_str("\nProposed batch:\n");
    }
    for change in policy.changes.as_array().into_iter().flatten() {
        message.push_str(&quote(&change.to_string()));
        message.push('\n');
    }
    if let Some(reason) = &row.reason {
        let _ = write!(message, "\nAgent reason: {}", quote(reason));
    }
    if message.len() > super::MAX_FORM {
        return Err(Error::Invalid(
            "temporary policy review exceeds 12000 bytes; narrow the batch",
        ));
    }
    Ok(message)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct ModeRecord {
    pub(in crate::review) session: Conversation,
    pub(in crate::review) mode: Mode,
    pub(in crate::review) revision: String,
}

pub(in crate::review) fn mode_record<'a>(
    state: &'a State,
    authority: &Authority,
    key: &str,
    now: u64,
) -> Option<&'a ModeRecord> {
    let registry = &state.session_grants;
    let entry = registry.modes.get(key)?;
    let session = registry.contexts.get(key)?;
    // Enforce retention before the next writer compacts expired bindings.
    (now < session.created.saturating_add(super::RETAIN)
        && session.reference == entry.session.reference
        && authority.direct(&entry.session.agent, &entry.session.registration))
    .then_some(entry)
}

/// Session authorization state retained through native disposition, including
/// absence of a grant or mode so a concurrent tightening cannot release an old
/// Allow. The advisory conversation reference is kept outside this binding so
/// capturing it on a parallel hook cannot invalidate unchanged authority.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NativeSession {
    key: String,
    policy: Option<(String, String)>,
    mode: Mode,
    mode_revision: Option<String>,
}

pub(crate) struct HostSession {
    pub(crate) binding: NativeSession,
    pub(crate) reference: Option<String>,
    pub(crate) overlay: Option<SessionOverlay>,
}

pub(crate) struct SessionOverlay {
    pub(crate) evaluator: Evaluator,
    pub(crate) candidate: Candidate,
    pub(crate) evidence: Value,
}

impl SessionOverlay {
    fn from_record(record: &Record, root: &Path) -> Result<Self, Error> {
        let grant = record.grant.as_ref().ok_or(Error::StaleSnapshot)?;
        let candidate = record.policy.clone().ok_or(Error::StaleSnapshot)?;
        let evaluator = candidate.evaluator(root)?;
        let evidence = json!({"kind":"session_grant","coverage":"session_policy",
            "grants":[{"grant_id":grant.id,"approval_id":grant.approval}]});
        Ok(Self {
            evaluator,
            candidate,
            evidence,
        })
    }
}

impl NativeSession {
    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn from_host(
        state: &State,
        agent: &str,
        session: &str,
        base: &str,
    ) -> Result<HostSession, Error> {
        let key = super::session_key(agent, session);
        let now = crate::review::clock::now_ms()?;
        let authority = Authority::with_base(state, Some(base.into()));
        let (binding, record) = Self::read(state, key, &authority, now)?;
        let reference = state
            .session_grants
            .contexts
            .get(&binding.key)
            .filter(|context| {
                now < context.created.saturating_add(super::RETAIN)
                    && authority.context_matches(&binding.key, context)
            })
            .map(|context| context.reference.clone());
        let overlay = record
            .map(|record| SessionOverlay::from_record(record, Path::new(&state.project_root)))
            .transpose()?;
        Ok(HostSession {
            binding,
            reference,
            overlay,
        })
    }

    fn read<'a>(
        state: &'a State,
        key: String,
        authority: &Authority,
        now: u64,
    ) -> Result<(Self, Option<&'a Record>), Error> {
        state.check_operations()?;
        let record = selected(state, authority, &key, now)
            .filter(|row| row.effective_with(authority, now) == "active");
        let mode = mode_record(state, authority, &key, now);
        Ok((
            Self {
                key,
                policy: record.map(|record| (record.id.clone(), record.digest.clone())),
                mode: mode.map_or(Mode::Default, |row| row.mode),
                mode_revision: mode.map(|row| row.revision.clone()),
            },
            record,
        ))
    }

    pub(crate) fn check(&self, state: &State, base: &str) -> Result<(), Error> {
        let now = crate::review::clock::now_ms()?;
        let authority = Authority::with_base(state, Some(base.into()));
        let (current, _) = Self::read(state, self.key.clone(), &authority, now)?;
        if current != *self {
            return Err(Error::StaleSnapshot);
        }
        Ok(())
    }
}
