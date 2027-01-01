//! Machine-local publication state: current entry receipts and the journal of
//! accepted operations. Both live in the private state folder, never in
//! committed files; a clone without receipts owns nothing.

use super::super::{
    Error, Result,
    layout::{Layer, Root, Scope},
};
use super::checkout::Reason;
use crate::integrations::hosts::{self, Format};
use crate::integrations::mcp_project;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

const VERSION: u32 = 1;
/// Aggregate ownership and recovery records can exceed any one source file.
const STATE_LIMIT: u64 = 64 * 1024 * 1024;
/// Most unresolved operations per scope.
pub(crate) const MAX_UNRESOLVED: usize = 8;
/// Newest completed or discarded operations kept for inspection.
pub(crate) const KEEP_COMPLETED: usize = 128;

/// The boolean `private` field that receipts and journal effects written by
/// earlier Hub versions carry. It is accepted when read so their ownership and
/// accepted intent stay readable, never written, and equal to its absence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RetiredPrivate;

impl<'de> Deserialize<'de> for RetiredPrivate {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        bool::deserialize(deserializer)?;
        Ok(Self)
    }
}

/// The `tool_review` digest that receipts written by earlier Hub versions
/// carry. Publication does not depend on catalog evidence: Hub never sets the
/// field, and it takes no part in comparing receipts. An unchanged receipt
/// keeps the value it was read with, so a workspace approval recorded over
/// it keeps its digest.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct RetiredToolReview(Option<String>);

impl RetiredToolReview {
    fn is_absent(&self) -> bool {
        self.0.is_none()
    }
}

impl PartialEq for RetiredToolReview {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RetiredToolReview {}

/// Hub's ownership of one native entry.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    /// Required for native skill files; absent for MCP entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bundle_root: Option<String>,
    pub(crate) destination: String,
    pub(crate) format: Format,
    /// The object path holding the entry, or the list's key.
    pub(crate) key: Vec<String>,
    pub(crate) alias: String,
    /// A list item Hub inserted, rather than an object entry.
    #[serde(default)]
    pub(crate) list: bool,
    #[serde(default, rename = "private", skip_serializing)]
    pub(crate) retired_private: RetiredPrivate,
    pub(crate) server: String,
    pub(crate) surfaces: Vec<String>,
    /// The exact value Hub wrote or adopted.
    pub(crate) value: Value,
    pub(crate) identity: String,
    pub(crate) catalog: String,
    #[serde(
        default,
        rename = "tool_review",
        skip_serializing_if = "RetiredToolReview::is_absent"
    )]
    pub(crate) retired_tool_review: RetiredToolReview,
    /// Approved generation for a route forwarded through Hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) managed_grant: Option<super::super::managed_catalog::Grant>,
    pub(crate) operation: String,
    /// A reviewed Claude Code connection approval that an identical item
    /// already satisfied. It authorizes the approval in new managed
    /// checkouts, but the item stays its author's: Hub never rewrites or
    /// withdraws it here. Receipts written before this field read as owned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) preexisting: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipts {
    pub(crate) schema_version: u32,
    pub(crate) next_sequence: u64,
    /// The agents this checkout is set up for, chosen by the last `hub setup`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) agents: Vec<String>,
    /// The digest of the project setup the operator approved for future
    /// checkouts; see [`Receipts::workspace_digest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace_approval: Option<String>,
    /// Legacy folder-trust approval retained when reading older receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) claude_workspace_trust: Option<String>,
    /// Keyed by the physical entry ID.
    pub(crate) entries: BTreeMap<String, Receipt>,
}

impl Receipt {
    /// The entry as a review approves it. Journal IDs and revisions of the
    /// host adapter catalog are bookkeeping, as are a managed grant's
    /// generation and the locator of the receipts holding it, which each
    /// folder derives for itself. So is whether an identical item preceded
    /// Hub: a checkout owns the approval its project found already present.
    /// The flag is false when a managed grant's entry cannot carry another
    /// folder's generation; it keeps both.
    fn reviewed(&self) -> (Self, bool) {
        let mut entry = self.clone();
        entry.operation.clear();
        entry.catalog.clear();
        entry.preexisting = false;
        let portable =
            entry.managed_grant.is_none() || super::managed::detach(&mut entry).is_some();
        (entry, portable)
    }

    /// Whether both receipts are portable and record the same reviewed content.
    pub(super) fn same_reviewed(&self, other: &Self) -> bool {
        let (this, this_portable) = self.reviewed();
        let (other, other_portable) = other.reviewed();
        this_portable && other_portable && this == other
    }

    /// A Claude hook's list key includes its entire rendered group. Changing
    /// only the server connection doesn't change that command. Keep the
    /// identity binding for registrations, tool permissions and all grants.
    #[cfg(target_os = "macos")]
    pub(super) fn matches_claude_launch(&self, other: &Self) -> bool {
        if self.list
            && self.key.first().is_some_and(|key| key == "hooks")
            && self.managed_grant.is_none()
            && other.managed_grant.is_none()
        {
            let (mut hook, _) = self.reviewed();
            hook.identity.clone_from(&other.identity);
            return hook == other.reviewed().0;
        }
        self.same_reviewed(other)
    }

    /// Whether this records Claude Code's `attribution` setting rather than
    /// an MCP connection, approval, hook or skill.
    pub(crate) fn is_attribution(&self) -> bool {
        self.server == super::projection::ATTRIBUTION
    }
}

