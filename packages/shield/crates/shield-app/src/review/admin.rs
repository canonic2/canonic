//! Frozen administrative reviews shared by operator and MCP adapters.
//!
//! Preparation never authorizes a change. MCP retains this server-owned value
//! while the enrolled host asks the human, and commits only that exact value
//! after its existing trusted confirmation exchange succeeds.
use super::{
    Checkpoint, Context, Error,
    integrations::{self, IntegrationChoice},
    project,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

pub(in crate::review) mod policy;
pub(in crate::review) mod registries;

#[derive(Deserialize)]
#[serde(tag = "operation", deny_unknown_fields)]
enum Input {
    #[serde(rename = "registry_trust")]
    RegistryTrust { name: String },
    #[serde(rename = "enable")]
    Enable {},
    #[serde(rename = "disable")]
    Disable {},
    #[serde(rename = "registry_add")]
    RegistryAdd {
        name: String,
        location: String,
        #[serde(default)]
        scope: Scope,
    },
    #[serde(rename = "registry_remove")]
    RegistryRemove {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        names: Option<Vec<String>>,
        #[serde(default)]
        scope: Scope,
    },
    #[serde(rename = "registry_default")]
    RegistryDefault {
        name: String,
        #[serde(default)]
        scope: Scope,
    },
    #[serde(rename = "history_configure")]
    History {
        enabled: Option<bool>,
        limit: Option<usize>,
        #[serde(default)]
        purge: bool,
    },
    #[serde(rename = "policy_reject")]
    Reject {
        #[serde(default)]
        proposal_id: Option<String>,
        #[serde(default)]
        proposal_ids: Option<Vec<String>>,
        reason: Option<String>,
    },
    #[serde(rename = "mcp_setup")]
    Setup {
        #[serde(default)]
        agents: Vec<String>,
        #[serde(default)]
        remove: bool,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        scope: Scope,
        #[serde(default)]
        repair: bool,
        #[serde(default)]
        pending: Option<integrations::recovery::Action>,
    },
    #[serde(rename = "setup")]
    ProjectSetup {
        #[serde(default)]
        agents: Vec<String>,
        #[serde(default)]
        baseline: bool,
    },
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[default]
    Project,
    User,
}

enum Operation {
    RegistryTrust(Box<super::registry_trust::Prepared>),
    Mode(super::mode::Prepared),
    Registry(Box<registries::Prepared>, Scope),
    History(policy::History),
    Reject(policy::Reject),
    Setup {
        metadata: Value,
        plan: Option<Box<integrations::Plan>>,
        project_setup: bool,
    },
    UnchangedSetup(Value),
    Recovery(Box<integrations::recovery::Prepared>),
}

pub(super) fn changed_files(files: &Value) -> impl Iterator<Item = &Value> {
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter(|file| file["before"] != file["after"])
}

/// Only a single rules file can use the abbreviated terminal review.
pub(super) fn only_creates_codex_rules(files: &Value) -> bool {
    creates_rules(changed_files(files))
}

fn creates_rules<'a>(mut changed: impl Iterator<Item = &'a Value>) -> bool {
    let Some(path) = integrations::prefix_rules::codex_path() else {
        return false;
    };
    changed.next().is_some_and(|file| {
        file["path"] == path && file["before"].is_null() && file["after"].is_string()
    }) && changed.next().is_none()
}

/// A server-owned exact review. It contains no client-provided confirmation.
pub(super) struct Prepared {
    project_id: String,
    root: String,
    owner: String,
    review: Value,
    dry_run: bool,
    operation: Operation,
    /// Explicit registration-repair target; never changes the connection owner.
    target: Option<Context>,
}

impl Prepared {
    /// Only the exact private launcher can be restored without review. Never
    /// republish a shared definition, hook, tool approval or prefix this way.
    fn pin_repair(&self) -> Option<&integrations::files::Change> {
        let Operation::Setup {
            plan: Some(plan),
            project_setup: true,
            ..
        } = &self.operation
        else {
            return None;
        };
        let host = &integrations::host_definition::HUB;
        let previous = plan.previous.as_ref()?;
        let owned = previous.definition.as_ref()?;
        if owned.host() != host
            || plan.previous != plan.desired
            || !owned.pinned_to(&previous.binary)
            || !owned.portable_codec(previous.approved_tools.as_ref()?)
        {
            return None;
        }
        let pin = plan
            .files
            .iter()
            .find(|file| file.path == host.local_path)?;
        let missing = pin.before.is_none();
        if pin.after.as_ref() != Some(&owned.local)
            || (!missing
                && (pin.before != pin.after || self.review["private_definition_access"].is_null()))
            || changed_files(&self.review["files"]).any(|file| file["path"] != host.local_path)
        {
            return None;
        }
        Some(pin)
    }

