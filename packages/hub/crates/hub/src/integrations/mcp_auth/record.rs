//! Non-secret OAuth session records under `~/.hub/state/mcp-auth/`, the index
//! the manager loads from. Tokens never appear here.

use super::{home::Home, key::SessionKey};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const LIMIT: u64 = 256 * 1024;
/// Readers before transaction intents must refuse records published by a writer
/// that can leave an uncertain credential mutation pending across process loss.
pub(super) const SCHEMA_VERSION: u32 = 2;

/// Whether a session can authorize requests.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Ready,
    NeedsLogin,
    WaitingForStore,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Refreshed,
    NeedsLogin,
    TemporaryFailure,
    ProviderError,
    StoreFailure,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Refresh {
    pub(crate) at: u64,
    pub(crate) outcome: Outcome,
}

pub(crate) use super::private_wire::Authorization;

/// The OAuth client a session's tokens were issued to. A dynamically registered
/// client keeps its secret, if any, in the credential store.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "OAuth's own name for the client identifier"
)]
pub(crate) struct Client {
    pub(crate) client_id: String,
    pub(crate) redirect_uri: String,
    pub(crate) registered: bool,
}

/// Tokens Hub issued to one agent client for a session. Only SHA-256 digests
/// are kept, so a record never holds a usable token.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub(crate) client_id: String,
    pub(crate) access: String,
    pub(crate) access_expires_at: u64,
    pub(crate) refresh: String,
    /// The refresh token this one replaced; presenting it again revokes the grant.
    pub(crate) previous: Option<String>,
    pub(crate) issued_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) schema_version: u32,
    pub(crate) key: SessionKey,
    pub(crate) state: State,
    /// The OAuth client; absent until a login completes.
    pub(crate) client: Option<Client>,
    /// The authorization server; absent until a login completes.
    pub(crate) authorization: Option<Authorization>,
    pub(crate) account: Option<String>,
    pub(crate) scopes: Vec<String>,
    /// When the current access token was issued.
    pub(crate) issued_at: u64,
    /// When the current access token expires, if the server said.
    pub(crate) expires_at: Option<u64>,
    pub(crate) created_at: u64,
    pub(crate) last_used: u64,
    pub(crate) last_refresh: Option<Refresh>,
    /// Tokens issued to agents through the passthrough.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) grants: Vec<Grant>,
    /// Fields earlier records carry; read so those logins keep working, never written.
    #[serde(default, rename = "secret_header", skip_serializing)]
    pub(crate) legacy_secret_header: Option<serde_json::Value>,
    #[serde(default, rename = "folder", skip_serializing)]
    pub(crate) legacy_folder: Option<serde_json::Value>,
}

impl Record {
    pub(crate) fn id(&self) -> String {
        self.key.id()
    }
}

pub(crate) use super::private_wire::now;

/// The records directory. Each record is one JSON file named by its session ID.
#[derive(Clone, Debug)]
pub(crate) struct Records {
    home: Home,
}

#[derive(Clone, Copy)]
pub(crate) enum Intent {
    Refresh,
    Grants,
    Logout,
    Login,
}
impl Intent {
    fn name(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::Grants => "grants",
            Self::Logout => "logout",
            Self::Login => "login",
        }
    }
}

impl Records {
    /// Nonsecret intent survives a crash between a provider consuming a rotating
    /// token and publication of its replacement. It is deliberately outside the
    /// record extension so ordinary record discovery cannot interpret it as a login.
    pub(crate) fn pending(&self, id: &str) -> Result<bool> {
        self.pending_for(
            id,
            &[
                Intent::Refresh,
                Intent::Grants,
                Intent::Logout,
                Intent::Login,
            ],
        )
    }

    /// Only these transactions may have consumed/replaced remote credentials.
    pub(crate) fn remote_pending(&self, id: &str) -> Result<bool> {
        self.pending_for(id, &[Intent::Refresh, Intent::Logout, Intent::Login])
    }

