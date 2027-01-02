use canonic_driver_kit::{
    desktop::{
        Action, Assurance, Backend, Control, Mode, Plan, Session, Snapshot, State, Strategy,
        native::{Native, Platform},
    },
    element::{Element, Selector},
    error::{Error, Result},
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    num::NonZeroU32,
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

#[cfg(feature = "diagnostics")]
mod diagnostics;
#[cfg(target_os = "macos")]
mod macos;

fn plan() -> Plan {
    Plan {
        path: std::env::temp_dir().join("Acme.app"),
        application: "com.example.acme".into(),
        strategy: Strategy::AgentHandoff {
            agent: std::env::temp_dir().join("Acme Agent.app"),
        },
        mode: Mode::Invisible,
        assurance: Assurance::Monitored,
    }
}

fn refused(backend: impl Backend, request: Plan) -> String {
    Session::open(backend, request).err().unwrap().code
}

#[cfg(unix)]
#[test]
fn desktop_private_pipe_checks_isolation_and_never_replays_lost_input() {
    use std::{io::Write, process::Stdio};
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    let helper = |scenario: &str| {
        let mut command = Command::new("python3");
        command
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/integration/desktop/pipe.py"
            ))
            .arg(&dir)
            .arg(scenario);
        command
    };
    let native = |scenario: &str| {
        Native::new(
            Platform::IsolatedHost,
            helper(scenario),
            dir.join("lease"),
            Duration::from_secs(5),
        )
    };
    let mut request = plan();
    request.strategy = Strategy::SeparateSession;
    request.assurance = Assurance::Enforced;
    assert_eq!(
        refused(native("downgrade"), request.clone()),
        "CAPABILITY_UNAVAILABLE"
    );
    assert_eq!(
        std::fs::read(dir.join("downgrade")).unwrap(),
        b"admit\nclose\n"
    );
    let mut session = Session::open(native("lost"), request.clone()).unwrap();
    assert_eq!(refused(native("duplicate"), request.clone()), "TARGET_BUSY");
    let button = selector(json!({"role":"button","name":"Acme"}));
    assert_eq!(
        session.act(&button, &Action::Press {}).unwrap_err().code,
        "INPUT_UNCERTAIN"
    );
    assert_eq!(session.observe().unwrap_err().code, "SESSION_STOPPED");
    assert!(session.close().is_err());
    assert_eq!(
        std::fs::read(dir.join("lost")).unwrap(),
        b"admit\nopen\nobserve\nact\n"
    );
    let mut session = Session::open(native("uncertain"), request.clone()).unwrap();
    assert_eq!(
        session.act(&button, &Action::Press {}).unwrap_err().code,
        "INPUT_UNCERTAIN"
    );
    assert_eq!(session.observe().unwrap_err().code, "SESSION_STOPPED");
    session.close().unwrap();
    assert_eq!(
        std::fs::read(dir.join("uncertain")).unwrap(),
        b"admit\nopen\nobserve\nact\nclose\n"
    );

    // Simulate a manager disappearing while its helper is still retiring.
    let mut owner = helper("disconnect")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let open = json!({"op":"open","lease":dir.join("lease.owner")});
    writeln!(owner.stdin.take().unwrap(), "{open}").unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !dir.join("closing").exists() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(refused(native("second"), request.clone()), "TARGET_BUSY");
    std::fs::write(dir.join("release"), []).unwrap();
    assert!(owner.wait().unwrap().success());
    drop(Session::open(native("drop"), request).unwrap());
    assert_eq!(
        std::fs::read(dir.join("drop")).unwrap(),
        b"admit\nopen\nclose\n"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn selector(value: Value) -> Element {
    serde_json::from_value::<Selector>(value)
        .unwrap()
        .element()
        .unwrap()
}

fn state() -> State {
    State {
        pid: NonZeroU32::new(42).unwrap(),
        active: Some(false),
        visible: Some(false),
        dock: Some(false),
        breached: false,
    }
}

fn control(role: &str, name: &str, parent: Option<usize>) -> Control {
    Control {
        parent,
        role: role.into(),
        native_role: role.into(),
        name: name.into(),
        identifier: String::new(),
        value: None,
        enabled: true,
        protected: false,
    }
}

fn screen() -> Snapshot {
    Snapshot {
        state: state(),
        complete: true,
        controls: vec![
            control("dialog", "Acme", None),
            control("button", "/OK/", Some(0)),
            control("dialog", "Settings", None),
            control("button", "/OK/", Some(2)),
        ],
    }
}

#[derive(Default)]
struct Calls {
    input: Cell<usize>,
    closed: Cell<usize>,
}

struct Stub {
    initial: State,
    snapshot: Snapshot,
    after_input: State,
    calls: Rc<Calls>,
}

impl Stub {
    fn new(calls: &Rc<Calls>) -> Self {
        Self {
            initial: state(),
            snapshot: screen(),
            after_input: state(),
            calls: calls.clone(),
        }
    }
}

impl Backend for Stub {
    fn admit(&self, _: &Plan) -> Result<()> {
        Ok(())
    }
    fn open(&mut self, _: &Plan) -> Result<State> {
        Ok(self.initial.clone())
    }
    fn observe(&mut self) -> Result<Snapshot> {
        Ok(self.snapshot.clone())
    }
    fn perform(&mut self, index: usize, _: &Action) -> Result<State> {
        assert_eq!(index, 3);
        self.calls.input.set(self.calls.input.get() + 1);
        Ok(self.after_input.clone())
    }
    fn close(&mut self) -> Result<()> {
        self.calls.closed.set(self.calls.closed.get() + 1);
        Ok(())
    }
}

#[test]
fn desktop_selection_is_literal_scoped_and_complete() {
    let calls = Rc::new(Calls::default());
    let mut session = Session::open(Stub::new(&calls), plan()).unwrap();
    let all = selector(json!({"role":"button", "name":"/OK/"}));
    assert_eq!(
        session.act(&all, &Action::Press {}).unwrap_err().code,
        "AMBIGUOUS_ELEMENT"
    );
    let button = selector(
        json!({"role":"button", "name":"/OK/", "within":[{"role":"dialog","name":"Settings"}]}),
    );
    session.act(&button, &Action::Press {}).unwrap();
    assert_eq!(session.read(&button).unwrap().parent, Some(2));
    assert_eq!(
        session.capture("/OK/").unwrap_err().code,
        "ELEMENT_NOT_FOUND"
    );
    assert_eq!(
        session.capture("Settings").unwrap_err().code,
        "CAPABILITY_UNAVAILABLE"
    );
    assert_eq!(
        session.changed(&screen(), Instant::now()).unwrap_err().code,
        "CONDITION_TIMEOUT"
    );
    session.close().unwrap();
    assert_eq!(calls.input.get(), 1);
    assert_eq!(calls.closed.get(), 1);
    let mut partial = screen();
    partial.complete = false;
    assert_eq!(partial.resolve(&button).unwrap_err().code, "INCONCLUSIVE");
    partial.complete = true;
    partial.controls[3].parent = Some(3);
    assert_eq!(
        partial.resolve(&all).unwrap_err().code,
        "INVALID_OBSERVATION"
    );
}

#[test]
fn desktop_does_not_touch_protected_or_replaced_controls() {
    let calls = Rc::new(Calls::default());
    let mut host = Stub::new(&calls);
    let mut field = control("textbox", "", None);
    field.protected = true;
    host.snapshot.controls.push(field);
    let mut session = Session::open(host, plan()).unwrap();
    let field = selector(json!({"role":"textbox"}));
    assert_eq!(session.read(&field).unwrap_err().code, "PROTECTED_VALUE");
    assert!(
        session
            .act(
                &field,
                &Action::SetValue {
                    value: "Acme".into()
                }
            )
            .is_err()
    );
    drop(session);
    let mut host = Stub::new(&calls);
    host.snapshot.state.pid = NonZeroU32::new(43).unwrap();
    let mut session = Session::open(host, plan()).unwrap();
    assert_eq!(session.observe().unwrap_err().code, "STALE_TARGET");
    assert!(session.observe().is_err());
    drop(session);
    assert_eq!(calls.input.get(), 0);
    assert_eq!(calls.closed.get(), 2);
}

#[test]
fn desktop_startup_and_delayed_violations_fail_closed() {
    let calls = Rc::new(Calls::default());
    for initial in [
        State {
            dock: None,
            ..state()
        },
        State {
            active: Some(true),
            ..state()
        },
        State {
            visible: Some(true),
            ..state()
        },
        State {
            breached: true,
            ..state()
        },
    ] {
        let mut host = Stub::new(&calls);
        host.initial = initial;
        assert!(Session::open(host, plan()).is_err());
    }
    let mut host = Stub::new(&calls);
    host.after_input.breached = true;
    let mut session = Session::open(host, plan()).unwrap();
    let button = selector(json!({"role":"button","nth":2}));
    assert_eq!(
        session.act(&button, &Action::Press {}).unwrap_err().code,
        "INPUT_UNCERTAIN"
    );
    assert_eq!(
        session.act(&button, &Action::Press {}).unwrap_err().code,
        "SESSION_STOPPED"
    );
    assert_eq!(calls.input.get(), 1);
    drop(session);
    assert_eq!(calls.closed.get(), 5);
}

#[test]
fn desktop_adapter_admission_precedes_any_launch() {
    let lock = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for platform in [Platform::Mac, Platform::Linux, Platform::Windows] {
        let native = Native::new(
            platform,
            Command::new("unreachable"),
            lock.clone(),
            Duration::from_secs(1),
        );
        let mut request = plan();
        request.assurance = Assurance::Enforced;
        assert_eq!(refused(native, request), "CAPABILITY_UNAVAILABLE");
    }
    assert!(!lock.exists());
    assert!(serde_json::from_value::<Action>(json!({"kind":"press","foreground":true})).is_err());
    let mut request = plan();
    request.strategy = Strategy::Attach {
        pid: NonZeroU32::new(43).unwrap(),
    };
    assert_eq!(refused(Stub::new(&Rc::default()), request), "STALE_TARGET");
}

#[test]
fn desktop_lease_excludes_concurrent_managers_and_survives_release() -> Result<()> {
    let lock = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let lease = std::fs::File::create_new(&lock).map_err(|_| Error::invalid("lease file"))?;
    lease.try_lock().unwrap();
    let native = Native::new(
        Platform::Mac,
        Command::new("unreachable"),
        lock.clone(),
        Duration::from_secs(1),
    );
    assert_eq!(refused(native, plan()), "TARGET_BUSY");
    drop(lease);
    let native = Native::new(
        Platform::Mac,
        Command::new(lock.with_extension("absent")),
        lock.clone(),
        Duration::from_secs(1),
    );
    assert_eq!(refused(native, plan()), "DESKTOP_DISCONNECTED");
    std::fs::remove_file(lock).unwrap();
    Ok(())
}
