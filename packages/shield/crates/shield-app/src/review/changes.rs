//! Complete project candidates shared by MCP proposal capture and operator commit.
pub(super) mod diff;
pub(in crate::review) mod historical;
pub(super) mod preparation;
pub(super) mod project_files;
use super::{Checkpoint, Context, Error, model::Proposal, snapshots, storage::Store};
use crate::{configuration, policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Change {
    RuleAdd {
        rule: policy::resolution::normalized::Rule,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    RuleEdit {
        rule_id: String,
        rule: policy::resolution::normalized::Rule,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    RuleRemove {
        rule_id: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    PackAdd {
        reference: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    PackUpdate {
        #[serde(default, deserialize_with = "present")]
        reference: Option<String>,
    },
    PackRemove {
        reference: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    PackConfigure {
        reference: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        set: BTreeMap<String, Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unset: Vec<String>,
        #[serde(
            default,
            rename = "override",
            skip_serializing_if = "BTreeMap::is_empty"
        )]
        overrides: BTreeMap<String, policy::Override>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clear_override: Vec<String>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    AccessPathAdd {
        access: Access,
        path: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
    AccessPathRemove {
        access: Access,
        path: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        layer: Option<Layer>,
    },
}

impl Change {
    /// What the change writes, as keys that a later change to the same thing
    /// shares: a rule ID, a pack's `publisher/name` (`pack:*` for every pack)
    /// or an access path. The layer is ignored. `installed` names the
    /// installed pack a reference selects; a pack that is not installed is
    /// keyed by the reference's last two segments, without its version.
    fn targets(&self, installed: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
        let pack = |reference: &str| {
            if let Some(id) = installed(reference) {
                return format!("pack:{id}");
            }
            let unversioned = reference.split('@').next().unwrap_or_default();
            let mut parts = unversioned.rsplit('/');
            let name = parts.next().unwrap_or_default();
            match parts.next() {
                Some(publisher) => format!("pack:{publisher}/{name}"),
                None => format!("pack:{name}"),
            }
        };
        match self {
            Self::RuleAdd { rule, .. } => vec![format!("rule:{}", rule.id)],
            Self::RuleEdit { rule_id, rule, .. } => {
                vec![format!("rule:{rule_id}"), format!("rule:{}", rule.id)]
            }
            Self::RuleRemove { rule_id, .. } => vec![format!("rule:{rule_id}")],
            Self::PackAdd { reference, .. }
            | Self::PackRemove { reference, .. }
            | Self::PackConfigure { reference, .. }
            | Self::PackUpdate {
                reference: Some(reference),
            } => vec![pack(reference)],
            Self::PackUpdate { reference: None } => vec!["pack:*".into()],
            Self::AccessPathAdd { path, .. } | Self::AccessPathRemove { path, .. } => {
                vec![format!("access_path:{path}")]
            }
        }
    }
}

/// Whether a new proposal with `targets` replaces the retained `row`: the
/// caller named it, or both change a common target.
fn supersedes(row: &Proposal, named: Option<&str>, targets: &[String]) -> bool {
    if named == Some(row.id.as_str()) {
        return true;
    }
    let all_packs = |a: &str, b: &str| a == "pack:*" && b.starts_with("pack:");
    match row.links["targets"].as_array() {
        Some(previous) => previous.iter().filter_map(Value::as_str).any(|old| {
            targets
                .iter()
                .any(|new| new.as_str() == old || all_packs(new, old) || all_packs(old, new))
        }),
        // Earlier releases only recorded a target for single-rule proposals.
        None => {
            !row.rule_id.is_empty()
                && targets
                    .iter()
                    .any(|new| new.strip_prefix("rule:") == Some(row.rule_id.as_str()))
        }
    }
}

/// The configuration layer a change writes: shared project files, or the
/// developer's uncommitted local configuration.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Layer {
    Project,
    Local,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Access {
    Read,
    Write,
    DenyRead,
    DenyWrite,
}

/// The most changes one proposal applies together.
const MAX_BATCH: usize = 16;
pub(super) const MAX_REVIEW_IDS: usize = 16;
// Two observed variants per linked family and one restrictive example.
pub(super) const MAX_COMMAND_CHECKS: usize = MAX_REVIEW_IDS * 2 + 1;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    /// Captured application workflow data; never deserialized from tool arguments.
    #[serde(skip)]
    pub(super) prepared: Option<Prepared>,
    /// Private workflow binding; never accepted from model-supplied JSON.
    #[serde(skip)]
    pub(super) expected_policy_revision: Option<String>,
    /// Whether Shield derived `idempotency_key` because the agent set none.
    #[serde(skip)]
    pub(super) derived_key: bool,
    /// One change, or `changes` for several applied together.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) change: Option<Change>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) changes: Option<Vec<Change>>,
    #[serde(default, deserialize_with = "present")]
    pub(super) idempotency_key: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) agent_reason: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) source_entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) review_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    command_checks: Vec<CommandCheck>,
    #[serde(default, deserialize_with = "present")]
    pub(super) supersedes_proposal_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CommandCheck {
    input: Value,
    context: Value,
    expected: policy::Decision,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

impl Input {
    /// The submitted changes in order: exactly one of `change` or a nonempty,
    /// bounded `changes`.
    pub(super) fn changes(&self) -> Result<Vec<&Change>, Error> {
        match (&self.change, &self.changes) {
            (Some(change), None) => Ok(vec![change]),
            (None, Some(changes)) if (1..=MAX_BATCH).contains(&changes.len()) => {
                Ok(changes.iter().collect())
            }
            _ => Err(Error::Invalid("propose either one change or 1-16 changes")),
        }
    }

    /// The retry key: the agent's own, or one derived from the submitted
    /// input, so an identical retry finds its proposal and a changed one is new.
    fn retry_key(&self) -> String {
        self.idempotency_key.clone().unwrap_or_else(|| {
            let digest = policy::fingerprint(json!(self).to_string().as_bytes());
            format!("proposal-{}", &digest[..32])
        })
    }

    /// The retained proposal this submission replays. Without a key of its
    /// own, a submission passes over a proposal that a policy change closed:
    /// the same change is then prepared again on the current files.
    fn replayed<'a>(
        &self,
        proposals: &'a mut [Proposal],
        owner: &str,
        key: &str,
    ) -> Option<&'a mut Proposal> {
        let keyed = self.idempotency_key.is_some() && !self.derived_key;
        proposals.iter_mut().find(|row| {
            row.retry_owner == owner && row.retry_key == key && (keyed || row.status != "stale")
        })
    }
}

/// What a proposal's `command_checks` have to show.
const COMMAND_CHECK_COVERAGE: &str = "command_checks requires two different allowed argument vectors and one Ask or Deny boundary; one allowed vector is enough when every Allow rule in the proposal has arguments of kind exact and no pack is added, updated or configured";

/// Live pending proposals a project retains.
const MAX_PENDING_PROPOSALS: usize = 128;
/// Proposals a project retains in every status.
const MAX_RETAINED_PROPOSALS: usize = 1024;

/// Refuse a new proposal when either bound is reached, with the counts.
fn capacity(proposals: &[Proposal]) -> Result<(), Error> {
    let pending = proposals.iter().filter(|p| p.status == "pending").count();
    let (kind, limit) = if pending >= MAX_PENDING_PROPOSALS {
        (super::CapacityKind::Proposals, MAX_PENDING_PROPOSALS)
    } else if proposals.len() >= MAX_RETAINED_PROPOSALS {
        (
            super::CapacityKind::RetainedProposals,
            MAX_RETAINED_PROPOSALS,
        )
    } else {
        return Ok(());
    };
    Err(Error::Capacity {
        kind,
        pending,
        retained: proposals.len(),
        limit,
    })
}

type PreparedPair = (configuration::Evaluator, configuration::Evaluator);
pub(super) type CandidateChange = (Value, Value, Option<configuration::Snapshot>);
/// An installation candidate whose exact artifacts were captured before user input.
#[derive(Serialize, Deserialize)]
pub(super) struct Prepared {
    pub(super) binding: String,
    pub(super) candidate: Value,
    pub(super) metadata: Value,
    pub(super) comparison: Option<Value>,
}

pub(super) fn prepared_binding(state: &super::model::State) -> String {
    policy::fingerprint(
        json!({"candidates":super::map_digest(&state.candidates),"metadata":state.operator})
            .to_string()
            .as_bytes(),
    )
}
/// Reserve handles for a base and candidate with their metadata, their
/// [`super::candidate_identity`] digests and, for a fresh review, their plans.
type Reservation<'a> = &'a mut dyn FnMut(
    (&Value, &Value),
    (&Value, &Value),
    (&str, &str),
    Option<PreparedPair>,
) -> Result<(), Error>;

/// An explicitly keyed completed captured operation can replay without acquiring
/// its inputs again. Pending operations still bind the complete captured image.
pub(super) fn applied_retry(context: &Context, input: &Input) -> Result<bool, Error> {
    validate_input(input)?;
    let Some(key) = &input.idempotency_key else {
        return Ok(false);
    };
    let state = Store::open(Path::new(&context.project_root))?.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    let request = policy::fingerprint(json!(input).to_string().as_bytes());
    Ok(state.proposals.iter().any(|row| {
        row.retry_owner == context.retry_owner()
            && row.retry_key == *key
            && row.status == "applied"
            && row
                .signature
                .split_once(':')
                .is_some_and(|(original, _)| original == request)
    }))
}

#[expect(
    clippy::too_many_lines,
    reason = "Keep ordered capture, reservation and writer-locked revalidation together with their request-owned spans"
)]
pub(super) fn propose(
    context: &Context,
    input: &Input,
    checkpoint: Checkpoint<'_>,
    reserve: Reservation<'_>,
    present: &dyn Fn(&Proposal) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let _trace = crate::diagnostics::trace::span("proposal.prepare");
    validate_input(input)?;
    let changes = input.changes()?;
    validate_command_checks(input, &changes)?;
    let request_signature = policy::fingerprint(json!(input).to_string().as_bytes());
    let mut signature = request_signature.clone();
    if let Some(prepared) = &input.prepared {
        let captured = policy::fingerprint(
            json!([
                input,
                prepared.binding,
                prepared.candidate,
                prepared.metadata
            ])
            .to_string()
            .as_bytes(),
        );
        signature = format!("{request_signature}:{captured}");
    }
    let mut retry_key = input.retry_key();
    if input.idempotency_key.is_none() && input.prepared.is_some() {
        retry_key = format!(
            "proposal-{}",
            &policy::fingerprint(signature.as_bytes())[..32]
        );
    }
    let store = Store::open(Path::new(&context.project_root))?;
    let mut before = store.read_following_files()?;
    before.check(context)?;
    before.check_operations()?;
    if input
        .expected_policy_revision
        .as_ref()
        .is_some_and(|revision| revision != &before.policy_revision)
    {
        return Err(Error::StaleSnapshot);
    }
    if before.candidates.len() != 1 {
        return Err(Error::Invalid(
            "operator workflow requires project-only policy",
        ));
    }
    let retry_owner = context.retry_owner();
    if let Some(row) = input.replayed(&mut before.proposals, &retry_owner, &retry_key) {
        let applied_replay = input.idempotency_key.is_some()
            && row.status == "applied"
            && row
                .signature
                .split_once(':')
                .is_some_and(|(original, _)| original == request_signature);
        if row.signature != signature && !applied_replay {
            return Err(Error::Invalid("idempotency key reused with changed input"));
        }
        // Hydration checked the stored digests against these candidates.
        store.hydrate_proposal(row)?;
        reserve(
            (&row.base_candidate, &row.base_metadata),
            (&row.candidate, &row.candidate_metadata),
            (&row.base_digest, &row.candidate_digest),
            None,
        )?;
        return present(row);
    }
    super::web_reviews::check_proposal(&before, context, &input.review_ids)?;
    checkpoint()?;
    if !input.review_ids.is_empty()
        && changes.iter().any(|change| {
            matches!(change,
        Change::RuleAdd {rule, ..} | Change::RuleEdit {rule, ..}
        if rule.conditions["domain"] == "argv" && json!(rule.decision) == "allow")
        })
    {
        require_family_examples(context, &input.review_ids, &input.command_checks)?;
    }
    context
        .progress
        .stage(super::progress::Stage::PreparePolicy);
    let (mut before, base_plan, base_snapshots) = Store::read_for_comparison(before)?;
    let (candidate, meta, captured) = if let Some(prepared) = &input.prepared {
        if prepared.binding != prepared_binding(&before) {
            return Err(Error::StaleSnapshot);
        }
        (prepared.candidate.clone(), prepared.metadata.clone(), None)
    } else {
        let _trace = crate::diagnostics::trace::span("proposal.changes");
        prepare_all(
            context,
            &mut before,
            &changes,
            checkpoint,
            base_snapshots.first().map(|(_, snapshot)| snapshot),
        )?
    };
    // Applying writes the files only while they still hold what this review
    // was prepared from.
    let reviewed_paths = {
        let _trace = crate::diagnostics::trace::span("proposal.reviewed_paths");
        Some(super::files::write::base(
            context, &before, &candidate, &meta,
        )?)
    };
    // The proposal is the file texts it writes. Both sides are rebuilt from
    // them here, as every later load rebuilds them and refuses texts that
    // no longer match these digests.
    let files = {
        let _trace = crate::diagnostics::trace::span("proposal.file_texts");
        super::files::write::texts(context, &before, &candidate, &meta)?
    };
    let root = Path::new(&context.project_root);
    let prepared_candidate = candidate;
    let (candidate, base_candidate) = {
        let _trace = crate::diagnostics::trace::span("proposal.rebuild_sides");
        (
            super::files::write::bundle(root, &files, true)?,
            super::files::write::bundle(root, &files, false)?,
        )
    };
    // The prepared plan and comparison describe the stored candidate only
    // when the texts rebuild it exactly.
    let rebuilt_exactly = candidate == prepared_candidate;
    let captured = captured.filter(|_| rebuilt_exactly);
    let mut after = BTreeMap::new();
    {
        let _trace = crate::diagnostics::trace::span("proposal.historical");
        historical::validate(&base_candidate, &candidate)?;
    }
    after.insert("project".into(), candidate.clone());
    let next_snapshots = {
        let _trace = crate::diagnostics::trace::span("proposal.capture_next");
        match captured {
            Some(snapshot) => vec![(policy::Scope::Project, snapshot)],
            None => snapshots(&after)?,
        }
    };
    let mut comparison = {
        let _trace = crate::diagnostics::trace::span("proposal.compare");
        if let Some(comparison) = input
            .prepared
            .as_ref()
            .and_then(|prepared| prepared.comparison.as_ref())
            .filter(|_| rebuilt_exactly)
        {
            comparison.clone()
        } else {
            context
                .progress
                .stage(super::progress::Stage::ComparePolicy);
            json!(configuration::compare_policy(
                &base_snapshots,
                &next_snapshots
            )?)
        }
    };
    let next_plan = configuration::Evaluator::new(next_snapshots)?;
    if !input.command_checks.is_empty() {
        comparison["command_checks"] = check_commands(
            context,
            &base_plan,
            &next_plan,
            &meta,
            &input.command_checks,
            required_allowed_vectors(&changes),
            checkpoint,
        )?;
    }
    context
        .progress
        .stage(super::progress::Stage::PrepareReview);
    compare_prefixes(
        Path::new(&context.project_root),
        &before,
        &base_plan,
        &next_plan,
        &mut comparison,
    );
    if let Some(summary) =
        diff::override_permission_review(&base_candidate, &candidate, &comparison)
    {
        comparison["override_permission_review"] = summary;
    }
    if let Some(lines) = super::formatting_changes(&base_candidate, &candidate) {
        comparison["formatting"] = lines;
    }
    // Each side is hashed once: the handles, the presentation and the
    // proposal row all bind these identities.
    let presentation_before = super::candidate_identity(&base_candidate);
    let presentation_after = super::candidate_identity(&candidate);
    {
        let _trace = crate::diagnostics::trace::span("proposal.reserve");
        reserve(
            (&base_candidate, &before.operator),
            (&candidate, &meta),
            (&presentation_before, &presentation_after),
            Some((base_plan, next_plan)),
        )?;
    }
    checkpoint()?;
    // A file that would only be written in another form, such as a lock an
    // earlier Shield rendered, is no change to review.
    let same_policy = prepared_candidate == before.candidates["project"]
        || files.values().all(|texts| texts.before == texts.after);
    if same_policy && meta == before.operator {
        let mut result =
            json!({"unchanged":true,"committed":false,"policy_revision":before.policy_revision});
        if let Some(references) = updated_packs(&changes) {
            super::packs::explain_unchanged_update(
                context,
                &before,
                &references,
                "call pack_update with its reference and @version",
                &mut result,
            );
        }
        return Ok(result);
    }
    // The complete base was validated above. Under the writer lock, bind to
    // those exact source bytes and metadata instead of hydrating every retained
    // proposal and preparing the same active policy again.
    let presentation_ref = super::model::presentation::capture(
        &before,
        (&base_candidate, &candidate),
        (&presentation_before, &presentation_after),
        &meta,
        &comparison,
    )
    .ok()
    .flatten()
    .unwrap_or(Value::Null);
    let installed = |reference: &str| super::packs::installed_id(&before, reference);
    let mut targets: Vec<String> = changes
        .iter()
        .flat_map(|change| change.targets(&installed))
        .collect();
    targets.sort();
    targets.dedup();
    store.update_checkpoint(context, checkpoint, |state| {
        state.check_operations()?;
        if state.policy_revision != before.policy_revision
            || state.operator != before.operator
            || state.candidates != before.candidates
        {
            return Err(Error::StaleSnapshot);
        }
        if let Some(row) = input.replayed(&mut state.proposals, &retry_owner, &retry_key) {
            let applied_replay = input.idempotency_key.is_some() && row.status == "applied"
                && row.signature.split_once(':').is_some_and(|(original, _)| original == request_signature);
            return if row.signature == signature || applied_replay {
                // A concurrent identical request may have won after our first
                // read. Reserve that retained row, not this request's candidate.
                store.hydrate_proposal(row)?;
                reserve((&row.base_candidate, &row.base_metadata), (&row.candidate, &row.candidate_metadata), (&row.base_digest, &row.candidate_digest), None)?;
                present(row)
            } else { Err(Error::Invalid("idempotency key reused with changed input")) };
        }
        if input.supersedes_proposal_id.as_ref().is_some_and(|id| !state.proposals.iter().any(|p| p.id == *id)) { return Err(Error::Missing); }
        super::web_reviews::check_proposal(state, context, &input.review_ids)?;
        let id = state.id("proposal");
        for previous in &mut state.proposals {
            if previous.status == "pending"
                && super::proposal_lifecycle::owns(previous, context)
                && supersedes(previous, input.supersedes_proposal_id.as_deref(), &targets)
            {
                super::proposal_lifecycle::supersede(previous, &id);
            }
        }
        super::proposal_lifecycle::reclaim(state);
        capacity(&state.proposals)?;
        super::web_reviews::attach(state, context, &input.review_ids, &id)?;
        let (kind, rule_id) = match changes.as_slice() {
            [change] => (json!(change)["kind"].as_str().unwrap_or_default().to_owned(), match change { Change::RuleAdd { rule, .. } | Change::RuleEdit { rule, .. } => rule.id.clone(), Change::RuleRemove { rule_id, .. } => rule_id.clone(), _ => String::new() }),
            _ => ("batch".to_owned(), String::new()),
        };
        let event = state.event("proposal_created", context, json!({"proposal_id":id,"source_entry_id":input.source_entry_id,"supersedes_proposal_id":input.supersedes_proposal_id}),json!({"agent_reason":input.agent_reason}),json!({"operation":kind,"policy_revision":state.policy_revision}));
        let mut event = event;
        event["links"]["review_ids"] = json!(input.review_ids);
        // The row alone keeps its targets, to find what a later proposal replaces.
        let mut links = event["links"].clone();
        links["targets"] = json!(targets);
        event["details"]["presentation"] =
            super::model::presentation::digest(&presentation_ref);
        event["details"]["before_candidate"] = json!(presentation_before);
        event["details"]["after_candidate"] = json!(presentation_after);
        let row = Proposal { id, created_at:event["recorded_at"].as_str().ok_or(Error::Invalid("timestamp unavailable"))?.into(), status:"pending".into(), provenance:context.provenance(), links, reasons:event["reasons"].clone(), policy_revision:state.policy_revision.clone(),target_scope:"project".into(),operation:kind,rule_id,candidate_digest:presentation_after.clone(),base_digest:presentation_before.clone(),files:files.clone(),candidate,base_candidate:base_candidate.clone(),retired_candidate:None,retired_base_candidate:None,base_metadata:before.operator.clone(),candidate_metadata:meta,receipt:Value::Null,comparison,presentation:presentation_ref,operator:None,retry_key:retry_key.clone(),retry_owner:context.retry_owner(),signature,reviewed_files:None, reviewed_paths, interaction:Some(super::proposal_lifecycle::Interaction::new(context)?), closed_reason:None };
        let result = {
            let _trace = crate::diagnostics::trace::span("proposal.present");
            present(&row)?
        };
        state.proposals.push(row);
        state.record(event);
        Ok(result)
    })
}