    pub(super) fn needs_review(&self) -> bool {
        self.committed_result().is_none() && self.pin_repair().is_none()
    }

    /// A missing explicit-policy projection is optional. A noninteractive
    /// caller can leave it unpublished, never grant the access itself.
    pub(super) fn optional_prefix_setup(&self) -> bool {
        let Operation::Setup {
            plan: Some(plan),
            project_setup: true,
            ..
        } = &self.operation
        else {
            return false;
        };
        plan.previous.is_some()
            && plan.previous == plan.desired
            && self.review["private_definition_access"].is_null()
            // Deferring the rules also defers their generated ignore file.
            // An edit to an existing ignore file still requires review.
            && creates_rules(changed_files(&self.review["files"]).filter(|file| {
                !(file["path"] == integrations::prefix_rules::CODEX_RULES_IGNORE
                    && file["before"].is_null()
                    && file["after"] == integrations::prefix_rules::CODEX_RULES_IGNORE_NEW)
            }))
            && super::uses_explicit_policy(Path::new(&self.root))
    }

    pub(super) fn committed_result(&self) -> Option<Value> {
        match &self.operation {
            Operation::Registry(plan, _) => plan.committed_result(),
            Operation::UnchangedSetup(receipt) => Some(receipt.clone()),
            _ => None,
        }
    }
    #[cfg(test)]
    pub(super) fn review(&self) -> Value {
        self.review.clone()
    }
    pub(super) fn review_ref(&self) -> &Value {
        &self.review
    }
    pub(super) fn setup_operator_action(&self) -> Option<Value> {
        let Operation::Setup {
            plan: Some(plan),
            project_setup: true,
            ..
        } = &self.operation
        else {
            return None;
        };
        Some(super::setup::operator_action(
            Path::new(&self.root),
            &json!({"agents":plan.targets.as_ref()?}),
        ))
    }
    /// A model-visible setup preview never reads protected settings back to
    /// the caller. The exact sources remain private to the human review.
    pub(super) fn public_review(&self) -> Value {
        if !matches!(
            self.operation,
            Operation::Setup { .. } | Operation::Recovery(_)
        ) {
            return self.review_ref().clone();
        }
        let mut value = serde_json::Map::new();
        for field in [
            "operation",
            "project",
            "binary",
            "agents",
            "default_modes",
            "approval_changes",
            "host",
            "adopt_existing_entries",
            "dry_run",
            "repair",
            "pending",
            "preserved_paths",
            "dropped_ownership",
            "effect",
            "connection_lifecycle",
        ] {
            if let Some(shown) = self.review.get(field) {
                value.insert(field.into(), shown.clone());
            }
        }
        let files = changed_files(&self.review["files"])
            .map(|file| {
                let before = file["before"].as_str();
                let after = file["after"].as_str();
                let change = match (before, after) {
                    (None, Some(_)) => "added",
                    (Some(_), None) => "removed",
                    _ => "updated",
                };
                json!({"path":file["path"],"change":change,
                "before_digest":before.map(|bytes|crate::policy::fingerprint(bytes.as_bytes())),
                "after_digest":after.map(|bytes|crate::policy::fingerprint(bytes.as_bytes()))})
            })
            .collect::<Vec<_>>();
        value.insert("files".into(), json!(files));
        if self.review["initial_tool_approvals"] == true {
            value.insert(
                "tool_approvals".into(),
                self.review["tool_approvals"].clone(),
            );
        }
        if self.review["prefix_files_changed"] == true {
            value.insert(
                "codex_prefix_count".into(),
                json!(self.review["codex_prefixes"].as_array().map_or(0, Vec::len)),
            );
        }
        value.insert(
            "protected_contents".into(),
            json!("Exact settings are available through Inspect details in the operator terminal review."),
        );
        Value::Object(value)
    }
    #[cfg(test)]
    pub(super) fn dry_run(&self) -> bool {
        self.dry_run
    }