impl Receipts {
    /// The entries Hub owns: all but preexisting approvals, whose items
    /// stay their authors'.
    pub(crate) fn owned(&self) -> impl Iterator<Item = &Receipt> {
        self.entries.values().filter(|receipt| !receipt.preexisting)
    }

    /// The digest a project-root review records to approve future managed
    /// checkouts: the agent choice and each entry's reviewed content.
    /// Preexisting approvals follow from a reviewed registration and the
    /// user's own item, so recording one leaves the approval in force.
    pub(super) fn workspace_digest(&self) -> Result<String> {
        let entries: BTreeMap<&String, Receipt> = self
            .entries
            .iter()
            .filter(|(_, receipt)| !receipt.preexisting)
            .map(|(key, receipt)| (key, receipt.reviewed().0))
            .collect();
        digest(&(&self.agents, &entries))
    }

    /// Through Hub 0.68.0 the approval was the digest of the complete
    /// receipts; it stays valid while they are unchanged, and the next
    /// publication records the current form of the content it approved
    /// (`prepare` in publication.rs).
    fn legacy_workspace_digest(&self) -> Result<String> {
        digest(&(&self.agents, &self.entries))
    }

    pub(super) fn approves_workspaces(&self) -> Result<bool> {
        Ok(self.approved_workspace_digest()?.is_some())
    }

    /// Returns the digest of the reviewed content if the stored approval is valid.
    pub(super) fn approved_workspace_digest(&self) -> Result<Option<String>> {
        let Some(approved) = &self.workspace_approval else {
            return Ok(None);
        };
        let digest = self.workspace_digest()?;
        Ok((*approved == digest || *approved == self.legacy_workspace_digest()?).then_some(digest))
    }

    /// Whether these approved receipts record `entry`, the receipt a new
    /// managed checkout would write under `id`, as a Hub-owned entry with the
    /// same reviewed content. A checkout takes ownership of a native value
    /// that already matches only then: never of a preexisting approval, whose
    /// item stays its author's, nor of anything the project didn't review.
    pub(super) fn approves_owned(&self, id: &str, entry: &Receipt) -> bool {
        self.entries.get(id).is_some_and(|approved| {
            !approved.preexisting && !entry.preexisting && approved.same_reviewed(entry)
        })
    }

    /// The publisher must derive the same reviewed entries in the destination.
    pub(super) fn matches_checkout(&self, checkout: &Self) -> bool {
        self.matches_checkout_except(checkout, |_| false)
    }

    /// Native trace callbacks ship with Hub itself. A project that already
    /// approved the unchanged Hub registration also carries its built-in
    /// additions into a new checkout after an executable upgrade. Keep this
    /// separate from general hook/connection review: arbitrary hooks, changed
    /// registrations and edits to previously reviewed callbacks still refuse.
    pub(super) fn inherit_builtin_trace_hooks(&mut self, checkout: &Self) {
        for (id, entry) in &checkout.entries {
            if self.entries.contains_key(id) || !super::projection::is_builtin_trace_hook(entry) {
                continue;
            }
            let Some(file) = hosts::get(&entry.surfaces[0])
                .and_then(|host| host.file(hosts::Scope::Project).ok())
            else {
                continue;
            };
            let approved_registration = self.entries.iter().any(|(registration_id, approved)| {
                approved.server == "hub"
                    && approved.destination == file.path
                    && approved.format == file.format
                    && approved.key == [file.key]
                    && approved.alias == "hub"
                    && !approved.list
                    && !approved.preexisting
                    && approved.identity == entry.identity
                    && approved.surfaces.contains(&entry.surfaces[0])
                    && checkout
                        .entries
                        .get(registration_id)
                        .is_some_and(|published| approved.same_reviewed(published))
            });
            if approved_registration {
                self.entries.insert(id.clone(), entry.clone());
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn matches_checkout_without_claude_mcp_approvals(&self, checkout: &Self) -> bool {
        // A manually approved Claude connection in main can be Hub-owned in a
        // checkout. Native approval names do not bind the underlying declaration.
        self.matches_checkout_except(
            checkout,
            super::claude_approvals::is_project_connection_approval,
        )
    }

    fn matches_checkout_except(
        &self,
        checkout: &Self,
        excluded: impl Fn(&Receipt) -> bool,
    ) -> bool {
        if self.agents != checkout.agents {
            return false;
        }
        // Attribution grants nothing: a checkout writes what the project's
        // committed configuration says, whatever the project's own copy holds.
        let included =
            |(_, receipt): &(&String, &Receipt)| !receipt.is_attribution() && !excluded(receipt);
        let mut published = checkout.entries.iter().filter(included);
        for (key, approved) in self.entries.iter().filter(included) {
            let Some((published_key, entry)) = published.next() else {
                return false;
            };
            if key != published_key || !approved.same_reviewed(entry) {
                return false;
            }
        }
        published.next().is_none()
    }

    /// The first difference that makes [`Receipts::matches_checkout`] refuse
    /// `checkout`, for display only: it decides nothing. A tool permission
    /// whose mode changed pairs the approved rule with the proposed one.
    pub(super) fn checkout_difference(&self, checkout: &Self) -> Reason {
        fn included(receipts: &Receipts) -> impl Iterator<Item = (&String, &Receipt)> {
            receipts
                .entries
                .iter()
                .filter(|(_, receipt)| !receipt.is_attribution())
        }
        if self.agents != checkout.agents {
            return Reason::AgentsDiffer {
                approved: self.agents.clone(),
                proposed: checkout.agents.clone(),
            };
        }
        for (id, approved) in included(self) {
            let proposed = checkout.entries.get(id);
            if proposed.is_none_or(|proposed| !approved.same_reviewed(proposed)) {
                let proposed = proposed.or_else(|| counterpart(checkout, approved));
                return entry_difference(Some(approved), proposed);
            }
        }
        for (id, proposed) in included(checkout) {
            if !self.entries.contains_key(id) {
                return entry_difference(counterpart(self, proposed), Some(proposed));
            }
        }
        Reason::ConfigurationDiffers
    }
}

/// The tool permission rule in `receipts` for the same tool as `receipt`,
/// under another mode.
fn counterpart<'a>(receipts: &'a Receipts, receipt: &Receipt) -> Option<&'a Receipt> {
    permission_mode(receipt)?;
    receipts.entries.values().find(|other| {
        other.destination == receipt.destination
            && other.server == receipt.server
            && other.alias == receipt.alias
            && permission_mode(other).is_some()
    })
}

/// The mode of a Claude Code permission rule receipt, such as `ask`.
fn permission_mode(receipt: &Receipt) -> Option<&str> {
    match receipt.key.as_slice() {
        [permissions, mode]
            if receipt.list
                && permissions == "permissions"
                && matches!(mode.as_str(), "allow" | "ask" | "deny") =>
        {
            Some(mode)
        }
        _ => None,
    }
}

fn decision_label(decision: canonic_agent_kit::permissions::Decision) -> &'static str {
    use canonic_agent_kit::permissions::Decision;
    match decision {
        Decision::Ask => "ask",
        Decision::Allow => "allow",
        Decision::Deny => "deny",
    }
}

