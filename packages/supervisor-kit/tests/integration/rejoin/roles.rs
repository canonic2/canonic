//! The re-executed worker, helper and application, and how tests watch them.

use super::super::fixtures::{self, ChildGuard, wait};
use canonic_supervisor_kit::{
    endpoint::{Lease, Root},
    rejoin::{
        Custody, Failure, Helper, Options, Process, Reason, Registration, Report, Session, Target,
    },
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

pub(super) fn never() -> bool {
    false
}

pub(super) fn target(key: &str) -> Target {
    Target::new(key, "acme-policy-1").unwrap()
}

pub(super) fn slot(root: &Root, key: &str, suffix: &str) -> PathBuf {
    root.path().join(format!("rejoin-{key}.{suffix}"))
}

/// How a fixture helper behaves.
#[derive(Clone, Copy)]
pub(super) struct Setup {
    pub window: Duration,
    /// How many stop requests its application survives.
    pub refusals: u32,
    /// Whether its application exits as soon as it starts.
    pub brief: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(20),
            refusals: 0,
            brief: false,
        }
    }
}

/// Start a detached helper the way a product would.
pub(super) fn helper(root: &Root, key: &str, setup: Setup) -> ChildGuard {
    let mut spawn = fixtures::spawn(root);
    let millis = setup.window.as_millis().to_string();
    spawn.environment = vec![
        ("ACME_ROOT".into(), root.path().into()),
        ("ACME_MODE".into(), "rejoin-helper".into()),
        ("ACME_KEY".into(), key.into()),
        ("ACME_WINDOW".into(), millis.into()),
        ("ACME_REFUSALS".into(), setup.refusals.to_string().into()),
        ("ACME_BRIEF".into(), setup.brief.to_string().into()),
    ];
    let executable = std::env::current_exe().unwrap();
    ChildGuard(spawn.start_detached_from(&executable).unwrap())
}

/// Start a helper and take the first controller generation.
pub(super) fn armed(lease: &Lease, root: &Root, key: &str, setup: Setup) -> (ChildGuard, Session) {
    let helper = helper(root, key, setup);
    let session = Registration::new(lease, target(key))
        .unwrap()
        .publish(helper.0.id(), soon(), &never)
        .unwrap()
        .arm(soon())
        .unwrap();
    (helper, session)
}

/// Start a worker process that parks once it reaches `stage`, and return the
/// controller generation it saw.
pub(super) fn worker(root: &Root, stage: &str) -> (ChildGuard, u64) {
    let reached = root.path().join("reached");
    let _ = fs::remove_file(&reached);
    let worker = fixtures::child(root, &format!("rejoin-worker-{stage}"));
    let generation = wait(|| fs::read_to_string(&reached).ok()?.trim().parse().ok());
    (worker, generation)
}

/// The outcomes and generations a helper has reported so far.
pub(super) fn reports(root: &Root, key: &str) -> Vec<(String, u64)> {
    let text = fs::read_to_string(root.path().join(format!("{key}.reports"))).unwrap_or_default();
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| {
            let report: Value = serde_json::from_str(line).unwrap();
            (
                report["outcome"].as_str().unwrap().into(),
                report["generation"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[track_caller]
pub(super) fn reported(root: &Root, key: &str, outcome: &str, generation: u64) {
    wait(|| {
        reports(root, key)
            .contains(&(outcome.into(), generation))
            .then_some(())
    });
}

/// The applications every helper beneath the root has launched, in order.
pub(super) fn launches(root: &Root) -> Vec<u32> {
    fs::read_to_string(root.path().join("launches"))
        .unwrap_or_default()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

#[track_caller]
pub(super) fn gone(pid: u32) {
    wait(|| Process::observe(pid).unwrap().is_none().then_some(()));
}

fn append(path: &Path, line: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

pub(crate) fn entry(root: &Root, mode: &str) {
    match mode {
        "rejoin-application" => application(root),
        "rejoin-helper" => run_helper(root),
        "rejoin-worker-unwritable" => unwritable(root),
        _ => run_worker(root, mode.strip_prefix("rejoin-worker-").unwrap()),
    }
}

/// Outlive everything except a stop, a kill or the end of the test's root.
fn application(root: &Root) {
    if std::env::var("ACME_BRIEF").unwrap() == "true" {
        return;
    }
    let until = Instant::now() + Duration::from_secs(60);
    while root.path().exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Retained {
    child: Child,
    refusals: u32,
}

impl Custody for Retained {
    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn evidence(&mut self) -> Value {
        json!({"native": self.child.id()})
    }

    fn stop(&mut self, _: Reason, _: Instant) -> bool {
        if self.refusals > 0 {
            self.refusals -= 1;
            return false;
        }
        let _ = self.child.kill();
        self.child.wait().is_ok()
    }
}

fn run_helper(root: &Root) {
    let variable = |name| std::env::var(name).unwrap();
    let key = variable("ACME_KEY");
    let options = Options {
        startup: Duration::from_secs(5),
        window: Duration::from_millis(variable("ACME_WINDOW").parse().unwrap()),
        check: Duration::from_millis(20),
        ..Options::default()
    };
    let helper = Helper::start(root, target(&key), options).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fixtures::entry", "--nocapture"])
        .env("ACME_MODE", "rejoin-application")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    append(&root.path().join("launches"), &child.id().to_string());
    let application = child.id();
    let mut custody = Retained {
        child,
        refusals: variable("ACME_REFUSALS").parse().unwrap(),
    };
    let log = root.path().join(format!("{key}.reports"));
    let mut observe = |report: Report| append(&log, &serde_json::to_string(&report).unwrap());
    helper.run(application, &mut custody, &mut observe).unwrap();
}

fn run_worker(root: &Root, stage: &str) {
    let lease = Lease::acquire(root, Duration::from_secs(5)).unwrap();
    let reached = |generation: u64| {
        fs::write(root.path().join("reached"), format!("{generation}\n")).unwrap();
    };
    let park = || -> ! {
        loop {
            std::thread::park();
        }
    };
    if stage == "armed" {
        let (_helper, session) = armed(&lease, root, "acme", Setup::default());
        reached(session.report().generation);
        park();
    }
    let _session = Registration::new(&lease, target("acme"))
        .unwrap()
        .rejoin(soon(), &never, |evidence| {
            if stage == "joining" {
                reached(evidence.generation);
                park();
            }
            true
        })
        .inspect(|session| reached(session.report().generation))
        .unwrap();
    park();
}

/// Publish under a file-size limit that fails every write, and report which
/// failure came back through the exit status.
fn unwritable(root: &Root) {
    let lease = Lease::acquire(root, Duration::from_secs(5)).unwrap();
    let helper = std::env::var("ACME_HELPER").unwrap().parse().unwrap();
    let result = Registration::new(&lease, target("acme"))
        .unwrap()
        .publish(helper, soon(), &never);
    let refused = matches!(
        result,
        Err(Failure::Kit(canonic_supervisor_kit::Error::Io(_)))
    );
    std::process::exit(if refused { 75 } else { 76 });
}

pub(super) fn run_unwritable(root: &Root, helper: u32) -> Option<i32> {
    let mut worker = ChildGuard(
        Command::new("/bin/sh")
            .args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$0" "$@""#])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "fixtures::entry", "--nocapture"])
            .env("ACME_ROOT", root.path())
            .env("ACME_MODE", "rejoin-worker-unwritable")
            .env("ACME_HELPER", helper.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait(|| worker.0.try_wait().unwrap()).code()
}
