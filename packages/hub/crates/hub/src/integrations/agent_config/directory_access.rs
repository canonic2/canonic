//! Directory access between a project's managed workspaces. An agent in one
//! checkout of a Hub project gets its native directory-access setting for the
//! project root and the project's other verified checkouts, so it does not
//! ask before reading or writing them.
//!
//! One publisher owns the setting. When the checkout holds Shield
//! configuration, or its agent configuration selects Shield as permission
//! authority, Shield publishes the grants with its own policy, and Hub hands
//! over by withdrawing its own entries, never falling back while Shield is
//! unavailable, unready or disabled. Otherwise Hub publishes them, using
//! `canonic_agent_kit::access` and a receipt of the entries it added, so
//! user entries are never adopted or withdrawn.
//!
//! The grants name folders on this computer, so Hub writes them only into a
//! settings file Git ignores in the checkout. A file Git would commit gets no
//! new grants, keeps none of Hub's earlier ones and is reported as skipped
//! with the step that lets Hub write it.

use super::{
    layout::{self, Root, Scope},
    publication::{files, state},
};
use crate::integrations::{mcp_project, shield};
use canonic_agent_kit::access::{self, Roots};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// The receipt of the entries Hub added, in each checkout's local state.
const RECEIPT: &str = "directory-access.json";
/// The digest of the membership Hub last handed to Shield's setup in a
/// checkout where Shield publishes, so a launch runs that setup only when the
/// project's workspaces changed since.
const HANDOVER: &str = "directory-access-shield.json";
/// The kernel lock held across one checkout's reconciliation, so Hub
/// processes never interleave reading the receipt, editing settings and
/// recording ownership.
const LOCK: &str = ".hub/local/agent-config/directory-access.lock";
const VERSION: u32 = 1;
const RECEIPT_LIMIT: u64 = 1024 * 1024;

/// Reconciliations in one process run one at a time; the kernel lock alone
/// would refuse a second one from the same process instead of waiting.
static RECONCILE: Mutex<()> = Mutex::new(());
/// Coalesced background reconciliations started after workspace changes, joined
/// before a CLI process exits so a short command still finishes them.
#[cfg(unix)]
struct Background {
    queued: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    active: bool,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
static BACKGROUND: Mutex<Background> = Mutex::new(Background {
    queued: BTreeMap::new(),
    active: false,
    worker: None,
});

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    /// The roots Hub added, by agent ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, Roots>,
}

/// A receipt's format version alone, read before the receipt itself.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// The membership last handed to Shield, by digest.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handover {
    version: u32,
    members: String,
}

/// Who publishes directory access in a checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Publisher {
    Hub,
    /// Shield's setup publishes the grants; Hub withdrew its own.
    Shield,
}

/// One checkout's reconciliation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    pub(crate) publisher: Publisher,
    /// Agents whose setting changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) changed: Vec<String>,
    /// Agents whose running sessions keep the old setting until restarted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) restart: Vec<String>,
    /// Agents whose settings file Git would commit, so Hub grants nothing
    /// there, with the step that lets it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) skipped: BTreeMap<String, String>,
    /// Settings Hub could not reconcile, by agent, with the repair step.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) errors: BTreeMap<String, String>,
}

/// The grants a checkout should hold, by agent, and the agents skipped
/// because Git would commit their settings file.
#[derive(Default)]
struct Selection {
    grants: BTreeMap<String, Roots>,
    skipped: BTreeMap<String, String>,
}

/// Who publishes directory access for `checkout`.
pub(crate) fn publisher(checkout: &Path) -> Publisher {
    if shield::configured(checkout) || shield::authority(checkout) {
        Publisher::Shield
    } else {
        Publisher::Hub
    }
}