/// Whether a tool name may be repeated in a reason: MCP's tool name
/// characters only. Hub accepts other names in configuration, and a reason is
/// stored and shown, so a name that could carry an address or key is left out.
fn displayable_tool(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// An entry difference naming the integration, its agents, the file and,
/// for a tool permission, both modes. It never carries the entry's value.
fn entry_difference(approved: Option<&Receipt>, proposed: Option<&Receipt>) -> Reason {
    let receipt = approved.or(proposed).expect("an entry on one side");
    let (tool, approved_mode, proposed_mode) = if permission_mode(receipt).is_some() {
        (
            Some(receipt.alias.as_str()),
            approved.and_then(permission_mode),
            proposed.and_then(permission_mode),
        )
    } else {
        canonic_agent_kit::permissions::codex_decision_change(
            approved.map(|receipt| &receipt.value),
            proposed.map(|receipt| &receipt.value),
        )
        .map_or_default(|change| {
            (
                change.tool,
                change.before.map(decision_label),
                change.after.map(decision_label),
            )
        })
    };
    Reason::EntryDiffers {
        integration: receipt.server.clone(),
        agents: receipt.surfaces.clone(),
        path: receipt.destination.clone(),
        tool: tool
            .filter(|tool| displayable_tool(tool))
            .map(str::to_owned),
        approved_mode: approved_mode.map(str::to_owned),
        proposed_mode: proposed_mode.map(str::to_owned),
    }
}

fn digest(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|error| other(error.into()))?;
    Ok(crate::interface::hash::digest(&bytes))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationState {
    /// Intent recorded; no effect has started.
    Accepted,
    /// Effects started and did not all finish.
    RecoveryRequired,
    Complete,
    /// Discarded after a reviewed confirmation because an affected entry
    /// changed; native files keep their current values.
    Discarded,
}

impl OperationState {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Discarded)
    }
}

/// One entry change of an accepted operation.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "journal effect flags serialize directly to the private operation format"
)]
pub(crate) struct Effect {
    #[serde(default)]
    pub(crate) owner_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) plugin_hook: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bundle_root: Option<String>,
    pub(crate) destination: String,
    pub(crate) key: Vec<String>,
    pub(crate) alias: String,
    #[serde(default)]
    pub(crate) list: bool,
    pub(crate) format: Format,
    #[serde(default, rename = "private", skip_serializing)]
    pub(crate) retired_private: RetiredPrivate,
    /// The observed value when the operation was reviewed.
    pub(crate) before: Option<Value>,
    /// The value to write; `None` removes the entry.
    pub(crate) desired: Option<Value>,
    pub(crate) done: bool,
}

/// An accepted publication, journaled before its first effect.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) schema_version: u32,
    pub(crate) id: String,
    pub(crate) sequence: u64,
    pub(crate) state: OperationState,
    pub(crate) catalog: String,
    pub(crate) sources: String,
    pub(crate) effects: Vec<Effect>,
    /// Older readers must refuse journals that require Copilot hook handling.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) copilot_hooks: bool,
    /// The reviewed definition edit that must precede native publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_edit: Option<SourceEdit>,
    /// The receipts this operation establishes once every effect is done.
    #[serde(default, skip_serializing_if = "empty_receipts")]
    pub(crate) receipts: Receipts,
    /// Bare addresses to retire after native writes verify and before the
    /// operation's receipts take effect.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) retirements: BTreeSet<super::super::managed_catalog::LegacyAddress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceEdit {
    pub(super) relative: PathBuf,
    pub(super) before: String,
    pub(super) after: String,
}

