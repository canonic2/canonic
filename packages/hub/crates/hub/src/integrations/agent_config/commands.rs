//! `hub setup`: publishing the agent configuration in `.hub/` to the agents a
//! developer chose. One preparation serves the CLI and the MCP `setup` tool:
//! it finishes an interrupted publication exactly as accepted, or offers to
//! discard one whose entries changed, chooses the agents, creates a missing
//! marker as part of the review, and prepares the reviewed publication. The
//! CLI and MCP share onboarding, compact reviews and owned publication.

use super::{
    Error, Result, discovery, init,
    layout::{self, Root, Scope},
    onboarding,
    publication::{
        self, Environment,
        projection::Selection,
        unfinished::{self, Unfinished},
    },
    resolve,
    sources::Snapshot,
    summary,
};
use crate::integrations::hosts;
use crate::integrations::mcp_options::Cancelled;
use crate::interface::cli::{Cli, SetupArgs};
use crate::interface::output::shell_quote;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};

pub(super) fn interactive(json: bool) -> bool {
    !json && io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// A readable rendering of a review or result.
pub(crate) fn human(value: &Value) -> String {
    let mut review = value.clone();
    // Follow-up tool calls are agent guidance, not publication effects for
    // the person to approve. Keep the readiness evidence in their review.
    if let Some(fields) = review.as_object_mut() {
        fields.remove("setup_scope");
    }
    if let Some(configuration) = review
        .get_mut("project_configuration")
        .and_then(Value::as_object_mut)
    {
        configuration.remove("next");
    }
    crate::interface::output::config(&review)
}

/// Ask for the final confirmation in a terminal. The safe choice is the
/// default; without a terminal nothing is applied.
pub(super) fn confirm(title: &str, review: &Value, json: bool) -> Result<()> {
    if !interactive(json) {
        return Err(Error::ConfirmationRequired(
            "Run setup with --yes for unattended setup, or use a terminal to choose Apply".into(),
        ));
    }
    let mut out = io::stdout().lock();
    let summary =
        canonic_tui_kit::runtime::prompts::setup::review(&summary::terminal_review(review));
    write!(out, "{summary}").map_err(|e| Error::Other(e.into()))?;
    drop(out);
    let answer = canonic_tui_kit::runtime::prompts::choose_choices(
        title,
        "Use --dry-run --details to inspect the full plan.",
        vec![
            canonic_tui_kit::picker::Choice::new("cancel", "Cancel"),
            canonic_tui_kit::picker::Choice::new("apply", "Apply reviewed changes"),
        ],
        Some("cancel"),
    )
    .map_err(|e| Error::Other(e.into()))?;
    if answer.as_deref() == Some("apply") {
        Ok(())
    } else {
        Err(Error::Other(anyhow::Error::new(Cancelled(
            "Cancelled; nothing changed",
        ))))
    }
}

/// The configuration root of `scope`, without creating anything.
pub(crate) fn root_for(cli: &Cli, scope: crate::integrations::agent_setup::Scope) -> Result<Root> {
    match scope {
        crate::integrations::agent_setup::Scope::Project => {
            discovery::discover(&cli.root, cli.root_explicit, cli.agent_config.as_deref())
        }
        crate::integrations::agent_setup::Scope::User => {
            if cli.root_explicit {
                return Err(Error::InvalidSelection(
                    "--scope user selects the home folder; remove --project".into(),
                ));
            }
            if cli.agent_config.is_some() {
                return Err(Error::InvalidSelection(
                    "--scope user uses ~/.hub/config.yml; remove --agent-config".into(),
                ));
            }
            discovery::user_root()
        }
    }
}

/// The root setup publishes, and the marker it creates there when the root
/// has none: the explicit project, the incomplete `.hub/` that stopped
/// discovery, the closest checkout or project boundary, or the invocation
/// directory; for user scope, the home folder.
fn locate(
    cli: &Cli,
    scope: crate::integrations::agent_setup::Scope,
) -> Result<(Root, Option<init::Plan>)> {
    let located = root_for(cli, scope);
    let scope = Scope::from(scope);
    let path = match located {
        // An explicit marker that does not exist yet is created as reviewed.
        Err(Error::Invalid { .. })
            if scope == Scope::Project
                && cli
                    .agent_config
                    .as_deref()
                    .is_some_and(|marker| marker.symlink_metadata().is_err()) =>
        {
            return explicit_marker(cli);
        }
        Ok(root) => return Ok((root, None)),
        Err(Error::NotConfigured { suggestion, .. }) => suggestion,
        Err(Error::Incomplete { root, .. })
            if scope == Scope::Project
                && discovery::classify(&root)? == discovery::State::Incomplete =>
        {
            root
        }
        Err(error) => return Err(error),
    };
    // Creation preserves the grouped layout when an incomplete grouped tree,
    // and no root folder with sources, is what the project already has.
    let source = if scope == Scope::Project
        && !path.join(layout::SOURCE).join("mcp").exists()
        && !path.join(layout::SOURCE).join("skills").exists()
        && discovery::grouped_incomplete(&path)?
    {
        layout::GROUPED_SOURCE
    } else {
        layout::SOURCE
    };
    let marker = init::plan(&path, scope, Path::new(source))?;
    Ok((marker.root().clone(), Some(marker)))
}

/// The root and creation plan for an `--agent-config` marker that does not
/// exist yet: its folder, inside the project discovery selects.
fn explicit_marker(cli: &Cli) -> Result<(Root, Option<init::Plan>)> {
    let marker = cli.agent_config.as_deref().expect("explicit marker");
    let invalid = |message: String| Error::invalid(marker.to_string_lossy(), "", message);
    if marker.file_name().is_none_or(|name| name != "config.yml") {
        return Err(invalid(
            "--agent-config must name a config.yml marker".into(),
        ));
    }
    let project = match discovery::discover(&cli.root, cli.root_explicit, None) {
        Ok(root) => root.path,
        Err(Error::NotConfigured { suggestion, .. }) => suggestion,
        Err(error) => return Err(error),
    };
    let folder = marker
        .parent()
        .and_then(|folder| {
            let parent = folder.parent()?.canonicalize().ok()?;
            Some(parent.join(folder.file_name()?))
        })
        .ok_or_else(|| invalid("--agent-config needs an existing parent folder".into()))?;
    let source = folder
        .strip_prefix(&project)
        .map_err(|_| {
            invalid(format!(
                "--agent-config must be in a folder inside {}",
                project.display()
            ))
        })?
        .to_path_buf();
    let marker = init::plan(&project, Scope::Project, &source)?;
    Ok((marker.root().clone(), Some(marker)))
}

/// `agents` in catalog order without repeats. An unknown agent, or one this
/// scope cannot configure, refuses.
fn known_agents(root: &Root, agents: &[String]) -> Result<Vec<String>> {
    for agent in agents {
        known_agent(root, agent)?;
    }
    Ok(hosts::SURFACES
        .iter()
        .filter(|surface| agents.iter().any(|agent| agent == surface.id))
        .map(|surface| surface.id.to_owned())
        .collect())
}

pub(super) fn known_agent(root: &Root, agent: &str) -> Result<()> {
    let Some(surface) = hosts::get(agent) else {
        return Err(Error::InvalidSelection(format!(
            "Unknown agent {agent}; choose one of: {}",
            hosts::SURFACES
                .iter()
                .map(|surface| surface.id)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };
    surface.file(root.scope.into()).map_err(|reason| {
        Error::InvalidSelection(format!("{agent} cannot be set up at this scope: {reason}"))
    })?;
    Ok(())
}

/// PATH hints that can select a host automatically, and why others cannot.
fn installed_choices(root: &Root, installed: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let scope = hosts::Scope::from(root.scope);
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();
    for surface in installed.iter().filter_map(|id| hosts::get(id)) {
        if let Some(reason) = surface.automatic_refusal(scope) {
            skipped.push((surface.id.into(), reason.into()));
        } else {
            eligible.push(surface.id.into());
        }
    }
    (eligible, skipped)
}

/// Finds the installed agents without running them.
pub(crate) type Installed = fn() -> Vec<String>;

/// Where the agents a setup publishes to come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Named with `--agent`, the MCP `agents` argument or the picker.
    Selected,
    /// This checkout's saved choice.
    Recorded,
    /// The recorded choice of the project this workspace checkout links to.
    Project,
    /// The installed agents that can take every definition.
    Installed,
}

impl Choice {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Recorded => "recorded",
            Self::Project => "project",
            Self::Installed => "installed",
        }
    }
}

/// The configuration a setup publishes and where its agents came from.
pub(crate) struct Chosen {
    pub(crate) effective: resolve::Effective,
    pub(crate) choice: Choice,
    /// Installed agents left out, each with the reason it cannot take the
    /// definitions.
    pub(crate) skipped: Vec<(String, String)>,
}

/// Resolve the configuration with its agents: `selected` when given,
/// otherwise the saved choice. Like a Git clone, a checkout with `.hub/` needs
/// no setup step: without publication records, a workspace checkout takes the
/// agents its project chose, and any other checkout the installed agents that
/// can take every definition. Existing records are never replaced implicitly,
/// so a choice cleared by `hub setup --remove` stays empty.
pub(crate) fn choose(
    root: &Root,
    marker: Option<&str>,
    selected: Option<&[String]>,
    installed: Installed,
) -> Result<Chosen> {
    choose_servers(root, marker, selected, installed, &[])
}

fn choose_servers(
    root: &Root,
    marker: Option<&str>,
    selected: Option<&[String]>,
    installed: Installed,
    servers: &[String],
) -> Result<Chosen> {
    let mut snapshot = Snapshot::capture_with(root, marker)?.with_hub();
    let use_saved_choice = !servers.is_empty() || selected.is_none();
    let choice = if use_saved_choice && snapshot.recorded {
        Choice::Recorded
    } else if use_saved_choice && let Some(agents) = project_choice(root)? {
        snapshot.agents = agents;
        Choice::Project
    } else if let Some(agents) = selected {
        snapshot.agents = agents.to_vec();
        Choice::Selected
    } else {
        Choice::Installed
    };
    if choice != Choice::Installed {
        if !servers.is_empty()
            && selected.is_some_and(|agents| agents.iter().any(|id| !snapshot.agents.contains(id)))
        {
            return Err(Error::InvalidSelection("Select agents already set up here, or run `hub setup --agent` without --server to change the agent choice".into()));
        }
        return Ok(Chosen {
            effective: resolve::resolve(snapshot)?,
            choice,
            skipped: Vec::new(),
        });
    }
    let (agents, mut skipped) = installed_choices(root, &installed());
    snapshot.agents = agents;
    let all = resolve::resolve(snapshot)?;
    let homes = crate::integrations::agent_setup::agent_homes();
    let previously_skipped = skipped.len();
    for host in &all.snapshot.agents {
        if let Some(reason) = refusal(&all, host, &homes, servers)? {
            skipped.push((host.clone(), reason));
        }
    }
    let effective = if skipped.len() == previously_skipped {
        all
    } else {
        let mut snapshot = all.snapshot;
        snapshot
            .agents
            .retain(|host| !skipped.iter().any(|(id, _)| id == host));
        resolve::resolve(snapshot)?
    };
    Ok(Chosen {
        effective,
        choice: Choice::Installed,
        skipped,
    })
}

/// The agents recorded by the project a workspace checkout links to, when it
/// is linked and the project has chosen some.
fn project_choice(root: &Root) -> Result<Option<Vec<String>>> {
    if root.scope != Scope::Project {
        return Ok(None);
    }
    // A link that no longer resolves is reported with its path and fix, as
    // every other Hub command reports it, never guessed past.
    let project = crate::workspaces::project::linked(&root.path).map_err(Error::Project)?;
    let Some(project) = project.filter(|project| *project != root.path) else {
        return Ok(None);
    };
    let (_, receipts) = publication::state::receipts(&Root::new(project, Scope::Project))?;
    Ok(Some(receipts.agents).filter(|agents| !agents.is_empty()))
}

/// Why `host` cannot take every active definition and skill, or `None`.
/// Project-scoped logins are checked against a stand-in project ID, since
/// the real one is assigned when the publication is applied.
fn refusal(
    effective: &resolve::Effective,
    host: &str,
    homes: &std::collections::BTreeMap<String, std::path::PathBuf>,
    servers: &[String],
) -> Result<Option<String>> {
    let selection = Selection {
        agents: vec![host.to_owned()],
        servers: servers.to_vec(),
    };
    let login = publication::projection::Login {
        project: Some("00000000-0000-4000-8000-000000000000"),
        hub: "hub",
    };
    let outcome = publication::projection::project(effective, &selection, login, homes, None)
        .and_then(|projected| {
            let skills = if servers.is_empty() {
                super::skills::project_host(effective, host, homes)?
            } else {
                Vec::new()
            };
            Ok((projected, skills))
        });
    match outcome {
        Ok((projected, skills))
            if projected.desired.is_empty()
                && skills.is_empty()
                && !projected.skipped.is_empty() =>
        {
            Ok(Some(publication::projection::skipped_reasons(
                &projected.skipped,
            )))
        }
        Ok(_) => Ok(None),
        Err(Error::CapabilityUnavailable(reason)) => Ok(Some(
            reason
                .strip_prefix(publication::projection::UNREPRESENTABLE)
                .unwrap_or(&reason)
                .to_owned(),
        )),
        Err(error) => Err(error),
    }
}

/// The agents the picker offers and the ones it marks: every catalog agent
/// with a file at this scope, marking the project's choice in a workspace
/// checkout, otherwise the installed ones.
pub(crate) fn offered(root: &Root, installed: Installed) -> Result<(Vec<String>, Vec<String>)> {
    let scope = hosts::Scope::from(root.scope);
    let all = hosts::SURFACES
        .iter()
        .filter(|surface| surface.file(scope).is_ok())
        .map(|surface| surface.id.to_owned())
        .collect();
    let marked = match project_choice(root)? {
        Some(agents) => agents,
        None => installed_choices(root, &installed()).0,
    };
    Ok((all, marked))
}

fn pick(root: &Root, marked: &[String]) -> Result<Vec<String>> {
    let scope = hosts::Scope::from(root.scope);
    let choices = hosts::SURFACES
        .iter()
        .map(|surface| {
            let mut choice = canonic_tui_kit::picker::Choice::new(surface.id, surface.id);
            choice.detail = surface
                .version_requirement(scope)
                .unwrap_or(surface.name)
                .into();
            if let Err(reason) = surface.file(scope) {
                choice.disabled = Some(reason.into());
            }
            choice
        })
        .collect();
    let marked: Vec<&str> = marked.iter().map(String::as_str).collect();
    canonic_tui_kit::runtime::prompts::choose_many(
        "Choose your agents",
        &format!("Connect the marked agents to {}.", root.path.display()),
        choices,
        &marked,
        1,
        "continue",
    )
    .map_err(|e| Error::Other(e.into()))?
    .ok_or_else(|| Error::Other(anyhow::Error::new(Cancelled("Cancelled; nothing changed"))))
}

/// Opens the agent picker with the given agents marked; the CLI's terminal only.
pub(crate) type Picker<'a> = &'a dyn Fn(&Root, &[String]) -> Result<Vec<String>>;

/// What a setup does next.
pub(crate) enum Prepared {
    /// An interrupted publication whose entries changed: confirming the
    /// review discards it, then setup reviews the publication again.
    Discard(Box<Unfinished>),
    /// The reviewed publication, with the marker it creates.
    Publish(Box<Publication>),
    /// Inspection or a saved opt-out, writing nothing.
    Report(Value),
}

/// A reviewed publication and the marker created with it.
pub(crate) struct Publication {
    plan: publication::Plan,
    marker: Option<init::Plan>,
    runtime_config: Option<std::path::PathBuf>,
    onboarding: Option<onboarding::Plan>,
}

impl Publication {
    pub(crate) fn retained_bytes(&self, limit: usize) -> usize {
        let marker = self.marker.as_ref().map_or(0, init::Plan::retained_bytes);
        marker + self.plan.retained_bytes(limit.saturating_sub(marker))
    }

    /// Creating the marker or onboarding the project writes and needs review.
    fn creates_or_onboards(&self) -> bool {
        self.marker.is_some()
            || self
                .onboarding
                .as_ref()
                .is_some_and(onboarding::Plan::changes)
    }

    pub(crate) fn requires_confirmation(&self) -> bool {
        self.creates_or_onboards() || self.plan.requires_confirmation()
    }
    #[cfg(test)]
    pub(crate) fn from_plan(plan: publication::Plan) -> Self {
        Self {
            plan,
            marker: None,
            runtime_config: None,
            onboarding: None,
        }
    }

    pub(crate) fn review(&self) -> Value {
        self.with_marker(self.plan.review())
    }

    fn with_marker(&self, mut review: Value) -> Value {
        review["changed"] = json!(self.changes());
        review["requires_confirmation"] = json!(self.requires_confirmation());
        if let Some(onboarding) = &self.onboarding {
            review["onboarding"] = onboarding.review();
            if crate::integrations::shield::detected(onboarding.root()) {
                review["shield"] = json!({"setup": "after_publication"});
                if !self.changes()
                    && let Some(status) = crate::integrations::shield::readiness(onboarding.root())
                {
                    review["shield"] = status.view(onboarding.root());
                    review["shield"]["setup"] = json!("after_publication");
                }
            }
        }
        if let Some(marker) = &self.marker {
            review["creates"] = marker.review();
        }
        setup_scope(&mut review, self.runtime_config.as_deref());
        review
    }

    /// Whether applying writes anything.
    pub(crate) fn changes(&self) -> bool {
        self.creates_or_onboards() || self.plan.changes()
    }

    /// Apply after the person confirmed this exact review.
    pub(crate) fn apply(self, environment: &Environment) -> Result<Value> {
        self.apply_with_terminal(environment, false)
    }

    fn apply_with_terminal(self, environment: &Environment, terminal: bool) -> Result<Value> {
        let mut changed = self.changes();
        let created = self.marker.as_ref().map(init::Plan::review);
        self.plan
            .validate(self.marker.as_ref().map(init::Plan::config))?;
        if let Some(onboarding) = &self.onboarding {
            onboarding.validate()?;
        }
        if let Some(marker) = &self.marker {
            marker.apply()?;
        }
        let onboarding = self
            .onboarding
            .as_ref()
            .map(onboarding::Plan::apply)
            .transpose()?;
        let mut result = self.plan.apply(environment)?;
        if let Some(onboarding) = onboarding {
            result["onboarding"] = onboarding;
        }
        // Before Shield's setup, so a handover to Shield withdraws Hub's
        // entries first and Shield never mistakes them for the user's.
        if result["scope"] == "project"
            && let Some(root) = result["root"].as_str().map(std::path::PathBuf::from)
        {
            let report = super::directory_access::reconcile_checkout(&root);
            changed |= !report.changed.is_empty();
            if let Some(access) = super::directory_access::view(&report) {
                result["directory_access"] = access;
            }
            // People can target Shield explicitly without onboarding the project.
            let selected = summary::strings(&result["selected_servers"]).any(|s| s == "shield");
            if (self.onboarding.is_some() || terminal && selected)
                && let Some((report, repaired)) =
                    crate::integrations::shield::after_publication(&root, changed, terminal)
            {
                changed |= repaired;
                result["shield"] = report.view(&root);
            }
        }
        result["changed"] = json!(changed);
        if let Some(created) = created {
            result["creates"] = created;
        }
        setup_scope(&mut result, self.runtime_config.as_deref());
        Ok(result)
    }
}

/// Publication is one part of project setup. Make a missing runtime config
/// visible without creating it as an unreviewed side effect of publication.
fn setup_scope(report: &mut Value, config: Option<&Path>) {
    report["setup_scope"] = json!(if report.get("onboarding").is_some() {
        "project"
    } else {
        "agent_configuration"
    });
    if report["scope"] != "project" || report["setup_action"] == "remove" {
        return;
    }
    let Some(root) = report["root"].as_str() else {
        return;
    };
    let location = crate::features::configuration::location::select(Path::new(root), config);
    report["project_configuration"] = match location {
        Ok(Some(location)) => {
            json!({"state":"present","validation":"unchecked","location":location.view()})
        }
        Ok(None) => {
            json!({"state":"missing"})
        }
        Err(error) => json!({"state":"unavailable","message":error.to_string()}),
    };
}

/// Prepare `hub setup` for `args`. An unfinished publication whose entries
/// are unchanged is finished first, exactly as accepted, without a new
/// confirmation; `pick` opens the picker when the CLI may show one.
pub(crate) fn prepare(
    cli: &Cli,
    args: &SetupArgs,
    environment: &Environment,
    installed: Installed,
    pick: Option<Picker<'_>>,
) -> Result<Prepared> {
    check_removal(args)?;
    let (root, marker) = locate(cli, args.scope)?;
    let finished = match settle_unfinished(&root, args, environment)? {
        Ok(finished) => finished,
        Err(prepared) => return Ok(prepared),
    };
    let scoped = !args.servers.is_empty();
    let onboarding = if args.remove || scoped {
        if args.remove && marker.is_some() {
            return Err(Error::SelectionEmpty(
                "There is no agent configuration here, so Hub owns no agent entries to remove"
                    .into(),
            ));
        }
        None
    } else {
        onboarding::Plan::prepare(cli, &root)?
    };
    let selected = if args.agents.is_empty() {
        None
    } else {
        Some(known_agents(&root, &args.agents)?)
    };
    let marker_text = marker.as_ref().map(init::Plan::config);
    let chosen = choose_servers(
        &root,
        marker_text,
        selected.as_deref(),
        installed,
        &args.servers,
    )?;
    check_project_approvals(args, &chosen.effective)?;
    // Removal saves an empty choice. It must survive detection on the next
    // run, but a damaged record with entries is not evidence of an opt-out.
    if chosen.choice == Choice::Recorded
        && chosen.effective.snapshot.agents.is_empty()
        && !args.select
        && !args.remove
        && !args.adopt
        && !args.repair_hooks
        && !scoped
        && finished.is_none()
        && publication::state::receipts(&root)?.1.entries.is_empty()
    {
        return Ok(Prepared::Report(json!({
            "root":root.path, "scope":root.scope, "agents":[],
            "agent_choice":"recorded", "changed":false, "applied":!args.dry_run,
            "state":"disabled", "changes":[]
        })));
    }
    let chosen = pick_agents(&root, marker_text, args, chosen, installed, pick)?;
    let effective = &chosen.effective;
    let selection = Selection {
        agents: selected.filter(|_| scoped).unwrap_or_default(),
        servers: args.servers.clone(),
    };
    let mut plan = if args.remove {
        publication::removal(effective, environment)?
    } else if args.repair_hooks {
        publication::plan_repair_hooks(effective, &selection, args.adopt, environment)?
    } else if !args.yes && !args.adopt {
        publication::plan_review(effective, &selection, environment)?
    } else {
        publication::plan(effective, &selection, args.adopt, environment)?
    };
    if args.remove {
        plan.set("setup_action", json!("remove"));
    } else {
        approve_workspaces(&mut plan, onboarding.as_ref())?;
        annotate(&mut plan, &chosen);
        if args.details {
            plan.set("configuration", effective_review(effective));
            plan.set(
                "hook_conflicts",
                json!(publication::hooks::status(effective, environment)?),
            );
        }
        if chosen.choice == Choice::Selected && !scoped {
            plan.set("selected_agents", json!(chosen.effective.snapshot.agents));
        }
        if scoped {
            plan.set("selected_servers", json!(selection.servers));
            plan.set("selected_agents", json!(selection.agents));
        }
    }
    if args.details && marker.is_none() {
        plan.set(
            "owned_entries",
            publication::status(&root)?["owned_entries"].take(),
        );
    }
    if let Some(finished) = finished {
        plan.set("unfinished_publication", finished);
    }
    Ok(Prepared::Publish(Box::new(Publication {
        plan,
        marker,
        runtime_config: cli.config.clone(),
        onboarding,
    })))
}

/// Check the approvals Hub reads at startup without blocking removal.
fn check_project_approvals(args: &SetupArgs, effective: &resolve::Effective) -> Result<()> {
    if args.remove
        || effective.snapshot.root.scope != Scope::Project
        || effective.approvals.is_empty()
    {
        return Ok(());
    }
    let file = effective.snapshot.config.name();
    crate::interface::mcp::catalog::catalog()
        .map_err(|error| Error::invalid(&file, "approvals", error.to_string()))?
        .with_approvals(effective.approvals.clone())
        .map_err(|error| Error::invalid(&file, "approvals", error.to_string()))?;
    Ok(())
}

/// Refuse `--remove` combined with a selection: it withdraws every entry.
fn check_removal(args: &SetupArgs) -> Result<()> {
    if args.remove
        && (!args.agents.is_empty() || !args.servers.is_empty() || args.repair_hooks || args.adopt)
    {
        return Err(Error::InvalidSelection(
            "--remove withdraws every entry at this scope; it takes no --agent, --server, --adopt or --repair-hooks"
                .into(),
        ));
    }
    Ok(())
}

/// Finish a publication an earlier run left unfinished and return its review.
/// A dry run reports it instead, and one that can't be finished is returned
/// for discarding; either way `prepare` returns that result unchanged.
fn settle_unfinished(
    root: &Root,
    args: &SetupArgs,
    environment: &Environment,
) -> Result<std::result::Result<Option<Value>, Prepared>> {
    let Some(pending) = unfinished::assess(root, Some(environment))? else {
        return Ok(Ok(None));
    };
    if args.dry_run {
        return Ok(Err(Prepared::Report(json!({
            "root": root.path,
            "scope": root.scope,
            "unfinished_publication": pending.review(),
            "notes": ["`hub setup` finishes or discards this publication first, then reviews the publication again"],
            "applied": false,
        }))));
    }
    if !pending.finishable() {
        return Ok(Err(Prepared::Discard(Box::new(pending))));
    }
    let review = pending.review();
    pending.finish(environment)?;
    Ok(Ok(Some(review)))
}

/// Ask once on first use. Only --select reopens a saved choice.
fn pick_agents(
    root: &Root,
    marker_text: Option<&str>,
    args: &SetupArgs,
    chosen: Chosen,
    installed: Installed,
    pick: Option<Picker<'_>>,
) -> Result<Chosen> {
    if args.remove {
        return Ok(chosen);
    }
    let pick = pick.filter(|_| !args.dry_run && args.servers.is_empty() && args.agents.is_empty());
    let (pick, preselected) = if chosen.effective.snapshot.agents.is_empty() {
        let Some(pick) = pick else {
            return Err(empty_choice(&chosen));
        };
        (pick, offered(root, installed)?.1)
    } else if let Some(pick) = pick.filter(|_| {
        args.select || (chosen.choice == Choice::Installed && !args.adopt && !args.repair_hooks)
    }) {
        (pick, chosen.effective.snapshot.agents.clone())
    } else {
        return Ok(chosen);
    };
    let agents = pick(root, &preselected)?;
    // Preserve Installed/Project/Recorded provenance and agents_skipped when
    // the user keeps the preselected agents unchanged.
    if !chosen.effective.snapshot.agents.is_empty() && agents == chosen.effective.snapshot.agents {
        return Ok(chosen);
    }
    choose(root, marker_text, Some(&agents), installed)
}

/// Only a full project-root setup reviews publication to future checkouts.
fn approve_workspaces(
    plan: &mut publication::Plan,
    onboarding: Option<&onboarding::Plan>,
) -> Result<()> {
    if onboarding.is_some_and(onboarding::Plan::covers_workspaces) {
        plan.approve_workspaces()?;
    }
    Ok(())
}

/// The review fields of a publication: where the agents came from and the
/// agents left out. `--details` adds the configuration and hook conflicts.
fn annotate(plan: &mut publication::Plan, chosen: &Chosen) {
    plan.set("agent_choice", json!(chosen.choice.name()));
    plan.set(
        "agents_skipped",
        json!(
            chosen
                .skipped
                .iter()
                .map(|(agent, reason)| json!({"agent": agent, "reason": reason}))
                .collect::<Vec<_>>()
        ),
    );
    match chosen.choice {
        Choice::Selected | Choice::Recorded => {}
        Choice::Project => plan.note(
            "Agents come from this workspace's project; applying records them for this checkout"
                .into(),
        ),
        Choice::Installed => plan.note(
            "Agents are the installed ones that can take this configuration; applying records them for this checkout".into(),
        ),
    }
    for (agent, reason) in &chosen.skipped {
        plan.note(format!("Skipped installed agent {agent}: {reason}"));
    }
}

/// The effective configuration with provenance, private values redacted,
/// for the setup review.
pub(crate) fn effective_review(effective: &resolve::Effective) -> Value {
    json!({
        "authority": effective.authority,
        "packages": effective.packages,
        "attribution": effective.attribution,
        "servers": effective.servers.values().map(super::privacy::server).collect::<Vec<_>>(),
        "skills": super::skills::inventory(&effective.skills),
        "skill_outcomes": super::skills::outcomes(effective),
    })
}

/// The refusal when no agents are chosen and no picker can open.
fn empty_choice(chosen: &Chosen) -> Error {
    match chosen.choice {
        Choice::Installed if !chosen.skipped.is_empty() => Error::CapabilityUnavailable(format!(
            "No installed agent can take this configuration; revise the definitions or choose agents with `hub setup --agent`: {}",
            chosen
                .skipped
                .iter()
                .map(|(_, reason)| reason.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )),
        Choice::Installed => Error::SelectionEmpty(
            "Hub found none installed. Choose an agent with `hub setup --agent ID`. For workspaces alone, run `hub workspace create NAME --from HEAD` in a Git project.".into(),
        ),
        _ => Error::SelectionEmpty(
            "No agents are set up in this checkout; choose them with `hub setup --agent`, or run `hub setup` in a terminal".into(),
        ),
    }
}

/// Repeat the selection in a terminal for a fresh review. The command carries
/// no approval and never uses --yes on behalf of the unavailable form.
pub(crate) fn terminal_command(
    cli: &Cli,
    args: &SetupArgs,
    root: &Path,
    review: Option<&Value>,
) -> String {
    let mut command = if args.scope == crate::integrations::agent_setup::Scope::User {
        "hub setup --scope user".to_owned()
    } else {
        format!(
            "hub --project {} setup",
            shell_quote(&root.to_string_lossy())
        )
    };
    for (flag, path) in [
        ("--agent-config", &cli.agent_config),
        ("--config", &cli.config),
    ] {
        if let Some(path) = path {
            let _ = write!(command, " {flag} {}", shell_quote(&path.to_string_lossy()));
        }
    }
    if args.remove {
        command.push_str(" --remove");
    } else {
        // A server-scoped retry must keep the original agent filter.
        let mut add_agent = |agent: &str| {
            let _ = write!(command, " --agent {}", shell_quote(agent));
        };
        if let Some(review) = review.filter(|_| args.servers.is_empty()) {
            summary::strings(&review["agents"]).for_each(add_agent);
        } else {
            for agent in &args.agents {
                add_agent(agent);
            }
        }
        for server in &args.servers {
            let _ = write!(command, " --server {}", shell_quote(server));
        }
        if args.adopt {
            command.push_str(" --adopt");
        }
        if args.repair_hooks {
            command.push_str(" --repair-hooks");
        }
    }
    command
}

/// `hub setup` in a terminal.
pub(super) fn setup(cli: &Cli, args: &SetupArgs) -> Result<Value> {
    let environment = Environment::native()?;
    let report = |value| summary::report(value, args.details);
    let terminal = !args.yes && interactive(cli.json);
    if args.select && !terminal {
        return Err(Error::InvalidSelection(
            "Use --select in a terminal or repeat --agent for each agent to keep".into(),
        ));
    }
    let picker = |root: &Root, marked: &[String]| pick(root, marked);
    let pick: Option<Picker<'_>> = terminal.then_some(&picker);
    let publication = match prepare(
        cli,
        args,
        &environment,
        crate::integrations::agent_setup::detection::installed,
        pick,
    )? {
        Prepared::Report(review) => return Ok(report(review)),
        Prepared::Discard(pending) => {
            let review = json!({"unfinished_publication": pending.review()});
            if !terminal && !args.yes {
                return Err(Error::ConfirmationRequired(format!(
                    "Publication {} cannot be finished because agent entries changed ({}); run `hub setup` in a terminal to review discarding it",
                    pending.id(),
                    changed_entries(&review)
                )));
            }
            if !args.yes {
                confirm("Discard the unfinished publication?", &review, cli.json)?;
            }
            let discarded = (*pending).discard(&environment)?;
            match prepare(
                cli,
                args,
                &environment,
                crate::integrations::agent_setup::detection::installed,
                pick,
            )? {
                Prepared::Publish(mut publication) => {
                    publication.plan.set("unfinished_publication", discarded);
                    *publication
                }
                Prepared::Report(review) => return Ok(report(review)),
                Prepared::Discard(_) => {
                    return Err(Error::Stale(
                        "Another publication became unfinished; run `hub setup` again".into(),
                    ));
                }
            }
        }
        Prepared::Publish(publication) => *publication,
    };
    let review = || {
        let mut value = publication.review();
        if let Some(root) = value["root"].as_str() {
            let command = terminal_command(cli, args, Path::new(root), Some(&value));
            value["inspection"] = json!(format!("{command} --dry-run --details"));
        }
        value
    };
    if args.dry_run {
        return Ok(report(review()));
    }
    if args.yes && publication.plan.changes_permissions() {
        return Err(Error::ConfirmationRequired(
            "Tool permission changes need review. Run `hub setup` without --yes in a terminal, or call MCP setup in a session that supports confirmation.".into(),
        ));
    }
    if !args.yes && publication.requires_confirmation() {
        let review = review();
        if !terminal && review.get("restored_entries").is_some() {
            return Err(Error::ConfirmationRequired(
                "Missing agent entries need review. Run hub setup in a terminal or use MCP setup with confirmation.".into(),
            ));
        }
        let question = if args.remove {
            "Remove Hub's entries from your agents?"
        } else {
            "Set up these agents?"
        };
        confirm(question, &review, cli.json)?;
    }
    let result = publication.apply_with_terminal(&environment, terminal)?;
    Ok(report(result))
}

/// Changed destinations, aliases and relevant settings errors for a discard review.
pub(crate) fn changed_entries(review: &Value) -> String {
    let pending = &review["unfinished_publication"];
    pending["changed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            format!(
                "{} in {}",
                entry["alias"].as_str().unwrap_or_default(),
                entry["destination"].as_str().unwrap_or_default()
            )
        })
        .chain(
            pending["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        )
        .collect::<Vec<_>>()
        .join(", ")
}

/// Agent configuration state for `hub status`: an unfinished publication and
/// the installed agents setup skips, at project and user scope. Reads
/// recorded state, sources and pending publication inputs. Writes nothing.
pub(crate) fn status(cli: &Cli) -> Value {
    status_with(cli, crate::integrations::agent_setup::detection::installed)
}

pub(crate) fn status_with(cli: &Cli, installed: Installed) -> Value {
    let scope = |scope| -> Value {
        let root = match root_for(cli, scope) {
            Ok(root) => root,
            Err(Error::NotConfigured { .. }) => return json!({"configured": false}),
            Err(error) => {
                return json!({"error": {"code": error.code(), "message": error.to_string()}});
            }
        };
        let read = || -> Result<Value> {
            let pending = unfinished::assess(&root, None)?;
            let chosen = choose(&root, None, None, installed)?;
            Ok(json!({
                "configured": true,
                "root": root.path,
                "agents": chosen.effective.snapshot.agents,
                "agent_choice": chosen.choice.name(),
                "agents_skipped": chosen.skipped.iter().map(|(agent, reason)| json!({"agent": agent, "reason": reason})).collect::<Vec<_>>(),
                "unfinished_publication": pending.as_ref().map(Unfinished::review),
            }))
        };
        read().unwrap_or_else(
            |error| json!({"configured": true, "root": root.path, "error": {"code": error.code(), "message": error.to_string()}}),
        )
    };
    let user = if cli.root_explicit {
        Value::Null
    } else {
        scope(crate::integrations::agent_setup::Scope::User)
    };
    json!({
        "project": scope(crate::integrations::agent_setup::Scope::Project),
        "user": user,
    })
}

fn render(result: Result<Value>, json: bool) -> std::process::ExitCode {
    match result {
        Ok(data) => {
            if json {
                println!("{}", crate::integrations::mcp_options::json_result(data));
            } else {
                println!(
                    "{}",
                    if data.get("changes").is_some() {
                        summary::human(&data)
                    } else {
                        human(&data)
                    }
                );
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            let cancelled = matches!(&error, Error::Other(inner) if inner.is::<Cancelled>());
            let code = if cancelled { "cancelled" } else { error.code() };
            if json {
                let context = match &error {
                    Error::Project(error) => json!(error),
                    _ => json!({"message":error.to_string()}),
                };
                println!(
                    "{}",
                    json!({"version":2,"ok":false,"error":{"code":code,"context":context}})
                );
            } else {
                eprintln!("hub: {error}");
            }
            std::process::ExitCode::from(match error {
                _ if cancelled => 130,
                Error::InvalidSelection(_) | Error::ConfirmationRequired(_) => 2,
                _ => 1,
            })
        }
    }
}

/// Route `hub setup` before any runtime or workspace discovery.
pub(crate) fn dispatch(cli: &Cli) -> Option<std::process::ExitCode> {
    let crate::interface::cli::Command::Setup(args) = &cli.command else {
        return None;
    };
    Some(render(setup(cli, args), cli.json))
}