    fn pending_for(&self, id: &str, intents: &[Intent]) -> Result<bool> {
        for &intent in intents {
            match fs::symlink_metadata(self.intent_path(id, intent)) {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(false)
    }

    fn intent_path(&self, id: &str, intent: Intent) -> PathBuf {
        self.home
            .records()
            .join(format!("{id}.{}-pending", intent.name()))
    }

    pub(crate) fn begin(&self, id: &str, intent: Intent) -> Result<()> {
        self.home.private_dir(&self.home.records())?;
        let path = self.intent_path(id, intent);
        let mut file = private_file(&path)?;
        file.write_all(b"hub-auth-intent-v1\n")?;
        crate::integrations::mcp_project::sync(&file)?;
        sync_directory(&self.home.records())?;
        self.writer_format(id)
    }

    fn writer_format(&self, id: &str) -> Result<()> {
        // Intent-unaware readers must refuse the record before any effect can
        // become ambiguous. Startup's best-effort save is not this barrier.
        match fs::symlink_metadata(self.path(id)) {
            Ok(_) => {
                if let Read::Record(mut record) = read(&self.path(id))? {
                    ensure!(record.id() == id, "Session record identity mismatch");
                    if record.schema_version != SCHEMA_VERSION {
                        record.schema_version = SCHEMA_VERSION;
                        self.save(&record)?;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// A newly authorized login may resolve an earlier unknown transaction.
    /// Keeping an existing intent is safe; it is cleared only after publication.
    pub(crate) fn begin_login(&self, id: &str) -> Result<()> {
        if fs::symlink_metadata(self.intent_path(id, Intent::Login)).is_ok() {
            return self.writer_format(id);
        }
        self.begin(id, Intent::Login)
    }

    pub(crate) fn finish(&self, id: &str, intent: Intent) -> Result<()> {
        let path = self.intent_path(id, intent);
        match fs::remove_file(path) {
            Ok(()) => sync_directory(&self.home.records()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn settle(&self, id: &str) -> Result<()> {
        for intent in [
            Intent::Refresh,
            Intent::Grants,
            Intent::Logout,
            Intent::Login,
        ] {
            self.finish(id, intent)?;
        }
        Ok(())
    }

    pub(crate) fn directory(&self) -> PathBuf {
        self.home.records()
    }

    pub(crate) fn ids(&self) -> Result<std::collections::BTreeSet<String>> {
        let entries = match fs::read_dir(self.home.records()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(std::collections::BTreeSet::default());
            }
            Err(error) => return Err(error.into()),
        };
        let mut ids = std::collections::BTreeSet::new();
        for entry in entries {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
                && let Some(id) = path.file_stem().and_then(|id| id.to_str())
                && id.len() == 32
                && id.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                ids.insert(id.to_owned());
            }
        }
        Ok(ids)
    }
    pub(crate) fn new(home: Home) -> Self {
        Self { home }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.home.records().join(format!("{id}.json"))
    }

    /// Every record. A record that cannot be read is skipped and reported, so
    /// one damaged file never hides the others.
    pub(crate) fn load_all(&self) -> Result<Loaded> {
        let mut loaded = Loaded::default();
        let dir = self.home.records();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(loaded),
            Err(error) => return Err(error).with_context(|| format!("Read {}", dir.display())),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let stem = path
                .file_stem()
                .map_or_default(|stem| stem.to_string_lossy().into_owned());
            match read(&path) {
                Ok(Read::Record(mut record)) if stem == record.id() => {
                    record.schema_version = SCHEMA_VERSION;
                    loaded.records.push(*record);
                }
                Ok(Read::Record(_)) => loaded
                    .problems
                    .push(format!("{} does not match its session", path.display())),
                Ok(Read::Retired(resource)) => loaded.retired.push(Retired { id: stem, resource }),
                Err(error) => loaded
                    .problems
                    .push(format!("{}: {error:#}", path.display())),
            }
        }
        loaded.records.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(loaded)
    }

    /// One record. A retired API-key record reads as none; the manager removes it.
    pub(crate) fn load(&self, id: &str) -> Result<Option<Record>> {
        let path = self.path(id);
        if !path.exists() {
            return Ok(None);
        }
        Ok(match read(&path)? {
            Read::Record(mut record) => {
                record.schema_version = SCHEMA_VERSION;
                Some(*record)
            }
            Read::Retired(_) => None,
        })
    }

    /// Inspection must not present an unresolved mutation as a usable login.
    /// This projection never settles intent or writes the stored record.
    pub(crate) fn inspect(&self, id: &str) -> Result<Option<Record>> {
        let mut record = self.load(id)?;
        if let Some(record) = &mut record
            && self.pending(id)?
        {
            if self.remote_pending(id)? {
                record.state = State::NeedsLogin;
            }
            record.grants.clear();
        }
        Ok(record)
    }

    pub(crate) fn save(&self, record: &Record) -> Result<()> {
        ensure!(
            record.schema_version == SCHEMA_VERSION,
            "Cannot publish a legacy session record"
        );
        self.home.private_dir(&self.home.records())?;
        let path = self.path(&record.id());
        let bytes = serde_json::to_vec_pretty(record)?;
        let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let result = (|| -> Result<()> {
            let mut file = private_file(&temporary)?;
            file.write_all(&bytes)?;
            crate::integrations::mcp_project::sync(&file)?;
            fs::rename(&temporary, &path)?;
            sync_directory(&self.home.records())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.with_context(|| format!("Write session record {}", path.display()))
    }

    pub(crate) fn delete(&self, id: &str) -> Result<()> {
        match fs::remove_file(self.path(id)) {
            Ok(()) => sync_directory(&self.home.records()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("Delete session record"),
        }
    }
}

#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix syncs the directory")
)]
fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn private_file(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    Ok(options.open(path)?)
}

/// What [`Records::load_all`] found.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub(crate) records: Vec<Record>,
    /// Files that could not be read, one message each.
    pub(crate) problems: Vec<String>,
    pub(crate) retired: Vec<Retired>,
}

/// A record of an API-key login Hub held through its earlier bridge. Hub no
/// longer holds API keys; the manager deletes the record and its stored key.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Retired {
    /// The record's name, which is also its credential-store entry.
    pub(crate) id: String,
    pub(crate) resource: String,
}

enum Read {
    Record(Box<Record>),
    /// A retired API-key record, with its server's resource URL.
    Retired(String),
}

fn read(path: &Path) -> Result<Read> {
    use std::io::Read as _;
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "Not a regular file");
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Record exceeds size limit");
    let record: Record = match serde_json::from_slice(&bytes) {
        Ok(record) => record,
        Err(error) => {
            // Only a failed read pays for the second parse.
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            if value["key"]["adapter"] == "secret" {
                let resource = value["key"]["resource"].as_str().unwrap_or_default();
                return Ok(Read::Retired(resource.to_owned()));
            }
            return Err(error).context("Invalid session record");
        }
    };
    ensure!(
        matches!(record.schema_version, 1 | SCHEMA_VERSION),
        "Unsupported session record schema"
    );
    Ok(Read::Record(Box::new(record)))
}

#[cfg(test)]
pub(crate) fn sample(key: SessionKey) -> Record {
    Record {
        schema_version: SCHEMA_VERSION,
        key,
        state: State::Ready,
        client: Some(Client {
            client_id: "1234.5678".into(),
            redirect_uri: "http://localhost:3118/callback".into(),
            registered: false,
        }),
        authorization: Some(Authorization {
            issuer: "https://auth.example.com".into(),
            authorization_endpoint: "https://auth.example.com/authorize".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            revocation_endpoint: None,
        }),
        account: None,
        scopes: vec!["read".into()],
        issued_at: 1_000,
        expires_at: Some(4_600),
        created_at: 1_000,
        last_used: 1_000,
        last_refresh: None,
        grants: Vec::new(),
        legacy_secret_header: None,
        legacy_folder: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(project: &str) -> SessionKey {
        SessionKey {
            resource: "https://mcp.example.com/mcp".into(),
            adapter: crate::integrations::mcp_auth::key::Adapter::Oauth,
            client_id: Some("1234.5678".into()),
            project_id: Some(project.into()),
        }
    }

    #[test]
    fn inspection_projects_pending_mutations_without_publishing_or_clearing_intent() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let records = Records::new(home.clone());
        let mut record = sample(key("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"));
        record.grants.push(Grant {
            client_id: "client".into(),
            access: "a".repeat(64),
            access_expires_at: 9999,
            refresh: "b".repeat(64),
            previous: None,
            issued_at: 1000,
        });
        records.save(&record).unwrap();
        let path = home.records().join(format!("{}.json", record.id()));
        let original = fs::read(&path).unwrap();
        records.begin(&record.id(), Intent::Refresh).unwrap();
        let inspected = records.inspect(&record.id()).unwrap().unwrap();
        assert_eq!(inspected.state, State::NeedsLogin);
        assert_eq!(
            inspected.grants,
            [] as [crate::integrations::mcp_auth::record::Grant; 0]
        );
        assert!(records.pending(&record.id()).unwrap());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(records.load(&record.id()).unwrap().unwrap(), record);
    }

    #[test]
    fn old_records_migrate_to_a_writer_format_that_intent_unaware_readers_refuse() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let records = Records::new(home.clone());
        let record = sample(key("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"));
        records.save(&record).unwrap();
        let path = home.records().join(format!("{}.json", record.id()));
        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy["schema_version"] = serde_json::json!(1);
        fs::write(&path, legacy.to_string()).unwrap();
        let migrated = records.load(&record.id()).unwrap().unwrap();
        assert_eq!(migrated.schema_version, SCHEMA_VERSION);
        records.save(&migrated).unwrap();
        let published: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(published["schema_version"], SCHEMA_VERSION);
        assert_ne!(published["schema_version"], 1);
        for intent in [
            Intent::Refresh,
            Intent::Grants,
            Intent::Logout,
            Intent::Login,
        ] {
            fs::write(&path, legacy.to_string()).unwrap();
            // Exercise the offline/startup-save-failed path directly: no
            // successful startup migration is assumed before intent.
            records.begin(&record.id(), intent).unwrap();
            let published: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(published["schema_version"], SCHEMA_VERSION);
            assert!(records.pending(&record.id()).unwrap());
            if let Intent::Login = intent {
                fs::write(&path, legacy.to_string()).unwrap();
                records.begin_login(&record.id()).unwrap();
                let published: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                assert_eq!(published["schema_version"], SCHEMA_VERSION);
            }
            records.finish(&record.id(), intent).unwrap();
        }
        legacy["schema_version"] = serde_json::json!(3);
        fs::write(&path, legacy.to_string()).unwrap();
        assert!(records.load(&record.id()).is_err());
        assert!(records.begin(&record.id(), Intent::Refresh).is_err());
        assert!(records.pending(&record.id()).unwrap());
        let mut old_writer = record;
        old_writer.schema_version = 1;
        assert!(records.save(&old_writer).is_err());
    }

    #[test]
    fn records_round_trip_and_damaged_files_are_reported() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let records = Records::new(home.clone());
        let record = sample(key("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"));
        records.save(&record).unwrap();
        records.save(&record).unwrap();
        assert_eq!(
            records.ids().unwrap(),
            std::collections::BTreeSet::from([record.id()])
        );
        fs::write(home.records().join("damaged.json"), b"{").unwrap();
        let loaded = records.load_all().unwrap();
        assert_eq!(loaded.records, std::slice::from_ref(&record));
        assert_eq!(loaded.problems.len(), 1);
        assert_eq!(loaded.retired, []);
        assert_eq!(records.load(&record.id()).unwrap(), Some(record.clone()));
        records.delete(&record.id()).unwrap();
        records.delete(&record.id()).unwrap();
        assert_eq!(records.load(&record.id()).unwrap(), None);
    }

    #[test]
    fn records_written_by_the_earlier_bridge_still_load_and_drop_its_fields() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let records = Records::new(home.clone());
        let record = sample(key("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"));
        let mut earlier = serde_json::to_value(&record).unwrap();
        earlier["secret_header"] = serde_json::Value::Null;
        earlier["folder"] = serde_json::json!("/acme");
        // Hub creates the private records folder; the earlier file replaces its record.
        records.save(&record).unwrap();
        fs::write(
            home.records().join(format!("{}.json", record.id())),
            earlier.to_string(),
        )
        .unwrap();
        let loaded = records.load(&record.id()).unwrap().unwrap();
        assert_eq!(loaded.key, record.key);
        records.save(&loaded).unwrap();
        let written =
            fs::read_to_string(home.records().join(format!("{}.json", record.id()))).unwrap();
        assert!(!written.contains("folder") && !written.contains("secret_header"));

        // An API-key login from the earlier bridge is set aside for removal,
        // not reported as damaged.
        earlier["key"]["adapter"] = "secret".into();
        fs::write(
            home.records().join(format!("{}.json", record.id())),
            earlier.to_string(),
        )
        .unwrap();
        let loaded = records.load_all().unwrap();
        assert!(loaded.records.is_empty() && loaded.problems.is_empty());
        assert_eq!(
            loaded.retired,
            [Retired {
                id: record.id(),
                resource: record.key.resource.clone(),
            }]
        );
        assert_eq!(records.load(&record.id()).unwrap(), None);
    }
}