impl SourceEdit {
    pub(super) fn path(&self, root: &Root) -> Result<PathBuf> {
        let parent = self.relative.parent();
        if parent != Some(root.mcp(Layer::Shared).as_path())
            && !(root.has_local_layer() && parent == Some(root.mcp(Layer::Local).as_path()))
        {
            return Err(Error::RecoveryRequired(
                "Invalid publication source path".into(),
            ));
        }
        if !matches!(
            self.relative.extension().and_then(std::ffi::OsStr::to_str),
            Some("yml" | "yaml")
        ) {
            return Err(Error::RecoveryRequired(
                "Invalid publication definition filename".into(),
            ));
        }
        mcp_project::checked(&root.path, &self.relative).map_err(other)
    }

    pub(super) fn read(&self, root: &Root) -> Result<Option<String>> {
        super::files::read(&self.path(root)?, false)
    }

    pub(super) fn apply(&self, root: &Root) -> Result<()> {
        let path = self.path(root)?;
        if super::files::read(&path, false)?.as_deref() == Some(self.after.as_str()) {
            return Ok(());
        }
        let private = root.scope == Scope::User || self.relative.starts_with(root.local());
        super::storage::write(&path, &self.after, private, Some(&self.before))
            .map_err(|error| super::codec(&error, &path.to_string_lossy()))
    }

    pub(super) fn verify(&self, root: &Root) -> Result<()> {
        if self.read(root)?.as_deref() != Some(self.after.as_str()) {
            return Err(Error::Stale(format!(
                "{} changed during publication",
                self.relative.display()
            )));
        }
        Ok(())
    }
}

fn empty_receipts(receipts: &Receipts) -> bool {
    receipts == &Receipts::default()
}

impl Operation {
    pub(crate) fn destinations(&self) -> impl Iterator<Item = &str> {
        self.effects
            .iter()
            .map(|effect| effect.destination.as_str())
    }
}

fn receipts_path(root: &Root) -> PathBuf {
    root.state().join("receipts.json")
}

fn operations_dir(root: &Root) -> PathBuf {
    root.state().join("operations")
}

fn operation_path(root: &Root, id: &str) -> PathBuf {
    operations_dir(root).join(format!("{id}.json"))
}

fn completed_dir(root: &Root) -> PathBuf {
    operations_dir(root).join("completed")
}

fn completed_path(root: &Root, operation: &Operation) -> PathBuf {
    completed_dir(root).join(format!("{:020}-{}.json", operation.sequence, operation.id))
}

fn other(error: anyhow::Error) -> Error {
    Error::Other(error)
}

/// Whether state under `root` can hold names written by an earlier Hub on
/// Windows, which separated the folders of some project files with `\`.
/// [`Root::destination`] now uses `/`, so reading renames them: otherwise one
/// file would have an owned name and a desired name.
fn renames(root: &Root) -> bool {
    cfg!(windows) && root.scope == Scope::Project
}

/// Respell a project-relative name with `/`; an absolute one keeps its form.
fn portable(name: &mut String) {
    if !std::path::Path::new(name.as_str()).is_absolute() {
        *name = name.replace('\\', "/");
    }
}

/// Respell every entry's names, and the entry IDs that start with one. A
/// valid workspace approval covers the names too, so it follows them.
fn rename_receipts(receipts: &mut Receipts) -> Result<()> {
    let approved = receipts.approves_workspaces()?;
    for (id, mut receipt) in std::mem::take(&mut receipts.entries) {
        let rest = id.strip_prefix(&receipt.destination).map(str::to_owned);
        portable(&mut receipt.destination);
        if let Some(name) = &mut receipt.bundle_root {
            portable(name);
        }
        let id = rest.map_or(id, |rest| format!("{}{rest}", receipt.destination));
        let destination = receipt.destination.clone();
        if receipts.entries.insert(id, receipt).is_some() {
            return Err(Error::RecoveryRequired(format!(
                "Publication receipts record an entry of {destination} twice; restore or remove them, then review again"
            )));
        }
    }
    if approved {
        receipts.workspace_approval = Some(receipts.workspace_digest()?);
    }
    Ok(())
}

/// Respell the names in a journal's effects and in the receipts it establishes.
fn rename_operation(operation: &mut Operation) -> Result<()> {
    rename_receipts(&mut operation.receipts)?;
    for effect in &mut operation.effects {
        portable(&mut effect.destination);
        if let Some(name) = &mut effect.bundle_root {
            portable(name);
        }
    }
    Ok(())
}

/// The current receipts and their exact bytes, for revalidation.
pub(crate) fn receipts(root: &Root) -> Result<(Option<Vec<u8>>, Receipts)> {
    let bytes =
        mcp_project::read_bounded(&root.path, &receipts_path(root), STATE_LIMIT).map_err(other)?;
    let receipts = match &bytes {
        None => Receipts {
            schema_version: VERSION,
            ..Receipts::default()
        },
        Some(bytes) => {
            let mut receipts: Receipts = serde_json::from_slice(bytes).map_err(|_| {
                Error::RecoveryRequired(format!(
                    "Publication receipts at {} are unreadable; restore or remove them, then review again",
                    receipts_path(root).display()
                ))
            })?;
            if receipts.schema_version != VERSION {
                return Err(Error::RecoveryRequired(
                    "Unsupported publication receipt version".into(),
                ));
            }
            validate_receipts(&receipts)?;
            if renames(root) {
                rename_receipts(&mut receipts)?;
            }
            receipts
        }
    };
    Ok((bytes, receipts))
}

