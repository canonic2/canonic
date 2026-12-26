//! Real transport transitions and IPC; only the final control reply is discarded.
mod tls;
use super::*;
use std::net::Shutdown;

struct Replies {
    service: Service,
    lost: &'static str,
    expire: Mutex<Option<Instant>>,
    calls: Mutex<Vec<String>>,
}
impl Handler for Replies {
    fn call(&self, r: &Request, c: &server::Context<'_>) -> Result<Value, ProductError> {
        self.service.call(r, c)
    }
    fn extensions(&self) -> &[&str] {
        self.service.extensions()
    }
    fn control_role(&self, r: &Control) -> ControlRole {
        self.service.control_role(r)
    }
    fn control(&self, r: &Control, c: &server::Context<'_>) -> Result<Value, ProductError> {
        let op = r.arguments["operation"]["op"].as_str().unwrap();
        self.calls.lock().unwrap().push(op.into());
        let result = self.service.control(r, c);
        if result.is_ok() && (op == self.lost || op == "status") {
            if let Some(until) = *self.expire.lock().unwrap() {
                // Deliberately consume the caller's budget after the effect.
                thread::sleep(until.saturating_duration_since(Instant::now()));
            }
            if op == self.lost {
                c.stream.shutdown(Shutdown::Both).unwrap();
            }
        }
        result
    }
    fn open(&self, r: &Request, c: &server::Context<'_>) -> Result<Handoff, ProductError> {
        self.service.open(r, c)
    }
    fn drain(&self) {
        self.service.drain();
    }
}

