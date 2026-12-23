//! Target selection and validation of saved device actor identity. The
//! pool's records directory holds one directory per target any client
//! connected, with that target's selection, actions and device actor records.
use super::{Caller, Connection, WIRE, hash, identity::POOL, now, storage};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

/// The private records directory of the pool named by `key` under `root`.
pub(crate) fn pool_directory(root: &Path, key: &str) -> Result<PathBuf> {
    storage::directory(root)?;
    // Protocol generations own separate records; target leases still exclude
    // controllers from every version, including ones finishing shutdown.
    let directory = root.join(format!("v{WIRE}-{}", &hash(key)[..16]));
    storage::directory(&directory)?;
    Ok(directory)
}

/// The records directory of `target` inside pool directory `pool`.
pub(crate) fn target_directory(pool: &Path, target: &str) -> Result<PathBuf> {
    let directory = pool.join(format!("{TARGET_PREFIX}{}", &hash(target)[..16]));
    storage::directory(&directory)?;
    Ok(directory)
}

pub(crate) const TARGET_PREFIX: &str = "t-";

/// Resolve only the saved data root's spelling. The pool, target, and actor
/// names must match the manager's layout without resolving links there.
fn actor_path(root: &Path, records: &Path, saved: &Path) -> Option<PathBuf> {
    let name = saved.file_name()?;
    let parent = saved.parent()?;
    if !name.to_str()?.starts_with("o-")
        || !saved.is_absolute()
        || saved.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    if parent != records {
        let layout = records.strip_prefix(root).ok()?;
        let saved_root = parent.ancestors().nth(layout.components().count())?;
        if !parent.ends_with(layout)
            || super::host::root(saved_root).ok()?.identity().ok()?
                != super::host::root(root).ok()?.identity().ok()?
        {
            return None;
        }
    }
    Some(records.join(name))
}

impl Connection {
    /// Interpret the actor location without making the record a live owner.
    pub(super) fn saved_path(&self, root: &Path, records: &Path) -> Result<PathBuf> {
        if self.task != hash(POOL) {
            return Err(Error::new(
                "STATE_IO",
                "The saved connection does not belong to this manager",
            ));
        }
        // The selected records directory binds the location. A request using
        // a running emulator serial can share its pooled AVD's directory.
        actor_path(root, records, &self.directory)
            .ok_or_else(|| Error::new("STATE_IO", "Saved connection location is invalid"))
    }

    fn resolve_saved(mut self, root: &Path, records: &Path, version: Option<u32>) -> Result<Self> {
        self.directory = self.saved_path(root, records)?;
        if version.is_some_and(|version| self.version != version) {
            return Err(Error::new(
                "OWNER_PROTOCOL_UNSUPPORTED",
                "Finish cleanup with the owning Testrun build before using this protocol",
            ));
        }
        // Reconnect can recover a missing actor. Existing actors must be
        // private directories before we read their state or use their endpoints.
        if let Err(error) = crate::artifacts::check_private_directory(&self.directory)
            && !std::fs::symlink_metadata(&self.directory)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(error);
        }
        Ok(self)
    }
}

/// Target record directories inside pool directory `pool`.
pub(crate) fn target_directories(pool: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(pool) else {
        return Vec::new();
    };
    let mut directories: Vec<PathBuf> = entries
        .take(4096)
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(TARGET_PREFIX)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
        .collect();
    directories.sort();
    directories
}

/// Targets with a recorded connection that is still held or not yet closed,
/// read from durable records while no manager describes them.
pub(crate) fn recorded_targets(pool: &Path) -> Vec<String> {
    recorded_connections(pool)
        .filter_map(|(directory, connection)| {
            let connection = connection
                .resolve_saved(pool.parent()?, &directory, None)
                .ok()?;
            let closed = storage::read::<Value>(&connection.directory.join("state.json"))
                .ok()
                .flatten()
                .is_some_and(|state| state["state"] == "closed");
            (connection.held().unwrap_or(false) || !closed).then_some(connection.target)
        })
        .collect()
}

fn recorded_connections(pool: &Path) -> impl Iterator<Item = (PathBuf, Connection)> {
    target_directories(pool)
        .into_iter()
        .filter_map(|directory| {
            let connection = storage::read::<Connection>(&directory.join("selected.json"))
                .ok()
                .flatten()?;
            Some((directory, connection))
        })
}

