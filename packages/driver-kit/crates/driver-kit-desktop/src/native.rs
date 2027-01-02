//! Local, single-session helper transport. Hosts build and authorize helpers
//! separately. No executable path or shell command comes from an element action.
mod feed;
mod pipe;

use crate::{
    Access, Action, Assurance, Backend, Delivery, Mode, Plan, Scope, Snapshot, State, Strategy,
    unavailable, uncertain,
};
use canonic_driver_kit_core::error::{Error, Result};
pub(crate) use feed::Feed;
use pipe::Pipe;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{fs::File, path::PathBuf, process::Command, time::Duration};

/// Source for a host-built macOS owner and its optional fixed-target agent.
pub const MACOS_OWNER: &str = include_str!("../native/macos/Owner.swift");
pub const MACOS_AGENT: &str = include_str!("../native/macos/Agent.swift");
/// Source for the host-built macOS helper behind [`crate::Controller`].
pub const MACOS_CONTROLLER: &str = concat!(
    include_str!("../native/macos/Streamer.swift"),
    include_str!("../native/macos/Cursor.swift"),
    include_str!("../native/macos/Background.swift"),
    include_str!("../native/macos/Controller.swift")
);
/// Source for adapters to deploy alongside an authorized host.
pub const LINUX: &str = include_str!("../native/linux.py");
pub const WINDOWS: &str = include_str!("../native/windows.ps1");

#[derive(Clone, Copy)]
pub enum Platform {
    Mac,
    Windows,
    Linux,
    /// A host-supplied command bound to a dedicated environment. It must confirm
    /// the exact plan before launch and report effects relative to the operator.
    IsolatedHost,
}

/// One trusted helper command and one private, stable lease path per target.
/// Use the same lease path across managers and launch strategies for the app.
pub struct Native {
    platform: Platform,
    command: Command,
    lock: PathBuf,
    active: Option<(Pipe, File)>,
    timeout: Duration,
}

impl Native {
    #[must_use]
    pub fn new(platform: Platform, command: Command, lock: PathBuf, timeout: Duration) -> Self {
        Self {
            platform,
            command,
            lock,
            active: None,
            timeout,
        }
    }

    pub(crate) fn call<T: DeserializeOwned>(&mut self, request: &Value, input: bool) -> Result<T> {
        self.active
            .as_mut()
            .ok_or_else(disconnected)?
            .0
            .call(request, input)
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Refuse access this platform cannot provide as requested.
    pub(crate) fn admit_access(&self, access: &Access) -> Result<()> {
        self.configured()?;
        match (self.platform, &access.scope, access.input) {
            (Platform::IsolatedHost, ..)
            | (Platform::Mac, Scope::Application { .. }, _)
            | (Platform::Mac, Scope::Desktop, Delivery::None | Delivery::Shared) => Ok(()),
            _ => Err(unavailable()),
        }
    }

    /// Take the lease, start the helper and open `request` under `name`.
    /// Only a helper with a `feed` can send media.
    pub(crate) fn acquire<T: DeserializeOwned>(
        &mut self,
        name: &str,
        request: &Value,
        feed: Option<Feed>,
    ) -> Result<T> {
        if self.active.is_some() {
            return Err(busy());
        }
        let lease = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock)
            .map_err(|_| Error::new("LEASE_UNAVAILABLE", "cannot open desktop lease"))?;
        lease.try_lock().map_err(|_| busy())?;
        self.active = Some((Pipe::start(&mut self.command, self.timeout, feed)?, lease));
        if matches!(self.platform, Platform::IsolatedHost) {
            let admitted: Value = self.call(&json!({"op":"admit", (name):request}), false)?;
            if admitted != *request {
                return Err(unavailable());
            }
        }
        // The helper holds the companion lock until exit, including when
        // the manager disappears during a request or shutdown.
        self.call(
            &json!({
                "op":"open", (name):request,
                "lease":self.lock.with_added_extension("owner"),
                "timeout_ms":self.timeout.as_millis()
            }),
            false,
        )
    }

    /// Check the lease path and timeout every helper needs.
    fn configured(&self) -> Result<()> {
        if !self.lock.is_absolute()
            || self.lock.to_str().is_none()
            || self.timeout.is_zero()
            || self.timeout > canonic_driver_kit_core::MAX_TIMEOUT
        {
            return Err(Error::invalid(
                "expected an absolute lease path and a bounded timeout",
            ));
        }
        Ok(())
    }
}

impl Backend for Native {
    fn admit(&self, plan: &Plan) -> Result<()> {
        self.configured()?;
        if plan.assurance == Assurance::Enforced && !matches!(self.platform, Platform::IsolatedHost)
        {
            return Err(unavailable());
        }
        let supported = matches!(
            (self.platform, &plan.strategy, plan.mode),
            (
                Platform::IsolatedHost,
                Strategy::VirtualDisplay | Strategy::SeparateSession | Strategy::VirtualMachine,
                _
            ) | (
                Platform::Mac,
                Strategy::AgentHandoff { .. } | Strategy::Attach { .. },
                _
            ) | (Platform::Linux, Strategy::VirtualDisplay, _)
                | (
                    Platform::Windows | Platform::Linux,
                    Strategy::Attach { .. },
                    Mode::Background | Mode::Hidden
                )
                | (
                    Platform::Mac | Platform::Windows,
                    Strategy::LaunchHidden,
                    Mode::Background | Mode::Hidden
                )
                | (Platform::Mac, Strategy::NonActivating, Mode::Background)
        );
        if !supported {
            return Err(unavailable());
        }
        Ok(())
    }

    fn open(&mut self, plan: &Plan) -> Result<State> {
        self.admit(plan)?;
        self.acquire("plan", &json!(plan), None)
    }

    fn observe(&mut self) -> Result<Snapshot> {
        self.call(&json!({"op":"observe"}), false)
    }

    fn perform(&mut self, index: usize, action: &Action) -> Result<State> {
        self.call(&json!({"op":"act","index":index,"action":action}), true)
    }

    fn capture(&mut self, index: usize) -> Result<Vec<u8>> {
        let data: String = self.call(&json!({"op":"capture","index":index}), false)?;
        data_encoding::BASE64
            .decode(data.as_bytes())
            .map_err(|_| disconnected())
    }

    fn close(&mut self) -> Result<()> {
        let Some((pipe, _lease)) = self.active.take() else {
            return Ok(());
        };
        pipe.close()
    }
}

fn busy() -> Error {
    Error::new("TARGET_BUSY", "desktop application already in use")
}

fn disconnected() -> Error {
    Error::new(
        "DESKTOP_DISCONNECTED",
        "desktop owner unavailable or invalid reply",
    )
}
