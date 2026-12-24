//! Codex metadata sources are optional and scoped to an explicit host instance.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::history::{
    Error, Format,
    scan::{CodexIndex, Discovery, Key, discover},
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn profile() -> (tempfile::TempDir, PathBuf, CodexIndex) {
    let dir = tempfile::tempdir().expect("profile");
    let home = dir.path().canonicalize().expect("path");
    let index = CodexIndex::new(&home, "test").expect("profile index");
    (dir, home, index)
}

fn key() -> Key {
    Key {
        format: Format::Codex,
        instance: "test".into(),
        session: "same".into(),
    }
}

fn state() -> serde_json::Value {
    json!({
        "local-projects":{"p":{"rootPaths":["", "first", "second"]}},
        "thread-project-assignments":{
            "same":{"projectKind":"local","projectId":"p"},
            "remote":{"projectKind":"remote","projectId":"p"}
        }
    })
}

#[test]
fn tail_renames_skip_partial_invalid_and_blank_records_and_check_the_profile() {
    let (_dir, home, mut index) = profile();
    let path = home.join("session_index.jsonl");
    let older = json!({"id":"same","thread_name":"old"});
    let recent = json!({"id":"same","thread_name":"  updated ✓ "});
    let empty = json!({"id":"same","thread_name":" "});
    let tail = format!("{recent}\nno JSON\n{empty}\n");
    fs::write(&path, format!("{older}\n{tail}")).unwrap();
    index.read_titles(4096).unwrap();
    assert_eq!(index.title(&key()), Some("updated ✓"));
    assert!(
        index
            .title(&Key {
                instance: "other".into(),
                ..key()
            })
            .is_none()
    );
    assert!(
        index
            .title(&Key {
                format: Format::Pi,
                ..key()
            })
            .is_none()
    );
    index.read_titles(tail.len() as u64).unwrap();
    assert_eq!(index.title(&key()), Some("updated ✓"));
    index.read_titles(tail.len() as u64 - 1).unwrap();
    assert!(index.title(&key()).is_none());
    fs::write(&path, format!("{recent}")).unwrap();
    index.read_titles(4096).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(index.read_titles(4096).is_err());
    assert!(index.title(&key()).is_none());
}

#[test]
fn project_suggestions_require_an_explicit_scratch_mapping_and_never_change_the_recorded_path() {
    let (_dir, home, mut index) = profile();
    let data = state().to_string();
    fs::write(home.join(".codex-global-state.json"), &data).unwrap();
    let sessions = home.join("sessions");
    fs::create_dir(&sessions).unwrap();
    fs::write(
        sessions.join("rollout.jsonl"),
        json!({"type":"session_meta","payload":{"id":"same","cwd":"scratch"}}).to_string(),
    )
    .unwrap();
    let catalog = discover(&sessions, Format::Codex, "test", Discovery::default()).unwrap();
    let item = &catalog.candidates[0];
    index.read_desktop(data.len() as u64).unwrap();
    assert_eq!(
        index.roots(item.key()),
        [PathBuf::from("first"), PathBuf::from("second")]
    );
    let empty: &[PathBuf] = &[];
    assert_eq!(
        index.roots(&Key {
            session: "remote".into(),
            ..key()
        }),
        empty
    );
    assert_eq!(
        index.roots(&Key {
            instance: "other".into(),
            ..key()
        }),
        empty
    );
    assert_eq!(index.project(item, |_| false), Path::new("scratch"));
    assert_eq!(
        index.project(item, |cwd| cwd == Path::new("scratch")),
        Path::new("first")
    );
    assert_eq!(item.cwd(), Path::new("scratch"));
    assert_eq!(index.read_desktop(data.len() as u64 - 1), Err(Error::Limit));
    assert_eq!(index.roots(item.key()), empty);
}

#[test]
fn an_unreadable_current_database_cannot_reactivate_stale_json() {
    let (_dir, home, mut index) = profile();
    fs::write(home.join(".codex-global-state.json"), state().to_string()).unwrap();
    index.read_desktop(4096).unwrap();
    assert_eq!(index.roots(&key())[0], Path::new("first"));
    fs::write(home.join(".codex-global-state.sqlite"), b"unreadable").unwrap();
    assert!(index.read_desktop(4096).is_err());
    let empty: &[PathBuf] = &[];
    assert_eq!(index.roots(&key()), empty);
}

#[cfg(feature = "history-sqlite")]
#[test]
fn state_roots_override_desktop_in_position_order_and_load_atomically() {
    use rusqlite::Connection;
    let (_dir, home, mut index) = profile();
    let main = home.join("state_5.sqlite");
    assert!(index.read_projects(10, 4096).is_err());
    assert!(!main.exists());
    let db = Connection::open(&main).unwrap();
    db.execute_batch(
        "CREATE TABLE threads(id TEXT, project_id TEXT);
         CREATE TABLE project_roots(project_id TEXT, path TEXT, position INTEGER);
         INSERT INTO threads VALUES ('same','p');
         INSERT INTO project_roots VALUES ('p','b',1),('p','a',0);",
    )
    .unwrap();
    drop(db);
    let before = fs::read(&main).unwrap();
    fs::write(home.join(".codex-global-state.json"), b"stale").unwrap();
    let desktop = Connection::open(home.join(".codex-global-state.sqlite")).unwrap();
    desktop
        .execute_batch(
            "CREATE TABLE settings(scope TEXT, key TEXT, value TEXT);
         INSERT INTO settings VALUES ('profile','local-projects','invalid');",
        )
        .unwrap();
    for name in ["thread-project-assignments", "local-projects"] {
        desktop
            .execute(
                "INSERT INTO settings VALUES ('global', ?1, ?2)",
                [name, &state()[name].to_string()],
            )
            .unwrap();
    }
    drop(desktop);
    assert_eq!(index.read_desktop(1), Err(Error::Limit));
    index.read_desktop(4096).unwrap();
    assert_eq!(index.roots(&key())[0], Path::new("first"));
    assert_eq!(index.read_projects(1, 4096), Err(Error::Limit));
    assert_eq!(index.roots(&key())[0], Path::new("first"));
    assert_eq!(index.read_projects(2, 9), Err(Error::Limit));
    index.read_projects(2, 10).unwrap();
    assert_eq!(
        index.roots(&key()),
        [PathBuf::from("a"), PathBuf::from("b")]
    );
    assert_eq!(fs::read(main).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn linked_profile_metadata_is_rejected() {
    use std::os::unix::fs::symlink;
    let (_dir, home, mut index) = profile();
    fs::write(home.join("unrelated"), state().to_string()).unwrap();
    for name in [
        "session_index.jsonl",
        ".codex-global-state.json",
        "state_5.sqlite",
    ] {
        symlink(home.join("unrelated"), home.join(name)).unwrap();
    }
    assert_eq!(index.read_titles(4096), Err(Error::Unavailable));
    assert_eq!(index.read_desktop(4096), Err(Error::Unavailable));
    #[cfg(feature = "history-sqlite")]
    assert_eq!(index.read_projects(10, 4096), Err(Error::Unavailable));
}