/// The target of the most recent connection when it was interrupted, as by
/// a manager loss, rather than released: with nothing connected an omitted
/// target resolves to it, so its durable action records still answer. A
/// release marks the connection disconnected, and then nothing is resolved.
pub(crate) fn interrupted_target(pool: &Path) -> Option<String> {
    let (directory, connection) =
        recorded_connections(pool).max_by_key(|(_, connection)| connection.created)?;
    let connection = connection
        .resolve_saved(pool.parent()?, &directory, None)
        .ok()?;
    let released = connection.release_marker().ok().flatten().is_some();
    (!released).then_some(connection.target)
}

/// Why a device is being released, kept in its connection's marker so a later
/// call knows whether it may connect the device again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Release {
    /// A client asked for it, or the manager is retiring.
    #[default]
    Requested,
    /// Nobody used the device for the idle period.
    Idle,
    /// Another attempt at an unfinished release: the first reason stands.
    Retried,
}

const IDLE: &str = "idle";

const RELEASE_MARKER: &str = "disconnected.json";

impl Connection {
    /// Mark this connection released, so nothing treats it as interrupted.
    pub(super) fn mark_released(&self, release: Release) -> Result<()> {
        // One writer at a time, so an idle release cannot overwrite a request
        // that arrives between its check and its write.
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _writer = WRITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only a client's request changes the reason of a release that began.
        if release != Release::Requested && self.release_marker()?.is_some() {
            return Ok(());
        }
        let mut marker = json!({"epoch":self.epoch});
        if release == Release::Idle {
            marker["reason"] = json!(IDLE);
        }
        storage::write(&self.directory.join(RELEASE_MARKER), &marker)
    }
    /// The marker of this connection's release, once one began.
    pub(super) fn release_marker(&self) -> Result<Option<Value>> {
        Ok(
            storage::read::<Value>(&self.directory.join(RELEASE_MARKER))?
                .filter(|marker| marker["epoch"] == self.epoch),
        )
    }
    /// The `connect` arguments that made this connection.
    pub(crate) fn arguments(&self) -> Value {
        let mut args = json!({"targetId":self.target,"androidCapture":self.android_capture,"runnerTeamId":self.runner_team_id,"runnerBundleId":self.runner_bundle_id,"controlPath":self.control_path,"appId":self.bundle_id,"setup":self.setup,"boot":self.boot,"window":self.window});
        if let Some(fields) = args.as_object_mut() {
            fields.retain(|_, value| !value.is_null() && *value != false);
        }
        args
    }
    /// Whether connecting again only reopens the device: it neither starts a
    /// simulator or emulator nor installs a runner on a phone.
    pub(crate) fn reopens(&self) -> bool {
        !self.boot && !self.setup
    }
}

/// Connections the manager released because nobody used them: to `target`, or
/// to any device when none is named. A later connection to the same target, or
/// an explicit disconnect, ends that. The saved target decides, not its
/// directory: an emulator's serial can share its AVD's records.
fn idle_releases(root: &Path, target: Option<&str>) -> Vec<Connection> {
    let Ok(pool) = pool_directory(root, POOL) else {
        return Vec::new();
    };
    recorded_connections(&pool)
        .filter(|(_, connection)| target.is_none_or(|target| connection.target == target))
        .filter_map(|(directory, connection)| {
            let connection = connection.resolve_saved(root, &directory, None).ok()?;
            let marker = connection.release_marker().ok().flatten()?;
            (marker["reason"] == IDLE && !connection.held().unwrap_or(true)).then_some(connection)
        })
        .collect()
}

/// The connection to `target` that an idle release ended.
pub(crate) fn idle_release(root: &Path, target: &str) -> Option<Connection> {
    idle_releases(root, Some(target))
        .into_iter()
        .max_by_key(|connection| connection.created)
}