    /// The adapter must complete its trusted human-confirmation exchange first.
    pub(super) fn commit(
        self,
        context: &Context,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Value, Error> {
        checkpoint()?;
        if context.project_id != self.project_id
            || context.project_root != self.root
            || context.retry_owner() != self.owner
        {
            return Err(Error::StaleSnapshot);
        }
        if self.dry_run {
            return Ok(self.public_review());
        }
        if let Some(pin) = self.pin_repair() {
            let root = Path::new(&self.root);
            let lease = super::publication::ProjectionLease::acquire(root, checkpoint)?;
            lease.check(context)?;
            let current = project::checkpoint(context)?;
            let Operation::Setup {
                plan: Some(plan),
                metadata,
                ..
            } = &self.operation
            else {
                return Err(Error::StaleSnapshot);
            };
            if integrations::pending(&current.operator)?.is_some()
                || current.operator["integration"] != metadata["integration"]
                || integrations::binary_digest(&std::env::current_exe()?.canonicalize()?)?
                    != plan
                        .previous
                        .as_ref()
                        .ok_or(Error::StaleSnapshot)?
                        .binary_digest
            {
                return Err(Error::StaleSnapshot);
            }
            integrations::files::validate_before(root, &plan.files)?;
            checkpoint()?;
            integrations::files::publish(root, std::slice::from_ref(pin))?;
            return Ok(super::setup::receipt(
                root,
                project::status(context)?,
                "repaired",
            ));
        }
        let cross_project = self.target.as_ref().is_some_and(|target| {
            target.project_id != context.project_id || target.project_root != context.project_root
        });
        let context = self.target.as_ref().unwrap_or(context);
        let prefix_only = self.optional_prefix_setup();
        let mut receipt = match self.operation {
            Operation::RegistryTrust(plan) => (*plan).commit(context, checkpoint),
            Operation::Mode(plan) => plan.commit(context, checkpoint),
            Operation::Registry(plan, scope) => {
                (*plan).commit((scope == Scope::Project).then_some(context), checkpoint)
            }
            Operation::History(plan) => plan.commit(context, checkpoint),
            Operation::Reject(plan) => plan.commit(context, checkpoint),
            Operation::Setup {
                metadata,
                plan,
                project_setup,
            } => {
                let receipt = integrations::setup::finish_checked(
                    context,
                    &metadata,
                    plan.as_deref(),
                    None,
                    checkpoint,
                )?;
                Ok(if project_setup {
                    let outcome = if prefix_only {
                        "rules_published"
                    } else {
                        "configured"
                    };
                    super::setup::receipt(Path::new(&context.project_root), receipt, outcome)
                } else {
                    receipt
                })
            }
            Operation::UnchangedSetup(receipt) => Ok(receipt),
            Operation::Recovery(plan) => plan.commit(context, checkpoint),
        }?;
        if cross_project && !receipt["setup_error"].is_null() {
            target_setup_recovery(context, &mut receipt);
        }
        Ok(receipt)
    }
}

/// Pending MCP actions are relative to their connection. A foreign target must
/// hand recovery to its operator without advertising a source-project retry.
fn target_setup_recovery(context: &Context, receipt: &mut Value) {
    let command = |pending: Option<&str>| {
        let mut arguments = vec![
            json!("--project"),
            json!(context.project_root),
            json!("mcp"),
            json!("setup"),
        ];
        if let Some(action) = pending {
            arguments.extend([json!("--pending"), json!(action)]);
        }
        json!({"command":"shield","arguments":arguments})
    };
    let mut handoff = json!({"project":context.project_root,"project_id":context.project_id});
    if receipt["pending_setup"].is_object() {
        handoff["review"] = command(Some("review"));
        handoff["cancel"] = command(Some("cancel"));
    } else {
        handoff["setup"] = command(None);
    }
    receipt["repair_route"] = json!("operator_cli");
    receipt["repair_arguments"] = Value::Null;
    receipt["pending_setup"] = Value::Null;
    receipt["operator_recovery"] = handoff;
    receipt["next_action"] = json!(
        "Agent setup for the target project needs recovery. Ask the user to run the chosen operator_recovery command in an operator terminal and review its confirmation. Do not retry unqualified mcp_setup recovery on this connection: it still selects the original project."
    );
}

pub(super) fn supports(name: &str) -> bool {
    super::mcp::admin_route(name).is_some()
}

/// Capture everything shown to the human before obtaining host approval.
pub(super) fn prepare(
    context: &Context,
    name: &str,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Result<Prepared, Error> {
    checkpoint()?;
    if !supports(name) {
        return Err(Error::Invalid("unknown administrative operation"));
    }
    let target = repair_target(context, name, args)?;
    let mut input_args = args.clone();
    if name == "mcp_setup" {
        input_args
            .as_object_mut()
            .ok_or(Error::Invalid("administrative arguments must be an object"))?
            .remove("project");
    }
    let input = decode(name, &input_args)?;
    let caller = context;
    let context = target.as_ref().unwrap_or(context);
    let dry_run = matches!(input, Input::Setup { dry_run: true, .. });
    let (operation, review) = prepare_operation(context, input, checkpoint)?;
    checkpoint()?;
    Ok(Prepared {
        project_id: caller.project_id.clone(),
        root: caller.project_root.clone(),
        owner: caller.retry_owner(),
        review,
        dry_run,
        operation,
        target,
    })
}

fn prepare_operation(
    context: &Context,
    input: Input,
    checkpoint: Checkpoint<'_>,
) -> Result<(Operation, Value), Error> {
    Ok(match input {
        Input::RegistryTrust { name } => {
            let plan = super::registry_trust::Prepared::new(context, &name, checkpoint)?;
            let review = plan.review();
            (Operation::RegistryTrust(Box::new(plan)), review)
        }
        Input::Enable {} | Input::Disable {} => {
            let plan = super::mode::Prepared::new(context, matches!(input, Input::Enable {}))?;
            let review = plan.review();
            (Operation::Mode(plan), review)
        }
        Input::RegistryAdd {
            name,
            location,
            scope,
        } => registry(
            context,
            scope,
            registries::Change::Add {
                name: &name,
                location: &location,
            },
        )?,
        Input::RegistryRemove { name, names, scope } => match (name, names) {
            (Some(name), None) => {
                registry(context, scope, registries::Change::Remove { name: &name })?
            }
            (None, Some(names)) => registry(
                context,
                scope,
                registries::Change::RemoveMany { names: &names },
            )?,
            _ => {
                return Err(Error::Invalid(
                    "supply either name or names for registry_remove",
                ));
            }
        },
        Input::RegistryDefault { name, scope } => {
            registry(context, scope, registries::Change::Default { name: &name })?
        }
        Input::History {
            enabled,
            limit,
            purge,
        } => {
            let plan = policy::History::new(context, enabled, limit, purge)?;
            let review = plan.review();
            (Operation::History(plan), review)
        }
        Input::Reject {
            proposal_id,
            proposal_ids,
            reason,
        } => {
            let (ids, batch) = match (proposal_id, proposal_ids) {
                (Some(id), None) => (vec![id], false),
                (None, Some(ids)) => (ids, true),
                _ => {
                    return Err(Error::Invalid(
                        "supply either proposal_id or proposal_ids for policy_reject",
                    ));
                }
            };
            let plan = policy::Reject::new_many(context, &ids, batch, reason.as_deref())?;
            let review = plan.review();
            (Operation::Reject(plan), review)
        }
        Input::Setup {
            agents,
            remove,
            dry_run: preview,
            scope,
            repair: repair_hooks,
            pending,
        } => setup(
            context,
            &agents,
            remove,
            preview,
            scope,
            repair_hooks,
            pending,
        )?,
        Input::ProjectSetup { agents, baseline } => project_setup(context, &agents, baseline)?,
    })
}

/// Registration repair alone may select another already enrolled project.
/// Policy tools and the server's ordinary project binding remain unchanged.
fn repair_target(context: &Context, name: &str, args: &Value) -> Result<Option<Context>, Error> {
    let Some(path) = args.get("project") else {
        return Ok(None);
    };
    if name != "mcp_setup"
        || args["repair"] != true
        || args["remove"] == true
        || !args["pending"].is_null()
        || args["agents"].as_array().is_none_or(Vec::is_empty)
    {
        return Err(Error::Invalid(
            "project is only supported for explicit agent registration repair; use mcp_setup with repair: true and agents",
        ));
    }
    let path = Path::new(
        path.as_str()
            .ok_or(Error::Invalid("project must be an absolute directory"))?,
    );
    if !path.is_absolute() {
        return Err(Error::Invalid("project must be an absolute directory"));
    }
    let root = path.canonicalize()?;
    let enrolled = super::open_diagnostics(&root)?;
    if Path::new(&enrolled.project_root) != root {
        return Err(Error::Invalid(
            "project must name the enrolled project root exactly",
        ));
    }
    let mut target = context.clone();
    target.project_root = enrolled.project_root;
    target.project_id = enrolled.project_id;
    project::checkpoint(&target)?;
    Ok(Some(target))
}

fn decode(name: &str, args: &Value) -> Result<Input, Error> {
    let mut input = args
        .as_object()
        .ok_or(Error::Invalid("administrative arguments must be an object"))?
        .clone();
    if input.contains_key("operation") {
        return Err(Error::Invalid("unexpected operation argument"));
    }
    input.insert("operation".into(), json!(name));
    serde_json::from_value(Value::Object(input))
        .map_err(|_| Error::Invalid("invalid administrative arguments"))
}

pub(super) fn registration_conflict(error: &Error) -> bool {
    matches!(
        error,
        Error::HookOwnership(_)
            | Error::Invalid(
                "unowned Codex Shield MCP table"
                    | "Codex Shield MCP table was manually changed"
                    | "shield MCP entry is unowned or manually changed; resolve the conflict before setup"
            )
    )
}

fn project_setup(
    context: &Context,
    agents: &[String],
    baseline: bool,
) -> Result<(Operation, Value), Error> {
    if baseline {
        return Err(Error::Invalid(
            "setup adds Baseline only to a new project; use pack add to install it in this one",
        ));
    }
    let root = Path::new(&context.project_root);
    let state = project::checkpoint(context)?;
    let metadata = project::metadata(&state);
    if integrations::pending(&metadata)?.is_some() {
        return Err(Error::Invalid(if context.surface == "cli" {
            "an approved setup is pending; run shield setup without options to resume, or use shield mcp setup --pending review to inspect conflicts"
        } else {
            "an approved setup is pending; call setup without arguments to resume it, or mcp_setup with pending: review to inspect conflicts"
        }));
    }
    let agents = super::setup::agents(root, &metadata, agents, context.agent.as_deref())?;
    let choice = IntegrationChoice::Agents(IntegrationChoice::bits(&agents)?);
    let repair = match integrations::setup::current(root, &state, choice) {
        Ok(true) => {
            let status = project::status(context)?;
            return Ok((
                Operation::UnchangedSetup(super::setup::receipt(root, status, "unchanged")),
                Value::Null,
            ));
        }
        Ok(false) => false,
        Err(error)
            if registration_conflict(&error)
                && agents.len() == 1
                && matches!(agents[0].as_str(), "claude" | "codex")
                && integrations::registration(&metadata)?
                    .is_some_and(|r| r.agents.contains_key(&agents[0])) =>
        {
            true
        }
        Err(error) => return Err(error),
    };
    let mut plan =
        integrations::setup::prepare_with(root, &metadata, choice, false, None, true, repair)?;
    integrations::setup::with_default_modes(root, &state.settings, choice, plan.as_mut());
    let mut review = integrations::setup::setup_preview(root, plan.as_mut())?;
    if repair {
        review["repair"] = json!(true);
    }
    Ok((
        Operation::Setup {
            metadata,
            plan: plan.map(Box::new),
            project_setup: true,
        },
        review,
    ))
}

/// The Hub choice when a repair of Hub-managed agents has drift in the files
/// Shield owns. Those files are Shield's to repair even though Hub publishes
/// the hooks; Hub is named only when Shield has nothing left to change, so the
/// two never refer a caller to each other for the same problem.
fn repairs_hub_outputs(
    root: &Path,
    state: &super::model::State,
    metadata: &Value,
    agents: &[String],
) -> Result<Option<IntegrationChoice>, Error> {
    let hub = &integrations::host_definition::HUB;
    let registration = integrations::registration(metadata)?;
    let Some((registration, definition)) = registration
        .as_ref()
        .and_then(|registration| Some((registration, registration.definition.as_ref()?)))
    else {
        return if agents.iter().any(|agent| agent == hub.id) {
            Err(Error::Invalid(
                "Hub does not manage this project's Shield hooks; repair Claude or Codex, or use Shield setup to connect Hub",
            ))
        } else {
            Ok(None)
        };
    };
    if agents
        .iter()
        .all(|agent| registration.agents.contains_key(agent))
    {
        return Ok(None);
    }
    if definition.host() != hub {
        return Err(Error::Invalid(integrations::host_definition::RETIRED_SETUP));
    }
    let managed = |agent: &String| {
        agent == hub.id || definition.covers(agent) && !registration.agents.contains_key(agent)
    };
    let choice = IntegrationChoice::Agents(IntegrationChoice::bits(&[hub.id])?);
    if agents.iter().all(managed) && !integrations::setup::current(root, state, choice)? {
        return Ok(Some(choice));
    }
    Err(Error::Invalid(
        "Hub manages these hooks. Use Hub setup with the same project, explicit agents and repair_hooks: true for a reviewed reconciliation that preserves Hub ownership",
    ))
}

fn setup(
    context: &Context,
    agents: &[String],
    remove: bool,
    dry_run: bool,
    scope: Scope,
    repair_hooks: bool,
    pending: Option<integrations::recovery::Action>,
) -> Result<(Operation, Value), Error> {
    if let Some(action) = pending {
        if !agents.is_empty() || remove || repair_hooks || scope != Scope::Project {
            return Err(Error::Invalid(
                "pending review or cancel cannot be combined with agent selection, removal, repair or user scope",
            ));
        }
        let metadata = project::metadata(&project::checkpoint(context)?);
        let plan =
            integrations::recovery::prepare(Path::new(&context.project_root), &metadata, action)
                .map_err(|error| match error {
                    Error::StaleSnapshot if action == integrations::recovery::Action::Review => {
                        Error::StaleSetup
                    }
                    other => other,
                })?;
        let mut review = plan.review(Path::new(&context.project_root));
        review["dry_run"] = json!(dry_run);
        return Ok((Operation::Recovery(Box::new(plan)), review));
    }
    if scope != Scope::Project {
        return Err(Error::Invalid(
            "Shield integrations are project scoped; user scope is not supported",
        ));
    }
    if repair_hooks
        && (remove
            || agents.is_empty()
            || agents
                .iter()
                .any(|agent| !matches!(agent.as_str(), "claude" | "codex" | "hub")))
    {
        return Err(Error::Invalid(
            "repair requires explicit Claude, Codex or Hub installation targets",
        ));
    }
    let root = Path::new(&context.project_root);
    let state = project::checkpoint(context)?;
    let metadata = project::metadata(&state);
    let hub = if repair_hooks {
        repairs_hub_outputs(root, &state, &metadata, agents)?
    } else {
        None
    };
    let choice = if let Some(hub) = hub {
        hub
    } else if agents.is_empty() {
        if remove {
            return Err(Error::Invalid("choose agents to remove"));
        }
        if integrations::pending(&metadata)?.is_some() {
            IntegrationChoice::Keep
        } else {
            return Err(Error::Invalid("choose agents to set up"));
        }
    } else if remove {
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(agents)?)
    } else {
        IntegrationChoice::Agents(IntegrationChoice::bits(agents)?)
    };
    let mut plan = integrations::setup::prepare_with(
        root,
        &metadata,
        choice,
        false,
        None,
        true,
        // Hub publishes the native hooks, so Shield reconciles only its own files.
        repair_hooks && hub.is_none(),
    )?;
    integrations::setup::with_default_modes(root, &state.settings, choice, plan.as_mut());
    let mut review = integrations::setup::setup_preview(root, plan.as_mut())?;
    review["dry_run"] = json!(dry_run);
    review["repair"] = json!(repair_hooks);
    review["connection_lifecycle"] =
        json!("Restart the agent connection after changing its Shield registration.");
    Ok((
        Operation::Setup {
            metadata,
            plan: plan.map(Box::new),
            project_setup: false,
        },
        review,
    ))
}

fn registry(
    context: &Context,
    scope: Scope,
    change: registries::Change<'_>,
) -> Result<(Operation, Value), Error> {
    // Source paths belong to the selected project even when the registration
    // will be user-wide. Never reinterpret them against the MCP server's cwd.
    let location;
    let change = match change {
        registries::Change::Add {
            name,
            location: input,
        } if !input.starts_with("https://") && !Path::new(input).is_absolute() => {
            location = Path::new(&context.project_root).join(input);
            registries::Change::Add {
                name,
                location: location
                    .to_str()
                    .ok_or(Error::Invalid("registry path must be UTF-8"))?,
            }
        }
        change => change,
    };
    if matches!(change, registries::Change::Add { .. }) {
        context
            .progress
            .stage(super::progress::Stage::DiscoverRegistry);
    }
    let plan = registries::Prepared::new(
        (scope == Scope::Project).then_some(context),
        &context.fetcher,
        change,
    )?;
    let review = plan.review();
    Ok((Operation::Registry(Box::new(plan), scope), review))
}

#[cfg(test)]
mod tests;
