//! Authority and executable identity for a planned coordinator replacement.
use super::{BUILD_ID, PROTOCOL, RELEASE, clock::Awake, host, service::Service, storage};
use crate::error::{Error, Result};
use canonic_mcp_kit::worker::installation::{self, Image};
use canonic_supervisor_kit::{
    core::Admission,
    endpoint::{Lease, RootIdentity},
    frame,
    version::Version,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::{
        fd::{AsFd as _, OwnedFd},
        unix::{fs::MetadataExt as _, net::UnixStream, process::CommandExt as _},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

mod package;
pub(super) mod receipts;

pub(super) const CAPABILITY: &str = "testrun_manager_handover_v1";
const IMAGE_STORE: &str = ".testrun-manager";
const EXECUTABLE: &str = "testrun";
const STATE: u64 = 1;
pub(super) const BUDGET: Duration = Duration::from_secs(10);
const ACTIVATION_BUDGET: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Process {
    pub(super) pid: u32,
    birth: u64,
}

impl Process {
    pub(super) fn observe(pid: u32) -> Option<Self> {
        Some(Self {
            pid,
            birth: crate::process::start_time(pid)?,
        })
    }

    pub(super) fn current() -> Result<Self> {
        Self::observe(std::process::id()).ok_or_else(|| failure("Cannot identify this process"))
    }

    pub(super) fn live(&self) -> bool {
        Self::observe(self.pid).as_ref() == Some(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Coordinator {
    pub(super) process: Process,
    pub(super) incarnation: String,
    pub(super) build: String,
    pub(super) binary: String,
    protocol: u32,
    state: u64,
    owner_protocol: u32,
    device_protocol: u32,
}

impl Coordinator {
    pub(super) fn current(incarnation: String) -> Result<Self> {
        Ok(Self {
            process: Process::current()?,
            incarnation,
            build: RELEASE.into(),
            binary: BUILD_ID.into(),
            protocol: PROTOCOL,
            state: STATE,
            owner_protocol: super::retained::PROTOCOL,
            device_protocol: super::WIRE,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transfer {
    pub(super) attempt: uuid::Uuid,
    pub(super) successor: Coordinator,
    pub(super) owners: Vec<super::retained::Owner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pool: Option<super::service::registry::PoolSnapshot>,
    pub(super) requests: Vec<String>,
    pub(super) active: bool,
    until: Awake,
}

impl Transfer {
    pub(super) fn eligible(&self) -> bool {
        (self.active || Awake::now() < self.until) && self.successor.process.live()
    }

    fn verify_owners(&self, root: &Path, deadline: Instant) -> Result<()> {
        let targets: std::collections::BTreeSet<_> =
            self.pool.iter().flat_map(|pool| pool.targets()).collect();
        let owners: std::collections::BTreeSet<_> = self
            .owners
            .iter()
            .map(|owner| {
                self.pool
                    .as_ref()
                    .map_or(owner.target.as_str(), |pool| pool.primary(&owner.target))
            })
            .collect();
        if owners.len() != self.owners.len()
            || !targets.iter().all(|target| owners.contains(target))
            || owners
                .iter()
                .any(|target| !super::retained::program_target(target) && !targets.contains(target))
        {
            return Err(failure(
                "The retained inventory does not match the target pool",
            ));
        }
        for owner in &self.owners {
            owner.verify(root, deadline)?;
        }
        Ok(())
    }

    fn activation_inventory(&mut self, mut verified: impl FnMut(&super::retained::Owner) -> bool) {
        // Losing a target after commit cannot reopen the old writer. Retain
        // every other independently verified owner and leave durable cleanup
        // records for the targets whose owners can no longer be proved.
        self.owners.retain(|owner| {
            if verified(owner) {
                return true;
            }
            if let Some(pool) = &mut self.pool {
                pool.remove(&owner.target);
            }
            false
        });
        if self
            .pool
            .as_ref()
            .is_some_and(|pool| pool.targets().next().is_none())
        {
            self.pool = None;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Authority {
    version: u64,
    root: RootIdentity,
    pub(super) coordinator: Coordinator,
    pub(super) transfer: Option<Transfer>,
}

impl Authority {
    pub(super) fn pending(&self) -> Option<&Transfer> {
        self.transfer.as_ref().filter(|transfer| !transfer.active)
    }

    pub(super) fn new(root: &Path, coordinator: Coordinator) -> Result<Self> {
        Ok(Self {
            version: STATE,
            root: root_identity(root)?,
            coordinator,
            transfer: None,
        })
    }

    pub(super) fn read(root: &Path) -> Result<Option<Self>> {
        Self::load(root, false)
    }

    /// Ordinary startup holds the current root lease. A copied authority can
    /// only be recovered when its original coordinator and successor are gone.
    fn load(root: &Path, recover_moved: bool) -> Result<Option<Self>> {
        let record = storage::read_versioned::<Self>(
            &root.join("coordinator.json"),
            "manager authority",
            STATE,
        )?;
        if let Some(record) = &record
            && record.root != root_identity(root)?
            && (!recover_moved
                || record.coordinator.process.live()
                || record
                    .transfer
                    .as_ref()
                    .is_some_and(|transfer| transfer.successor.process.live()))
        {
            return Err(failure("The manager authority belongs to another data root")
                .details(serde_json::json!({"recovery":"Stop the original manager before starting this copy of its data root"})));
        }
        Ok(record)
    }

    pub(super) fn write(&self, root: &Path) -> Result<()> {
        if self.root != root_identity(root)? {
            return Err(failure("The manager data root was replaced"));
        }
        storage::write(&root.join("coordinator.json"), self)
    }
}

fn root_identity(root: &Path) -> Result<RootIdentity> {
    host::root(root)?
        .identity()
        .map_err(|error| host::failure(&error))
}

pub(super) fn failure(message: &str) -> Error {
    Error::new("HANDOVER_FAILED", message)
}

pub(super) struct Installation {
    pub(super) executable: PathBuf,
    anchor: PathBuf,
    build: String,
    resident: Option<String>,
    _lease: Option<File>,
    stamp: ImageStamp,
}

#[derive(Clone, PartialEq, Eq)]
struct ImageStamp(u64, u64, u64, i64, i64);

impl ImageStamp {
    fn read(executable: &Path) -> Result<Self> {
        let metadata = std::fs::symlink_metadata(executable)
            .ok()
            .filter(|metadata| metadata.is_file())
            .ok_or_else(|| failure("The verified executable was replaced"))?;
        Ok(Self(
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ))
    }
}

impl Installation {
    pub(super) fn candidate(anchor: &Path) -> Result<Option<Self>> {
        if std::fs::symlink_metadata(anchor).is_ok_and(|metadata| metadata.is_symlink()) {
            return package::selected(anchor);
        }
        let image = installation::read(anchor, IMAGE_STORE, EXECUTABLE)
            .map_err(|_| failure("Cannot verify the Testrun installation receipt"))?;
        image.map(Self::verify).transpose()
    }

    fn verify(image: Image) -> Result<Self> {
        let lease = installation::hold_image(&image)
            .map_err(|_| failure("The Testrun installation image is being replaced"))?;
        let stamp = ImageStamp::read(&image.image)?;
        installation::verify(&image, Instant::now() + BUDGET)
            .map_err(|_| failure("The Testrun image differs from its installation receipt"))?;
        let installation = Self {
            executable: image.image,
            anchor: image.anchor,
            build: image.build,
            resident: Some(image.resident),
            _lease: Some(lease),
            stamp,
        };
        installation.revalidate()?;
        Ok(installation)
    }

    pub(super) fn current() -> Result<Option<Self>> {
        let running = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|_| failure("Cannot locate the running Testrun image"))?;
        if let Some(package) = package::running(&running)? {
            return Ok((package.build == RELEASE).then_some(package));
        }
        let anchor = local_install_executable(&running);
        let Some(mut image) = installation::read(&anchor, IMAGE_STORE, EXECUTABLE)
            .map_err(|_| failure("Cannot read this Testrun installation receipt"))?
        else {
            return Ok(None);
        };
        if running != anchor && running != image.image {
            // Workers can start from their coordinator's immutable image after
            // the installation receipt advances to a later release.
            let Some(digest) = running
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .filter(|digest| installation::valid_digest(digest))
            else {
                return Ok(None);
            };
            image.image = running.clone();
            image.digest = digest.into();
            image.build = RELEASE.into();
            image.resident = resident();
        }
        if image.build != RELEASE || image.resident != resident() {
            return Ok(None);
        }
        if running == anchor
            && installation::digest(&running, Instant::now() + BUDGET)
                .ok()
                .as_ref()
                != Some(&image.digest)
        {
            return Ok(None);
        }
        Self::verify(image).map(Some)
    }

    pub(super) fn compatible_newer(&self) -> bool {
        self.resident
            .as_ref()
            .is_none_or(|resident| resident.starts_with(&format!("{PROTOCOL}:{STATE}:")))
            && Version::parse(&self.build)
                .ok()
                .zip(Version::parse(RELEASE).ok())
                .is_some_and(|(candidate, current)| candidate.is_newer_than(&current))
    }

    pub(super) fn revalidate(&self) -> Result<()> {
        if ImageStamp::read(&self.executable)? == self.stamp {
            Ok(())
        } else {
            Err(failure("The verified executable changed during launch"))
        }
    }

    fn verify_successor(&self, pid: u32, hello: &Coordinator) -> Result<()> {
        self.revalidate()?;
        if Process::observe(pid).as_ref() != Some(&hello.process)
            || hello.build != self.build
            || self
                .resident
                .as_ref()
                .is_some_and(|resident| resident != &format!("{PROTOCOL}:{STATE}:{}", hello.binary))
            || uuid::Uuid::parse_str(&hello.incarnation).is_err()
        {
            return Err(failure(
                "The successor process does not match the installed image",
            ));
        }
        if hello.protocol != PROTOCOL
            || hello.state != STATE
            || hello.owner_protocol != super::retained::PROTOCOL
            || hello.device_protocol != super::WIRE
        {
            return Err(Error::new(
                "HANDOVER_INCOMPATIBLE",
                "The successor uses a different manager or owner protocol",
            ));
        }
        Ok(())
    }
}

fn resident() -> String {
    format!("{PROTOCOL}:{STATE}:{BUILD_ID}")
}

pub(crate) fn local_install_executable(executable: &Path) -> PathBuf {
    let store = executable.parent().and_then(Path::parent);
    match store.filter(|store| store.ends_with(IMAGE_STORE) && executable.ends_with(EXECUTABLE)) {
        Some(store) => store.with_file_name(EXECUTABLE),
        None => executable.to_owned(),
    }
}

pub(crate) fn publish() -> Result<serde_json::Value> {
    let running =
        std::env::current_exe().map_err(|_| failure("Cannot find this Testrun executable"))?;
    installation::publish(&running, IMAGE_STORE, EXECUTABLE, RELEASE, &resident())
        .map_err(|_| failure("Cannot publish the Testrun manager image"))?;
    Ok(serde_json::json!({"published":true}))
}

const FRAME: usize = 512 * 1024;

pub(super) struct Handover {
    pub(super) installation: std::sync::Arc<Installation>,
    pub(super) coordinator: Coordinator,
    attempt: Mutex<Attempt>,
}

#[derive(Default)]
struct Attempt {
    outcome: Option<serde_json::Value>,
    incompatible: Option<ImageStamp>,
}

impl Handover {
    pub(super) fn new(
        installation: std::sync::Arc<Installation>,
        coordinator: Coordinator,
    ) -> Self {
        Self {
            installation,
            coordinator,
            attempt: Mutex::default(),
        }
    }

    pub(super) fn record_activation(&mut self, prepared: &Transfer, active: &Transfer) {
        let lost: Vec<_> = prepared
            .owners
            .iter()
            .filter(|owner| !active.owners.contains(owner))
            .map(|owner| &owner.target)
            .collect();
        if !lost.is_empty() {
            self.attempt = Mutex::new(Attempt {
                outcome: Some(serde_json::json!({
                    "phase":"active", "attempt":active.attempt, "successor":self.coordinator.incarnation,
                    "unavailableTargets":lost,
                })),
                ..Attempt::default()
            });
        }
    }

    pub(super) fn offer(
        &self,
        service: &Service,
        gate: &Admission,
        lease: &Lease,
        build: &str,
    ) -> Result<serde_json::Value> {
        use serde_json::json;
        if gate.snapshot().handover_fenced {
            return Ok(self.status(&service.root));
        }
        let Ok(mut attempt) = self.attempt.try_lock() else {
            return Ok(json!({"phase":"preparing"}));
        };
        let blockers = service.handover_blockers();
        let outcome = if !blockers.is_empty() {
            json!({"phase":"deferred","blockers":blockers})
        } else {
            match Installation::candidate(&self.installation.anchor) {
                Ok(Some(candidate)) if candidate.build == build && candidate.compatible_newer() => {
                    if attempt.incompatible.as_ref() == Some(&candidate.stamp) {
                        let outcome = unsupported();
                        attempt.outcome = Some(outcome.clone());
                        return Ok(outcome);
                    }
                    match self.replace(service, gate, lease, &candidate) {
                        Ok(transfer) => {
                            json!({"phase":"committed","attempt":transfer.attempt,"successor":transfer.successor.incarnation})
                        }
                        Err(error) if error.code == "HANDOVER_INCOMPATIBLE" => {
                            attempt.incompatible = Some(candidate.stamp.clone());
                            unsupported()
                        }
                        Err(error) if gate.snapshot().handover_fenced => {
                            json!({"phase":"reconciling","error":error})
                        }
                        Err(error) => json!({"phase":"deferred","error":error}),
                    }
                }
                Ok(Some(_)) => {
                    json!({"phase":"unsupported","reason":"The installed candidate has a different build or state contract"})
                }
                Ok(None) => {
                    json!({"phase":"unsupported","reason":"No verified installation receipt"})
                }
                Err(error) => json!({"phase":"deferred","error":error}),
            }
        };
        attempt.outcome = Some(outcome.clone());
        Ok(outcome)
    }

    pub(super) fn status(&self, root: &Path) -> serde_json::Value {
        self.attempt.try_lock().map_or_else(
            |_| serde_json::json!({"phase":"preparing"}),
            |attempt| {
                attempt.outcome.clone().unwrap_or_else(|| {
                    let durable = Authority::read(root).ok().flatten().and_then(|record| record.transfer);
                    match durable {
                        Some(transfer) if transfer.active && transfer.successor == self.coordinator => serde_json::json!({"phase":"active","attempt":transfer.attempt,"successor":self.coordinator.incarnation}),
                        _ => serde_json::json!({"phase":"idle"}),
                    }
                })
            },
        )
    }

    fn replace(
        &self,
        service: &Service,
        gate: &Admission,
        lease: &Lease,
        candidate: &Installation,
    ) -> Result<Transfer> {
        let deadline = Instant::now() + BUDGET;
        let (mut child, mut channel) = start(candidate, &service.root)?;
        let hello: Coordinator = read(&mut channel, deadline)?;
        candidate.verify_successor(child.id(), &hello)?;
        let mut preparation = gate.quiesce().map_err(|error| host::failure(&error))?;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        while gate.snapshot().work != 0 || gate.snapshot().held > service.handover_holds() {
            if remaining().is_zero() {
                return Err(failure("Admitted work or cleanup is still running"));
            }
            std::thread::sleep(Duration::from_millis(10).min(remaining()));
        }
        if !service.handover_blockers().is_empty() {
            return Err(failure(
                "An unsupported resource became active during preparation",
            ));
        }
        let owners = service
            .retained_resources
            .as_ref()
            .ok_or_else(|| failure("The predecessor has no retained owner registry"))?
            .inventory();
        let mut transfer = Transfer {
            attempt: uuid::Uuid::new_v4(),
            successor: hello,
            owners,
            pool: service.handover_pool()?,
            requests: service.handover_requests(),
            active: false,
            until: Awake::now().later(BUDGET),
        };
        let mut authority = Authority::new(&service.root, self.coordinator.clone())?;
        authority.transfer = Some(transfer.clone());
        send(&mut channel, &authority, deadline)?;
        let prepared: uuid::Uuid = read(&mut channel, deadline)?;
        if prepared != transfer.attempt || !transfer.successor.process.live() {
            return Err(failure("The successor did not prepare this inventory"));
        }
        let current = Authority::read(&service.root)?;
        if !service.handover_blockers().is_empty()
            || gate.snapshot().held > service.handover_holds()
            || current.as_ref().is_none_or(|record| {
                record.coordinator != self.coordinator || record.pending().is_some()
            })
            || service
                .retained_resources
                .as_ref()
                .is_none_or(|resources| resources.inventory() != transfer.owners)
            || service.handover_requests() != transfer.requests
            || service.handover_pool()? != transfer.pool
        {
            return Err(failure(
                "The authority or owner inventory changed during preparation",
            ));
        }
        transfer.verify_owners(&service.root, deadline)?;
        candidate.revalidate()?;
        lease.verify().map_err(|error| host::failure(&error))?;
        // The current writer is still authoritative here. Preserve the
        // dispatch guards even if fencing succeeds and publication fails.
        receipts::archive(&service.root, &transfer)?;
        preparation.fence().map_err(|error| host::failure(&error))?;
        let committed = (|| {
            candidate.revalidate()?;
            lease.verify().map_err(|error| host::failure(&error))?;
            if !transfer.successor.process.live() {
                return Err(failure("The prepared successor exited before publication"));
            }
            // Preparation did not consume the successor's lease budget.
            transfer.until = Awake::now().later(ACTIVATION_BUDGET);
            authority.transfer = Some(transfer.clone());
            authority.write(&service.root)
        })();
        // Publication may have reached disk even if directory synchronization
        // failed. The successor reconciles the exact durable record under lease.
        service.release_hold();
        if let Err(error) = preparation.commit() {
            eprintln!("testrun: fenced predecessor could not retire: {error}");
            std::process::exit(1);
        }
        child.reap();
        let _ = send(&mut channel, &transfer.attempt, deadline);
        committed.map_err(|error| Error::new("HANDOVER_RECONCILIATION", "The predecessor fenced admission; the next lease holder will reconcile the durable authority")
            .details(serde_json::json!({"attempt":transfer.attempt,"cause":error})))?;
        Ok(transfer)
    }
}

fn unsupported() -> serde_json::Value {
    serde_json::json!({"phase":"unsupported","reason":"The installed candidate uses a different manager or owner protocol"})
}

struct Candidate(Option<Child>);

impl Candidate {
    fn id(&self) -> u32 {
        self.0.as_ref().expect("candidate is still owned").id()
    }

    fn reap(&mut self) {
        if let Some(mut child) = self.0.take() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

impl Drop for Candidate {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start(candidate: &Installation, root: &Path) -> Result<(Candidate, UnixStream)> {
    candidate.revalidate()?;
    let refused = |_| failure("Cannot start the verified successor process");
    let (channel, child) = UnixStream::pair().map_err(refused)?;
    let log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("owner.log"))
        .map_err(refused)?;
    let output = log.try_clone().map_err(refused)?;
    let child = Command::new(&candidate.executable)
        .args(["managed-owner", "--root"])
        .arg(root)
        .arg("--handover")
        .stdin(Stdio::from(OwnedFd::from(child)))
        .stdout(output)
        .stderr(log)
        .process_group(0)
        .spawn()
        .map_err(refused)?;
    Ok((Candidate(Some(child)), channel))
}

fn read<T: serde::de::DeserializeOwned>(channel: &mut UnixStream, deadline: Instant) -> Result<T> {
    frame::read_json(&mut frame::Deadline::new(channel, deadline), FRAME)
        .map_err(|_| failure("The successor exchange could not be read"))
}

fn send(channel: &mut UnixStream, value: &impl Serialize, deadline: Instant) -> Result<()> {
    frame::write_json(&mut frame::Deadline::new(channel, deadline), value, FRAME)
        .map_err(|_| failure("The successor exchange could not be written"))
}

pub(super) fn prepare_successor(root: &Path, coordinator: &Coordinator) -> Result<Transfer> {
    let deadline = Instant::now() + BUDGET;
    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|_| failure("The successor lacks its private channel"))?;
    let mut channel = UnixStream::from(fd);
    send(&mut channel, coordinator, deadline)?;
    let authority: Authority = read(&mut channel, deadline)?;
    let current = Authority::read(root)?.ok_or_else(|| failure("Missing predecessor authority"))?;
    let transfer = authority
        .pending()
        .filter(|transfer| transfer.successor == *coordinator)
        .ok_or_else(|| failure("The standby inventory names another successor"))?;
    // SAFETY: the kernel supplies our parent PID. Preparation must finish
    // while the process that created this private channel is still our parent.
    let peer = u32::try_from(unsafe { libc::getppid() })
        .ok()
        .and_then(Process::observe);
    if authority.root != current.root
        || authority.coordinator != current.coordinator
        || peer.as_ref() != Some(&current.coordinator.process)
    {
        return Err(failure("The standby inventory names another predecessor"));
    }
    transfer.verify_owners(root, deadline)?;
    send(&mut channel, &transfer.attempt, deadline)?;
    // A closed channel can hide a durable commit. Startup checks the exact
    // record again after acquiring the exclusive manager lease.
    let _ = read::<uuid::Uuid>(&mut channel, deadline);
    Ok(transfer.clone())
}

pub(super) fn activate(
    root: &Path,
    coordinator: &Coordinator,
    prepared: Option<&Transfer>,
) -> Result<Authority> {
    let previous = Authority::load(root, prepared.is_none())?;
    let pending = previous.as_ref().and_then(Authority::pending);
    let Some(prepared) = prepared else {
        if pending.is_some_and(Transfer::eligible) {
            return Err(failure(
                "The committed successor is still acquiring manager authority",
            ));
        }
        if let Some(transfer) = previous
            .as_ref()
            .and_then(|record| record.transfer.as_ref())
        {
            receipts::archive(root, transfer)?;
        }
        return Authority::new(root, coordinator.clone());
    };
    let Some(pending) = pending.filter(|pending| pending.eligible()) else {
        return Err(failure("The successor inventory was never committed"));
    };
    let mut transfer = prepared.clone();
    transfer.until = pending.until;
    if *pending != transfer {
        return Err(failure(
            "The committed inventory differs from the prepared inventory",
        ));
    }
    let deadline = Instant::now() + BUDGET;
    transfer.activation_inventory(|owner| owner.verify_identity(root, deadline).is_ok());
    if !transfer.eligible() {
        return Err(failure("The successor activation budget expired"));
    }
    receipts::archive(root, pending)?;
    let mut authority = Authority::new(root, coordinator.clone())?;
    transfer.active = true;
    authority.transfer = Some(transfer);
    Ok(authority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn activation_preserves_healthy_owners_when_one_target_disappears() {
        let successor = Coordinator::current(Uuid::new_v4().to_string()).unwrap();
        let now = Awake::now();
        let lost = "browser:acme";
        let device = "android:Acme-device";
        let alias = "android-avd:Acme-device";
        let program = "command:acme";
        let owners = [lost, alias, program].map(|target| {
            serde_json::from_value(json!({
                "target":target, "process":successor.process, "generation":Uuid::new_v4(),
                "instance":Uuid::new_v4(), "build":successor.build,
            }))
            .unwrap()
        });
        let pool = serde_json::from_value(json!({
            "id":Uuid::new_v4(), "generation":1, "created":0,
            "targets":{(lost):now,(device):now}, "aliases":{(alias):device},
        }))
        .unwrap();
        let mut transfer = Transfer {
            attempt: Uuid::new_v4(),
            successor,
            owners: owners.into(),
            pool: Some(pool),
            requests: vec![],
            active: false,
            until: now.later(BUDGET),
        };
        transfer.activation_inventory(|owner| owner.target != lost);
        assert_eq!(
            transfer
                .owners
                .iter()
                .map(|owner| owner.target.as_str())
                .collect::<Vec<_>>(),
            [alias, program]
        );
        let pool = transfer.pool.unwrap();
        assert_eq!(pool.targets().collect::<Vec<_>>(), [device]);
        assert_eq!(pool.primary(alias), device);
    }
}