/// Record that a client asked to release the held `target`, which its records
/// directory is named after, while another release of it runs.
pub(crate) fn request_release(root: &Path, target: &str) -> Result<()> {
    let directory = target_directory(&pool_directory(root, POOL)?, target)?;
    match storage::read::<Connection>(&directory.join("selected.json"))? {
        Some(connection) => connection
            .resolve_saved(root, &directory, None)?
            .mark_released(Release::Requested),
        None => Ok(()),
    }
}

/// An explicit disconnect also ends what an idle release would let a read
/// connect again: `target`, or every device when none is named.
pub(crate) fn confirm_disconnect(root: &Path, target: Option<&str>) -> Result<()> {
    idle_releases(root, target)
        .into_iter()
        .try_for_each(|connection| connection.mark_released(Release::Requested))
}

impl Caller {
    /// The records directory this request works in: its target's, or the
    /// pool's when it addresses no target.
    pub(super) fn directory(&self) -> Result<PathBuf> {
        let pool = self.pool_records()?;
        match &self.target {
            Some(target) => target_directory(&pool, target),
            None => Ok(pool),
        }
    }
    /// The pool's own records directory.
    pub(super) fn pool_records(&self) -> Result<PathBuf> {
        pool_directory(&self.root, POOL)
    }
    /// Whether the pool's records show `target` still open.
    pub(super) fn recorded(&self, target: &str) -> bool {
        self.pool_records()
            .is_ok_and(|pool| recorded_targets(&pool).iter().any(|open| open == target))
    }
    /// The connected device targets: in the pool, or recorded as still open
    /// when no manager describes them.
    pub(super) fn pool_targets(&self) -> Result<Vec<String>> {
        if let (Some(service), Some(_)) = (&self.service, &self.pool) {
            return Ok(service.devices());
        }
        Ok(recorded_targets(&self.pool_records()?))
    }
    pub(super) fn selected(&self, directory: &Path) -> Result<Connection> {
        let connection = match storage::read(&directory.join("selected.json"))? {
            Some(connection) => self.validate_saved(directory, connection)?,
            None => {
                let mut owners = Vec::new();
                for entry in std::fs::read_dir(directory)
                    .map_err(|_| Error::new("STATE_IO", "Cannot resolve this target's connection"))?
                    .take(4096)
                {
                    let entry = entry.map_err(|_| {
                        Error::new("STATE_IO", "Cannot resolve this target's connection")
                    })?;
                    if entry.file_name().to_string_lossy().starts_with("o-")
                        && entry.file_type().is_ok_and(|kind| kind.is_dir())
                        && let Some(owner) =
                            storage::read::<Connection>(&entry.path().join("owner.json"))?
                        && owner.task == hash(POOL)
                        && owner.held()?
                    {
                        owners.push(self.validate_owner(directory, &entry.path(), owner)?);
                    }
                }
                if owners.len() != 1 {
                    return Err(Error::new(
                        "NOT_CONNECTED",
                        "Select a device with connect first",
                    ));
                }
                let owner = owners.remove(0);
                storage::write(&directory.join("selected.json"), &owner)?;
                owner
            }
        };
        #[cfg(target_os = "macos")]
        let connection = {
            let mut connection = connection;
            connection.retained = self
                .service
                .as_ref()
                .and_then(|service| service.retained_resources.as_ref())
                .and_then(|resources| resources.device_route(&connection));
            connection
        };
        Ok(connection)
    }
    pub(super) fn validate_saved(
        &self,
        directory: &Path,
        connection: Connection,
    ) -> Result<Connection> {
        connection.resolve_saved(&self.root, directory, Some(WIRE))
    }