pub(crate) fn save_receipts(root: &Root, receipts: &Receipts) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(receipts).map_err(|e| other(e.into()))?;
    write(root, &receipts_path(root), &bytes)
}

/// Refuse a candidate before confirmation, using the exact durable encoding.
pub(super) fn admit(operation: &Operation) -> Result<()> {
    for bytes in [
        serde_json::to_vec_pretty(operation),
        serde_json::to_vec_pretty(&operation.receipts),
    ] {
        if bytes.map_err(|error| other(error.into()))?.len() as u64 > STATE_LIMIT {
            return Err(Error::invalid(
                "publication",
                "capacity",
                "recovery state exceeds 64 MiB; reduce the publication selection",
            ));
        }
    }
    Ok(())
}

fn write(root: &Root, path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(Error::RecoveryRequired(
            "Publication state exceeds 64 MiB; reduce the publication selection before retrying"
                .into(),
        ));
    }
    prepare(root)?;
    mcp_project::publish_bounded(&root.path, path, bytes, true, STATE_LIMIT).map_err(other)
}

pub(in crate::integrations::agent_config) fn prepare(root: &Root) -> Result<()> {
    if root.has_local_layer() {
        mcp_project::prepare_local(&root.path).map_err(other)?;
    }
    Ok(())
}

pub(crate) fn save(root: &Root, operation: &Operation) -> Result<()> {
    let mut compact;
    let record = if operation.state.terminal() {
        compact = operation.clone();
        compact.receipts = Receipts::default();
        compact.source_edit = None;
        compact.retirements.clear();
        &compact
    } else {
        operation
    };
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| other(e.into()))?;
    // First replace the active journal with the terminal record. A crash before
    // archival leaves a recognizable terminal record, never stale active intent.
    let active = operation_path(root, &operation.id);
    write(root, &active, &bytes)?;
    if operation.state.terminal() {
        write(root, &completed_path(root, operation), &bytes)?;
        std::fs::remove_file(mcp_project::checked(&root.path, &active).map_err(other)?)?;
    }
    Ok(())
}

pub(crate) fn load(root: &Root, id: &str) -> Result<Operation> {
    if !valid_id(id) {
        return Err(Error::RecordUnavailable(format!(
            "No configuration operation {id}"
        )));
    }
    let bytes = if let Some(bytes) =
        mcp_project::read_bounded(&root.path, &operation_path(root, id), STATE_LIMIT)
            .map_err(other)?
    {
        bytes
    } else {
        let filename = format!("{id}.json");
        let path = completed(root)?
            .into_iter()
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.split_once('-')
                            .is_some_and(|(_, tail)| tail == filename)
                    })
            })
            .ok_or_else(|| Error::RecordUnavailable(format!("No configuration operation {id}")))?;
        mcp_project::read_bounded(&root.path, &path, STATE_LIMIT)
            .map_err(other)?
            .ok_or_else(|| Error::RecordUnavailable(format!("No configuration operation {id}")))?
    };
    let mut operation: Operation = serde_json::from_slice(&bytes).map_err(|_| {
        Error::RecoveryRequired(format!("Configuration operation {id} is unreadable"))
    })?;
    validate_receipts(&operation.receipts)?;
    for effect in &operation.effects {
        if effect.plugin_hook && !effect.key.is_empty() {
            return Err(Error::RecoveryRequired(
                "Invalid plugin hook effect key".into(),
            ));
        }
        if !effect.key.is_empty() {
            continue;
        }
        validate_whole_file_boundary(!effect.plugin_hook, effect.bundle_root.as_deref())?;
        if let Some(value) = &effect.before {
            super::files::validate_identity(value)?;
        }
        if let Some(value) = &effect.desired {
            super::files::validate(value)?;
        }
    }
    if renames(root) {
        rename_operation(&mut operation)?;
    }
    Ok(operation)
}

fn validate_whole_file_boundary(is_skill: bool, boundary: Option<&str>) -> Result<()> {
    if is_skill {
        if boundary.is_none_or(str::is_empty) {
            return Err(Error::RecoveryRequired(
                "Missing native skill bundle boundary".into(),
            ));
        }
    } else if boundary.is_some() {
        return Err(Error::RecoveryRequired(
            "Unexpected bundle boundary on non-skill file".into(),
        ));
    }
    Ok(())
}

