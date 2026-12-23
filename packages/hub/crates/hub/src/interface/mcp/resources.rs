//! Fresh committed task resources and one bounded observer per connection.

use crate::features::task;
use crate::interface::cli::Cli;
use crate::workspaces;
use canonic_mcp_kit::{
    Change, Resource, ResourceCatalog, SubscriptionOptions,
    stdio::{ChangeSender, Outcome, SendChangeError},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

/// Changes when an agent this connection started reports or its task changes.
pub(crate) const AGENTS_URI: &str = "hub://agents/reports";
/// The newest messages the agents resource shows per workspace.
const AGENT_MESSAGES: usize = 8;

/// The project state and workspace of each live agent terminal and `agent_run`
/// turn this connection owns, sorted and without repeats.
pub(crate) type Tracked = Arc<dyn Fn() -> Vec<(PathBuf, String)> + Send + Sync>;

/// Publishes the startup workspace's task resources, when one was selected,
/// and the agents resource, with subscriptions to exactly those addresses.
pub(super) fn configure(scope: Option<&Scope>, options: &mut canonic_mcp_kit::stdio::Options) {
    let mut named: Vec<(String, &str)> = scope.map_or_else(Vec::new, |scope| {
        scope
            .uris
            .iter()
            .cloned()
            .zip(["Current task", "Current task steps"])
            .collect()
    });
    named.push((
        AGENTS_URI.into(),
        "Reports from agents this connection started",
    ));
    let uris = named.iter().map(|(uri, _)| uri.clone()).collect();
    let resources = named
        .iter()
        .map(|(uri, name)| {
            let mut resource = Resource::new(uri, *name);
            resource.mime_type = Some("application/json".into());
            resource
        })
        .collect();
    options.session.resources = Some(Arc::new(
        ResourceCatalog::new(resources, vec![]).expect("fixed Hub resource catalog"),
    ));
    options.session.subscriptions = Some(SubscriptionOptions {
        resource_uris: uris,
        ..Default::default()
    });
}

/// The newest messages and revision of each workspace in `tracked`.
pub(crate) fn read_agents(tracked: &[(PathBuf, String)]) -> Outcome {
    let mut workspaces = Vec::new();
    let mut states = BTreeMap::new();
    for (root, workspace) in tracked {
        let state = match states.get(root) {
            Some(state) => state,
            None => match workspaces::storage::Store::snapshot(root) {
                Ok(state) => states.entry(root.clone()).or_insert(state),
                Err(_) => {
                    return failure("Agent tasks could not be read; retry or inspect task_show");
                }
            },
        };
        let Ok(selected) = task::storage::selected(state, workspace) else {
            workspaces.push(json!({"workspace_id":workspace,"missing":true}));
            continue;
        };
        let Ok(document) = task::storage::load(root, state, selected) else {
            return failure("Agent tasks could not be read; retry or inspect task_show");
        };
        let messages: Vec<_> = document
            .messages
            .iter()
            .rev()
            .take(AGENT_MESSAGES)
            .collect();
        workspaces.push(json!({
            "workspace_id": workspace,
            "revision": document.revision,
            "messages": messages,
            "messages_total": document.messages.len(),
            "messages_tool": "task_show",
        }));
    }
    let data = json!({"workspaces":workspaces});
    match canonic_mcp_kit::ResourceContents::text(
        AGENTS_URI,
        Some("application/json".into()),
        data.to_string(),
    )
    .and_then(|content| canonic_mcp_kit::ReadResourceResult::new(vec![content]))
    {
        Ok(result) => Outcome::ResourceWithCache(result, canonic_mcp_kit::CachePolicy::default()),
        Err(_) => {
            failure("Resource exceeds the response limit; use task_show with section: messages")
        }
    }
}

fn workspace_revision(state: &workspaces::model::Registry, workspace: &str) -> Revision {
    state
        .workspaces
        .get(workspace)
        .map_or(Revision::Missing, |_| {
            Revision::Present(
                state
                    .planning
                    .get(workspace)
                    .map_or(0, |reference| reference.revision),
            )
        })
}

/// Task revisions of one committed project state, by workspace ID.
type Revisions = Box<dyn Fn(&str) -> Revision>;

/// Coalesces task revision changes of tracked agent workspaces into one
/// pending update. A workspace's first observation is its baseline.
#[derive(Default)]
struct Agents {
    known: BTreeMap<(PathBuf, String), Revision>,
    #[cfg(unix)]
    stamps: BTreeMap<PathBuf, workspaces::storage::Stamp>,
    pending: bool,
}

impl Agents {
    fn poll(
        &mut self,
        tracked: &[(PathBuf, String)],
        mut snapshot: impl FnMut(&std::path::Path) -> Option<Revisions>,
    ) {
        self.known.retain(|key, _| tracked.contains(key));
        let mut roots: Vec<_> = tracked.iter().map(|(root, _)| root).collect();
        roots.dedup();
        for root in roots {
            let known = tracked
                .iter()
                .filter(|(other, _)| other == root)
                .all(|key| self.known.contains_key(key));
            #[cfg(unix)]
            let stamp = workspaces::storage::stamp(root);
            #[cfg(unix)]
            if known && stamp.is_some() && self.stamps.get(root) == stamp.as_ref() {
                continue;
            }
            #[cfg(not(unix))]
            let _ = known;
            let Some(revisions) = snapshot(root) else {
                continue;
            };
            for (other, workspace) in tracked.iter().filter(|(other, _)| other == root) {
                let revision = revisions(workspace);
                if self
                    .known
                    .insert((other.clone(), workspace.clone()), revision)
                    .is_some_and(|previous| previous != revision)
                {
                    self.pending = true;
                }
            }
            #[cfg(unix)]
            if let Some(stamp) = stamp {
                self.stamps.insert(root.clone(), stamp);
            }
        }
        #[cfg(unix)]
        self.stamps
            .retain(|root, _| tracked.iter().any(|(other, _)| other == root));
    }

    /// Sends a pending update; false once the connection can take no more.
    fn flush(&mut self, mut send: impl FnMut() -> Result<(), SendChangeError>) -> bool {
        if !self.pending {
            return true;
        }
        match send() {
            Ok(()) => {
                self.pending = false;
                true
            }
            Err(SendChangeError::Full(_)) => true,
            Err(SendChangeError::Closed(_) | SendChangeError::Invalid(_)) => false,
        }
    }
}

/// Observes the workspaces of this connection's agents once a second while
/// any is live, and waits for a wake otherwise.
pub(super) fn watch_agents(
    tracked: Tracked,
    sender: ChangeSender,
) -> std::io::Result<AgentWatcher> {
    let (signal, receiver) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("hub-agent-reports".into())
        .spawn(move || {
            let mut agents = Agents::default();
            let mut current = Vec::new();
            loop {
                let wait = if current.is_empty() {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(1)
                };
                match receiver.recv_timeout(wait) {
                    Ok(true) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(false) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                current = tracked();
                agents.poll(&current, |root| {
                    let state = workspaces::storage::Store::snapshot(root).ok()?;
                    Some(Box::new(move |workspace| {
                        workspace_revision(&state, workspace)
                    }))
                });
                if !agents.flush(|| sender.send(Change::ResourceUpdated(AGENTS_URI.into()))) {
                    break;
                }
            }
        })?;
    Ok(AgentWatcher {
        signal,
        worker: Some(worker),
    })
}

pub(super) struct AgentWatcher {
    signal: mpsc::Sender<bool>,
    worker: Option<thread::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl AgentWatcher {
    pub(super) fn waker(&self) -> Waker {
        Waker(self.signal.clone())
    }
}

/// Reaches an `AgentWatcher` from where this connection's agents start.
#[cfg(target_os = "macos")]
pub(super) struct Waker(mpsc::Sender<bool>);

#[cfg(target_os = "macos")]
impl Waker {
    /// Takes a baseline of a newly started agent's workspace at once.
    pub(super) fn wake(&self) {
        let _ = self.0.send(false);
    }
}

impl Drop for AgentWatcher {
    fn drop(&mut self) {
        let _ = self.signal.send(true);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Revision {
    Missing,
    Present(u64),
}

#[derive(Clone)]
pub(crate) struct Scope {
    root: PathBuf,
    workspace: String,
    uris: Vec<String>,
    baseline: Option<Revision>,
}

impl Scope {
    pub(super) fn discover(cli: &Cli) -> workspaces::Result<(Self, Value)> {
        let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
        let directory = workspaces::project::working_directory()?;
        let (workspace, revision, goal) = workspaces::saved_summary(&project, &directory)?;
        let summary = serde_json::json!({"workspace_id":workspace,"revision":revision,"goal":goal});
        let mut scope = Self::new(project.state, workspace);
        scope.baseline = Some(Revision::Present(revision));
        Ok((scope, summary))
    }

    pub(crate) fn new(root: PathBuf, workspace: String) -> Self {
        let uris = ["task", "steps"]
            .map(|kind| format!("hub://workspace/{workspace}/{kind}"))
            .to_vec();
        Self {
            root,
            workspace,
            uris,
            baseline: None,
        }
    }

    fn snapshot(&self) -> workspaces::Result<workspaces::model::Registry> {
        workspaces::storage::Store::snapshot(&self.root)
    }

    fn document(&self) -> workspaces::Result<task::model::Document> {
        let state = self.snapshot()?;
        let workspace = task::storage::selected(&state, &self.workspace)?;
        task::storage::load(&self.root, &state, workspace)
    }

    fn revision(&self) -> workspaces::Result<Revision> {
        Ok(workspace_revision(&self.snapshot()?, &self.workspace))
    }

    pub(crate) fn read(&self, uri: &str) -> Outcome {
        let Some(index) = self.uris.iter().position(|allowed| allowed == uri) else {
            return Outcome::ResourceNotFound(uri.into());
        };
        let data = self
            .document()
            .and_then(|document| contents(&document, index));
        match data {
            Ok(data) => {
                let result = canonic_mcp_kit::ResourceContents::text(
                    uri,
                    Some("application/json".into()),
                    data.to_string(),
                )
                .and_then(|content| canonic_mcp_kit::ReadResourceResult::new(vec![content]));
                match result {
                    Ok(result) => {
                        Outcome::ResourceWithCache(result, canonic_mcp_kit::CachePolicy::default())
                    }
                    Err(_) => failure(
                        "Resource exceeds the response limit; use paginated task_show or task_step_list",
                    ),
                }
            }
            Err(error)
                if matches!(
                    error.code.as_str(),
                    "workspace_selection" | "workspace_not_found"
                ) =>
            {
                Outcome::ResourceNotFound(uri.into())
            }
            Err(_) => failure("The committed task could not be read; retry or inspect task_show"),
        }
    }

    pub(super) fn watch(&self, sender: ChangeSender) -> std::io::Result<Watcher> {
        let scope = self.clone();
        let baseline = self.baseline;
        let (stop, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("hub-resources".into())
            .spawn(move || {
                let mut changes = Observed::new(baseline);
                while receiver.recv_timeout(changes.wait) == Err(mpsc::RecvTimeoutError::Timeout) {
                    changes.poll(&scope.root, || scope.revision().ok());
                    if !changes.flush(&scope.uris, |uri| {
                        sender.send(Change::ResourceUpdated(uri.into()))
                    }) {
                        break;
                    }
                }
            })?;
        Ok(Watcher {
            stop,
            worker: Some(worker),
        })
    }
}

fn failure(message: &str) -> Outcome {
    Outcome::Method(Err(canonic_mcp_kit::RpcError::new(-32603, message)))
}

fn contents(document: &task::model::Document, index: usize) -> workspaces::Result<Value> {
    if index == 0 {
        let input = task::model::Input {
            section: "summary".into(),
            ..Default::default()
        };
        return task::read(document, "task_show", &input);
    }
    let mut input = task::model::Input {
        limit: Some(100),
        ..Default::default()
    };
    let mut objects = Vec::new();
    loop {
        let page = task::read(document, "task_step_list", &input)?;
        objects.extend(
            page["objects"]
                .as_array()
                .expect("step page")
                .iter()
                .cloned(),
        );
        input.cursor = page["next_cursor"].as_str().map(str::to_owned);
        if input.cursor.is_none() {
            break;
        }
    }
    Ok(json!({"workspace_id":document.workspace_id,"revision":document.revision,"objects":objects}))
}

/// Coalesce all task changes to one dirty bit per resource, retaining full-queue work.
struct Observed {
    revision: Option<Revision>,
    pending: [bool; 2],
    #[cfg(unix)]
    stamp: Option<workspaces::storage::Stamp>,
    wait: Duration,
}

impl Observed {
    fn new(revision: Option<Revision>) -> Self {
        Self {
            revision,
            pending: [false; 2],
            #[cfg(unix)]
            stamp: None,
            wait: Duration::from_secs(1),
        }
    }
    fn poll(&mut self, root: &std::path::Path, read: impl FnOnce() -> Option<Revision>) {
        #[cfg(unix)]
        let stamp = workspaces::storage::stamp(root);
        #[cfg(unix)]
        let unchanged = stamp.is_some() && stamp == self.stamp;
        // Native metadata caching is Unix-specific. Other hosts retain the
        // same bounded revision polling without inventing a filesystem stamp.
        #[cfg(not(unix))]
        let unchanged = {
            let _ = root;
            false
        };
        let next = if unchanged { None } else { read() };
        let changed = next.is_some() && next != self.revision;
        #[cfg(unix)]
        if next.is_some() {
            self.stamp = stamp;
        }
        self.observe(next);
        self.wait = if changed || self.pending.iter().any(|pending| *pending) {
            Duration::from_secs(1)
        } else {
            (self.wait * 2).min(Duration::from_secs(30))
        };
    }
    fn observe(&mut self, revision: Option<Revision>) {
        if revision.is_some() && revision != self.revision {
            self.pending = [true; 2];
            self.revision = revision;
        }
    }
    fn flush(
        &mut self,
        uris: &[String],
        mut send: impl FnMut(&str) -> Result<(), SendChangeError>,
    ) -> bool {
        for (pending, uri) in self.pending.iter_mut().zip(uris) {
            if *pending {
                match send(uri) {
                    Ok(()) => *pending = false,
                    Err(SendChangeError::Full(_)) => return true,
                    Err(SendChangeError::Closed(_) | SendChangeError::Invalid(_)) => return false,
                }
            }
        }
        true
    }
}

pub(super) struct Watcher {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn unchanged_storage_skips_snapshot_reads_and_backs_off() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("format.json"), "{}").unwrap();
        let mut observed = Observed::new(Some(Revision::Present(1)));
        observed.poll(root.path(), || Some(Revision::Present(1)));
        for _ in 0..10 {
            observed.poll(root.path(), || {
                panic!("unchanged storage must not clone state")
            });
        }
        assert_eq!(observed.wait, Duration::from_secs(30));
        std::fs::write(root.path().join("journal.jsonl"), "changed").unwrap();
        observed.poll(root.path(), || None); // Failed read must be retried.
        observed.poll(root.path(), || Some(Revision::Present(2)));
        assert_eq!(observed.wait, Duration::from_secs(1));
        assert_eq!(observed.revision, Some(Revision::Present(2)));
        assert!(observed.pending.iter().all(|pending| *pending));
    }

    #[test]
    #[cfg(not(unix))]
    fn polling_without_native_stamps_keeps_reading_and_bounds_backoff() {
        let mut observed = Observed::new(Some(Revision::Present(1)));
        let reads = std::cell::Cell::new(0);
        for _ in 0..10 {
            observed.poll(std::path::Path::new("unused"), || {
                reads.set(reads.get() + 1);
                Some(Revision::Present(1))
            });
        }
        assert_eq!(reads.get(), 10);
        assert_eq!(observed.wait, Duration::from_secs(30));
        observed.poll(std::path::Path::new("unused"), || None);
        observed.poll(std::path::Path::new("unused"), || {
            Some(Revision::Present(2))
        });
        assert_eq!(observed.wait, Duration::from_secs(1));
        assert!(observed.pending.iter().all(|pending| *pending));
    }

    #[test]
    fn agent_reports_notify_after_a_baseline_and_retry_backpressure() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("format.json"), "{}").unwrap();
        let tracked = vec![(root.path().to_path_buf(), "a".repeat(32))];
        let state = |revision| -> Option<Revisions> {
            Some(Box::new(move |_| Revision::Present(revision)))
        };
        let mut agents = Agents::default();
        // The first observation is the baseline, not a report.
        agents.poll(&tracked, |_| state(4));
        assert!(agents.flush(|| panic!("baseline")));
        std::fs::write(root.path().join("journal.jsonl"), "report").unwrap();
        agents.poll(&tracked, |_| state(5));
        assert!(
            agents.flush(|| Err(SendChangeError::Full(Change::ResourceUpdated(
                AGENTS_URI.into()
            ))))
        );
        let mut sent = 0;
        assert!(agents.flush(|| {
            sent += 1;
            Ok(())
        }));
        assert_eq!(sent, 1);
        // Unchanged storage is not reread, and an ended terminal stops tracking.
        #[cfg(unix)]
        agents.poll(&tracked, |_| panic!("unchanged storage"));
        agents.poll(&[], |_| panic!("nothing tracked"));
        assert!(agents.known.is_empty());
        // A closed connection stops the observer.
        agents.pending = true;
        assert!(
            !agents.flush(|| Err(SendChangeError::Closed(Change::ResourceUpdated(
                AGENTS_URI.into()
            ))))
        );
    }

    #[test]
    fn resource_changes_coalesce_and_retry_backpressure_without_losing_updates() {
        let mut observed = Observed::new(Some(Revision::Present(1)));
        let uris = vec![
            "hub://workspace/a/task".into(),
            "hub://workspace/a/steps".into(),
        ];
        observed.observe(Some(Revision::Present(1)));
        assert!(observed.flush(&uris, |_| panic!("unchanged content")));
        observed.observe(None); // Read failure is not a committed update.
        assert!(observed.flush(&uris, |_| panic!("failed read")));
        observed.observe(Some(Revision::Present(2)));
        observed.observe(Some(Revision::Present(3)));
        let mut sent = Vec::new();
        assert!(observed.flush(&uris, |uri| {
            if sent.is_empty() {
                sent.push(uri.to_owned());
                Ok(())
            } else {
                Err(SendChangeError::Full(Change::ResourceUpdated(uri.into())))
            }
        }));
        assert!(observed.flush(&uris, |uri| {
            sent.push(uri.to_owned());
            Ok(())
        }));
        assert_eq!(sent, uris);
        observed.observe(Some(Revision::Missing)); // Forgotten workspace invalidates resources too.
        assert!(!observed.flush(&uris, |uri| Err(SendChangeError::Closed(
            Change::ResourceUpdated(uri.into())
        ))));
    }

    #[test]
    fn resource_catalog_scopes_subscription_delivery_and_connection_cleanup() {
        use canonic_mcp_kit::{Inbound, Session, rpc};
        let scope = Scope::new(PathBuf::from("/unused"), "a".repeat(32));
        let mut options =
            super::super::options("", crate::features::agents::ProjectSelection::Explicit).unwrap();
        configure(Some(&scope), &mut options);
        let mut session = Session::try_new(
            Arc::new(super::super::catalog::catalog().unwrap()),
            options.session,
        )
        .unwrap();
        let request = |id, method: &str, mut params: Value| {
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}});
            rpc::request(json!(id), method, params)
        };
        let Inbound::Reply(list) = session.receive_value(request(1, "resources/list", json!({})))
        else {
            panic!("resource catalog")
        };
        let resources = list["result"]["resources"].as_array().unwrap();
        for uri in &scope.uris {
            assert!(resources.iter().any(|resource| resource["uri"] == *uri));
        }
        let Inbound::Subscription {acknowledged, ..} = session.receive_value(request(2, "subscriptions/listen", json!({"notifications":{"resourceSubscriptions":[scope.uris[0],"hub://workspace/other/task"]}}))) else {panic!("listen")};
        assert_eq!(
            acknowledged["params"]["notifications"]["resourceSubscriptions"],
            json!([scope.uris[0]])
        );
        assert_eq!(
            session
                .publish(Change::ResourceUpdated(scope.uris[0].clone()))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            session
                .publish(Change::ResourceUpdated(scope.uris[1].clone()))
                .unwrap(),
            [] as [serde_json::Value; 0],
        );
        session.close();
        assert_eq!(session.outstanding(), 0);
        assert!(
            session
                .publish(Change::ResourceUpdated(scope.uris[0].clone()))
                .is_err()
        );
    }

    #[test]
    fn steps_resource_retains_all_pages_and_task_resource_shows_latest_notes() {
        let mut document = task::model::Document {
            workspace_id: "a".repeat(32),
            ..Default::default()
        };
        for batch in 0..3 {
            let changes = (0..35)
                .map(|index| task::model::Change {
                    op: "step_add".into(),
                    fields: json!({"title":format!("Step {batch}-{index}")}),
                    key: None,
                })
                .collect();
            // Multiple batches keep the normal mutation limits in force.
            let input = task::model::Input {
                if_revision: Some(document.revision),
                changes,
                ..Default::default()
            };
            // Build records using the same validated planner as CLI writes.
            document = task::apply(&document, &input, "test").unwrap().0;
        }
        let steps = contents(&document, 1).unwrap();
        assert_eq!(steps["objects"].as_array().unwrap().len(), 105);
        let notes = (0..4)
            .map(|index| task::model::Change {
                op: "note_add".into(),
                fields: json!({"text":format!("Note {index}")}),
                key: None,
            })
            .collect();
        let input = task::model::Input {
            if_revision: Some(document.revision),
            changes: notes,
            ..Default::default()
        };
        document = task::apply(&document, &input, "test").unwrap().0;
        let task = contents(&document, 0).unwrap();
        let latest: Vec<_> = task["notes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|note| note["text"].as_str().unwrap())
            .collect();
        assert_eq!(latest, ["Note 3", "Note 2", "Note 1"]);
    }
}