/// Reconciles directory access in `checkout` of the Hub project `project`
/// for the agents its last setup chose. Idempotent; a setting Hub cannot
/// read is reported and left as it is, with Hub's ownership kept.
pub(crate) fn reconcile(project: &Path, checkout: &Path) -> Report {
    let _serial = RECONCILE.lock().unwrap_or_else(PoisonError::into_inner);
    let publisher = publisher(checkout);
    let mut report = Report {
        publisher,
        changed: Vec::new(),
        restart: Vec::new(),
        skipped: BTreeMap::new(),
        errors: BTreeMap::new(),
    };
    let fail = |mut report: Report, error: String| {
        report.errors.insert("hub".into(), error);
        report
    };
    // Nothing to grant and nothing owned: leave the checkout untouched.
    // Otherwise ask Git, before the lock, which settings files it ignores.
    let ignored = match selection(project, checkout, publisher) {
        Ok(selected) if selected.is_empty() && !checkout.join(receipt_path()).exists() => {
            return report;
        }
        Ok(selected) if selected.is_empty() => BTreeSet::new(),
        Ok(_) => {
            let files: Vec<&str> = access::DESTINATIONS.iter().map(|d| d.file).collect();
            crate::execution::secrets::ignored_project_paths(checkout, &files)
        }
        Err(error) => return fail(report, error),
    };
    // Wait for any other Hub process reconciling this checkout, then read
    // membership under the lock, so the last run to finish always applies
    // the newest membership. The lock covers file work only.
    let _lease = match mcp_project::wait_lease(checkout, Path::new(LOCK)) {
        Ok(lease) => lease,
        Err(error) => return fail(report, error.to_string()),
    };
    let Selection {
        grants: selected,
        skipped,
    } = match selection(project, checkout, publisher) {
        Ok(selected) => uncommitted(&ignored, selected),
        Err(error) => return fail(report, error),
    };
    report.skipped = skipped;
    let previous = match read(checkout) {
        Ok(receipt) => receipt,
        Err(error) => return fail(report, error),
    };
    // Record the roots about to be added before adding them. A run cut off
    // after a settings write then still owns what it added, and the next run
    // withdraws or keeps it. Only roots absent from the settings are
    // claimed, so a user's own entry is never adopted.
    let intent = Receipt {
        version: VERSION,
        agents: intended(checkout, &previous.agents, &selected),
    };
    if intent != previous
        && let Err(error) = write(checkout, &intent)
    {
        return fail(report, error);
    }
    let mut owned = previous.agents.clone();
    let agents: BTreeSet<String> = previous
        .agents
        .keys()
        .chain(selected.keys())
        .cloned()
        .collect();
    for agent in agents {
        let empty = Roots::new();
        let before = previous.agents.get(&agent).unwrap_or(&empty);
        let wanted = selected.get(&agent).unwrap_or(&empty);
        match apply(checkout, &agent, before, wanted) {
            Ok((roots, changed)) => {
                if roots.is_empty() {
                    owned.remove(&agent);
                } else {
                    owned.insert(agent.clone(), roots);
                }
                if changed {
                    // Whether a running session rereads its setting is
                    // unverified for every agent, so each one that changed
                    // is reported for a restart.
                    report.restart.push(agent.clone());
                    report.changed.push(agent);
                }
            }
            Err(error) => {
                // The failed agent keeps every root claimed for it.
                if let Some(claimed) = intent.agents.get(&agent) {
                    owned.insert(agent.clone(), claimed.clone());
                }
                report.errors.insert(agent, error);
            }
        }
    }
    let receipt = Receipt {
        version: VERSION,
        agents: owned,
    };
    if receipt != intent
        && let Err(error) = write(checkout, &receipt)
    {
        report.errors.insert("hub".into(), error);
    }
    report
}

/// The members to grant, by agent: none where Shield publishes; otherwise
/// the project's members for each agent the checkout's last setup chose that
/// has a destination.
fn selection(
    project: &Path,
    checkout: &Path,
    publisher: Publisher,
) -> Result<BTreeMap<String, Roots>, String> {
    if publisher == Publisher::Shield {
        return Ok(BTreeMap::new());
    }
    let agents = chosen(checkout)?;
    let members: Roots = crate::workspaces::checkouts::members(project, checkout)
        .into_iter()
        .filter_map(|path| path.to_str().map(str::to_owned))
        .filter(|path| access::validate_root(path).is_ok())
        .take(access::MAX_ROOTS)
        .collect();
    if members.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(agents
        .into_iter()
        .filter(|agent| access::destination(agent).is_some())
        .map(|agent| (agent, members.clone()))
        .collect())
}

