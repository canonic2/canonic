//! Cross-run state uses real SQLite transactions and independent connections.
use super::{Error, Value, json, open};

#[test]
fn transactions_survive_restart_and_do_not_publish_incomplete_updates() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut writer = store.shared().unwrap();
    let mut other = store.shared().unwrap();
    writer
        .transaction(|db| {
            assert_eq!(db.get::<u64>("counter")?, None);
            db.set("counter", &json!(1))?;
            db.set("empty", &Value::Null)?;
            assert!(matches!(
                other.transaction(|state| state.set("counter", &json!(9))),
                Err(Error::Conflict(_))
            ));
            Ok(())
        })
        .unwrap();
    let failed: Result<(), Error> = other.transaction(|db| {
        let n = db.get::<u64>("counter")?.expect("published count");
        db.set("counter", &json!(n + 1))?;
        assert!(db.delete("empty")?);
        Err(Error::invalid("declined"))
    });
    assert!(failed.is_err());
    drop((writer, other));
    let mut restarted = open(dir.path()).shared().unwrap();
    restarted
        .transaction(|db| {
            assert_eq!(db.get::<u64>("counter")?, Some(1));
            assert_eq!(db.get::<Value>("empty")?, Some(Value::Null));
            assert!(db.delete("empty")?);
            assert!(!db.delete("empty")?);
            db.set("counter", &json!(2))
        })
        .unwrap();
    store
        .pending(|_| panic!("shared data appeared as a run"))
        .unwrap();
    assert_eq!(
        store
            .shared()
            .unwrap()
            .transaction(|db| db.get::<u64>("counter"))
            .unwrap(),
        Some(2)
    );
}

#[test]
fn database_failures_keep_the_native_code_without_private_detail() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = open(dir.path()).shared().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state/shared.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON entries
         BEGIN SELECT RAISE(ABORT, 'private-row'); END;",
    )
    .unwrap();
    let failure = state
        .transaction(|tx| tx.set("key", &json!(2)))
        .unwrap_err();
    assert!(!format!("{failure:?}").contains("private-row"));
    let Error::Io(io) = failure else {
        panic!("expected a database error")
    };
    let sqlite = io
        .get_ref()
        .unwrap()
        .downcast_ref::<rusqlite::Error>()
        .unwrap();
    assert_eq!(
        sqlite.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
}

#[test]
fn prefix_order_is_literal_and_failures_return_no_partial_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(dir.path()).shared().unwrap();
    store
        .transaction(|db| {
            db.set("a%/b", &json!(2))?;
            db.set("a%/a", &json!(1))?;
            db.set("ab/c", &json!("different"))?;
            assert_eq!(
                db.entries::<u64>("a%/", 2, 10)?,
                [("a%/a".into(), 1), ("a%/b".into(), 2)]
            );
            assert!(db.entries::<u64>("a%", 2, 9).is_err());
            assert!(db.entries::<u64>("a%", 1, 10).is_err());
            assert!(db.entries::<u64>("a", 4, 100).is_err());
            assert!(db.get::<String>("a%/a").is_err());
            assert!(db.set(" ", &json!(false)).is_err());
            Ok(())
        })
        .unwrap();
}

#[test]
fn foreign_and_newer_state_cannot_be_claimed_by_opening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut state = store.shared().unwrap();
    state
        .transaction(|db| db.set("private", &json!(42)))
        .unwrap();
    drop(state);
    let path = dir.path().join("state/shared.db");
    std::fs::create_dir(other.path().join("state")).unwrap();
    std::fs::copy(&path, other.path().join("state/shared.db")).unwrap();
    assert!(open(other.path()).shared().is_err());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE workflow_store SET version=2;")
        .unwrap();
    assert!(store.shared().is_err());
    assert_eq!(
        db.query_row("SELECT version FROM workflow_store", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[cfg(unix)]
#[test]
fn a_database_link_is_refused_before_creating_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outside");
    std::fs::create_dir(dir.path().join("state")).unwrap();
    std::os::unix::fs::symlink(&path, dir.path().join("state/shared.db")).unwrap();
    assert!(open(dir.path()).shared().is_err());
    assert!(!path.exists());
}
