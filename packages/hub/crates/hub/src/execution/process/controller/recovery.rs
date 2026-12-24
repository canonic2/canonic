//! Keep the entire generation intact if a different process still manages
//! one of its guards. The workspace and generation leases are held by the
//! caller. A replaced lock file alone cannot prove a supervisor exited.
use super::{Error, Native, Result, Run, load, native, path};
use canonic_agent_kit::runtime::recovery::{Birth, Inventory, State};
use std::num::NonZeroU32;

type Process = Birth<(u64, u64)>;

fn invalid() -> Error {
    Error::new(
        "guard_protocol",
        "cannot verify the guard controller's process identity",
    )
}

fn birth(process: &Native) -> Result<Process> {
    if process.pid < 2 || process.birth_seconds == 0 || process.birth_micros >= 1_000_000 {
        return Err(invalid());
    }
    Ok(Birth {
        pid: NonZeroU32::new(process.pid).ok_or_else(invalid)?,
        start: (process.birth_seconds, process.birth_micros),
    })
}

fn inspect(process: &Process) -> Result<State> {
    let identity = Native {
        pid: process.pid.get(),
        birth_seconds: process.start.0,
        birth_micros: process.start.1,
    };
    Ok(match native::observe(&identity)? {
        native::Observation::Running => State::Running,
        native::Observation::Gone => State::Gone,
        #[cfg(target_os = "macos")]
        native::Observation::Unreadable => State::Unknown,
    })
}

/// Run after copy detection and storage verification, before any cleanup.
/// A guard launched without controller support has no such file. Keep
/// its existing private report and exact-birth recovery path.
pub(crate) fn check(run: &Run) -> Result<()> {
    let mut inventory = Inventory::default();
    let mut registered = false;
    for (name, service) in &run.services {
        if service.guard.is_none() {
            continue;
        }
        match std::fs::symlink_metadata(path(run, name)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let receipt = load(run, name)?;
        inventory.register(birth(&receipt.owner.process)?, []);
        registered = true;
    }
    if !registered {
        return Ok(());
    }
    let current = native::identity(std::process::id())?.ok_or_else(invalid)?;
    if inventory
        .inspect(&birth(&current)?, inspect)?
        .blocks_shared_cleanup()
    {
        return Err(Error::new(
            "controller_active",
            "a guard's original controller may still be running. Hub will retry after it exits",
        ));
    }
    Ok(())
}