/// `selected`, less the agents whose settings file is not in `ignored`, the
/// files Git ignores, so Git would commit it. Those get no grants, so Hub
/// also withdraws the ones it added there earlier.
fn uncommitted(ignored: &BTreeSet<String>, selected: BTreeMap<String, Roots>) -> Selection {
    let mut selection = Selection::default();
    for (agent, roots) in selected {
        let Some(file) = access::destination(&agent).map(|destination| destination.file) else {
            continue;
        };
        if ignored.contains(file) {
            selection.grants.insert(agent, roots);
        } else {
            selection.skipped.insert(
                agent,
                format!(
                    "Git would commit {file}, and these entries name folders on this computer. Have Git ignore it in this checkout, for example in the exclude file `git rev-parse --git-path info/exclude` names, and stop tracking it if it is tracked, then run hub setup again"
                ),
            );
        }
    }
    selection
}

/// `previous` plus the `selected` roots absent from each agent's settings.
/// An agent whose settings cannot be read claims nothing new; its merge
/// reports the problem.
fn intended(
    checkout: &Path,
    previous: &BTreeMap<String, Roots>,
    selected: &BTreeMap<String, Roots>,
) -> BTreeMap<String, Roots> {
    let mut intent = previous.clone();
    for (agent, wanted) in selected {
        let Some(destination) = access::destination(agent) else {
            continue;
        };
        let Ok(source) = files::read(&checkout.join(destination.file), false) else {
            continue;
        };
        let Ok(present) = access::present(destination, source.as_deref()) else {
            continue;
        };
        let absent: Roots = wanted
            .iter()
            .filter(|root| !present.contains(root))
            .cloned()
            .collect();
        if !absent.is_empty() {
            intent.entry(agent.clone()).or_default().extend(absent);
        }
    }
    intent
}

/// Reconciles `checkout` in the project its workspace link names, or as the
/// project itself when it has none, for `hub setup`. A link whose project is
/// missing leaves only Hub's withdrawals to do.
pub(crate) fn reconcile_checkout(checkout: &Path) -> Report {
    let project = crate::workspaces::project::linked(checkout)
        .ok()
        .flatten()
        .unwrap_or_else(|| checkout.to_path_buf());
    reconcile(&project, checkout)
}

/// The result fields for `report`, or `None` when nothing needs saying.
pub(crate) fn view(report: &Report) -> Option<serde_json::Value> {
    (!report.changed.is_empty() || !report.skipped.is_empty() || !report.errors.is_empty())
        .then(|| serde_json::json!(report))
}

/// [`reconcile`], then, where Shield publishes, [`hand_to_shield`], whose
/// failure is reported under `shield`. Shield adopts nothing it finds, so it
/// takes over only once Hub has withdrawn its own entries; otherwise they
/// would stay behind with no publisher owning them. The next run retries.
pub(crate) fn reconcile_and_hand_over(project: &Path, checkout: &Path) -> Report {
    let mut report = reconcile(project, checkout);
    if report.publisher == Publisher::Shield
        && report.errors.is_empty()
        && let Err(error) = hand_to_shield(project, checkout)
    {
        report.errors.insert("shield".into(), error);
    }
    report
}

/// Hands a change in the project's membership to Shield where Shield
/// publishes in `checkout`: runs Shield's setup without a terminal when the
/// membership differs from the one last handed over, and records it once
/// Shield applied it. A setup that needs a person's review is refused and
/// returned as an error; the next launch or workspace change retries.
/// Hub runs no Shield on Windows, where a folder that uses Shield needs
/// Shield's own setup, nor in a checkout whose agent setup still awaits
/// review, so nothing is handed over there.
fn hand_to_shield(project: &Path, checkout: &Path) -> Result<(), String> {
    if cfg!(not(unix))
        || !crate::integrations::agent_config::publication::checkout::published(checkout)
    {
        return Ok(());
    }
    hand_over(project, checkout, || {
        let report = shield::setup(checkout)?;
        let view = report.view(checkout);
        Some(if report.applied() {
            Ok(())
        } else {
            Err(format!(
                "Shield's setup didn't apply the project's current workspaces; run {}",
                view["next_action"]["command"]
                    .as_str()
                    .unwrap_or("shield setup in this checkout")
            ))
        })
    })
}