    pub(super) fn validate_owner(
        &self,
        directory: &Path,
        entry: &Path,
        owner: Connection,
    ) -> Result<Connection> {
        let owner = self.validate_saved(directory, owner)?;
        if owner.directory != entry {
            return Err(Error::new(
                "STATE_IO",
                "Device actor location does not match its record",
            ));
        }
        Ok(owner)
    }
    pub(super) fn desired(&self, directory: &Path, args: &Value) -> Result<Connection> {
        let target = args["targetId"]
            .as_str()
            .filter(|s| {
                s.starts_with("device:") || s.starts_with("simulator:") || s.starts_with("android:")
            })
            .ok_or_else(|| Error::invalid("Choose an explicit discovered targetId"))?;
        let physical = target.starts_with("device:");
        let avd = target.starts_with(crate::android::emulator::AVD_PREFIX);
        if args["boot"] == true && !target.starts_with("simulator:") && !avd {
            return Err(Error::invalid(
                "boot applies to iOS simulators and android:avd: targets only",
            ));
        }
        if avd && args["boot"] != true {
            return Err(Error::new(
                "BOOT_REQUIRED",
                "An AVD target has no running instance; connect with boot to start one, or select its android:emulator- target",
            ));
        }
        if args["window"] == true && !avd {
            return Err(Error::invalid(
                "window applies to android:avd: targets only",
            ));
        }
        let simulator_device_set = if target.starts_with("simulator:") {
            // The set travels with the client's request, not the manager.
            let set = match self.device_set.clone() {
                Some(path) => crate::simulator::device_set::DeviceSet::at(path)?,
                None => crate::simulator::device_set::DeviceSet {
                    path: None,
                    identity: "default".into(),
                },
            };
            set.uuid(target)?;
            set.path
        } else {
            None
        };
        let control_path = if physical {
            Some(args["controlPath"].as_str().unwrap_or("hid").to_owned())
        } else {
            None
        };
        if let Some(field) = [
            "controlPath",
            "appId",
            "runnerTeamId",
            "runnerBundleId",
            "setup",
            "prepareSupport",
        ]
        .into_iter()
        .find(|field| !physical && !matches!(args[*field], Value::Null | Value::Bool(false)))
        {
            return Err(Error::invalid(format!(
                "{field} applies to physical iPhones only"
            )));
        }
        if let Some(id) = args["runnerBundleId"].as_str() {
            crate::host_setup::validate_bundle(id)?;
        }
        if physical && (args["appId"].is_string() != (control_path.as_deref() == Some("xctest"))) {
            return Err(Error::invalid(
                "XCTest inspection requires appId; HID uses full-display scope without appId",
            ));
        }
        let desired = Connection {
            version: WIRE,
            build_id: Some(super::BUILD_ID.into()),
            task: hash(POOL),
            target: target.into(),
            runner_team_id: args["runnerTeamId"].as_str().map(String::from),
            runner_bundle_id: args["runnerBundleId"].as_str().map(String::from),
            control_path,
            android_capture: crate::android::streaming::Mode::parse(
                args.get("androidCapture"),
                target.starts_with("android:"),
            )?,
            bundle_id: args["appId"].as_str().map(String::from),
            setup: args["setup"] == true,
            boot: args["boot"] == true,
            window: args["window"] == true,
            simulator_device_set,
            epoch: uuid::Uuid::new_v4().to_string(),
            directory: directory.join(format!(
                "o-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..16]
            )),
            created: now(),
            host_label: self.host.clone(),
            #[cfg(target_os = "macos")]
            retained: None,
        };
        Ok(desired)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_actor_alias_respects_offline_selection_and_release() {
        let fixture = super::super::tests::root();
        let workspace = fixture.path().canonicalize().unwrap();
        let root = workspace.join("state");
        let pool = pool_directory(&root, POOL).unwrap();
        let caller = Caller::new(None, root.clone(), super::super::Kind::Cli);
        let alias = workspace.join("alias");
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();

        let earlier = "android:emulator-65432";
        let newest = "android:Acme-newest";
        // A connect by the running serial can write into the pooled AVD's records.
        for (created, (pooled, target)) in [("android:avd:Acme", earlier), (newest, newest)]
            .into_iter()
            .enumerate()
        {
            let records = target_directory(&pool, pooled).unwrap();
            let mut owner = caller
                .desired(&records, &json!({"targetId":target}))
                .unwrap();
            owner.created = created as u64;
            storage::directory(&owner.directory).unwrap();
            owner.directory = alias.join(owner.directory.strip_prefix(&workspace).unwrap());
            storage::write(&records.join("selected.json"), &owner).unwrap();
        }
        let avd = target_directory(&pool, "android:avd:Acme").unwrap();
        assert_eq!(caller.selected(&avd).unwrap().target, earlier);
        assert_eq!(interrupted_target(&pool).as_deref(), Some(newest));
        assert!(
            recorded_targets(&pool)
                .iter()
                .any(|target| target == newest)
        );

        let records = target_directory(&pool, newest).unwrap();
        let mut owner: Connection = storage::read(&records.join("selected.json"))
            .unwrap()
            .unwrap();
        storage::write(
            &owner.directory.join("state.json"),
            &json!({"state":"closed"}),
        )
        .unwrap();
        storage::write(
            &owner.directory.join("disconnected.json"),
            &json!({"epoch":owner.epoch}),
        )
        .unwrap();
        assert_eq!(interrupted_target(&pool), None);
        assert_eq!(recorded_targets(&pool), [earlier]);

        owner.directory = owner.directory.with_file_name("o-missing");
        storage::write(&records.join("selected.json"), &owner).unwrap();
        assert_eq!(interrupted_target(&pool).as_deref(), Some(newest));

        owner.directory = owner.directory.with_file_name("no-actor");
        storage::write(&records.join("selected.json"), &owner).unwrap();
        assert_eq!(interrupted_target(&pool), None);
        assert_eq!(recorded_targets(&pool), [earlier]);
    }

    #[test]
    fn saved_actor_alias_uses_private_root_identity_and_keeps_the_layout() {
        let fixture = super::super::tests::root();
        let workspace = fixture.path().canonicalize().unwrap();
        let root = workspace.join("state");
        let pool = pool_directory(&root, POOL).unwrap();
        let records = target_directory(&pool, "android:Acme").unwrap();
        let actor = records.join("o-missing");
        let layout = actor.strip_prefix(&root).unwrap();

        let different_case = workspace.join("STATE");
        if different_case.is_dir() {
            assert_eq!(
                actor_path(&root, &records, &different_case.join(layout)),
                Some(actor.clone())
            );
        }
        let root_link = workspace.join("root-link");
        std::os::unix::fs::symlink(&root, &root_link).unwrap();
        assert_eq!(actor_path(&root, &records, &root_link.join(layout)), None);
        let different_target = target_directory(&pool, "android:Acme-other").unwrap();
        assert_eq!(
            actor_path(
                &root,
                &records,
                &different_target.join(actor.file_name().unwrap())
            ),
            None
        );
    }

    #[tokio::test]
    async fn saved_actor_alias_validates_a_captured_disconnect_before_writing() {
        let fixture = super::super::tests::root();
        let workspace = fixture.path().canonicalize().unwrap();
        let root = workspace.join("state");
        let alias = workspace.join("alias");
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        let target = format!("android:Acme-{}", uuid::Uuid::new_v4());
        let client = Caller::new(None, root.clone(), super::super::Kind::Cli).with_target(&target);
        let records = client.directory().unwrap();
        let current = client
            .desired(&records, &json!({"targetId":target}))
            .unwrap();
        let mut prior = client
            .desired(&records, &json!({"targetId":target}))
            .unwrap();
        let old_actor = prior.directory.clone();
        let captures = records.join("disconnects");
        for path in [&current.directory, &old_actor, &captures] {
            storage::directory(path).unwrap();
        }
        storage::write(&records.join("selected.json"), &current).unwrap();

        let capture = captures.join(format!("{}.json", hash("Acme-close")));
        let foreign = workspace.join("foreign");
        storage::directory(&foreign).unwrap();
        prior.directory = foreign.clone();
        storage::write(&capture, &prior).unwrap();
        assert_eq!(
            client
                .disconnect(&records, Some("Acme-close"))
                .await
                .unwrap_err()
                .code,
            "STATE_IO"
        );
        assert!(!foreign.join("disconnected.json").exists());

        prior.directory = alias.join(old_actor.strip_prefix(&workspace).unwrap());
        storage::write(&capture, &prior).unwrap();
        let bytes = std::fs::read(&capture).unwrap();
        let closed = client
            .disconnect(&records, Some("Acme-close"))
            .await
            .unwrap();
        assert_eq!(closed["closed"], true);
        let marker: Value = storage::read(&old_actor.join("disconnected.json"))
            .unwrap()
            .unwrap();
        assert_eq!(marker["epoch"], prior.epoch);
        assert!(!current.directory.join("disconnected.json").exists());
        assert_eq!(std::fs::read(&capture).unwrap(), bytes);
    }
}