struct Fixture {
    state: Arc<State>,
    replies: Arc<Replies>,
    source: String,
    successor: Identity,
    destination: Destination,
    task: Option<thread::JoinHandle<()>>,
    credential_nonce: String,
    _temp: tempfile::TempDir,
}
impl Fixture {
    fn new(lost: &'static str, expire: Option<Instant>) -> Self {
        Self::with_http(lost, expire, http::Client::new().unwrap())
    }
    fn with_http(lost: &'static str, expire: Option<Instant>, http: http::Client) -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("hub-auth-");
        #[cfg(unix)]
        let temp = builder.tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let temp = builder.tempdir().unwrap();
        let home = Home::locate(&Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let resource = root(&home).unwrap();
        resource.prepare().unwrap();
        let lease = Lease::acquire(&resource, Duration::ZERO).unwrap();
        let source = Identity::new("fixture".into(), 1, vec![])
            .unwrap()
            .manager_id;
        let credential_nonce = id().unwrap();
        let successor = Identity::new("fixture".into(), 1, vec![]).unwrap();
        let destination = Destination {
            owner: successor.manager_id.clone(),
            nonce: id().unwrap(),
        };
        let receipt = Receipt {
            identity: Identity::new("fixture".into(), 1, vec![CAP.into()]).unwrap(),
            nonce: id().unwrap(),
        };
        let gate = Admission::new();
        let network = Admission::new();
        network.ready();
        let access = Access::remote(
            Peer {
                root: super::super::manager::root(&home, true).unwrap(),
                owner: source.clone(),
                nonce: credential_nonce.clone(),
            },
            network.clone(),
        );
        let passthrough =
            Passthrough::start_access(0, access.clone(), Arc::new(http), network.clone(), None)
                .unwrap();
        let state = Arc::new(State {
            home,
            receipt: receipt.clone(),
            access,
            passthrough,
            gate: gate.clone(),
            network,
            inner: Mutex::new(Inner {
                owner: source.clone(),
                connected: None,
                preparation: None,
                attach_until: Instant::now() + WINDOW,
            }),
            links: Mutex::default(),
            pause: Mutex::default(),
        });
        let replies = Arc::new(Replies {
            service: Service(state.clone()),
            lost,
            expire: Mutex::new(expire),
            calls: Mutex::default(),
        });
        let serving = replies.clone();
        let task = thread::spawn(move || {
            server::serve(
                lease,
                receipt.identity,
                gate,
                serving,
                &Explicit,
                server::Options::default(),
            )
            .unwrap();
        });
        let until = Instant::now() + Duration::from_secs(5);
        while client::connect(&resource, None, &options()).is_err() {
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        Self {
            state,
            replies,
            source,
            successor,
            destination,
            task: Some(task),
            credential_nonce,
            _temp: temp,
        }
    }
    fn client(&self) -> Client {
        Client::attach(&self.state.home, self.state.receipt.clone(), &self.source).unwrap()
    }
    fn commit(&self) {
        use super::super::handover::{Phase, Transfer};
        let home = &self.state.home;
        super::super::handover::write(
            home,
            &Transfer {
                version: 1,
                home: home.dir().canonicalize().unwrap(),
                binding: Root::explicit(home.dir()).unwrap().identity().unwrap(),
                id: "attempt".into(),
                source: self.source.clone(),
                successor: self.successor.clone(),
                candidate: std::env::current_exe().unwrap().canonicalize().unwrap(),
                digest: "0".repeat(64),
                authority_nonce: self.destination.nonce.clone(),
                transport: self.state.receipt.clone(),
                fingerprint: fingerprint().into(),
                phase: Phase::Committed,
                expires: super::super::record::now() + WINDOW.as_secs(),
            },
        )
        .unwrap();
    }
    fn adopt(&self) -> Result<Client> {
        Client::adopt(
            &self.state.home,
            self.state.receipt.clone(),
            &self.source,
            "attempt",
            &self.destination,
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.state.stop();
        if let Some(task) = self.task.take() {
            task.join().unwrap();
        }
    }
}

#[test]
fn lost_control_replies_reconcile_exact_epochs_without_replaying_transitions() {
    for lost in ["prepare", "fence", "adopt"] {
        let f = Fixture::new(lost, None);
        let source = f.client();
        source
            .prepare("attempt", &f.destination.owner, Instant::now() + WINDOW)
            .unwrap();
        let prepared_until = f
            .state
            .inner
            .lock()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .until;
        source.fence("attempt").unwrap();
        let fenced_until = f
            .state
            .inner
            .lock()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .until;
        assert!(fenced_until >= prepared_until);
        f.commit();
        let successor = f.adopt().unwrap();
        assert_eq!(successor.status().unwrap()["owner"], f.destination.owner);
        {
            let inner = f.state.inner.lock().unwrap();
            assert_eq!(inner.connected.as_ref(), Some(&f.destination.owner));
            assert_eq!(inner.attach_until, fenced_until);
            assert!(inner.preparation.is_none());
        }
        let calls = f.replies.calls.lock().unwrap().clone();
        for operation in ["prepare", "fence", "adopt"] {
            assert_eq!(
                calls.iter().filter(|op| *op == operation).count(),
                1,
                "{calls:?}"
            );
        }
        assert!(source.status().is_err());
        assert!(source.fence("attempt").is_err());
        assert!(f.adopt().is_err());
        let mut foreign = successor.clone();
        foreign.receipt.identity.manager_id = id().unwrap();
        assert!(foreign.status().is_err());
        assert_eq!(successor.status().unwrap()["owner"], f.destination.owner);
        assert_eq!(f.state.inner.lock().unwrap().attach_until, fenced_until);
    }
}

#[test]
fn reconnecting_prepare_and_fence_never_renew_the_original_phase_deadlines() {
    let f = Fixture::new("", None);
    let source = f.client();
    source
        .prepare("attempt", &f.destination.owner, Instant::now() + WINDOW)
        .unwrap();
    let prepared_until = f
        .state
        .inner
        .lock()
        .unwrap()
        .preparation
        .as_ref()
        .unwrap()
        .until;
    source
        .prepare("attempt", &f.destination.owner, Instant::now() + WINDOW)
        .unwrap();
    assert_eq!(
        f.state
            .inner
            .lock()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .until,
        prepared_until
    );
    assert!(
        source
            .prepare("other", &f.destination.owner, Instant::now() + WINDOW)
            .is_err()
    );
    assert!(
        source
            .prepare("attempt", &id().unwrap(), Instant::now() + WINDOW)
            .is_err()
    );
    source.fence("attempt").unwrap();
    let fenced_until = f
        .state
        .inner
        .lock()
        .unwrap()
        .preparation
        .as_ref()
        .unwrap()
        .until;
    source.fence("attempt").unwrap();
    assert_eq!(
        f.state
            .inner
            .lock()
            .unwrap()
            .preparation
            .as_ref()
            .unwrap()
            .until,
        fenced_until
    );
    assert!(source.fence("other").is_err());
}

#[test]
fn adoption_reconciliation_refuses_foreign_attempt_successor_and_transport() {
    let f = Fixture::new("adopt", None);
    let source = f.client();
    source
        .prepare("attempt", &f.destination.owner, Instant::now() + WINDOW)
        .unwrap();
    source.fence("attempt").unwrap();
    f.commit();
    let until = f
        .state
        .inner
        .lock()
        .unwrap()
        .preparation
        .as_ref()
        .unwrap()
        .until;
    let mut foreign_destination = f.destination.clone();
    foreign_destination.owner = id().unwrap();
    let mut foreign_receipt = f.state.receipt.clone();
    foreign_receipt.identity.manager_id = id().unwrap();
    for (attempt, destination, receipt) in [
        ("other", &f.destination, &f.state.receipt),
        ("attempt", &foreign_destination, &f.state.receipt),
        ("attempt", &f.destination, &foreign_receipt),
    ] {
        assert!(
            Client::adopt(
                &f.state.home,
                receipt.clone(),
                &f.source,
                attempt,
                destination
            )
            .is_err()
        );
        let inner = f.state.inner.lock().unwrap();
        assert_eq!(inner.owner, f.source);
        assert_eq!(inner.preparation.as_ref().unwrap().until, until);
    }
    let successor = f.adopt().unwrap();
    assert_eq!(successor.status().unwrap()["owner"], f.destination.owner);
    assert_eq!(f.state.inner.lock().unwrap().attach_until, until);
}

#[test]
fn a_lost_prepare_reply_cannot_turn_expired_budget_into_success() {
    let f = Fixture::new("prepare", None);
    let source = f.client();
    // Expire the original caller budget after the actual preparation succeeds.
    // The budget has to outlast connecting and sending on a busy host.
    let until = Instant::now() + Duration::from_secs(2);
    *f.replies.expire.lock().unwrap() = Some(until);
    assert!(
        source
            .prepare("attempt", &f.destination.owner, until)
            .is_err()
    );
    let calls = f.replies.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|op| *op == "prepare").count(), 1);
}