fn validate_receipts(receipts: &Receipts) -> Result<()> {
    for receipt in receipts
        .entries
        .values()
        .filter(|receipt| receipt.key.is_empty())
    {
        validate_whole_file_boundary(
            receipt.server.starts_with("skill:"),
            receipt.bundle_root.as_deref(),
        )?;
        super::files::validate_identity(&receipt.value)?;
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// History remains ordered even if the independent ownership ledger was lost,
/// or a discarded operation did not advance that ledger.
pub(crate) fn next_sequence(root: &Root, ledger: u64) -> Result<u64> {
    let archived = completed(root)?
        .into_iter()
        .filter_map(|path| {
            path.file_name()?
                .to_str()?
                .split_once('-')?
                .0
                .parse::<u64>()
                .ok()
        })
        .max();
    let active = operations(root)?
        .into_iter()
        .map(|operation| operation.sequence)
        .max();
    match archived.into_iter().chain(active).max() {
        Some(last) => last.checked_add(1).map(|next| next.max(ledger)).ok_or_else(||
            Error::RecoveryRequired("Publication history sequence is exhausted; preserve the state folder and inspect its history".into())),
        None => Ok(ledger),
    }
}

/// Active journals, oldest first. Legacy terminal journals are recognized here
/// until the next retirement archives them. Archived history is never parsed.
pub(crate) fn operations(root: &Root) -> Result<Vec<Operation>> {
    let dir = mcp_project::checked(&root.path, &operations_dir(root)).map_err(other)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut operations = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        operations.push(load(root, id)?);
        if operations.len() > KEEP_COMPLETED + MAX_UNRESOLVED + 1 {
            return Err(Error::RecoveryRequired(
                "Too many retained configuration operations; inspect the state folder".into(),
            ));
        }
    }
    operations.sort_by_key(|operation| operation.sequence);
    Ok(operations)
}

/// Archive legacy terminal journals, then retire by ordered file name alone.
pub(crate) fn retire(root: &Root) -> Result<()> {
    for operation in operations(root)? {
        if operation.state.terminal() {
            save(root, &operation)?;
        }
    }
    let completed = completed(root)?;
    let excess = completed.len().saturating_sub(KEEP_COMPLETED);
    for path in &completed[..excess] {
        let path = mcp_project::checked(&root.path, path).map_err(other)?;
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Names carry the sequence and operation identity; history contents are not
/// consulted to check admission, find an operation, or enforce retention.
fn completed(root: &Root) -> Result<Vec<PathBuf>> {
    let dir = mcp_project::checked(&root.path, &completed_dir(root)).map_err(other)?;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((sequence, id)) = name.split_once('-') else {
            continue;
        };
        if sequence.len() == 20
            && sequence.bytes().all(|b| b.is_ascii_digit())
            && id.strip_suffix(".json").is_some_and(valid_id)
        {
            paths.push(completed_dir(root).join(name));
        }
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::Receipts;

    fn receipts(operation: &str, command: &str) -> Receipts {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "next_sequence": 1,
            "agents": ["codex"],
            "entries": {"entry": {
                "destination": ".codex/config.toml",
                "format": "toml",
                "key": ["mcp_servers", "acme"],
                "alias": "acme",
                "server": "acme",
                "surfaces": ["codex"],
                "value": {"command": command},
                "identity": "",
                "catalog": "1",
                "operation": operation,
            }},
        }))
        .unwrap()
    }

    /// Receipts an earlier Hub on Windows wrote, naming a skill file, its
    /// bundle and the entry ID with `\`.
    fn backslashed() -> Receipts {
        let mut earlier = receipts("a", "acme");
        let mut receipt = earlier.entries.remove("entry").unwrap();
        receipt.destination = r".codex\hooks.json".into();
        receipt.bundle_root = Some(r".codex\skills".into());
        receipt.key = vec![r"a\b".into()];
        earlier
            .entries
            .insert(r".codex\hooks.json|a\b|acme".into(), receipt);
        earlier
    }

    /// A key holding a backslash is content and keeps it.
    #[test]
    fn receipts_named_with_backslashes_are_respelled() {
        let mut earlier = backslashed();
        super::rename_receipts(&mut earlier).unwrap();
        let (id, receipt) = earlier.entries.first_key_value().unwrap();
        assert_eq!(id, r".codex/hooks.json|a\b|acme");
        assert_eq!(receipt.destination, ".codex/hooks.json");
        assert_eq!(receipt.bundle_root.as_deref(), Some(".codex/skills"));
        assert_eq!(receipt.key, [r"a\b"]);
        assert_eq!(earlier.workspace_approval, None);
    }

    #[test]
    fn respelling_keeps_a_valid_workspace_approval_and_no_other() {
        let approvals = [
            (backslashed().workspace_digest().unwrap(), true),
            (backslashed().legacy_workspace_digest().unwrap(), true),
            ("0".repeat(64), false),
        ];
        for (approval, valid) in approvals {
            let mut earlier = backslashed();
            earlier.workspace_approval = Some(approval);
            super::rename_receipts(&mut earlier).unwrap();
            assert_eq!(earlier.approves_workspaces().unwrap(), valid);
        }
    }

    #[test]
    fn respelling_refuses_two_receipts_for_one_entry() {
        let mut both = backslashed();
        super::rename_receipts(&mut both).unwrap();
        both.entries.extend(backslashed().entries);
        let error = super::rename_receipts(&mut both).unwrap_err();
        assert!(
            matches!(error, super::Error::RecoveryRequired(_)),
            "{error}"
        );
    }

    /// An interrupted publication finishes under the new names, and a file
    /// outside the project keeps its own.
    #[test]
    fn journals_named_with_backslashes_are_respelled() {
        let outside = if cfg!(windows) {
            r"C:\Users\acme\settings.json"
        } else {
            r"/home/acme\settings.json"
        };
        let effect = |destination: &str| {
            serde_json::json!({
                "bundle_root": r".codex\skills",
                "destination": destination,
                "key": [],
                "alias": "acme",
                "format": "json",
                "before": null,
                "desired": null,
                "done": false,
            })
        };
        let mut operation: super::Operation = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "id": "a",
            "sequence": 1,
            "state": "accepted",
            "catalog": "1",
            "sources": "",
            "effects": [effect(r".codex\skills\acme\SKILL.md"), effect(outside)],
            "receipts": backslashed(),
        }))
        .unwrap();
        super::rename_operation(&mut operation).unwrap();
        assert_eq!(
            operation.destinations().collect::<Vec<_>>(),
            [".codex/skills/acme/SKILL.md", outside]
        );
        assert_eq!(
            operation.effects[0].bundle_root.as_deref(),
            Some(".codex/skills")
        );
        assert!(
            operation
                .receipts
                .entries
                .contains_key(r".codex/hooks.json|a\b|acme")
        );
    }

    /// An approval Hub 0.68 recorded over the complete receipts stays valid
    /// while they are unchanged; the current form survives new bookkeeping
    /// and neither survives a reviewed change.
    #[test]
    fn approvals_bind_reviewed_content_and_accept_the_legacy_form() {
        let mut legacy = receipts("a", "acme");
        legacy.workspace_approval = Some(legacy.legacy_workspace_digest().unwrap());
        assert!(legacy.approves_workspaces().unwrap());

        let mut rewritten = receipts("b", "acme");
        rewritten
            .workspace_approval
            .clone_from(&legacy.workspace_approval);
        assert!(!rewritten.approves_workspaces().unwrap());

        rewritten.workspace_approval = Some(legacy.workspace_digest().unwrap());
        assert!(rewritten.approves_workspaces().unwrap());

        let mut changed = receipts("b", "other");
        changed
            .workspace_approval
            .clone_from(&rewritten.workspace_approval);
        assert!(!changed.approves_workspaces().unwrap());
    }

    /// A receipt written before `tool_review` was retired keeps the approval
    /// digests that version recorded over it. The expected digests hash fixed
    /// bytes in that version's encoding, not this version's encoder output, so
    /// dropping the field on read or changing how it is written fails here.
    #[test]
    fn approvals_recorded_over_a_tool_review_receipt_stay_valid() {
        use crate::interface::hash::digest;
        let review = "a".repeat(64);
        let entry = |catalog: &str, operation: &str| {
            format!(
                r#"{{"destination":".codex/config.toml","format":"toml","key":["mcp_servers","acme"],"alias":"acme","list":false,"server":"acme","surfaces":["codex"],"value":{{"command":"acme"}},"identity":"","catalog":"{catalog}","tool_review":"{review}","operation":"{operation}"}}"#
            )
        };
        let historical = entry("1", "a");
        // The complete receipts, as approvals through Hub 0.68.0 hashed them,
        // and the reviewed content later versions hash.
        let legacy = digest(format!(r#"[["codex"],{{"entry":{historical}}}]"#).as_bytes());
        let reviewed = digest(format!(r#"[["codex"],{{"entry":{}}}]"#, entry("", "")).as_bytes());
        for approval in [legacy, reviewed] {
            let file = format!(
                r#"{{"schema_version":1,"next_sequence":1,"agents":["codex"],"workspace_approval":"{approval}","entries":{{"entry":{historical}}}}}"#
            );
            let receipts: Receipts = serde_json::from_str(&file).unwrap();
            assert!(receipts.approves_workspaces().unwrap(), "{approval}");
            assert_eq!(serde_json::to_string(&receipts).unwrap(), file);
        }
    }

    fn with_value(value: serde_json::Value) -> Receipts {
        let mut receipts = receipts("a", "acme");
        receipts.entries.get_mut("entry").unwrap().value = value;
        receipts
    }

    type Modes = (Option<String>, Option<String>, Option<String>);

    fn modes(reason: super::super::checkout::Reason) -> Modes {
        match reason {
            super::super::checkout::Reason::EntryDiffers {
                tool,
                approved_mode,
                proposed_mode,
                ..
            } => (tool, approved_mode, proposed_mode),
            other => panic!("{other:?}"),
        }
    }

    /// The difference names the first refused entry without its value: a
    /// Codex tool that follows the project's Ask default and that the checkout
    /// allows, an added or missing entry, and other agents.
    #[test]
    fn checkout_difference_names_tools_modes_and_agents_without_values() {
        use super::super::checkout::Reason;
        let project = with_value(serde_json::json!({"url":"https://mcp.example.com/mcp",
            "default_tools_approval_mode":"prompt","tools":{"list":{"approval_mode":"approve"}}}));
        let checkout = with_value(serde_json::json!({"url":"https://mcp.example.com/mcp",
            "default_tools_approval_mode":"prompt","tools":{"list":{"approval_mode":"approve"},
            "describe":{"approval_mode":"approve"}}}));
        assert!(!project.matches_checkout(&checkout));
        let reason = project.checkout_difference(&checkout);
        assert_eq!(
            reason,
            Reason::EntryDiffers {
                integration: "acme".into(),
                agents: vec!["codex".into()],
                path: ".codex/config.toml".into(),
                tool: Some("describe".into()),
                approved_mode: Some("ask".into()),
                proposed_mode: Some("allow".into()),
            }
        );
        assert!(
            !serde_json::to_string(&reason)
                .unwrap()
                .contains("example.com")
        );

        // A changed value with no permission difference names no modes.
        let reason = receipts("a", "acme").checkout_difference(&receipts("a", "other"));
        assert!(
            matches!(
                &reason,
                Reason::EntryDiffers {
                    tool: None,
                    approved_mode: None,
                    proposed_mode: None,
                    ..
                }
            ),
            "{reason:?}"
        );
        // An entry the project didn't approve.
        let mut empty = receipts("a", "acme");
        empty.entries.clear();
        assert!(matches!(
            empty.checkout_difference(&receipts("a", "acme")),
            Reason::EntryDiffers { .. }
        ));
        let mut other_agents = receipts("a", "acme");
        other_agents.agents.push("claude".into());
        assert_eq!(
            receipts("a", "acme").checkout_difference(&other_agents),
            Reason::AgentsDiffer {
                approved: vec!["codex".into()],
                proposed: vec!["codex".into(), "claude".into()],
            }
        );
    }

    /// A Codex tool's mode follows `disabled_tools` and `enabled_tools`, and a
    /// reason repeats only known modes and plain tool names.
    #[test]
    fn checkout_difference_reads_codex_tool_lists_and_omits_unsafe_text() {
        let some = |text: &str| Some(text.to_owned());
        // Codex keeps denied tools in `disabled_tools`, outside `tools`.
        let allow = with_value(serde_json::json!({"default_tools_approval_mode":"prompt",
            "tools":{"delete":{"approval_mode":"approve"}}}));
        let deny = with_value(serde_json::json!({"default_tools_approval_mode":"prompt",
            "disabled_tools":["delete"]}));
        assert_eq!(
            modes(allow.checkout_difference(&deny)),
            (some("delete"), some("allow"), some("deny"))
        );
        assert_eq!(
            modes(deny.checkout_difference(&allow)),
            (some("delete"), some("deny"), some("allow"))
        );
        // A tool left out of an `enabled_tools` list may be denied or only
        // hidden, so its mode is not named; an unknown mode is not echoed.
        let hidden = with_value(serde_json::json!({"default_tools_approval_mode":"prompt",
            "enabled_tools":["list"],"tools":{"list":{"approval_mode":"approve"}}}));
        let shown = with_value(serde_json::json!({"default_tools_approval_mode":"prompt",
            "enabled_tools":["list","delete"],"tools":{"list":{"approval_mode":"approve"}}}));
        assert_eq!(
            modes(hidden.checkout_difference(&shown)),
            (some("delete"), None, some("ask"))
        );
        let odd = with_value(serde_json::json!({"default_tools_approval_mode":"sample-token"}));
        let ask = with_value(serde_json::json!({"default_tools_approval_mode":"prompt"}));
        assert_eq!(
            modes(odd.checkout_difference(&ask)),
            (None, None, some("ask"))
        );
        // A tool name outside MCP's name characters is not repeated.
        let url = "https://mcp.example.com/tool?key=sample";
        let named = |mode: &str| {
            with_value(serde_json::json!({"default_tools_approval_mode":"prompt",
                "tools":{url:{"approval_mode":mode}}}))
        };
        let reason = named("prompt").checkout_difference(&named("approve"));
        assert!(!format!("{reason:?}").contains("example.com"), "{reason:?}");
        assert_eq!(modes(reason), (None, some("ask"), some("allow")));
    }

    /// Checkout comparison requires the same agents and reviewed entries; the
    /// Codex hook comparison also ignores a Claude connection approval on
    /// either side, and nothing else.
    #[test]
    fn checkout_comparison_ignores_only_claude_approvals_for_codex_hooks() {
        let with_entry = |mut receipts: Receipts, id: &str, entry: serde_json::Value| {
            receipts
                .entries
                .insert(id.to_owned(), serde_json::from_value(entry).unwrap());
            receipts
        };
        let entry = |destination: &str, key: &str, value: serde_json::Value, surface: &str| {
            serde_json::json!({
                "destination": destination,
                "format": "json",
                "key": [key],
                "alias": "acme",
                "list": true,
                "server": "acme",
                "surfaces": [surface],
                "value": value,
                "identity": "",
                "catalog": "1",
                "operation": "c",
            })
        };
        let approval = || {
            entry(
                ".claude/settings.local.json",
                "enabledMcpjsonServers",
                serde_json::json!(true),
                "claude",
            )
        };
        let unrelated = entry(".mcp.json", "servers", serde_json::json!(true), "claude");
        let main = receipts("a", "acme");

        assert!(main.matches_checkout(&receipts("b", "acme")));
        assert!(!main.matches_checkout(&receipts("b", "other")));
        let mut other_agents = receipts("b", "acme");
        other_agents.agents.push("claude".to_owned());
        assert!(!main.matches_checkout(&other_agents));

        let approved = with_entry(receipts("b", "acme"), "approval", approval());
        let extra = with_entry(receipts("b", "acme"), "extra", unrelated);
        assert!(!main.matches_checkout(&approved));
        assert!(!main.matches_checkout(&extra));
        #[cfg(target_os = "macos")]
        {
            assert!(main.matches_checkout_without_claude_mcp_approvals(&approved));
            assert!(approved.matches_checkout_without_claude_mcp_approvals(&main));
            assert!(!main.matches_checkout_without_claude_mcp_approvals(&extra));
            assert!(!extra.matches_checkout_without_claude_mcp_approvals(&main));
            assert!(!main.matches_checkout_without_claude_mcp_approvals(&receipts("b", "other")));
            assert!(!main.matches_checkout_without_claude_mcp_approvals(&other_agents));

            for (field, value) in [
                ("surfaces", serde_json::json!(["codex"])),
                ("destination", serde_json::json!(".claude/settings.json")),
                ("key", serde_json::json!(["permissions", "allow"])),
            ] {
                let mut guarded_entry = approval();
                guarded_entry[field] = value;
                let changed = with_entry(receipts("b", "acme"), "approval", guarded_entry);
                assert!(
                    !main.matches_checkout_without_claude_mcp_approvals(&changed),
                    "{field}"
                );
                assert!(
                    !changed.matches_checkout_without_claude_mcp_approvals(&main),
                    "{field}"
                );
            }
        }
    }
}
