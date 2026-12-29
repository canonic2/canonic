//! Inert reader proof followed by exact committed-owner activation.
#[cfg(test)]
mod tests;
use super::super::{home::Home, private_state, transport};
use super::{Phase, Transfer, binding, candidate_root, digest, point, read, same};
use anyhow::{Context, Result, ensure};
use canonic_supervisor_kit::{
    core::{Admission, Explicit},
    endpoint::Lease,
    protocol::{Control, ProductError, Request},
    server::{self, Handler},
};
use serde_json::{Value, json};
use std::path::Path;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Native credential APIs can block on an unlock prompt. This inert/activating
/// CLI process has no post-fence rollback; process loss releases its leases.
pub(in crate::integrations::mcp_auth) struct Activation(Arc<std::sync::atomic::AtomicBool>);
impl Activation {
    fn new(until: Instant) -> Result<Self> {
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watch = Arc::clone(&finished);
        std::thread::Builder::new()
            .name("hub-auth-activation-deadline".into())
            .spawn(move || {
                while !watch.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(
                        Duration::from_millis(10)
                            .min(until.saturating_duration_since(Instant::now())),
                    );
                }
                if !watch.load(std::sync::atomic::Ordering::SeqCst) {
                    eprintln!("hub mcp auth manager: activation deadline expired");
                    std::process::exit(1);
                }
            })?;
        Ok(Self(finished))
    }
}
impl Drop for Activation {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
struct Standby {
    record: Transfer,
    image: String,
    home: Home,
    inventory: Arc<Mutex<Option<super::super::sessions::Inventory>>>,
}

fn read_inventory(
    home: &Home,
    wire: &mut impl std::io::Read,
) -> Result<super::super::sessions::Inventory> {
    let bytes = canonic_supervisor_kit::frame::read(wire, private_state::LIMIT)?;
    let inventory = serde_json::from_slice(&bytes)?;
    super::super::sessions::Sessions::validate_inventory(home, &inventory)?;
    Ok(inventory)
}
impl Handler for Standby {
    fn open(
        &self,
        r: &Request,
        _: &server::Context<'_>,
    ) -> Result<canonic_supervisor_kit::connection::Handoff, ProductError> {
        if r.payload["id"] != self.record.id || r.payload["nonce"] != self.record.authority_nonce {
            return Err(ProductError(
                json!({"error":"Invalid auth inventory authority"}),
            ));
        }
        let slot = Arc::clone(&self.inventory);
        let home = self.home.clone();
        Ok(canonic_supervisor_kit::connection::Handoff::new(
            Value::Null,
            move |connection| {
                let _ = std::thread::spawn(move || {
                    let mut wire = canonic_supervisor_kit::frame::Deadline::new(
                        connection.stream(),
                        Instant::now() + Duration::from_secs(3),
                    );
                    let accepted = (|| -> Result<()> {
                        let inventory = read_inventory(&home, &mut wire)?;
                        let mut target = slot
                            .lock()
                            .map_err(|_| anyhow::anyhow!("Auth inventory lock failed"))?;
                        ensure!(target.is_none(), "Auth inventory was already supplied");
                        *target = Some(inventory);
                        Ok(())
                    })()
                    .is_ok();
                    let _ = canonic_supervisor_kit::frame::write_json(
                        &mut wire,
                        &json!({"accepted":accepted}),
                        1024,
                    );
                });
            },
        ))
    }
    fn call(&self, _: &Request, _: &server::Context<'_>) -> Result<Value, ProductError> {
        Err(ProductError(
            json!({"error":"Standby has no credential authority"}),
        ))
    }
    fn extensions(&self) -> &[&str] {
        &["auth_standby"]
    }
    fn control_role(&self, _: &Control) -> canonic_supervisor_kit::core::ControlRole {
        canonic_supervisor_kit::core::ControlRole::Inspection
    }
    fn control(&self, r: &Control, _: &server::Context<'_>) -> Result<Value, ProductError> {
        if r.action != "auth_standby"
            || r.manager_id.as_deref() != Some(self.record.successor.manager_id.as_str())
            || r.arguments["id"] != self.record.id
            || r.arguments["nonce"] != self.record.authority_nonce
        {
            return Err(ProductError(json!({"error":"Invalid standby authority"})));
        }
        Ok(
            json!({"digest":self.image,"fingerprint":transport::fingerprint(),"candidate":self.record.candidate}),
        )
    }
}
#[expect(
    clippy::too_many_lines,
    reason = "The inert proof, committed-owner recheck and lease acquisition form one ordered activation sequence"
)]
pub(in crate::integrations::mcp_auth) fn serve(path: &Path) -> Result<()> {
    let overrides = super::super::home::Overrides::from_environment();
    let home = Home::locate(&overrides)?;
    let root = candidate_root(&home)?;
    ensure!(
        path == root.path().join("bootstrap.json"),
        "Foreign auth standby bootstrap"
    );
    let record: Transfer = private_state::read(&home, path)?;
    ensure!(
        record.home == home.dir().canonicalize()?
            && record.binding == binding(&home)?
            && record.phase == Phase::Preparing
            && record.successor.build == env!("CARGO_PKG_VERSION")
            && record.fingerprint == transport::fingerprint()
            && record.expires >= super::super::record::now(),
        "Incompatible auth standby bootstrap"
    );
    ensure!(
        std::env::current_exe()?.canonicalize()? == record.candidate,
        "Auth standby executable differs"
    );
    let image = digest(&std::env::current_exe()?)?;
    ensure!(image == record.digest, "Auth standby image digest differs");
    let lease = Lease::acquire(&root, Duration::ZERO)?;
    std::fs::remove_file(path)?;
    let admission = Admission::new();
    let inventory = Arc::new(Mutex::new(None));
    let watching = admission.clone();
    let inspect_home = home.clone();
    let expected = record.clone();
    let poll = std::thread::spawn(move || {
        let until = Instant::now() + transport::WINDOW * 2;
        loop {
            if Instant::now() >= until {
                let _ = watching.drain();
                return;
            }
            match read(&inspect_home) {
                Ok(Some(current))
                    if current.id == expected.id
                        && current.source == expected.source
                        && same(&current.successor, &expected.successor) =>
                {
                    if current.phase != Phase::Preparing {
                        let _ = watching.drain();
                        return;
                    }
                    if super::super::record::now() > current.expires {
                        let _ = watching.drain();
                        return;
                    }
                }
                _ => {
                    let _ = watching.drain();
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    server::serve(
        lease,
        record.successor.clone(),
        admission,
        Arc::new(Standby {
            record: record.clone(),
            image,
            home: home.clone(),
            inventory: Arc::clone(&inventory),
        }),
        &Explicit,
        server::Options::default(),
    )?;
    let _ = poll.join();
    let committed =
        read(&home)?.ok_or_else(|| anyhow::anyhow!("Auth handover record disappeared"))?;
    ensure!(
        committed.id == record.id
            && committed.source == record.source
            && same(&committed.successor, &record.successor)
            && committed.digest == record.digest
            && committed.phase == Phase::Committed,
        "Auth standby was not committed"
    );
    let until = Instant::now()
        + Duration::from_secs(
            committed
                .expires
                .saturating_sub(super::super::record::now())
                .min(transport::WINDOW.as_secs()),
        );
    let root = super::super::manager::root(&home, false)?;
    let activation = Activation::new(until)?;
    loop {
        ensure!(Instant::now() < until, "Auth activation deadline expired");
        match Lease::acquire(&root, Duration::ZERO) {
            Ok(lease) => {
                // Re-read under the fresh manager exclusion before any store read.
                let current = read(&home)?
                    .ok_or_else(|| anyhow::anyhow!("Missing committed auth handover"))?;
                ensure!(
                    current.id == record.id
                        && same(&current.successor, &record.successor)
                        && current.phase == Phase::Committed
                        && super::super::record::now() <= current.expires,
                    "Auth committed successor changed or expired"
                );
                point(&home, &current.id, "successor_lease", until)
                    .context("Auth successor lease checkpoint")?;
                let inventory = inventory
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Auth inventory lock failed"))?
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("Auth inventory was not validated"))?;
                return super::super::manager::run(
                    home,
                    overrides,
                    lease,
                    record.successor,
                    Some(current),
                    Some(inventory),
                    Some(activation),
                );
            }
            Err(canonic_supervisor_kit::Error::AlreadyRunning) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error).context("Acquire the committed auth manager lease"),
        }
    }
}