/// The references of a request that only updates packs, empty when it selects
/// every direct pack.
fn updated_packs<'a>(changes: &[&'a Change]) -> Option<Vec<&'a str>> {
    let references = changes
        .iter()
        .map(|change| match change {
            Change::PackUpdate { reference } => Some(reference.as_deref()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(
        references
            .into_iter()
            .collect::<Option<_>>()
            .unwrap_or_default(),
    )
}

pub(super) fn compare_prefixes(
    root: &Path,
    state: &super::model::State,
    before: &configuration::Evaluator,
    after: &configuration::Evaluator,
    comparison: &mut Value,
) {
    let old: std::collections::BTreeSet<_> = before.codex_prefixes().iter().collect();
    let new: std::collections::BTreeSet<_> = after.codex_prefixes().iter().collect();
    let fields = comparison
        .as_object_mut()
        .expect("policy comparison object");
    fields.remove("codex_prefixes");
    fields.remove("codex_prefix_review");
    let refresh = if after.effective().explicit_access() {
        use super::integrations::prefix_rules;
        if !state.settings.enabled() {
            return;
        }
        let Ok(changes) = prefix_rules::plan(root, &state.operator, after.codex_prefixes()) else {
            return;
        };
        let Some(change) = changes
            .iter()
            .find(|change| Some(change.path.as_str()) == prefix_rules::codex_path())
        else {
            return;
        };
        if let Some(rendered) = &change.after {
            fields.insert(
                "codex_prefix_review".into(),
                json!(prefix_rules::review_key(change.before.as_deref(), rendered)),
            );
        }
        crate::agents::find("codex").is_some_and(|adapter| {
            let active = adapter.prefix_rules(before.codex_prefixes());
            !adapter.same_prefix_rules(change.before.as_deref(), active.as_deref())
        })
    } else {
        false
    };
    if refresh || old != new {
        let added: Vec<_> = if refresh {
            new.iter().copied().collect()
        } else {
            new.difference(&old).copied().collect()
        };
        comparison["codex_prefixes"] =
            json!({"added":added,"removed":old.difference(&new).collect::<Vec<_>>()});
    }
}

/// The candidate after every change in order, each prepared against the
/// candidate and pack state the previous one produced, so a batch commits as
/// one generation.
pub(super) fn prepare_all(
    context: &Context,
    state: &mut super::model::State,
    changes: &[&Change],
    checkpoint: Checkpoint<'_>,
    patterns: Option<&configuration::Snapshot>,
) -> Result<CandidateChange, Error> {
    validate_changes(changes)?;
    validate_rule_targets(&state.candidates["project"], changes)?;
    // Each step reads the state the previous one produced; the loaded
    // candidate and pack state are restored afterwards, whatever the outcome.
    let candidate = state.candidates.get("project").cloned();
    let operator = state.operator.clone();
    let mut steps = || {
        let mut prepared = None;
        for change in changes {
            checkpoint()?;
            let previous = prepared
                .as_ref()
                .and_then(|(_, _, snapshot): &CandidateChange| snapshot.as_ref())
                .or(patterns);
            let (candidate, meta, snapshot) = prepare(context, state, change, previous)?;
            state.candidates.insert("project".into(), candidate.clone());
            state.operator = meta.clone();
            prepared = Some((candidate, meta, snapshot));
        }
        prepared.ok_or(Error::Invalid("proposal has no changes"))
    };
    let result = steps();
    if let Some(candidate) = candidate {
        state.candidates.insert("project".into(), candidate);
    }
    state.operator = operator;
    result
}

/// Check proposed rules and their targets, in batch order, before background
/// work is admitted. Adding then editing/removing a rule in one batch remains valid.
pub(super) fn validate_rule_targets(candidate: &Value, changes: &[&Change]) -> Result<(), Error> {
    refuse_ignored_node_trust(candidate, changes)?;
    if !changes
        .iter()
        .any(|change| matches!(change, Change::RuleEdit { .. } | Change::RuleRemove { .. }))
    {
        return Ok(());
    }
    let mut ids = [
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    ];
    for (index, field) in ["rules", "local_rules"].into_iter().enumerate() {
        if let Some(source) = candidate[field].as_str() {
            let document = policy::inspect_retained_custom(source)?;
            for row in document["rules"].as_array().into_iter().flatten() {
                if let Some(id) = row["id"].as_str() {
                    ids[index].insert(id.to_owned());
                }
            }
        }
    }
    for change in changes {
        let (id, layer, remove, add) = match change {
            Change::RuleAdd { rule, layer } => (&rule.id, layer, false, true),
            Change::RuleEdit { rule_id, layer, .. } => (rule_id, layer, false, false),
            Change::RuleRemove { rule_id, layer } => (rule_id, layer, true, false),
            _ => continue,
        };
        let index = usize::from(*layer == Some(Layer::Local));
        if add {
            ids[index].insert(id.clone());
        } else if !ids[index].contains(id) {
            return Err(Error::RuleLayer {
                rule: id.chars().filter(|c| !c.is_control()).take(128).collect(),
                layer: if index == 1 { "local" } else { "project" },
                location: if ids[1 - index].contains(id) {
                    format!(
                        "; it exists in the {} layer",
                        if index == 1 { "project" } else { "local" }
                    )
                } else {
                    String::new()
                },
            });
        } else if remove {
            ids[index].remove(id);
        }
    }
    Ok(())
}

/// Refuse a proposed rule whose Node trust explicit policy would ignore. Rules
/// already in the policy files still load, and doctor reports them.
fn refuse_ignored_node_trust(candidate: &Value, changes: &[&Change]) -> Result<(), Error> {
    let proposed = changes.iter().any(|change| {
        matches!(change, Change::RuleAdd { rule, .. } | Change::RuleEdit { rule, .. }
            if rule.sets_legacy_node_trust())
    });
    if proposed && configuration::layers::merged(candidate)?["schema_version"] == 2 {
        return Err(Error::Invalid(
            "trust_project_node_scripts and trust_project_node_tests have no effect in explicit policy; set trust_execution: true on the rule instead, with bounded arguments, such as kind: exact, and conditions.cwd inside the project",
        ));
    }
    Ok(())
}

fn prepare(
    context: &Context,
    before: &super::model::State,
    change: &Change,
    patterns: Option<&configuration::Snapshot>,
) -> Result<CandidateChange, Error> {
    if matches!(
        change,
        Change::PackAdd { .. }
            | Change::PackUpdate { .. }
            | Change::PackRemove { .. }
            | Change::PackConfigure { .. }
    ) {
        return super::packs::prepare_change(context, before, change)
            .map(|(candidate, metadata)| (candidate, metadata, None));
    }
    if let Change::AccessPathAdd {
        access,
        path,
        layer,
    }
    | Change::AccessPathRemove {
        access,
        path,
        layer,
    } = change
    {
        let add = matches!(change, Change::AccessPathAdd { .. });
        return access_path(
            before,
            add,
            *access,
            path,
            *layer == Some(Layer::Local),
            patterns,
        );
    }
    custom_rule(before, change, patterns)
}

/// A candidate with one custom rule added, edited or removed in its layer.
pub(super) fn custom_rule(
    before: &super::model::State,
    change: &Change,
    patterns: Option<&configuration::Snapshot>,
) -> Result<CandidateChange, Error> {
    let candidate = &before.candidates["project"];
    let local = matches!(
        change,
        Change::RuleAdd {
            layer: Some(Layer::Local),
            ..
        } | Change::RuleEdit {
            layer: Some(Layer::Local),
            ..
        } | Change::RuleRemove {
            layer: Some(Layer::Local),
            ..
        }
    );
    let field = if local { "local_rules" } else { "rules" };
    let mut document: Value = candidate[field].as_str().map_or_else(
        || Ok(policy::rules::document(&[])?),
        |s| policy::normalize_retained_custom(s).map_err(Error::from),
    )?;
    let rows = document["rules"]
        .as_array_mut()
        .ok_or(Error::Invalid("rules missing"))?;
    match change {
        Change::RuleAdd { rule, .. } => {
            rule.validate()?;
            if rows.iter().any(|r| r["id"] == rule.id) {
                return Err(Error::Invalid("rule already exists"));
            }
            rows.push(json!(rule));
        }
        Change::RuleEdit { rule_id, rule, .. } => {
            rule.validate()?;
            if *rule_id != rule.id {
                return Err(Error::Invalid("rule edit cannot change identity"));
            }
            let row = rows
                .iter_mut()
                .find(|r| r["id"] == *rule_id)
                .ok_or(Error::Missing)?;
            *row = json!(rule);
        }
        Change::RuleRemove { rule_id, .. } => {
            let index = rows
                .iter()
                .position(|r| r["id"] == *rule_id)
                .ok_or(Error::Missing)?;
            rows.remove(index);
        }
        _ => return Err(Error::Invalid("rule change required")),
    }
    document = policy::rules::document_with(
        document["rules"]
            .as_array()
            .ok_or(Error::Invalid("rules missing"))?,
        document["directory_options"]
            .as_array()
            .map_or(&[][..], Vec::as_slice),
    )?;
    policy::CustomRules::from_yaml(&document.to_string())?;
    // Re-capture so the lock's custom-rule digest follows the new bytes.
    let mut config = configuration::layers::merged(candidate)?;
    let source = document.to_string();
    let (bundle, snapshot) = if local {
        config["local_rules"] = json!("rules.local.yml");
        recapture(
            candidate,
            &config,
            candidate["rules"].as_str(),
            Some(&source),
            patterns,
        )?
    } else {
        config["rules"] = json!("rules.yml");
        recapture(
            candidate,
            &config,
            Some(&source),
            candidate["local_rules"].as_str(),
            patterns,
        )?
    };
    Ok((json!(bundle), before.operator.clone(), Some(snapshot)))
}

/// Checks what each change says on its own, without the policy files, so a
/// background preparation refuses invalid input before it starts, as
/// [`custom_rule`] would.
pub(super) fn validate_changes(changes: &[&Change]) -> Result<(), Error> {
    for change in changes {
        match change {
            Change::RuleAdd { rule, .. } => {
                rule.validate()?;
                rule.validate_patterns()?;
            }
            Change::RuleEdit { rule_id, rule, .. } => {
                rule.validate()?;
                rule.validate_patterns()?;
                if *rule_id != rule.id {
                    return Err(Error::Invalid("rule edit cannot change identity"));
                }
            }
            Change::AccessPathAdd {
                access: Access::Read | Access::Write,
                path,
                ..
            } if path != "." => {
                configuration::AccessPaths::validate_root(path)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Capture a changed configuration with the candidate's other artifacts, each
/// file edited from the candidate's source.
fn recapture(
    candidate: &Value,
    config: &Value,
    rules: Option<&str>,
    local_rules: Option<&str>,
    patterns: Option<&configuration::Snapshot>,
) -> Result<(configuration::Bundle, configuration::Snapshot), Error> {
    let artifacts = |field: &str| -> Result<Vec<String>, Error> {
        if candidate[field].is_null() {
            return Ok(Vec::new());
        }
        serde_json::from_value(candidate[field].clone())
            .map_err(|_| Error::Invalid("pack artifacts missing"))
    };
    Ok(configuration::Bundle::revise_prepared(
        candidate,
        config,
        &artifacts("packs")?,
        rules,
        local_rules,
        &artifacts("disabled")?,
        patterns,
    )?)
}

pub(super) fn explicit_access_migration(candidate: &Value) -> Result<Option<Value>, Error> {
    let mut config = configuration::layers::merged(candidate)?;
    if config["schema_version"] == 2 {
        return Ok(None);
    }
    config["schema_version"] = json!(2);
    let (bundle, _) = recapture(
        candidate,
        &config,
        candidate["rules"].as_str(),
        candidate["local_rules"].as_str(),
        None,
    )?;
    Ok(Some(json!(bundle)))
}

#[cfg(test)]
#[test]
fn explicit_access_migration_preserves_the_authored_layers() {
    let shared = "schema_version: 1\npacks: []\naccess_paths:\n  deny_read: [.env]\ndefault_mode:\n  codex: allow-asks\n";
    let local = "schema_version: 1\naccess_paths:\n  deny_read: [private/]\n";
    let bundle =
        configuration::Bundle::capture_layers(shared, Some(local), &[], None, None, &[]).unwrap();
    let original = json!(bundle);
    let candidate = explicit_access_migration(&original).unwrap().unwrap();
    assert_eq!(original["config"], shared);
    assert_eq!(original["local_config"], local);
    let shared: Value = policy::parse(candidate["config"].as_str().unwrap()).unwrap();
    let local: Value = policy::parse(candidate["local_config"].as_str().unwrap()).unwrap();
    assert_eq!(shared["schema_version"], 2);
    assert_eq!(shared["default_mode"]["codex"], "allow-asks");
    assert_eq!(shared["access_paths"]["deny_read"], json!([".env"]));
    assert_eq!(local["access_paths"]["deny_read"], json!(["private/"]));
    for layer in [shared, local] {
        for access in ["read", "write"] {
            assert!(layer["access_paths"].get(access).is_none());
        }
    }
    assert!(explicit_access_migration(&candidate).unwrap().is_none());
}

#[cfg(test)]
#[test]
fn migration_keeps_the_project_in_pack_roots() {
    let config = "schema_version: 1\npacks: [{id: acme/files, version: '0.1.0', path: pack.yml}]\n";
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/files","version":"0.1.0",
        "description":"Acme file policy","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","argument-rules-v1","location-v1","access-paths-v1","requirements-v1"],
        "rules":[{"id":"remove","decision":"allow","conditions":{"domain":"argv","executable":"rm","arguments":{"kind":"any"}},
        "requirements":{"targets":{"action":"remove","all":{"within":{"root":"write"}}}},
        "on_unmet":{"decision":"deny"}}]}).to_string();
    let original = json!(configuration::Bundle::capture(config, &[pack], None).unwrap());
    let candidate = explicit_access_migration(&original).unwrap().unwrap();
    let snapshots = |bundle: &Value| {
        let bytes = serde_json::to_vec(bundle).unwrap();
        vec![(
            policy::Scope::Project,
            configuration::Bundle::snapshot_from_json(&bytes).unwrap(),
        )]
    };
    let fixture = assert_fs::TempDir::new().unwrap();
    let project = fixture
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    std::fs::write(fixture.path().join("note.txt"), "example").unwrap();
    let request = policy::Request {
        executable: "rm".into(),
        arguments: vec!["note.txt".into()],
        project: project.clone(),
        cwd: project,
    };
    let before = snapshots(&original);
    let after = snapshots(&candidate);
    let decide = |inputs| {
        configuration::Evaluator::new(inputs)
            .unwrap()
            .evaluate(&request)
            .unwrap()
            .decision
    };
    assert_eq!(decide(before), policy::Decision::Allow);
    assert_eq!(decide(after), policy::Decision::Allow);
    let change = &diff::between(&json!({}), &original, &json!({}), &candidate)[0];
    assert!(change.get("implicit_location_roots_removed").is_none());
    assert_eq!(change["selected_packs"][0]["id"], "acme/files");
    assert!(change["selected_packs"][0].get("profile").is_none());
    assert!(change["shared_access"].is_null());
}

/// Adds or removes one root in the project's `access_paths`, or the local
/// layer's, keeping packs and rules.
fn access_path(
    before: &super::model::State,
    add: bool,
    access: Access,
    path: &str,
    local: bool,
    patterns: Option<&configuration::Snapshot>,
) -> Result<CandidateChange, Error> {
    let candidate = &before.candidates["project"];
    let mut config = configuration::layers::merged(candidate)?;
    let key = match access {
        Access::Read => "read",
        Access::Write => "write",
        Access::DenyRead => "deny_read",
        Access::DenyWrite => "deny_write",
    };
    let list = &mut config[if local {
        "local_access_paths"
    } else {
        "access_paths"
    }][key];
    if list.is_null() {
        *list = json!([]);
    }
    let rows = list
        .as_array_mut()
        .ok_or(Error::Invalid("access paths invalid"))?;
    match (add, rows.iter().position(|row| row == path)) {
        (true, None) => rows.push(json!(path)),
        (false, Some(index)) => {
            rows.remove(index);
        }
        (true, Some(_)) => return Err(Error::Invalid("access path already present")),
        (false, None) => return Err(Error::Missing),
    }
    let (bundle, snapshot) = recapture(
        candidate,
        &config,
        candidate["rules"].as_str(),
        candidate["local_rules"].as_str(),
        patterns,
    )?;
    Ok((json!(bundle), before.operator.clone(), Some(snapshot)))
}

pub(super) fn validate_input(input: &Input) -> Result<(), Error> {
    if input.review_ids.len() > MAX_REVIEW_IDS
        || input
            .review_ids
            .iter()
            .any(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        || input.agent_reason.as_ref().is_some_and(|s| s.len() > 4096)
        || [
            &input.idempotency_key,
            &input.source_entry_id,
            &input.supersedes_proposal_id,
        ]
        .into_iter()
        .flatten()
        .any(|s| s.is_empty() || s.len() > 128 || !s.is_ascii() || s.contains('\0'))
    {
        return Err(Error::Invalid("invalid proposal fields"));
    }
    if !input.command_checks.is_empty()
        && (!(3..=MAX_COMMAND_CHECKS).contains(&input.command_checks.len())
            || !crate::json::fits(&json!(input.command_checks), 16 * 1024))
    {
        return Err(Error::Invalid(
            "command_checks requires 3-33 examples within 16 KiB",
        ));
    }
    Ok(())
}

/// How many different allowed argument vectors `command_checks` must show. A
/// rule with exact arguments allows only one, so nothing else could be shown.
fn required_allowed_vectors(changes: &[&Change]) -> usize {
    let mut allows = changes
        .iter()
        .filter_map(|change| match change {
            Change::RuleAdd { rule, .. } | Change::RuleEdit { rule, .. } => (rule.decision
                == policy::Decision::Allow)
                .then(|| rule.conditions["arguments"]["kind"] == "exact"),
            // A pack can allow any number of argument vectors.
            Change::PackAdd { .. } | Change::PackUpdate { .. } | Change::PackConfigure { .. } => {
                Some(false)
            }
            _ => None,
        })
        .peekable();
    if allows.peek().is_some() && allows.all(|exact| exact) {
        1
    } else {
        2
    }
}

/// Refuse `command_checks` that cannot give the required coverage whatever the
/// policy decides, before any preparation. A shell sample's argument vector is
/// only known once it is evaluated and can depend on its context, so each
/// different sample counts as one.
fn validate_command_checks(input: &Input, changes: &[&Change]) -> Result<(), Error> {
    let checks = &input.command_checks;
    if checks.is_empty() {
        return Ok(());
    }
    let (allowed, boundaries): (Vec<_>, Vec<_>) = checks
        .iter()
        .partition(|check| check.expected == policy::Decision::Allow);
    let vectors: std::collections::BTreeSet<_> = allowed
        .iter()
        .map(|check| {
            if check.input["kind"] == "shell" {
                json!([check.input["source"], check.context]).to_string()
            } else {
                check.input["arguments"].to_string()
            }
        })
        .collect();
    if boundaries.is_empty() || vectors.len() < required_allowed_vectors(changes) {
        return Err(Error::Invalid(COMMAND_CHECK_COVERAGE));
    }
    Ok(())
}

fn check_commands(
    context: &Context,
    before: &configuration::Evaluator,
    after: &configuration::Evaluator,
    metadata: &Value,
    checks: &[CommandCheck],
    required: usize,
    checkpoint: super::Checkpoint<'_>,
) -> Result<Value, Error> {
    use super::mcp::diagnostics;
    use policy::{Decision, resolution::normalized::Input};
    let now = super::model::now();
    let mut examples = Vec::with_capacity(checks.len());
    let mut positive = std::collections::BTreeSet::new();
    let mut negative = false;
    for (index, check) in checks.iter().enumerate() {
        checkpoint()?;
        let (input, ctx) = diagnostics::request(
            context,
            &json!({"input":check.input,"context":check.context}),
        )?;
        diagnostics::admit_cwd(
            context,
            &input,
            &ctx,
            &[
                before.effective().access_paths(),
                after.effective().access_paths(),
            ],
        )?;
        if !matches!(&input, Input::Argv { .. })
            && !matches!(&input, Input::Shell { dialect, .. } if matches!(dialect.as_str(), "bash" | "posix"))
        {
            return Err(Error::Invalid(
                "command_checks requires normalized argv, Bash or POSIX shell examples",
            ));
        }
        let resolved = diagnostics::resolve(&input, &ctx);
        let evaluate = |plan: &configuration::Evaluator| {
            plan.evaluate_normalized_report(
                &input,
                &ctx,
                &context.project_root,
                resolved.as_deref(),
                &now,
                checkpoint,
            )
        };
        let before = evaluate(before)?;
        let after = evaluate(after)?;
        if after.decision != check.expected {
            return Err(Error::CommandCoverage {
                index: index + 1,
                expected: check.expected,
                actual: after.decision,
                evidence: command_check_evidence(&input, &after, check.expected, metadata),
            });
        }
        let cwd = Path::new(&ctx.cwd)
            .strip_prefix(&context.project_root)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut example = json!({"cwd":cwd,"before":before.decision,"after":after.decision});
        let arguments = match &input {
            Input::Argv {
                executable,
                arguments,
                ..
            } => {
                example["executable"] = json!(executable);
                example["arguments"] = json!(arguments);
                // Setting other variables through `env` launches the same
                // command, so it is not another allowed vector.
                Some(after.launched_arguments().unwrap_or(arguments))
            }
            Input::Shell {
                source, dialect, ..
            } => {
                let private =
                    !before.sensitive_sources().is_empty() || !after.sensitive_sources().is_empty();
                example["source"] = json!(if private { "[REDACTED]" } else { source });
                example["dialect"] = json!(dialect);
                after.checked_arguments()
            }
            _ => return Err(Error::Invalid("unsupported command check input")),
        };
        if after.decision == Decision::Allow {
            if let Some(arguments) = arguments {
                positive.insert(arguments.to_vec());
            }
        } else {
            negative = true;
        }
        super::model::redact(&mut example);
        examples.push(example);
    }
    if positive.len() < required || !negative {
        return Err(Error::Invalid(COMMAND_CHECK_COVERAGE));
    }
    Ok(json!(examples))
}

/// Use only validated rule identities and resolver codes. Request values and
/// authored guidance can contain secrets and are never part of this error.
fn command_check_evidence(
    input: &policy::resolution::normalized::Input,
    report: &configuration::NormalizedEvaluation,
    expected: policy::Decision,
    metadata: &Value,
) -> String {
    use canonic_registry_kit::{names::PackId, selector::InstalledSelector};
    use policy::resolution::normalized::Input;
    use std::fmt::Write as _;

    let mut applied = report.explanation.matches.iter().filter(|matched| {
        matched.applied && matched.yielded_reason.is_none() && matched.decision == report.decision
    });
    // Nested shell reports can retain checks from a whole-request decision
    // the child command overrode. Use the deciding match's own checks.
    let winner = applied
        .clone()
        .find(|matched| matched.unmet_requirement().is_some())
        .or_else(|| applied.next());
    let mut evidence = String::new();
    if let Some(matched) = winner {
        let _ = write!(evidence, "Applied rule `{}`", matched.rule_id);
        if matched.source != "custom" {
            let selectors = super::mcp::diagnostics::selectors(metadata);
            let owner = selectors
                .get(&matched.source)
                .map(String::as_str)
                .filter(|selector| selector.parse::<InstalledSelector>().is_ok())
                .or_else(|| {
                    matched
                        .source
                        .parse::<PackId>()
                        .is_ok()
                        .then_some(matched.source.as_str())
                });
            if let Some(owner) = owner {
                let _ = write!(evidence, " from pack `{owner}`");
            } else {
                evidence.push_str(" from a pack whose selector is unavailable");
            }
        }
        evidence.push_str(" contributed to this decision.");
    } else {
        evidence.push_str("No applied rule was identified for this decision.");
    }
    if let Some(check) = winner.and_then(policy::Match::unmet_requirement) {
        let _ = write!(
            evidence,
            " Its `{}` requirement did not pass ({}).",
            check.predicate_path, check.code,
        );
    } else {
        evidence.push_str(" No unmet requirement was identified for this decision.");
        if expected == policy::Decision::Allow {
            evidence.push_str(" Check the executable and argument selectors. Use an object with a `glob` key for an executable pattern.");
            match input {
                Input::Argv { executable, .. } if crate::http_client::is_client(executable) => evidence.push_str(" Web rules decide curl and wget only in shell samples. Use a Bash or POSIX shell sample."),
                Input::Argv { .. } => evidence.push_str(" To check an explicit `command_environment` assignment, launch the command through `env NAME=value`, or use a Bash or POSIX shell sample with `NAME=value COMMAND`."),
                Input::Shell { .. } if winner.is_none() => evidence.push_str(" Check that Bash or POSIX shell analysis can inspect the launch and any assignments."),
                _ => {}
            }
        }
    }
    evidence
}

fn require_family_examples(
    context: &Context,
    review_ids: &[String],
    checks: &[CommandCheck],
) -> Result<(), Error> {
    for variants in super::mcp::suggestions::linked_families(context, review_ids)? {
        let observed = variants
            .iter()
            .filter(|variant| {
                checks.iter().any(|check| {
                    check.expected == policy::Decision::Allow
                        && check.input["executable"] == variant["request"]["executable"]
                        && check.input["arguments"] == variant["request"]["arguments"]
                        && check.context["cwd"] == variant["cwd"]
                })
            })
            .count();
        if observed < 2 {
            return Err(Error::Invalid(
                "linked recurring command review requires command_checks for two observed variants per linked family and an Ask or Deny boundary",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod command_check_tests {
    use super::*;

    fn rule(kind: &str, decision: &str, arguments: &Value) -> Value {
        let mut change = json!({"kind":kind,"rule":{"id":"acme-check","decision":decision,
            "conditions":{"domain":"argv","executable":"acme","arguments":arguments}}});
        if kind == "rule_edit" {
            change["rule_id"] = json!("acme-check");
        }
        change
    }

    fn validate(changes: &[Value], checks: &[Value]) -> Result<(), Error> {
        let input: Input =
            serde_json::from_value(json!({"changes":changes,"command_checks":checks})).unwrap();
        validate_command_checks(&input, &input.changes()?)
    }

    #[test]
    fn one_allowed_vector_is_enough_only_for_fixed_commands() {
        let check = |argument: &str, expected: &str| {
            json!({"input":{"kind":"argv","executable":"acme","arguments":[argument]},
                "context":{"cwd":"/workspace/acme"},"expected":expected})
        };
        let one = [
            check("test", "allow"),
            check("read", "ask"),
            check("write", "ask"),
        ];
        let two = [
            check("test", "allow"),
            check("verify", "allow"),
            check("write", "ask"),
        ];
        let exact = json!({"kind":"exact","values":["test"]});
        let any = json!({"kind":"any"});
        for (changes, enough) in [
            (vec![rule("rule_add", "allow", &exact)], true),
            (vec![rule("rule_edit", "allow", &exact)], true),
            (
                vec![
                    rule("rule_add", "allow", &exact),
                    rule("rule_add", "deny", &any),
                ],
                true,
            ),
            (
                vec![
                    rule("rule_add", "allow", &exact),
                    rule("rule_add", "allow", &any),
                ],
                false,
            ),
            (
                vec![
                    rule("rule_add", "allow", &exact),
                    json!({"kind":"pack_configure","reference":"acme/tools","set":{"tool":"make"}}),
                ],
                false,
            ),
            (vec![rule("rule_add", "deny", &exact)], false),
        ] {
            assert_eq!(validate(&changes, &one).is_ok(), enough, "{changes:?}");
            assert!(validate(&changes, &two).is_ok(), "{changes:?}");
        }
    }

    #[test]
    fn shell_samples_with_different_homes_can_show_different_vectors() {
        let check = |home: &str, expected: &str| {
            json!({"input":{"kind":"shell","source":"ACME_MODE=fixture acme ~/a","dialect":"bash"},
                "context":{"cwd":"/workspace/acme","environment":{"HOME":home}},"expected":expected})
        };
        let changes = [rule("rule_add", "allow", &json!({"kind":"any"}))];
        let boundary = check("/work/other", "ask");
        for (second, enough) in [("/work/two", true), ("/work/one", false)] {
            let checks = [
                check("/work/one", "allow"),
                check(second, "allow"),
                boundary.clone(),
            ];
            assert_eq!(validate(&changes, &checks).is_ok(), enough, "{second}");
        }
    }
}

#[cfg(test)]
mod prepared_binding_tests {
    use super::*;

    #[test]
    fn prepared_binding_matches_every_reader_of_the_files_but_rejects_drift() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
        super::super::mcp::initialize_fixture(root.path(), &bundle);
        let store = Store::open(root.path()).unwrap();
        let mut compact = store.read_following_files().unwrap();
        let mut hydrated = store.read().unwrap();
        let binding = prepared_binding(&hydrated);
        assert_eq!(binding, prepared_binding(&compact));
        compact.operator["default"] = json!("other");
        assert_ne!(binding, prepared_binding(&compact));
        hydrated.candidates.get_mut("project").unwrap()["config"] =
            json!("schema_version: 1\npacks: []\n\n");
        assert_ne!(binding, prepared_binding(&hydrated));
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    fn targets(change: &Value) -> Vec<String> {
        serde_json::from_value::<Change>(change.clone())
            .unwrap()
            .targets(&|_| None)
    }

    #[test]
    fn an_installed_pack_has_one_target_whatever_reference_selects_it() {
        let installed = |reference: &str| {
            ["git", "team/git", "acme/git", "pack:0b5c"]
                .contains(&reference)
                .then(|| "acme/git".to_owned())
        };
        let keys: std::collections::BTreeSet<_> = ["git", "team/git", "pack:0b5c"]
            .into_iter()
            .flat_map(|reference| {
                serde_json::from_value::<Change>(
                    json!({"kind":"pack_configure","reference":reference,"set":{"mode":"strict"}}),
                )
                .unwrap()
                .targets(&installed)
            })
            .collect();
        assert_eq!(keys, ["pack:acme/git".to_owned()].into());
    }

    #[test]
    fn changes_to_one_pack_or_path_share_a_target_whatever_their_form() {
        assert_eq!(
            targets(&json!({"kind":"pack_add","reference":"acme-tools/acme/git@1.2.0"})),
            targets(&json!({"kind":"pack_remove","reference":"acme/git"})),
        );
        assert_eq!(
            targets(&json!({"kind":"pack_update"})),
            vec!["pack:*".to_owned()]
        );
        assert_eq!(
            targets(&json!({"kind":"access_path_add","access":"read","path":"docs/"})),
            targets(
                &json!({"kind":"access_path_remove","access":"deny_read","path":"docs/","layer":"local"})
            ),
        );
        assert_ne!(
            targets(&json!({"kind":"access_path_add","access":"read","path":"docs/"})),
            targets(&json!({"kind":"access_path_add","access":"read","path":"src/"})),
        );
        assert_eq!(
            targets(&json!({"kind":"rule_remove","rule_id":"acme-tool"})),
            vec!["rule:acme-tool".to_owned()]
        );
    }
}
