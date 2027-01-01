//! Shared in-memory CDP worker fixtures for cross-crate orchestration tests.
use super::*;
use crate::browser::contract::{Engine, Mode};
#[cfg(test)]
use futures_util::{SinkExt, StreamExt};
use tokio::io::DuplexStream;
use tokio_tungstenite::WebSocketStream;
#[cfg(test)]
use tokio_tungstenite::tungstenite::Message;

pub(super) type Peer = WebSocketStream<DuplexStream>;

pub async fn lost_with_fixture(
    fail_first_close: bool,
) -> (
    Uuid,
    Session,
    tokio::sync::oneshot::Receiver<tokio::sync::oneshot::Sender<()>>,
    tokio::task::JoinHandle<()>,
) {
    let (mut worker, peer, root) = fixture().await;
    let (mut session, mut ordinary, _executions, _responses, _controls) = client(&worker);
    let (sender, mut cleanup) = mpsc::channel(1);
    Arc::get_mut(&mut session.0).unwrap().cleanup = sender;
    worker
        .fixture_register(
            serde_json::from_value(json!({
                "name":"acme.txt","mimeType":"text/plain","dataBase64":"QWNtZQ==",
                "provenance":"synthetic_generated","cleared":{"by":"Acme","method":"Generated"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    lose_to_journal_failure(&mut worker, &session, &mut ordinary, root.path()).await;
    let connection = worker.shared.state.lock().unwrap().connection;
    let blocked = root.path().join("blocked-download-cleanup");
    if fail_first_close {
        std::fs::write(&blocked, []).unwrap();
        let context = Reference {
            connection_id: connection,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
        };
        worker
            .transfers
            .download_contexts
            .insert(context, blocked.clone());
    }
    let (started, admitted) = tokio::sync::oneshot::channel();
    let cleanup = tokio::spawn(async move {
        if fail_first_close {
            worker.perform(cleanup.recv().await.unwrap()).await;
            std::fs::remove_file(blocked).unwrap();
        }
        let command = cleanup.recv().await.unwrap();
        let (proceed, ready) = tokio::sync::oneshot::channel();
        let _ = started.send(proceed);
        let _ = ready.await;
        worker.perform(command).await;
        assert!(worker.connection.is_none());
        drop((peer, root));
    });
    (connection, session, admitted, cleanup)
}

pub(super) async fn lose_to_journal_failure(
    worker: &mut Worker,
    session: &Session,
    ordinary: &mut mpsc::Receiver<Command>,
    root: &Path,
) {
    std::fs::rename(worker.journal.directory(), root.join("retained-journal")).unwrap();
    let read = session
        .submit(Uuid::new_v4(), Request::PageList {}, 5000)
        .unwrap();
    worker.perform(ordinary.try_recv().unwrap()).await;
    assert_eq!(
        session.operation(read).unwrap().code.as_deref(),
        Some("STATE_IO")
    );
    assert_eq!(session.status()["phase"], "lost");
}

pub(super) fn client(
    worker: &Worker,
) -> (
    Session,
    mpsc::Receiver<Command>,
    mpsc::Receiver<Command>,
    mpsc::Receiver<Command>,
    mpsc::Receiver<control::ControlCommand>,
) {
    let (commands, ordinary) = mpsc::channel(32);
    let (executions, execution_queue) = mpsc::channel(32);
    let (cleanup, _cleanup) = mpsc::channel(8);
    let (responses, response_queue) = mpsc::channel(8);
    let (controls, control_queue) = mpsc::channel(4);
    let session = Session(Arc::new(Client {
        shared: worker.shared.clone(),
        commands,
        cleanup,
        responses,
        controls,
        executions,
        capacity: Arc::new(tokio::sync::Semaphore::new(32)),
        journal: worker.journal.clone(),
        startup: Uuid::new_v4(),
    }));
    (
        session,
        ordinary,
        execution_queue,
        response_queue,
        control_queue,
    )
}

pub(super) fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[expect(
    clippy::too_many_lines,
    reason = "The shared CDP fixture initializes one complete worker and an in-memory protocol peer"
)]
pub(super) async fn fixture() -> (Worker, Peer, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("private");
    crate::artifacts::directory(&directory).unwrap();
    let connection = Uuid::new_v4();
    let options = LaunchOptions {
        media_fixtures: Default::default(),
        proxy: None,
        engine: Engine::Chrome,
        mode: Mode::Headless,
        context: ContextOptions::default(),
    };
    let mut state = State::connection(connection, Uuid::new_v4(), Uuid::new_v4(), &options);
    state.phase = Phase::Ready;
    let (client, peer) = tokio::io::duplex(64 * 1024);
    let (connection_result, peer_result) = tokio::join!(
        Connection::open(
            client,
            "ws://127.0.0.1:12345/devtools/browser/acme",
            deadline()
        ),
        tokio_tungstenite::accept_async(peer)
    );
    let (transport, events) = connection_result.unwrap();
    let shared = Arc::new(Shared {
        state: Mutex::new(state),
        connection: Mutex::new(Some(transport.clone())),
        resources: Mutex::new(json!([])),
        details: Mutex::new(json!({})),
        control: Default::default(),
        changed: Notify::new(),
        #[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
        native_pid: Default::default(),
    });
    (
        Worker {
            shared,
            process: None,
            fixture_stage: None,
            profile: None,
            persistent_context: None,
            adoption: None,
            attached: false,
            connection: Some(transport),
            transport_loss_observed: false,
            process_exit_until: None,
            events: Some(events),
            index: Index::new(connection),
            journal: Journal::create(&directory, connection).unwrap(),
            lease: None,
            configured: BTreeSet::new(),
            startup: Default::default(),
            closed: BTreeMap::new(),
            navigation: Default::default(),
            diagnostics: Default::default(),
            argument_groups: Default::default(),
            evaluation: Default::default(),
            network_evidence: Default::default(),
            har_archives: Default::default(),
            routing_rules: Default::default(),
            fetch: Default::default(),
            har_servicing: false,
            http_contexts: Default::default(),
            http_requests: Default::default(),
            http_state: Default::default(),
            snapshots: Default::default(),
            authenticators: Default::default(),
            request_inputs: Default::default(),
            developer_tools: Default::default(),
            webmcp_debug: Default::default(),
            managed_apps: false,
            extension_profile: false,
            app_tab_probe: None,
            extensions: Default::default(),
            pwas: Default::default(),
            frameworks: Default::default(),
            heap: Default::default(),
            performance: Default::default(),
            websockets: Default::default(),
            developers: Default::default(),
            profiling: Default::default(),
            trace: None,
            trace_last: None,
            trace_tabs: Default::default(),
            debuggers: Default::default(),
            interactions: Default::default(),
            transfers: Default::default(),
            responses: None,
            executions: None,
            deferred_executions: VecDeque::new(),
            waits: BTreeMap::new(),
            condition_probes: BTreeMap::new(),
            action_scope: None,
            inputs: Default::default(),
            pointer_positions: BTreeMap::new(),
            touch_contexts: BTreeSet::new(),
            context_layout: BTreeMap::new(),
            certificate_tunnels: Default::default(),
            page_headers: BTreeMap::new(),
            emulation: Default::default(),
            capture_store: Default::default(),
            media: Default::default(),
            control_commands: None,
        },
        peer_result.unwrap(),
        root,
    )
}

#[cfg(test)]
pub(super) async fn command(peer: &mut Peer, method: &str) -> Value {
    let message = tokio::time::timeout_at(deadline(), peer.next())
        .await
        .expect(method)
        .unwrap_or_else(|| panic!("CDP peer closed while waiting for {method}"))
        .unwrap_or_else(|error| panic!("CDP transport failed while waiting for {method}: {error}"));
    let Message::Text(message) = message else {
        panic!("Expected CDP command");
    };
    let value: Value = serde_json::from_str(&message).unwrap();
    assert_eq!(value["method"], method);
    value
}
#[cfg(test)]
pub(super) async fn send(peer: &mut Peer, value: Value) {
    peer.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
#[cfg(test)]
pub(super) async fn reply(peer: &mut Peer, command: &Value, value: Value) {
    let mut result = json!({"id":command["id"],"result":value});
    if let Some(session) = command.get("sessionId") {
        result["sessionId"] = session.clone();
    }
    send(peer, result).await;
}
