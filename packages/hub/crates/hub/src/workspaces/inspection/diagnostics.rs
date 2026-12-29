//! Bounded lifecycle evidence; timers never write on each poll.

#[cfg(unix)]
use crate::workspaces::engine::{Engine, lock};
#[cfg(unix)]
use crate::workspaces::model::now;
use crate::workspaces::model::{Binding, Error, Result, valid_id};
use crate::workspaces::storage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventKind {
    Ready,
    IdleEntered,
    IdleCancelled,
    DrainAdmitted,
    DrainRefused,
    Exit,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    manager_id: String,
    at: u64,
    #[expect(
        clippy::struct_field_names,
        reason = "Persisted lifecycle event schema uses event"
    )]
    event: EventKind,
    reason: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    events: Vec<Event>,
}

#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "only the Unix workspace manager records lifecycle events"
    )
)]
pub(crate) struct Log {
    root: Binding,
    record: Record,
}

impl Log {
    pub(crate) fn open(root: Binding) -> Result<Self> {
        let path = root.path.join("manager-events.json");
        let record = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let record: Record = storage::decode(&storage::read(&path)?)?;
                if record.version != 1
                    || record.events.len() > 64
                    || record
                        .events
                        .iter()
                        .any(|event| !valid_id(&event.manager_id) || event.reason.len() > 128)
                {
                    return Err(Error::new(
                        "manager_diagnostics",
                        "invalid lifecycle evidence was preserved",
                    ));
                }
                record
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Record {
                version: 1,
                events: Vec::new(),
            },
            Err(error) => return Err(error.into()),
        };
        Ok(Self { root, record })
    }

    #[cfg(unix)]
    fn record(&mut self, manager: &str, event: EventKind, reason: &str) -> Result<()> {
        storage::verify(&self.root)?;
        if self.record.events.len() == 64 {
            self.record.events.remove(0);
        }
        self.record.events.push(Event {
            manager_id: manager.into(),
            at: now(),
            event,
            reason: reason.into(),
        });
        storage::atomic(
            &self.root.path.join("manager-events.json"),
            &storage::encode(&self.record)?,
        )
    }

    #[cfg(unix)]
    pub(crate) fn view(&self) -> serde_json::Value {
        serde_json::json!(self.record.events)
    }
}

#[cfg(unix)]
impl Engine {
    /// Persists the runtime's lifecycle transitions since the last call. The
    /// log stays locked while events are taken, so concurrent callers persist
    /// them in the order the runtime emitted them.
    pub(crate) fn record_lifecycle(&self) {
        use canonic_supervisor_kit::core::{Event, ExitReason};
        // Diagnostic callbacks retained by the old server cannot write after
        // the ownership publication, including after its locks are released.
        let Ok(store) = lock(&self.store) else { return };
        if store.handover_fenced {
            return;
        }
        let mut log = match lock(&self.diagnostics) {
            Ok(log) => log,
            Err(error) => {
                eprintln!("hub manager: lifecycle evidence: {error}");
                return;
            }
        };
        for event in self.pins.admission().events() {
            let (event, reason) = match event {
                Event::Ready => (EventKind::Ready, "listeners_ready"),
                Event::IdleEntered => (EventKind::IdleEntered, "no_obligations"),
                Event::IdleCancelled => (EventKind::IdleCancelled, "owned_work"),
                // An explicit drain closes admission with work still running;
                // its exit event names the cause.
                Event::DrainAdmitted => (EventKind::DrainAdmitted, "admission_closed"),
                Event::DrainRefused => (EventKind::DrainRefused, "owned_work"),
                Event::RetirementRequested => continue,
                Event::Exit(ExitReason::Policy) => (EventKind::Exit, "empty_grace"),
                Event::Exit(ExitReason::Retired) => (EventKind::Exit, "explicit_retirement"),
                Event::Exit(ExitReason::Drained) => (EventKind::Exit, "drained"),
            };
            if let Err(error) = log.record(&self.manager_id, event, reason) {
                eprintln!("hub manager: lifecycle evidence: {error}");
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn evidence_is_bounded_persists_exit_and_refuses_foreign_paths() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().join("profile");
        storage::directory(&root).unwrap();
        let mut log = Log::open(storage::binding(&root).unwrap()).unwrap();
        let manager = crate::workspaces::model::id().unwrap();
        for _ in 0..70 {
            log.record(&manager, EventKind::IdleEntered, "no_obligations")
                .unwrap();
        }
        log.record(&manager, EventKind::Exit, "empty_grace")
            .unwrap();
        let reloaded = Log::open(storage::binding(&root).unwrap()).unwrap();
        assert_eq!(reloaded.view().as_array().unwrap().len(), 64);
        assert_eq!(reloaded.view()[63]["event"], "exit");
        let path = root.join("manager-events.json");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(temp.path().join("foreign"), &path).unwrap();
        assert!(log.record(&manager, EventKind::Ready, "ready").is_err());
        assert!(!temp.path().join("foreign").exists());
    }
}
