//! Copy a persisted Pi conversation without switching the original child.
#![cfg(all(unix, feature = "relay", feature = "sessions"))]
use canonic_agent_kit::{
    pi::sessions::{
        Choice, Identity, Outcome,
        copy::{self, Preset},
    },
    relay::Result,
    sessions::Limits,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const SOURCE: &str = concat!(
    "{\"type\":\"session\",\"id\":\"original\",\"cwd\":\"/source\"}\n",
    "{\"id\":\"u1\",\"text\":\"first\"}\n",
    "{\"id\":\"u2\",\"text\":\"later\"}\n"
);

fn boundary() -> Choice {
    Choice {
        entry: "u2".into(),
        text: "later".into(),
    }
}

struct Case {
    _home: tempfile::TempDir,
    root: PathBuf,
    source: Identity,
    directory: PathBuf,
}

impl Case {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("temporary profile");
        let root = home.path().canonicalize().expect("physical path");
        let source = root.join("source session.jsonl");
        fs::write(&source, SOURCE).expect("original session");
        let source = Identity {
            session: "original".into(),
            file: Some(source.to_str().expect("session path").into()),
        };
        let directory = root.join("private sessions");
        fs::create_dir(&directory).expect("session directory");
        fs::create_dir(root.join("other workspace")).expect("destination");
        Self {
            _home: home,
            root,
            source,
            directory,
        }
    }

    fn command(&self, scenario: &str) -> Command {
        let path = env::var_os("PATH").expect("test PATH");
        let node = env::split_paths(&path)
            .map(|p| p.join("node"))
            .find(|p| p.is_absolute() && p.is_file())
            .expect("Node for Pi");
        let mut cmd = Command::new(node);
        cmd.env_clear()
            .env("HOME", &self.root)
            .env("SCENARIO", scenario)
            .current_dir(self.root.join("other workspace"))
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi-copy.mjs"))
            .arg("--offline");
        cmd
    }

    fn run(
        &self,
        command: Command,
        before: Option<Choice>,
        preset: Preset,
        limits: Limits,
    ) -> Result<Outcome> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(copy::create(
                command,
                &self.source,
                &self.directory,
                before,
                preset,
                limits,
            ))
    }

    fn copy(&self, scenario: &str, before: Option<Choice>) -> Result<Outcome> {
        self.run(self.command(scenario), before, Preset::Minimal, limits())
    }

    fn log(&self) -> String {
        fs::read_to_string(self.directory.join("requests")).expect("requests on independent child")
    }

    fn preserved(&self) {
        assert_eq!(
            fs::read_to_string(self.source.file.as_ref().expect("source path"))
                .expect("source file"),
            SOURCE
        );
    }
}

fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(15)),
        ..Limits::default()
    }
}

#[test]
fn independent_copy_retains_all_entries_and_respects_the_selected_launch() {
    for (scenario, preset) in [
        ("normal", Preset::Minimal),
        ("configured", Preset::Configured),
    ] {
        let case = Case::new();
        let Outcome::Changed { identity, draft } = case
            .run(case.command(scenario), None, preset, limits())
            .unwrap()
        else {
            panic!("copy cancelled")
        };
        assert_eq!(identity.session, "snapshot");
        assert!(draft.is_none());
        assert_eq!(case.log(), "get_state\n");
        let copy = fs::read_to_string(identity.file.unwrap()).unwrap();
        assert!(copy.ends_with(SOURCE.split_once('\n').unwrap().1));
        case.preserved();
    }
}

#[test]
fn historical_copy_forks_on_the_new_child_and_returns_the_unsent_text() {
    let case = Case::new();
    let Outcome::Changed { identity, draft } = case.copy("normal", Some(boundary())).unwrap()
    else {
        panic!("copy cancelled")
    };
    assert_eq!(identity.session, "branch");
    assert_eq!(draft.unwrap().text, "later");
    let branch = fs::read_to_string(identity.file.unwrap()).unwrap();
    assert!(branch.contains("first") && !branch.contains("later"));
    assert_eq!(
        case.log(),
        "get_state\nget_state\nget_fork_messages\nfork\nget_state\n"
    );
    assert!(case.directory.join("snapshot.jsonl").exists());
    case.preserved();
}

#[test]
fn cancellation_and_lost_receipts_do_not_adopt_or_automatically_retry() {
    let case = Case::new();
    assert!(matches!(
        case.copy("cancel", Some(boundary())),
        Ok(Outcome::Cancelled)
    ));
    assert!(case.directory.join("snapshot.jsonl").exists());
    case.preserved();
    let lost = Case::new();
    assert!(lost.copy("lost", Some(boundary())).is_err());
    assert_eq!(lost.log().lines().filter(|msg| *msg == "fork").count(), 1);
    lost.preserved();
}

#[test]
fn stale_choice_fails_before_a_second_branch_is_created() {
    let case = Case::new();
    let stale = Choice {
        text: "a different message".into(),
        ..boundary()
    };
    assert!(case.copy("normal", Some(stale)).is_err());
    assert_eq!(case.log(), "get_state\nget_state\nget_fork_messages\n");
    case.preserved();
}

#[test]
fn excludes_unverified_files_dialogs_and_concurrent_writes() {
    for scenario in [
        "same",
        "outside",
        "bad-id",
        "bad-parent",
        "bad-cwd",
        "link",
        "question",
        "mutated",
    ] {
        let case = Case::new();
        let err = case.copy(scenario, None).err().expect("expected rejection");
        assert!(!err.message.contains("sensitive") && !err.message.contains("source session"));
        assert_eq!(case.log(), "get_state\n");
        if scenario != "mutated" {
            case.preserved();
        }
    }
}

#[test]
fn refuses_invalid_launch_options_or_stale_source_before_creating_any_files() {
    let mut case = Case::new();
    for flag in [
        "--no-session",
        "--session-id=private",
        "-r",
        "--continue",
        "--fork",
        "--mode",
        "--extension",
        "--session-dir",
        "--",
    ] {
        let mut command = case.command("normal");
        command.arg(flag);
        assert!(case.run(command, None, Preset::Minimal, limits()).is_err());
    }
    let zero = Limits {
        timeout: Some(Duration::ZERO),
        ..limits()
    };
    assert!(
        case.run(case.command("normal"), None, Preset::Minimal, zero)
            .is_err()
    );
    case.source.session = "stale".into();
    assert!(case.copy("normal", None).is_err());
    assert!(case.directory.read_dir().unwrap().next().is_none());
    case.preserved();
}
