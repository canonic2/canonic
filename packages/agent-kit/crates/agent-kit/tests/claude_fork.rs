#![cfg(feature = "relay")]

use canonic_agent_kit::claude::fork::{Error, Job, Limits, Step};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[path = "claude_fork/rewind.rs"]
mod rewind;

const PARENT: &str = "00000000-0000-4000-8000-000000000001";
const CHILD: &str = "00000000-0000-4000-8000-000000000002";
const SCOPE: &str = "-tmp-acme";

fn name(id: &str) -> String {
    format!("{id}.jsonl")
}

struct Fixture {
    _root: TempDir,
    project: PathBuf,
    now: Instant,
}

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let root = tempfile::tempdir().expect("create isolated Claude home");
        let project = root
            .path()
            .canonicalize()
            .expect("resolve Claude home")
            .join("projects")
            .join(SCOPE);
        fs::create_dir_all(&project).expect("create project directory");
        fs::write(project.join(name(PARENT)), bytes).expect("seed parent session");
        Self {
            _root: root,
            project,
            now: Instant::now(),
        }
    }

    fn job(&self) -> Job<(), ()> {
        Job::begin(&self.project, PARENT, Limits::T3, self.now, (), ()).expect("begin fork")
    }

    fn start(&self) -> (Job<(), ()>, PathBuf) {
        let mut job = self.job();
        let Step::Start { home } = job.step(self.now).expect("stage parent") else {
            panic!("expected a short source");
        };
        (job, home)
    }

    fn only_parent(&self) {
        let entries: Vec<_> = fs::read_dir(&self.project)
            .expect("list project sessions")
            .map(|entry| entry.expect("read project entry").path())
            .collect();
        assert_eq!(entries, [self.project.join(name(PARENT))]);
    }
}

fn staged(home: &Path, id: &str) -> PathBuf {
    home.join("projects").join(SCOPE).join(name(id))
}

#[test]
fn a_slow_fork_keeps_its_provider_and_releases_checkout_without_relaunching() {
    let payload = b"{\"type\":\"user\"}\n".repeat(170_000);
    let f = Fixture::new(&payload);
    let session = Arc::new(());
    let checkout = Arc::new(());
    let mut job = Job::begin(
        &f.project,
        PARENT,
        Limits::T3,
        f.now,
        Arc::clone(&session),
        Arc::clone(&checkout),
    )
    .unwrap();
    let first = job.step(f.now).unwrap();
    assert_eq!(first, Step::Copying { bytes: 256 * 1024 });
    assert_eq!(Arc::strong_count(&checkout), 2);
    let after = f.now + Duration::from_secs(35);
    let home = loop {
        match job.step(after).unwrap() {
            Step::Copying { .. } => {}
            Step::Start { home } => break home,
            Step::Waiting => panic!("missed worker start"),
        }
    };
    assert_eq!(Arc::strong_count(&checkout), 1);
    assert_eq!(Arc::strong_count(&session), 2);
    assert_eq!(fs::read(staged(&home, PARENT)).unwrap(), payload);
    fs::write(staged(&home, PARENT), "worker edited the staged source").unwrap();
    assert_eq!(fs::read(f.project.join(name(PARENT))).unwrap(), payload);
    let later = f.now + Duration::from_secs(130);
    assert_eq!(job.step(later).unwrap(), Step::Waiting);
    assert_eq!(Arc::strong_count(&session), 2);
    fs::write(staged(&home, CHILD), "complete").unwrap();
    let child = job.publish(CHILD, later).unwrap();
    assert!(child.checkout.is_none());
    assert!(Arc::ptr_eq(&child.session, &session));
    assert_eq!(fs::read(child.transcript).unwrap(), b"complete");
    assert!(!home.exists());
}

#[test]
fn cancel_during_copy_and_timeout_after_worker_output_leave_no_orphans() {
    let f = Fixture::new(&vec![b'x'; 300_000]);
    let mut job = f.job();
    assert!(matches!(job.step(f.now).unwrap(), Step::Copying { .. }));
    job.cancel().unwrap();
    f.only_parent();

    let f = Fixture::new(b"parent");
    for _ in 0..5 {
        let (mut job, home) = f.start();
        fs::write(staged(&home, CHILD), b"incomplete").unwrap();
        assert_eq!(job.step(f.now + Limits::T3.deadline), Err(Error::Timeout));
        assert_eq!(job.step(f.now), Err(Error::Inactive));
        assert_eq!(job.publish(CHILD, f.now).err(), Some(Error::Inactive));
        f.only_parent();
    }
    let (job, home) = f.start();
    fs::write(staged(&home, CHILD), "readback pending").unwrap();
    assert_eq!(
        job.publish(CHILD, f.now + Limits::T3.deadline).err(),
        Some(Error::Timeout)
    );
    f.only_parent();
}