/// [`hand_to_shield`] with Shield's setup as `setup`: `None` where Hub
/// doesn't detect Shield, otherwise whether Shield applied it.
fn hand_over(
    project: &Path,
    checkout: &Path,
    setup: impl FnOnce() -> Option<Result<(), String>>,
) -> Result<(), String> {
    let members = membership(project, checkout);
    let handed = mcp_project::read_bounded(checkout, &handover_path(), RECEIPT_LIMIT)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Handover>(&bytes).ok());
    if handed.is_some_and(|handed| handed.version == VERSION && handed.members == members) {
        return Ok(());
    }
    let Some(applied) = setup() else {
        return Ok(());
    };
    applied?;
    write_handover(checkout, members)
}

/// Records that Shield's setup in `checkout` already saw the project's
/// current membership, as workspace creation's own setup does. A failure
/// only costs one more setup at the next launch.
pub(crate) fn record_handover(project: &Path, checkout: &Path) {
    let _ = write_handover(checkout, membership(project, checkout));
}

/// The digest of `checkout`'s members in `project`.
fn membership(project: &Path, checkout: &Path) -> String {
    crate::interface::hash::digest(
        crate::workspaces::checkouts::members(project, checkout)
            .iter()
            .map(|path| path.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\0")
            .as_bytes(),
    )
}

fn write_handover(checkout: &Path, members: String) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&Handover {
        version: VERSION,
        members,
    })
    .map_err(|error| error.to_string())?;
    mcp_project::prepare_local(checkout).map_err(|error| error.to_string())?;
    mcp_project::publish_bounded(checkout, &handover_path(), &bytes, true, RECEIPT_LIMIT)
        .map_err(|error| error.to_string())
}

/// Whether Hub has handed `checkout`'s membership to Shield before.
#[cfg(unix)]
fn handed_over(checkout: &Path) -> bool {
    mcp_project::read_bounded(checkout, &handover_path(), RECEIPT_LIMIT)
        .ok()
        .flatten()
        .is_some()
}

/// Reconciles one checkout, handing over to Shield only when Hub has already
/// handed over this checkout before (new checkouts hand over during their own
/// creation, setup or launch).
#[cfg(unix)]
fn reconcile_one(project: &Path, checkout: &Path) -> Report {
    if handed_over(checkout) {
        reconcile_and_hand_over(project, checkout)
    } else {
        reconcile(project, checkout)
    }
}

#[cfg(unix)]
fn checkout_gone(project: &Path, checkout: &Path) -> bool {
    !checkout.is_dir()
        || (checkout != project
            && crate::workspaces::checkouts::is_removing_or_deleted(project, checkout))
}

#[cfg(unix)]
fn reconcile_background_checkout(project: &Path, checkout: &Path) {
    if checkout_gone(project, checkout) {
        return;
    }
    let report = reconcile_one(project, checkout);
    if report.errors.is_empty() || checkout_gone(project, checkout) {
        return;
    }
    for (agent, error) in &report.errors {
        eprintln!(
            "hub: directory access for {agent} in {} was not updated: {error}",
            checkout.display()
        );
    }
}

#[cfg(unix)]
struct ClearActive {
    cleared: bool,
}

#[cfg(unix)]
impl Drop for ClearActive {
    fn drop(&mut self) {
        if self.cleared {
            return;
        }
        BACKGROUND
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active = false;
    }
}

#[cfg(unix)]
fn run_background() {
    let mut clear = ClearActive { cleared: false };
    loop {
        let next = {
            let mut state = BACKGROUND.lock().unwrap_or_else(PoisonError::into_inner);
            let next = state.queued.pop_first();
            if next.is_none() {
                state.active = false;
                clear.cleared = true;
            }
            next
        };
        let Some((project, checkouts)) = next else {
            break;
        };
        // Filter the whole project pass against one registry snapshot, falling
        // back to a fresh per-checkout check only when reconciliation errors.
        for checkout in crate::workspaces::checkouts::filter_eligible(&project, &checkouts) {
            reconcile_background_checkout(&project, &checkout);
        }
    }
}

