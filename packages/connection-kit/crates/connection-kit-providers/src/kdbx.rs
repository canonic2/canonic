//! In-process, read-only access to a host-approved `KeePass` database.
use crate::{Host, Resolver, Result, Settings, check_deadline, error, keychain};
use keepass::{DatabaseKey, db};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Instant};
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reader {
    database: PathBuf,
    password_entry: Option<String>,
    key_file: Option<PathBuf>,
    entry_uuid: String,
    field: Field,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Field {
    Username,
    Password,
}

impl Settings for Reader {
    const ID: &'static str = "keepass-db";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_password", "key_file"];
}

fn inaccessible() -> crate::Error {
    error(
        "secret_sign_in_required",
        "open a trusted private database with the configured factors",
    )
}

pub(super) fn unlock(
    host: &dyn Host,
    database: &std::path::Path,
    password: Option<&str>,
    key_file: Option<&std::path::Path>,
    deadline: Instant,
) -> Result<db::Database> {
    if !database.is_absolute() || (password.is_none() && key_file.is_none()) {
        return Err(inaccessible());
    }
    let read = |path: &std::path::Path, limit: usize| -> Result<Zeroizing<Vec<u8>>> {
        check_deadline(deadline)?;
        if !path.is_absolute() {
            return Err(inaccessible());
        }
        host.private_file(path, limit)
            .filter(|data| !data.is_empty() && data.len() <= limit)
            .ok_or_else(inaccessible)
    };
    let mut key = DatabaseKey::new();
    if let Some(entry) = password {
        let value = keychain::token(host, entry)?;
        key = key.with_password(&value);
    }
    if let Some(path) = key_file {
        let file = read(path, crate::RESPONSE_LIMIT)?;
        key = key
            .with_keyfile(&mut file.as_slice())
            .map_err(|_| inaccessible())?;
    }
    let bytes = read(database, 64 * 1024 * 1024)?;
    check_deadline(deadline)?;
    db::Database::open(&mut bytes.as_slice(), key).map_err(|_| inaccessible())
}

// A deleted group can contain further groups. Check ancestry for both
// discovery and direct UUID reads, and reject broken or cyclic paths.
pub(super) fn active_entries(database: &db::Database) -> impl Iterator<Item = db::EntryRef<'_>> {
    database.iter_all_entries().filter(move |entry| {
        let mut id = entry.parent().id();
        for _ in 0..database.num_groups() {
            if Some(id.uuid()) == database.meta.recyclebin_uuid {
                return false;
            }
            let Some(group) = database.group(id) else {
                return false;
            };
            let Some(parent) = group.parent() else {
                return id == database.root().id();
            };
            id = parent.id();
        }
        false
    })
}

#[cfg(test)]
#[test]
fn recycled_groups_are_excluded_from_search_and_reads() {
    let mut database = db::Database::new();
    let live = database.root_mut().add_entry().id();
    let deleted = database.root_mut().add_group().id();
    database.meta.recyclebin_uuid = Some(deleted.uuid());
    let mut bin = database.group_mut(deleted).expect("bin");
    bin.add_entry();
    bin.add_group().add_entry();
    let ids: Vec<_> = active_entries(&database).map(|item| item.id()).collect();
    assert_eq!(ids, [live]);
}

impl Resolver for Reader {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        crate::id(&self.entry_uuid)?;
        let db = unlock(
            host,
            &self.database,
            self.password_entry.as_deref(),
            self.key_file.as_deref(),
            deadline,
        )?;
        let entry = active_entries(&db)
            .find(|item| item.id().uuid().to_string() == self.entry_uuid)
            .ok_or_else(|| error("secret_reference", "KeePass entry was not found"))?;
        let value = match self.field {
            Field::Username => entry.get_username(),
            Field::Password => entry.get_password(),
        };
        crate::valid_string(value, "secret_reference")
    }
}

#[cfg(test)]
#[test]
#[ignore = "creates and opens a disposable encrypted KDBX4 account"]
fn disposable_database_supports_discovery_and_read_with_only_the_right_factor() {
    use crate::directory::{Directory, Limit, Query, Status};
    use std::{path::Path, time::Duration};
    struct Fixture {
        path: PathBuf,
        password: String,
    }
    impl Host for Fixture {
        fn keychain(&self, entry: &str) -> Result<Zeroizing<String>> {
            assert_eq!(entry, "fixture");
            Ok(Zeroizing::new(self.password.clone()))
        }
        fn private_file(&self, path: &Path, limit: usize) -> Option<Zeroizing<Vec<u8>>> {
            if path != self.path || path.metadata().ok()?.len() > limit as u64 {
                return None;
            }
            std::fs::read(path).ok().map(Zeroizing::new)
        }
    }
    let temp = tempfile::tempdir().expect("isolated account");
    let path = temp.path().join("fixture.kdbx");
    let mut host = Fixture {
        path: path.clone(),
        password: "local-test-factor".to_owned(),
    };
    let mut database = db::Database::new();
    let id = {
        let mut root = database.root_mut();
        let mut item = root.add_entry();
        item.set_unprotected(db::fields::TITLE, "Test service");
        item.set_protected(db::fields::PASSWORD, "synthetic-only");
        item.id().uuid().to_string()
    };
    let key = DatabaseKey::new().with_password(&host.password);
    database
        .save(&mut std::fs::File::create(&path).expect("create"), key)
        .expect("encrypt");
    drop(database);
    let d = Directory::KeePass {
        database: &path,
        password_entry: Some("fixture"),
        key_file: None,
    };
    let until = Instant::now() + Duration::from_secs(60);
    let page = d
        .list(
            &host,
            Query::Items {
                vault: "database",
                search: "SERVICE",
            },
            Limit::default(),
            None,
            until,
        )
        .expect("search");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, id);
    let reader = Reader {
        database: path.clone(),
        password_entry: Some("fixture".into()),
        key_file: None,
        entry_uuid: id,
        field: Field::Password,
    };
    assert_eq!(
        reader.resolve(&host, until).expect("read"),
        "synthetic-only"
    );
    host.password = "wrong-factor".into();
    assert_eq!(d.status(&host, until).expect("status"), Status::SignedOut);
    assert!(reader.resolve(&host, until).is_err());
}

#[cfg(test)]
#[test]
fn database_requires_an_unlock_factor_and_private_file_access() {
    struct Empty;
    impl Host for Empty {}
    let path = std::env::temp_dir().join("acme.kdbx");
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    assert!(unlock(&Empty, &path, None, None, deadline).is_err());
    assert!(unlock(&Empty, &path, Some("fixture"), None, deadline).is_err());
}
