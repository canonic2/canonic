//! Discovery is restricted to explicit fixture roots.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::history::{
    Error, Format, Limits,
    scan::{Discovery, discover},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

fn root() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("private fixture");
    let path = directory.path().canonicalize().expect("fixture path");
    (directory, path)
}

#[cfg(not(feature = "history-zstd"))]
#[test]
fn compressed_rollouts_need_explicit_decoder_support() {
    let (_temp, root) = root();
    let archive = root.join("rollout.jsonl.zst");
    fs::write(&archive, b"unsupported").unwrap();
    let files = discover(&root, Format::Codex, "test", Discovery::default()).unwrap();
    assert!(files.candidates.is_empty());
    assert_eq!(files.skipped, [(archive, Error::Encoding)]);
}

fn write(path: &Path, records: &[Value], day: u64) {
    fs::create_dir_all(path.parent().expect("transcript parent")).expect("fixture directory");
    let mut file = File::create(path).expect("native transcript");
    for record in records {
        writeln!(file, "{record}").expect("fixture write");
    }
    file.flush().expect("flush records");
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + day * 86400))
        .expect("fixed timestamp");
}

fn codex(path: &Path, id: &str, cwd: &Path, text: &str, day: u64) {
    write(
        path,
        &[
            json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":text}}),
        ],
        day,
    );
}

#[test]
fn newest_per_project_and_profile_wins_before_reserving_import_slots() {
    let (_temp, root) = root();
    let sessions = root.join("sessions");
    let project = root.join("project");
    let other = root.join("other");
    let dir = sessions.join("2026/10/12");
    codex(&dir.join("rollout-a.jsonl"), "one", &project, "original", 3);
    codex(&dir.join("rollout-b.jsonl"), "one", &project, "rewound", 3);
    codex(&dir.join("rollout-c.jsonl"), "two", &project, "next", 2);
    codex(
        &dir.join("rollout-d.jsonl"),
        "three",
        &other,
        "wrong project",
        4,
    );
    write(
        &dir.join("child.jsonl"),
        &[
            json!({"type":"session_meta","payload":{"id":"child","cwd":project,"source":{"subagent":"review"}}}),
        ],
        5,
    );
    let catalog = discover(&sessions, Format::Codex, "profile", Discovery::default()).unwrap();
    assert_eq!(catalog.candidates.len(), 3);
    assert_eq!(catalog.skipped.len(), 1);
    assert_eq!(catalog.skipped[0].1, Error::Subagent);
    assert!(!catalog.truncated);
    let pass = catalog.select(1, u64::MAX, |item| item.cwd() == project);
    assert_eq!(pass.deferred, 1);
    assert_eq!(pass.selected.len(), 1);
    let newest = pass.selected[0];
    assert_eq!(pass.bytes, newest.bytes());
    assert_eq!(newest.key().session, "one");
    assert_eq!(
        newest.read(Limits::default()).unwrap().messages[0].text,
        "rewound"
    );
    let imported = BTreeSet::from([newest.key().clone()]);
    let next = catalog.select(1, u64::MAX, |item| {
        item.cwd() == project && !imported.contains(item.key())
    });
    assert_eq!(next.selected[0].key().session, "two");
    assert_eq!(next.deferred, 0);
    assert!(catalog.select(10, 1, |_| true).selected.is_empty());
    let second = discover(&sessions, Format::Codex, "second", Discovery::default()).unwrap();
    assert!(
        second
            .candidates
            .iter()
            .all(|item| !imported.contains(item.key()))
    );
}

#[test]
fn codex_rewind_reads_only_approved_bytes_and_checks_each_predecessor() {
    let (_temp, root) = root();
    let project = root.join("acme");
    let earlier = root.join("rollout-a.jsonl");
    codex(&earlier, "one", &project, "before", 1);
    let inherited = fs::metadata(&earlier).unwrap().len();
    let mut file = File::options().append(true).open(&earlier).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"user_message","message":"abandoned"}})
    )
    .unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    drop(file);
    write(
        &root.join("rollout-b.jsonl"),
        &[
            json!({"type":"session_meta","payload":{"id":"one","cwd":project,
            "history_base":{"thread_id":"one","end_byte_offset":inherited}}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"after"}}),
        ],
        2,
    );
    let catalog = discover(&root, Format::Codex, "p", Discovery::default()).unwrap();
    assert_eq!(catalog.candidates.len(), 1);
    assert_eq!(catalog.superseded.len(), 1);
    let child = &catalog.candidates[0];
    let prior = &catalog.superseded[0];
    let suffix = child.read(Limits::default()).unwrap();
    assert_eq!(suffix.missing_base.unwrap().bytes, inherited);
    let exact = Limits {
        bytes: child.bytes() + inherited,
        records: 4,
        ..Limits::default()
    };
    let full = child.read_with_bases(&[prior], exact).unwrap();
    assert!(full.missing_base.is_none());
    assert_eq!(
        full.messages
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["before", "after"]
    );
    for budget in [
        Limits {
            bytes: exact.bytes - 1,
            ..exact
        },
        Limits {
            records: 3,
            ..exact
        },
    ] {
        assert!(matches!(
            child.read_with_bases(&[prior], budget),
            Err(Error::Limit)
        ));
    }
    assert!(matches!(
        child.read_with_bases(&[], exact),
        Err(Error::Base)
    ));
    assert!(matches!(
        child.read_with_bases(&[child], exact),
        Err(Error::Base)
    ));
    let other = discover(&root, Format::Codex, "another", Discovery::default()).unwrap();
    assert!(matches!(
        child.read_with_bases(&[&other.superseded[0]], exact),
        Err(Error::Base)
    ));
}