#[test]
fn bad_worker_results_and_late_collisions_never_replace_a_conversation() {
    let f = Fixture::new(b"parent");
    for invalid in ["../session", "bad", CHILD, PARENT] {
        let (job, home) = f.start();
        fs::write(staged(&home, CHILD), []).unwrap();
        assert_eq!(job.publish(invalid, f.now).err(), Some(Error::Unavailable));
        f.only_parent();
    }
    let (job, home) = f.start();
    fs::write(staged(&home, CHILD), b"fork").unwrap();
    let other = f.project.join(name(CHILD));
    fs::write(&other, "another session").unwrap();
    assert_eq!(job.publish(CHILD, f.now).err(), Some(Error::Conflict));
    assert!(!home.exists());
    assert_eq!(fs::read(other).unwrap(), b"another session");
    assert_eq!(fs::read(f.project.join(name(PARENT))).unwrap(), b"parent");
}

#[test]
fn enforce_limits_before_copying_and_again_before_publication() {
    let f = Fixture::new(b"parent");
    let start = |limit| {
        Job::begin(
            &f.project,
            PARENT,
            Limits {
                bytes: limit,
                ..Limits::T3
            },
            f.now,
            (),
            (),
        )
    };
    assert_eq!(start(5).err(), Some(Error::Limit));
    f.only_parent();
    let mut job = start(6).unwrap();
    let Step::Start { home } = job.step(f.now).unwrap() else {
        panic!("missing copy")
    };
    fs::write(staged(&home, CHILD), "too large").unwrap();
    assert_eq!(job.publish(CHILD, f.now).err(), Some(Error::Limit));
    f.only_parent();
    let mut shrinking = start(6).unwrap();
    fs::write(f.project.join(name(PARENT)), "short").unwrap();
    assert_eq!(shrinking.step(f.now), Err(Error::Unavailable));
    assert_eq!(shrinking.step(f.now), Err(Error::Inactive));
    drop(shrinking);
    f.only_parent();
}

#[cfg(unix)]
#[test]
fn worker_output_must_be_an_independent_private_file() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::new(b"parent");
    for hard in [false, true] {
        let (job, home) = f.start();
        assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o077, 0);
        let parent = f.project.join(name(PARENT));
        let output = staged(&home, CHILD);
        if hard {
            fs::hard_link(parent, output).unwrap();
        } else {
            symlink(parent, output).unwrap();
        }
        assert_eq!(job.publish(CHILD, f.now).err(), Some(Error::Unavailable));
        f.only_parent();
    }
}

#[cfg(unix)]
mod sdk {
    use super::{Fixture, PARENT, name};
    use std::{
        env, fs,
        path::{Path, PathBuf},
        process::Command,
        time::Instant,
    };

    fn run(home: &Path, mode: &str) -> String {
        let runtime =
            PathBuf::from(env::var_os("AGENT_KIT_LIVE_RUNTIME").expect("absolute Node path"));
        let sdk = PathBuf::from(env::var_os("AGENT_KIT_CLAUDE_SDK").expect("absolute SDK module"));
        assert!(runtime.is_absolute() && sdk.is_absolute());
        let script = home.join("worker.mjs");
        fs::write(&script, include_str!("fixtures/claude-fork.mjs")).expect("write fork worker");
        let output = Command::new(runtime)
            .env_clear()
            .env("HOME", home)
            .env("CLAUDE_CONFIG_DIR", home)
            .current_dir(home)
            .arg("--permission")
            .arg(format!(
                "--allow-fs-read={}",
                sdk.parent().expect("SDK package directory").display()
            ))
            .arg(format!("--allow-fs-read={}", home.display()))
            .arg(format!("--allow-fs-write={}", home.display()))
            .arg(script)
            .arg(sdk)
            .args([PARENT, mode])
            .output()
            .expect("launch fork worker");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("UTF-8 fork result")
    }

    #[test]
    #[ignore = "needs reviewed Node and Claude Agent SDK installations"]
    fn native_sdk_forks_at_a_message_and_reads_the_published_session() {
        use canonic_agent_kit::claude::rewind;
        let mut bytes = Vec::new();
        let mut previous = None;
        for (index, text) in ["first", "second"].into_iter().enumerate() {
            let uuid = format!("00000000-0000-4000-8000-00000000001{index}");
            let row = serde_json::json!({
                "parentUuid": previous, "uuid": uuid, "sessionId": PARENT,
                "type": "user", "message": {"role":"user", "content":text},
                "isSidechain":false, "cwd":"/tmp/acme", "userType":"external",
                "timestamp": format!("2026-12-01T12:00:0{index}.000Z")
            });
            serde_json::to_writer(&mut bytes, &row).unwrap();
            bytes.push(b'\n');
            previous = Some(uuid);
        }
        let f = Fixture::new(&bytes);
        let (job, home) = f.start();
        let child = run(&home, "fork");
        let published = job.publish(&child, Instant::now()).unwrap();
        assert_eq!(published.transcript, f.project.join(name(&child)));
        assert!(!home.exists());
        let profile = f.project.parent().unwrap().parent().unwrap();
        let native_id = run(profile, &child);
        let mapped = rewind::cursor(
            &child,
            "00000000-0000-4000-8000-000000000010",
            rewind::Limits::default(),
            |session| {
                assert_eq!(session, child);
                fs::File::open(&published.transcript).map(Some)
            },
        )
        .unwrap();
        assert_eq!(mapped.as_deref(), Some(native_id.as_str()));
        assert_ne!(native_id, "");
        println!("The copied parent message resolved to the SDK's published child entry.");
        assert_eq!(fs::read(f.project.join(name(PARENT))).unwrap(), bytes);
    }
}