/// Coalesces [`reconcile_one`] work per project on one background thread, off
/// the caller's locks, skipping checkouts deleted or selected for deletion and
/// reporting remaining failures on standard error. [`finish_background`] waits
/// for it. Hub keeps no workspace record, and so sees no membership change, off
/// Unix.
#[cfg(unix)]
pub(crate) fn reconcile_in_background(project: PathBuf, checkouts: Vec<PathBuf>) {
    if checkouts.is_empty() {
        return;
    }
    let mut state = BACKGROUND.lock().unwrap_or_else(PoisonError::into_inner);
    state.queued.entry(project).or_default().extend(checkouts);
    if state.active {
        return;
    }
    match std::thread::Builder::new()
        .name("hub-directory-access".into())
        .spawn(run_background)
    {
        Ok(handle) => {
            state.active = true;
            state.worker = Some(handle);
        }
        Err(_) => {
            eprintln!("hub: directory access was not reconciled after a workspace change");
        }
    }
}

/// Waits for the reconciliations [`reconcile_in_background`] started, so a
/// CLI process exits only after finishing them.
pub(crate) fn finish_background() {
    #[cfg(unix)]
    loop {
        let handle = BACKGROUND
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .worker
            .take();
        let Some(handle) = handle else {
            break;
        };
        let _ = handle.join();
    }
}

/// The agents the checkout's last setup chose.
fn chosen(checkout: &Path) -> Result<Vec<String>, String> {
    let root = Root::new(checkout.to_path_buf(), Scope::Project);
    state::receipts(&root)
        .map(|(_, receipts)| receipts.agents)
        .map_err(|error| error.to_string())
}

/// Merges `agent`'s setting from `before` to `wanted` and returns the roots
/// Hub owns afterwards and whether the file changed.
fn apply(
    checkout: &Path,
    agent: &str,
    before: &Roots,
    wanted: &Roots,
) -> Result<(Roots, bool), String> {
    let destination = access::destination(agent).ok_or("unknown agent")?;
    let path = checkout.join(destination.file);
    let repair = |error: &dyn std::fmt::Display| {
        format!(
            "{error}. Repair {} in {}, then run hub setup again",
            destination.file,
            checkout.display()
        )
    };
    let source = files::read(&path, false).map_err(|error| repair(&error))?;
    let merged = access::merge(destination, source.as_deref(), before, wanted)
        .map_err(|error| repair(&error))?;
    let (true, Some(after)) = (merged.changed, merged.source) else {
        return Ok((merged.owned, false));
    };
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent).map_err(|error| repair(&error))?;
    }
    files::write(&path, false, Some(&after), source.as_deref(), false)
        .map_err(|error| repair(&error))?;
    Ok((merged.owned, true))
}

fn receipt_path() -> PathBuf {
    Path::new(layout::PROJECT_STATE).join(RECEIPT)
}

fn handover_path() -> PathBuf {
    Path::new(layout::PROJECT_STATE).join(HANDOVER)
}

fn read(checkout: &Path) -> Result<Receipt, String> {
    let unreadable = || {
        format!(
            "Hub's directory-access receipt in {} is unreadable; remove {} and run hub setup again. Entries Hub added earlier then stay as user entries",
            checkout.display(),
            receipt_path().display()
        )
    };
    let Some(bytes) = mcp_project::read_bounded(checkout, &receipt_path(), RECEIPT_LIMIT)
        .map_err(|_| unreadable())?
    else {
        return Ok(Receipt {
            version: VERSION,
            agents: BTreeMap::new(),
        });
    };
    // A newer Hub's receipt is not corrupt: keep it and its ownership.
    if let Ok(Versioned { version }) = serde_json::from_slice(&bytes)
        && version != VERSION
    {
        return Err(format!(
            "Hub's directory-access receipt in {} has format {version}; this Hub reads format {VERSION}. Update Hub, then run hub setup again",
            checkout.display()
        ));
    }
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
    let valid = receipt.version == VERSION
        && receipt.agents.iter().all(|(agent, roots)| {
            access::destination(agent).is_some()
                && roots.len() <= access::MAX_ROOTS
                && roots.iter().all(|root| access::validate_root(root).is_ok())
        });
    if valid {
        Ok(receipt)
    } else {
        Err(unreadable())
    }
}

fn write(checkout: &Path, receipt: &Receipt) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(receipt).map_err(|error| error.to_string())?;
    mcp_project::prepare_local(checkout).map_err(|error| error.to_string())?;
    mcp_project::publish_bounded(checkout, &receipt_path(), &bytes, true, RECEIPT_LIMIT)
        .map_err(|error| error.to_string())
}

#[cfg(all(test, unix))]
mod tests;