#[test]
fn changing_a_selected_file_or_replacing_its_project_invalidates_the_preview() {
    let (_temp, root) = root();
    let path = root.join("rollout.jsonl");
    codex(&path, "one", &root.join("acme"), "original", 1);
    let catalog = discover(&root, Format::Codex, "p", Discovery::default()).unwrap();
    let selected = &catalog.candidates[0];
    codex(&path, "one", &root.join("beta"), "original", 1);
    assert!(matches!(
        selected.read(Limits::default()),
        Err(Error::Changed)
    ));
    codex(&path, "one", &root.join("acme"), "extended reply", 2);
    assert!(matches!(
        selected.read(Limits::default()),
        Err(Error::Changed)
    ));
    fs::remove_file(path).unwrap();
    assert!(matches!(
        selected.read(Limits::default()),
        Err(Error::Changed)
    ));
}

#[test]
fn real_claude_and_pi_layouts_use_recorded_paths_and_skip_child_transcripts() {
    let (_temp, root) = root();
    let project = root.join("Acme");
    let projects = root.join("projects");
    let dir = projects.join("-approximate-name");
    let rows = [json!({"type":"user","cwd":project,"message":{"content":"review"}})];
    write(&dir.join("session.jsonl"), &rows, 1);
    write(&dir.join("session/subagents/agent-worker.jsonl"), &rows, 2);
    let claude = discover(
        &projects,
        Format::ClaudeCode,
        "claude",
        Discovery::default(),
    )
    .unwrap();
    assert_eq!(claude.candidates.len(), 1);
    assert_eq!(claude.candidates[0].cwd(), project);
    assert_eq!(
        claude.candidates[0]
            .read(Limits::default())
            .unwrap()
            .session,
        "session"
    );
    let pi = root.join("sessions");
    write(
        &pi.join("--acme--/2026_uuid.jsonl"),
        &[
            json!({"type":"session","version":3,"id":"uuid","cwd":project}),
            json!({"type":"message","id":"a","parentId":null,"message":{"role":"user","content":"test"}}),
        ],
        1,
    );
    let pi = discover(&pi, Format::Pi, "pi", Discovery::default()).unwrap();
    assert_eq!(pi.candidates[0].cwd(), project);
    assert_eq!(
        pi.candidates[0].read(Limits::default()).unwrap().session,
        "uuid"
    );
}

#[test]
fn a_broken_session_does_not_hide_another_or_consume_its_next_pass() {
    let (_temp, root) = root();
    codex(&root.join("one.jsonl"), "one", &root, "valid", 1);
    let bad = root.join("bad.jsonl");
    codex(&bad, "bad", &root, "bad", 2);
    File::options()
        .append(true)
        .open(bad)
        .unwrap()
        .write_all(b"not json\n")
        .unwrap();
    let catalog = discover(&root, Format::Codex, "p", Discovery::default()).unwrap();
    let first = catalog.select(1, u64::MAX, |_| true);
    assert!(matches!(
        first.selected[0].read(Limits::default()),
        Err(Error::Malformed)
    ));
    let pass = catalog.select(1, u64::MAX, |item| item.key() != first.selected[0].key());
    assert_eq!(
        pass.selected[0].read(Limits::default()).unwrap().session,
        "one"
    );
}

#[test]
fn discovery_reports_exhaustion_and_refuses_unsafe_roots() {
    let (_temp, root) = root();
    codex(&root.join("one.jsonl"), "one", &root, "a", 1);
    codex(&root.join("two.jsonl"), "two", &root, "b", 2);
    let limits = Discovery::default();
    assert!(matches!(
        discover(Path::new("relative"), Format::Codex, "p", limits),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        discover(&root.join("../elsewhere"), Format::Codex, "p", limits),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        discover(
            &root,
            Format::Codex,
            "p",
            Discovery {
                entries: 1,
                ..limits
            }
        ),
        Err(Error::Limit)
    ));
    let capped = discover(&root, Format::Codex, "p", Discovery { files: 1, ..limits }).unwrap();
    assert!(capped.truncated);
    assert_eq!(capped.candidates[0].key().session, "two");
    let short = discover(&root, Format::Codex, "p", Discovery { bytes: 5, ..limits }).unwrap();
    assert!(short.truncated);
    assert!(short.candidates.is_empty());
    assert_eq!(short.skipped[0].1, Error::Limit);
}

#[cfg(unix)]
#[test]
fn linked_files_and_directories_never_contribute_conversations() {
    use std::os::unix::fs::symlink;
    let (_temp, root) = root();
    let outside = root.join("outside");
    let inside = root.join("inside");
    let real = outside.join("one.jsonl");
    codex(&real, "one", &root, "private", 1);
    fs::create_dir(&inside).unwrap();
    symlink(&outside, inside.join("nested")).unwrap();
    symlink(&real, inside.join("linked.jsonl")).unwrap();
    let found = discover(&inside, Format::Codex, "p", Discovery::default()).unwrap();
    assert!(found.candidates.is_empty());
    assert_eq!(found.skipped.len(), 2);
    assert!(matches!(
        discover(
            &inside.join("nested"),
            Format::Codex,
            "p",
            Discovery::default()
        ),
        Err(Error::Unavailable)
    ));
}
