//! One bounded, idempotent preparation per serving authority.
use super::super::{home::Home, private_state, transport};
use super::super::{home::Overrides, manager::Manager};
use super::{
    CAP, Phase, Transfer, binding, candidate_root, digest, point, random, read, same, valid_id,
    write,
};
use anyhow::{Result, ensure};
use canonic_supervisor_kit::protocol::Identity;
use canonic_supervisor_kit::{client, protocol::Control, version::Version};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    id: String,
    revision: u64,
    candidate: PathBuf,
    build: String,
    fingerprint: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    selection: Selection,
    phase: Phase,
    reason: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u32,
    home: PathBuf,
    binding: canonic_supervisor_kit::endpoint::RootIdentity,
    revision: u64,
    entries: Vec<Outcome>,
}
pub(in crate::integrations::mcp_auth) struct Coordinator {
    home: Home,
    overrides: Overrides,
    book: Mutex<Book>,
    residence: Mutex<Option<(String, canonic_supervisor_kit::core::Hold)>>,
    retry: Mutex<Option<(Selection, Instant)>>,
}
impl Coordinator {
    pub(in crate::integrations::mcp_auth) fn new(
        home: Home,
        overrides: Overrides,
    ) -> Result<Arc<Self>> {
        let canonical = home.dir().canonicalize()?;
        let path = home.run().join("auth-history.json");
        let mut book: Book = if path.try_exists()? {
            private_state::read(&home, &path)?
        } else {
            Book {
                version: 1,
                home: canonical.clone(),
                binding: binding(&home)?,
                revision: 0,
                entries: vec![],
            }
        };
        ensure!(
            book.version == 1
                && book.home == canonical
                && book.binding == binding(&home)?
                && book.entries.len() <= 33,
            "Invalid auth handover history"
        );
        if let Some(record) = read(&home)? {
            for entry in &mut book.entries {
                if entry.selection.id == record.id {
                    entry.phase = record.phase;
                }
            }
        }
        while book.entries.len() > 32
            && book
                .entries
                .iter()
                .all(|entry| entry.phase != Phase::Preparing)
        {
            book.entries.remove(0);
        }
        Ok(Arc::new(Self {
            home,
            overrides,
            book: Mutex::new(book),
            residence: Mutex::new(None),
            retry: Mutex::new(None),
        }))
    }
    fn save(&self, book: &Book) -> Result<()> {
        private_state::write(&self.home, &self.home.run().join("auth-history.json"), book)
    }
    fn retry_after(&self, selection: &Selection, now: Instant) -> Result<Option<Value>> {
        let mut retry = self
            .retry
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth retry lock failed"))?;
        if retry.as_ref().is_some_and(|(_, until)| now >= *until) {
            retry.take();
        }
        Ok(retry.as_ref().filter(|(previous, _)| {
            previous.candidate == selection.candidate && previous.build == selection.build
                && previous.fingerprint == selection.fingerprint
        }).map(|(previous, until)| json!({"id":previous.id,"phase":"deferred","retry_after_ms":until.saturating_duration_since(now).as_millis()})))
    }
    fn release(&self, id: &str) {
        if let Ok(mut residence) = self.residence.lock()
            && residence.as_ref().is_some_and(|(current, _)| current == id)
        {
            residence.take();
        }
    }
    pub(in crate::integrations::mcp_auth) fn cancel(
        &self,
        source: &Identity,
        gate: &canonic_supervisor_kit::core::Admission,
    ) {
        if gate.snapshot().handover_fenced {
            return;
        }
        if let Ok(mut residence) = self.residence.lock() {
            residence.take();
        }
        // Explicit drain may end an inert child immediately; it cannot target a
        // committed successor or a different source/transport incarnation.
        if let Ok(Some(record)) = read(&self.home)
            && record.phase == Phase::Preparing
            && record.source == source.manager_id
            && let Ok(root) = candidate_root(&self.home)
        {
            let options = client::Options {
                io: Duration::from_millis(100),
                readiness: Duration::from_millis(100),
                ..Default::default()
            };
            if let Ok(identity) = client::connect(&root, None, &options)
                && same(&identity, &record.successor)
            {
                let _ = client::control(
                    &root,
                    &Control {
                        control_version: 1,
                        request_id: "cancel-auth-preparation".into(),
                        requires: vec![],
                        manager_id: Some(identity.manager_id),
                        action: "drain".into(),
                        arguments: Value::Null,
                    },
                    &options,
                );
            }
        }
    }
    pub(in crate::integrations::mcp_auth) fn checkpoint(
        &self,
        id: &str,
        stage: &str,
        until: Instant,
    ) -> Result<()> {
        point(&self.home, id, stage, until)
    }
    pub(in crate::integrations::mcp_auth) fn status(&self) -> Result<Value> {
        let book = self
            .book
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth history lock failed"))?;
        let record = read(&self.home)?;
        let outcomes:Vec<_>=book.entries.iter().map(|entry|json!({
            "id":entry.selection.id,"build":entry.selection.build,
            "phase":record.as_ref().filter(|r|r.id==entry.selection.id).map_or(entry.phase,|r|r.phase),"reason":entry.reason
        })).collect();
        Ok(
            json!({"revision":book.revision,"attempts":outcomes,"fingerprint":transport::fingerprint()}),
        )
    }
    #[expect(
        clippy::too_many_lines,
        reason = "Admission checks and durable reservation precede the single asynchronous replacement"
    )]
    pub(in crate::integrations::mcp_auth) fn prepare(
        self: &Arc<Self>,
        manager: &Manager,
        args: Value,
    ) -> Result<Value> {
        let until = Instant::now() + transport::WINDOW;
        let selection: Selection = serde_json::from_value(args)
            .map_err(|_| anyhow::anyhow!("Invalid auth handover selection"))?;
        ensure!(
            valid_id(&selection.id)
                && selection.build.len() <= 128
                && selection.candidate.is_absolute()
                && selection.candidate.as_os_str().len() <= 4096,
            "Invalid auth handover selection"
        );
        let mut book = self
            .book
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth history lock failed"))?;
        if let Some(entry) = book
            .entries
            .iter()
            .find(|entry| entry.selection.id == selection.id)
        {
            ensure!(
                entry.selection.candidate == selection.candidate
                    && entry.selection.build == selection.build
                    && entry.selection.fingerprint == selection.fingerprint,
                "Attempt identity has different inputs"
            );
            let phase = read(&self.home)?
                .filter(|record| record.id == entry.selection.id)
                .map_or(entry.phase, |record| record.phase);
            return Ok(json!({"id":entry.selection.id,"phase":phase}));
        }
        if let Some(entry) = book
            .entries
            .iter()
            .find(|entry| entry.phase == Phase::Preparing)
        {
            ensure!(
                entry.selection.candidate == selection.candidate
                    && entry.selection.build == selection.build
                    && entry.selection.fingerprint == selection.fingerprint,
                "Another auth preparation is active"
            );
            let phase = read(&self.home)?
                .filter(|record| record.id == entry.selection.id)
                .map_or(entry.phase, |record| record.phase);
            return Ok(json!({"id":entry.selection.id,"phase":phase}));
        }
        if let Some(retry) = self.retry_after(&selection, Instant::now())? {
            return Ok(retry);
        }
        let _writer = manager.sessions.authority.enter()?;
        ensure!(
            Version::parse(&selection.build)?
                .is_newer_than(&Version::parse(&manager.identity.build)?),
            "Auth successor must be a newer release"
        );
        ensure!(
            selection.fingerprint == transport::fingerprint(),
            "Resident auth transport changed; retain the serving manager until explicit drain or natural retirement"
        );
        ensure!(
            selection.revision == book.revision,
            "Stale auth handover selection; inspect before requesting a new attempt"
        );
        ensure!(
            !manager.admission.snapshot().quiescing
                && matches!(
                    manager.admission.snapshot().state,
                    canonic_supervisor_kit::core::State::Serving
                        | canonic_supervisor_kit::core::State::Idle
                ),
            "Auth manager is already preparing retirement"
        );
        // Accepted preparation is an obligation even when no login is stored.
        // Otherwise idle retirement can kill the source before it quiesces.
        let residence = manager.admission.hold()?;
        let mut reserved = book.clone();
        reserved.revision = reserved
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Auth history generation exhausted"))?;
        while reserved.entries.len() >= 33 {
            reserved.entries.remove(0);
        }
        reserved.entries.push(Outcome {
            selection: selection.clone(),
            phase: Phase::Preparing,
            reason: None,
        });
        self.save(&reserved)?;
        *book = reserved;
        *self
            .residence
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth preparation residence lock failed"))? =
            Some((selection.id.clone(), residence));
        drop(book);
        let coordinator = Arc::clone(self);
        let authority = Arc::clone(&manager.sessions.authority);
        let manager = manager.clone();
        let id = selection.id.clone();
        let spawned = std::thread::Builder::new()
            .name("hub-auth-handover".into())
            .spawn(move || {
                if let Err(error) = coordinator.replace(&manager, &selection, until) {
                    // No post-fence writer may overwrite an uncertain commit.
                    if !manager.admission.snapshot().handover_fenced
                        && let Err(publication) = coordinator.finish(
                            &manager.sessions.authority,
                            &selection.id,
                            Phase::Deferred,
                            Some(error.to_string()),
                        )
                    {
                        eprintln!(
                            "hub mcp auth manager: cannot publish handover outcome: {publication:#}"
                        );
                    }
                }
                coordinator.release(&selection.id);
            });
        if spawned.is_err() {
            self.release(&id);
            self.finish(
                &authority,
                &id,
                Phase::Failed,
                Some("Could not start auth preparation".into()),
            )?;
        }
        Ok(json!({"id":id,"phase":"preparing"}))
    }
    fn finish(
        &self,
        authority: &super::super::authority::Authority,
        id: &str,
        phase: Phase,
        reason: Option<String>,
    ) -> Result<()> {
        let _writer = authority.enter()?;
        let mut book = self
            .book
            .lock()
            .map_err(|_| anyhow::anyhow!("Auth history lock failed"))?;
        if let Some(entry) = book
            .entries
            .iter_mut()
            .find(|entry| entry.selection.id == id)
        {
            entry.phase = phase;
            entry.reason = reason;
            if matches!(phase, Phase::Failed | Phase::Deferred) {
                *self
                    .retry
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Auth retry lock failed"))? = Some((
                    entry.selection.clone(),
                    Instant::now() + Duration::from_secs(30),
                ));
            }
        }
        while book.entries.len() > 32
            && book
                .entries
                .iter()
                .all(|entry| entry.phase != Phase::Preparing)
        {
            book.entries.remove(0);
        }
        self.save(&book)?;
        if let Some(mut record) = read(&self.home)?
            && record.id == id
            && record.phase == Phase::Preparing
        {
            record.phase = phase;
            write(&self.home, &record)?;
        }
        Ok(())
    }
    #[expect(
        clippy::too_many_lines,
        reason = "Keep image/inventory proof and irreversible source relinquishment in one auditable sequence"
    )]
    fn replace(&self, manager: &Manager, selection: &Selection, until: Instant) -> Result<()> {
        let transport = manager
            .passthrough
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Auth passthrough is unavailable"))?;
        ensure!(
            transport.status()?["fingerprint"] == selection.fingerprint,
            "Auth transport fingerprint differs"
        );
        let candidate = selection.candidate.canonicalize()?;
        let image = digest(&candidate)?;
        ensure!(
            Instant::now() < until,
            "Candidate image validation exceeded preparation deadline"
        );
        let root = candidate_root(&self.home)?;
        root.prepare()?;
        ensure!(!root.leased()?, "A previous auth standby is still alive");
        let successor = Identity::new(
            selection.build.clone(),
            super::super::protocol::PROTOCOL,
            vec![
                super::super::protocol::CAPABILITY.into(),
                super::super::access::CAP.into(),
                CAP.into(),
                "hub-auth-stored-retirement-v1".into(),
            ],
        )?;
        let mut record = Transfer {
            version: 1,
            home: self.home.dir().canonicalize()?,
            binding: binding(&self.home)?,
            id: selection.id.clone(),
            source: manager.identity.manager_id.clone(),
            successor,
            candidate: candidate.clone(),
            digest: image,
            authority_nonce: random()?,
            transport: transport.receipt.clone(),
            fingerprint: selection.fingerprint.clone(),
            phase: Phase::Preparing,
            expires: super::super::record::now() + transport::WINDOW.as_secs(),
        };
        write(&self.home, &record)?;
        let bootstrap = root.path().join("bootstrap.json");
        private_state::write(&self.home, &bootstrap, &record)?;
        let mut launch = super::super::launch::spawn(&self.home, &self.overrides)?;
        launch.args = vec![
            "mcp".into(),
            "auth".into(),
            "manager".into(),
            "standby".into(),
            "--bootstrap".into(),
            bootstrap.into_os_string(),
        ];
        let child = launch.start_reaped_from(&candidate)?;
        let options = client::Options {
            io: Duration::from_millis(500),
            ..client::Options::default()
        };
        let validate = |record: &Transfer| -> Result<()> {
            ensure!(!child.is_finished(), "Auth standby exited");
            let identity = client::connect(&root, None, &options)?;
            ensure!(
                same(&identity, &record.successor),
                "Auth standby identity differs"
            );
            let reply = client::control(
                &root,
                &Control {
                    control_version: 1,
                    request_id: random()?,
                    requires: vec![CAP.into()],
                    manager_id: Some(identity.manager_id),
                    action: "auth_standby".into(),
                    arguments: serde_json::json!({"id":record.id,"nonce":record.authority_nonce}),
                },
                &options,
            )?;
            ensure!(
                reply.code.is_none()
                    && reply.data["digest"] == record.digest
                    && reply.data["fingerprint"] == record.fingerprint
                    && reply.data["candidate"] == candidate.to_string_lossy().as_ref(),
                "Auth standby image or readers differ"
            );
            Ok(())
        };
        loop {
            if validate(&record).is_ok() {
                break;
            }
            ensure!(
                !child.is_finished() && Instant::now() < until,
                "Auth standby did not validate before its deadline"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Err(error) = transport.prepare(&record.id, &record.successor.manager_id, until) {
            let _ = transport.abort(&record.id);
            return Err(error);
        }
        // Transport consent admission is now paused; existing stream bodies stay resident.
        let outcome = (|| -> Result<()> {
            point(&self.home, &record.id, "prepared", until)?;
            let mut preparation = manager.admission.quiesce()?;
            while manager.admission.snapshot().work != 0 || manager.sessions.pending_rpcs() != 0 {
                ensure!(Instant::now() < until, "Credential calls have not settled");
                ensure!(
                    manager.admission.snapshot().quiescing,
                    "Explicit auth drain preempted handover"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut writers = manager.sessions.authority.prepare()?;
            while !writers.ready() {
                ensure!(
                    Instant::now() < until,
                    "Scheduled credential work has not settled"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let bytes = canonic_supervisor_kit::frame::encode_json(
                &manager.sessions.inventory(),
                private_state::LIMIT,
            )?;
            let (_, channel) = client::open(
                &root,
                &canonic_supervisor_kit::protocol::Request {
                    protocol: super::super::protocol::PROTOCOL,
                    request_id: random()?,
                    requires: vec![CAP.into()],
                    payload: json!({"id":record.id,"nonce":record.authority_nonce}),
                },
                &options,
            )?;
            let mut wire = canonic_supervisor_kit::frame::Deadline::new(&channel, until);
            canonic_supervisor_kit::frame::write(&mut wire, &bytes, private_state::LIMIT)?;
            let ack: Value = canonic_supervisor_kit::frame::read_json(&mut wire, 1024)?;
            ensure!(
                ack["accepted"] == true,
                "Auth standby refused the session inventory"
            );
            point(&self.home, &record.id, "exported", until)?;
            let resources = transport.status()?;
            ensure!(
                resources["attempt"] == record.id
                    && resources["fenced"] == false
                    && resources["port"].is_u64()
                    && resources["owner"] == record.source
                    && resources["pending_logins"] == 0,
                "Auth resources changed before fencing"
            );
            ensure!(
                digest(&candidate)? == record.digest && Instant::now() < until,
                "Auth candidate image changed before fencing"
            );
            validate(&record)?;
            // Any failure after this point relinquishes the source. It cannot
            // turn a possibly published commit into resumed credential authority.
            preparation.fence()?;
            let publication = (|| -> Result<()> {
                writers.fence()?;
                let activation = Instant::now() + transport::WINDOW;
                record.expires = super::super::record::now() + transport::WINDOW.as_secs();
                transport.fence(&record.id)?;
                point(&self.home, &record.id, "fenced", activation)?;
                record.phase = Phase::Committed;
                manager.sessions.authority.verify()?;
                write(&self.home, &record)?;
                point(
                    &self.home,
                    &record.id,
                    "committed",
                    Instant::now()
                        + Duration::from_secs(
                            record.expires.saturating_sub(super::super::record::now()),
                        ),
                )
            })();
            // A failed acknowledgement may follow rename/fsync. Never reopen or
            // replace that record with Failed: the named successor reconciles it.
            manager.sessions.stop();
            let release = manager.sessions.authority.release();
            transport.detach();
            self.release(&record.id);
            let checkpoint = point(
                &self.home,
                &record.id,
                "writers_released",
                Instant::now()
                    + Duration::from_secs(
                        record.expires.saturating_sub(super::super::record::now()),
                    ),
            );
            // A settled writer may still be dropping its SDK connection/hold.
            // Do not strand a fenced serving gate on that final RAII boundary.
            loop {
                match preparation.commit() {
                    Ok(()) => break,
                    Err(canonic_supervisor_kit::Error::HandoverBusy)
                        if super::super::record::now() < record.expires =>
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => {
                        let _ = manager.admission.drain();
                        return Err(error.into());
                    }
                }
            }
            release?;
            checkpoint?;
            publication
        })();
        if outcome.is_err() && !manager.admission.snapshot().handover_fenced {
            let _ = transport.abort(&record.id);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (assert_fs::TempDir, Home, Book) {
        let directory = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&Overrides {
            user_dir: Some(directory.path().join(".hub")),
            ..Overrides::default()
        })
        .unwrap();
        home.private_dir(&home.run()).unwrap();
        let book = Book {
            version: 1,
            home: home.dir().canonicalize().unwrap(),
            binding: binding(&home).unwrap(),
            revision: 33,
            entries: (0..33)
                .map(|index| Outcome {
                    selection: Selection {
                        id: format!("attempt-{index}"),
                        revision: index,
                        candidate: directory.path().join("hub"),
                        build: "0.39.1".into(),
                        fingerprint: "fixture".into(),
                    },
                    phase: Phase::Active,
                    reason: None,
                })
                .collect(),
        };
        (directory, home, book)
    }

    #[test]
    fn inspection_keeps_reserved_progress_and_does_not_publish_history() {
        let (_directory, home, mut book) = fixture();
        book.entries.last_mut().unwrap().phase = Phase::Preparing;
        let path = home.run().join("auth-history.json");
        private_state::write(&home, &path, &book).unwrap();
        let published = std::fs::read(&path).unwrap();
        let coordinator = Coordinator::new(home.clone(), Overrides::default()).unwrap();
        let status = coordinator.status().unwrap();
        assert_eq!(status["attempts"].as_array().unwrap().len(), 33);
        assert_eq!(status["attempts"][32]["phase"], "preparing");
        assert_eq!(std::fs::read(&path).unwrap(), published);

        book.entries.last_mut().unwrap().phase = Phase::Active;
        private_state::write(&home, &path, &book).unwrap();
        let published = std::fs::read(&path).unwrap();
        let coordinator = Coordinator::new(home, Overrides::default()).unwrap();
        let status = coordinator.status().unwrap();
        assert_eq!(status["attempts"].as_array().unwrap().len(), 32);
        assert_eq!(status["attempts"][0]["id"], "attempt-1");
        assert_eq!(std::fs::read(&path).unwrap(), published);
    }

    #[test]
    fn cancellation_releases_only_preparation_residence_and_respects_the_fence() {
        let (_directory, home, _book) = fixture();
        let coordinator = Coordinator::new(home, Overrides::default()).unwrap();
        let gate = canonic_supervisor_kit::core::Admission::new();
        gate.ready();
        let unrelated = gate.hold().unwrap();
        *coordinator.residence.lock().unwrap() = Some(("new".into(), gate.hold().unwrap()));
        coordinator.release("old");
        assert_eq!(gate.snapshot().held, 2);
        let source = Identity::new("fixture".into(), 2, vec![]).unwrap();
        coordinator.cancel(&source, &gate);
        assert_eq!(gate.snapshot().held, 1);
        *coordinator.residence.lock().unwrap() = Some(("new".into(), gate.hold().unwrap()));
        let mut preparation = gate.quiesce().unwrap();
        preparation.fence().unwrap();
        coordinator.cancel(&source, &gate);
        assert_eq!(gate.snapshot().held, 2);
        coordinator.release("new");
        assert_eq!(gate.snapshot().held, 1);
        drop(unrelated);
        preparation.commit().unwrap();
    }

    #[test]
    fn terminal_history_eviction_never_erases_the_unresolved_ownership_barrier() {
        let (_directory, home, book) = fixture();
        private_state::write(&home, &home.run().join("auth-history.json"), &book).unwrap();
        let successor = Identity::new("0.39.1".into(), 2, vec![]).unwrap();
        let destination = transport::Destination {
            owner: successor.manager_id.clone(),
            nonce: random().unwrap(),
        };
        let receipt = transport::Receipt {
            identity: Identity::new("0.39.0".into(), 1, vec![transport::CAP.into()]).unwrap(),
            nonce: random().unwrap(),
        };
        let source = random().unwrap();
        let record = Transfer {
            version: 1,
            home: home.dir().canonicalize().unwrap(),
            binding: binding(&home).unwrap(),
            id: "attempt-0".into(),
            source: source.clone(),
            successor,
            candidate: std::env::current_exe().unwrap().canonicalize().unwrap(),
            digest: "0".repeat(64),
            authority_nonce: destination.nonce.clone(),
            transport: receipt.clone(),
            fingerprint: transport::fingerprint().into(),
            phase: Phase::Committed,
            expires: super::super::super::record::now() + transport::WINDOW.as_secs(),
        };
        write(&home, &record).unwrap();
        let path = home.run().join("auth-handover.json");
        let barrier = std::fs::read(&path).unwrap();
        let coordinator = Coordinator::new(home.clone(), Overrides::default()).unwrap();
        assert_eq!(
            coordinator.status().unwrap()["attempts"]
                .as_array()
                .unwrap()
                .len(),
            32
        );
        assert_eq!(std::fs::read(path).unwrap(), barrier);
        assert!(
            super::super::committed(&home, "attempt-0", &source, &destination, &receipt).unwrap()
        );
        assert!(super::super::admit_start(&home).is_err());
    }

    #[test]
    fn a_fenced_history_writer_cannot_publish_even_a_terminal_outcome() {
        let (_directory, home, mut book) = fixture();
        book.entries.last_mut().unwrap().phase = Phase::Preparing;
        let path = home.run().join("auth-history.json");
        private_state::write(&home, &path, &book).unwrap();
        let published = std::fs::read(&path).unwrap();
        let coordinator = Coordinator::new(home.clone(), Overrides::default()).unwrap();
        let authority = super::super::super::authority::Authority::acquire(&home).unwrap();
        let mut preparation = authority.prepare().unwrap();
        preparation.fence().unwrap();
        authority.release().unwrap();
        assert!(
            coordinator
                .finish(&authority, "attempt-32", Phase::Failed, None)
                .is_err()
        );
        assert_eq!(std::fs::read(path).unwrap(), published);
        assert_eq!(
            coordinator.status().unwrap()["attempts"][32]["phase"],
            "preparing"
        );
    }

    #[test]
    fn history_refuses_over_capacity_unknown_readers_and_recreated_roots() {
        let (directory, home, mut book) = fixture();
        let path = home.run().join("auth-history.json");
        book.entries.push(book.entries[0].clone());
        private_state::write(&home, &path, &book).unwrap();
        assert!(Coordinator::new(home.clone(), Overrides::default()).is_err());
        book.entries.pop();
        book.version = 2;
        private_state::write(&home, &path, &book).unwrap();
        assert!(Coordinator::new(home.clone(), Overrides::default()).is_err());
        book.version = 1;
        std::fs::rename(home.dir(), directory.path().join("previous-home")).unwrap();
        home.private_dir(&home.run()).unwrap();
        private_state::write(&home, &path, &book).unwrap();
        let published = std::fs::read(&path).unwrap();
        assert!(Coordinator::new(home.clone(), Overrides::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), published);
        // Startup owns manager/credential exclusion. A live standby still
        // prevents copied-home recovery; after it settles preserve the bytes
        // separately and begin with history bound to the restored home.
        let manager_root = crate::integrations::mcp_auth::manager::root(&home, true).unwrap();
        let _manager =
            canonic_supervisor_kit::endpoint::Lease::acquire(&manager_root, Duration::ZERO)
                .unwrap();
        let _writer = crate::integrations::mcp_auth::authority::Authority::acquire(&home).unwrap();
        let standby_root = super::super::candidate_root(&home).unwrap();
        standby_root.prepare().unwrap();
        let standby =
            canonic_supervisor_kit::endpoint::Lease::acquire(&standby_root, Duration::ZERO)
                .unwrap();
        assert!(super::super::recover_foreign_start(&home).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), published);
        drop(standby);
        super::super::recover_foreign_start(&home).unwrap();
        assert!(Coordinator::new(home.clone(), Overrides::default()).is_ok());
        let archived = std::fs::read_dir(home.run())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("auth-history.foreign-")
            })
            .unwrap();
        assert_eq!(std::fs::read(archived.path()).unwrap(), published);
    }

    #[test]
    fn unusable_handover_records_skip_helper_inspection_and_move_aside_at_cold_start() {
        let (directory, home, _book) = fixture();
        let path = home.run().join("auth-handover.json");
        let mut record = Transfer {
            version: 1,
            home: home.dir().canonicalize().unwrap(),
            binding: binding(&home).unwrap(),
            id: "attempt-0".into(),
            source: random().unwrap(),
            successor: Identity::new("0.39.1".into(), 2, vec![]).unwrap(),
            candidate: std::env::current_exe().unwrap().canonicalize().unwrap(),
            digest: "0".repeat(64),
            authority_nonce: random().unwrap(),
            transport: transport::Receipt {
                identity: Identity::new("0.39.0".into(), 1, vec![transport::CAP.into()]).unwrap(),
                nonce: random().unwrap(),
            },
            fingerprint: transport::fingerprint().into(),
            phase: Phase::Failed,
            expires: 0,
        };
        let manager_root = crate::integrations::mcp_auth::manager::root(&home, true).unwrap();
        let _manager =
            canonic_supervisor_kit::endpoint::Lease::acquire(&manager_root, Duration::ZERO)
                .unwrap();
        let _writer = crate::integrations::mcp_auth::authority::Authority::acquire(&home).unwrap();
        let foreign = Transfer {
            home: directory.path().join("previous-home"),
            ..record.clone()
        };
        let mut invalid = Transfer {
            digest: "short".into(),
            ..record.clone()
        };
        for (transfer, kind) in [(&invalid, "invalid"), (&foreign, "foreign")] {
            private_state::write(&home, &path, transfer).unwrap();
            let published = std::fs::read(&path).unwrap();
            // Authority paths stay strict; the helper's inspection does not
            // fail on what it cannot use.
            assert!(super::super::read(&home).is_err());
            let until = Instant::now() + Duration::from_secs(1);
            assert_eq!(
                transport::committed_port(&home, until, false, false).unwrap(),
                None
            );
            super::super::admit_start(&home).unwrap();
            assert!(!path.exists());
            let prefix = format!("auth-handover.{kind}-");
            let archived = std::fs::read_dir(home.run())
                .unwrap()
                .filter_map(std::result::Result::ok)
                .find(|e| e.file_name().to_string_lossy().starts_with(&prefix))
                .unwrap();
            assert_eq!(std::fs::read(archived.path()).unwrap(), published);
        }
        // A still-settling activation or a live standby keeps the record.
        invalid.phase = Phase::Committed;
        invalid.expires = super::super::super::record::now() + 60;
        private_state::write(&home, &path, &invalid).unwrap();
        let refusal = super::super::admit_start(&home).unwrap_err().to_string();
        assert!(refusal.contains("move the file aside"), "{refusal}");
        assert!(path.exists());
        invalid.expires = 0;
        private_state::write(&home, &path, &invalid).unwrap();
        let standby_root = super::super::candidate_root(&home).unwrap();
        standby_root.prepare().unwrap();
        let standby =
            canonic_supervisor_kit::endpoint::Lease::acquire(&standby_root, Duration::ZERO)
                .unwrap();
        assert!(super::super::recover_foreign_start(&home).is_err());
        assert!(path.exists());
        drop(standby);
        super::super::recover_foreign_start(&home).unwrap();
        assert!(!path.exists());
        // An unknown version is never moved; the refusal names the file.
        record.version = 2;
        private_state::write(&home, &path, &record).unwrap();
        let refusal = super::super::admit_start(&home).unwrap_err().to_string();
        assert!(refusal.contains(&path.display().to_string()), "{refusal}");
        assert!(path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cold_start_classifies_raw_handover_bytes_like_the_strict_reader() {
        use std::os::unix::fs::OpenOptionsExt;
        let (directory, home, _book) = fixture();
        let path = home.run().join("auth-handover.json");
        let publish = |bytes: &[u8], mode: u32| {
            let _ = std::fs::remove_file(&path);
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(mode)
                .open(&path)
                .and_then(|mut file| std::io::Write::write_all(&mut file, bytes))
                .unwrap();
        };
        let record = Transfer {
            version: 1,
            home: home.dir().canonicalize().unwrap(),
            binding: binding(&home).unwrap(),
            id: "attempt-0".into(),
            source: random().unwrap(),
            successor: Identity::new("0.39.1".into(), 2, vec![]).unwrap(),
            candidate: std::env::current_exe().unwrap().canonicalize().unwrap(),
            digest: "0".repeat(64),
            authority_nonce: random().unwrap(),
            transport: transport::Receipt {
                identity: Identity::new("0.39.0".into(), 1, vec![transport::CAP.into()]).unwrap(),
                nonce: random().unwrap(),
            },
            fingerprint: transport::fingerprint().into(),
            phase: Phase::Failed,
            expires: 0,
        };
        let manager_root = crate::integrations::mcp_auth::manager::root(&home, true).unwrap();
        let _manager =
            canonic_supervisor_kit::endpoint::Lease::acquire(&manager_root, Duration::ZERO)
                .unwrap();
        let _writer = crate::integrations::mcp_auth::authority::Authority::acquire(&home).unwrap();

        // A repeated key the derived reader rejects is invalid, even though a
        // generic JSON value keeps the last copy and looks well formed.
        let text = serde_json::to_string(&record).unwrap();
        let digest = format!("\"digest\":\"{}\"", record.digest);
        let duplicated = text.replacen(&digest, &format!("{digest},{digest}"), 1);
        assert_ne!(duplicated, text);
        publish(duplicated.as_bytes(), 0o600);
        assert!(super::super::read(&home).is_err());
        assert_eq!(
            transport::committed_port(&home, Instant::now() + Duration::from_secs(1), false, false)
                .unwrap(),
            None
        );
        super::super::admit_start(&home).unwrap();
        assert!(!path.exists());
        let archived = std::fs::read_dir(home.run())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("auth-handover.invalid-")
            })
            .unwrap();
        assert_eq!(
            std::fs::read(archived.path()).unwrap(),
            duplicated.as_bytes()
        );

        // A path naming another home proves the record foreign even when its
        // binding is malformed, so a committed transfer must prove expiry.
        let mut value = serde_json::to_value(Transfer {
            home: directory.path().join("previous-home"),
            phase: Phase::Committed,
            ..record.clone()
        })
        .unwrap();
        value["binding"] = serde_json::json!("malformed");
        value.as_object_mut().unwrap().remove("expires");
        let foreign = serde_json::to_vec(&value).unwrap();
        publish(&foreign, 0o600);
        let refusal = super::super::admit_start(&home).unwrap_err().to_string();
        // With no deadline to wait for, the refusal must not say to wait.
        assert!(refusal.contains("records no expiry"), "{refusal}");
        assert!(!refusal.contains("retry after"), "{refusal}");
        assert_eq!(std::fs::read(&path).unwrap(), foreign);

        // A file that is not private refuses, names the file and stays put.
        let shared = serde_json::to_vec(&record).unwrap();
        publish(&shared, 0o644);
        let refusal = format!("{:#}", super::super::admit_start(&home).unwrap_err());
        assert!(refusal.contains(&path.display().to_string()), "{refusal}");
        assert!(refusal.contains("not private"), "{refusal}");
        assert_eq!(std::fs::read(&path).unwrap(), shared);
    }

    #[test]
    fn auth_candidate_retry_backoff_suppresses_fresh_ids_but_allows_changed_images_and_expiry() {
        let (_directory, home, mut book) = fixture();
        book.entries.last_mut().unwrap().phase = Phase::Preparing;
        let selection = book.entries.last().unwrap().selection.clone();
        private_state::write(&home, &home.run().join("auth-history.json"), &book).unwrap();
        let coordinator = Coordinator::new(home.clone(), Overrides::default()).unwrap();
        let authority = super::super::super::authority::Authority::acquire(&home).unwrap();
        coordinator
            .finish(&authority, &selection.id, Phase::Deferred, None)
            .unwrap();
        let now = Instant::now();
        for index in 0..100 {
            let mut next = selection.clone();
            next.id = format!("fresh-helper-{index}");
            assert!(coordinator.retry_after(&next, now).unwrap().is_some());
        }
        let mut changed = selection.clone();
        changed.candidate = changed.candidate.with_file_name("new-installation");
        assert!(coordinator.retry_after(&changed, now).unwrap().is_none());
        assert!(
            coordinator
                .retry_after(&selection, now + Duration::from_secs(31))
                .unwrap()
                .is_none()
        );
    }
}
