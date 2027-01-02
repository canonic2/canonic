//! Desktop automation at the level of access a host grants.
//!
//! [`Session`] drives one application through accessibility actions and never
//! uses the operator's pointer or keyboard. [`Controller`] adds pointer, keyboard,
//! screenshots, recordings and live streams for one application or the whole
//! desktop. A host selects the adapter, target, policy and evidence destination.
mod controller;
mod observation;
mod session;

pub mod native;

use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

pub use controller::{
    Access, Button, Capture, Clip, Controller, Cursor, Delivery, Input, Motion, Packet, Pointer,
    Reach, Scope, Sound, SoundSource, Stream, Surface, SurfaceId, Surfaces,
};
pub use observation::{Control, Snapshot};
pub use session::Session;

/// How a host acquires an application. An attachment never transfers ownership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Strategy {
    Attach {
        pid: NonZeroU32,
    },
    NonActivating,
    LaunchHidden,
    /// A host-built agent pinned to the target replaces itself in place.
    AgentHandoff {
        agent: PathBuf,
    },
    VirtualDisplay,
    SeparateSession,
    VirtualMachine,
}

/// Each policy also forbids activation, global input and driver clipboard writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Background,
    Hidden,
    Dockless,
    Invisible,
}

/// Observations can miss transients. Only an enforcing host can promise isolation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Assurance {
    Monitored,
    Enforced,
}

/// A host-authorized target. Never deserialize this from an action request.
#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    /// Absolute bundle path on macOS, executable path on Linux and Windows.
    pub path: PathBuf,
    /// Expected bundle identifier on macOS, host application key elsewhere.
    pub application: String,
    pub strategy: Strategy,
    pub mode: Mode,
    pub assurance: Assurance,
}

impl Plan {
    fn validate(&self) -> Result<()> {
        identity(&self.path, &self.application)?;
        if let Strategy::AgentHandoff { agent } = &self.strategy
            && (!agent.is_absolute()
                || agent == &self.path
                || agent.to_str().is_none_or(|s| s.contains('\0')))
        {
            return Err(Error::invalid("expected a distinct absolute agent path"));
        }
        Ok(())
    }

    fn check(&self, state: &State) -> Result<()> {
        if state.breached
            || state.active != Some(false)
            || (matches!(self.mode, Mode::Hidden | Mode::Invisible) && state.visible != Some(false))
            || (matches!(self.mode, Mode::Dockless | Mode::Invisible) && state.dock != Some(false))
        {
            return Err(Error::new(
                "PRESENTATION_VIOLATION",
                "desktop policy lost or unobservable",
            ));
        }
        Ok(())
    }
}

/// Effects on the operator's desktop. Unknown observations are never proof of absence.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct State {
    pub pid: NonZeroU32,
    pub active: Option<bool>,
    pub visible: Option<bool>,
    pub dock: Option<bool>,
    /// Latched until cleanup, even when a window has since disappeared.
    pub breached: bool,
}

/// A semantic action on one fresh element. There is no pointer or keyboard fallback.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Press {},
    SetValue { value: String },
    Select {},
    Increment {},
    Decrement {},
    ShowMenu {},
}

/// A trusted, single-use host transport. Implementations bind a process incarnation,
/// watch presentation between calls, redact secure fields and release on disconnect.
/// Calls are blocking. Run them on a dedicated worker with bounded native deadlines.
pub trait Backend {
    /// # Errors
    /// Refuse unsupported plans before starting or touching a target.
    fn admit(&self, plan: &Plan) -> Result<()>;
    /// # Errors
    /// Return the bound target or an error. Retain cleanup responsibility on failure.
    fn open(&mut self, plan: &Plan) -> Result<State>;
    /// # Errors
    /// Report exit, replacement and observation failures.
    fn observe(&mut self) -> Result<Snapshot>;
    /// # Errors
    /// Verify the last complete snapshot, native reference and policy again before
    /// dispatch. Mark any error after possible dispatch as uncertain.
    fn perform(&mut self, index: usize, action: &Action) -> Result<State>;
    /// # Errors
    /// Capture only the selected window, or refuse.
    fn capture(&mut self, _index: usize) -> Result<Vec<u8>> {
        Err(unavailable())
    }
    /// # Errors
    /// Release the session, terminating only owned instances. Safe after partial open.
    fn close(&mut self) -> Result<()>;
}

/// Check the host-supplied identity of one application.
fn identity(path: &Path, application: &str) -> Result<()> {
    if !path.is_absolute()
        || path.to_str().is_none_or(|s| s.contains('\0'))
        || application.trim().is_empty()
        || application.contains('\0')
    {
        return Err(Error::invalid(
            "expected an absolute path and application identity",
        ));
    }
    Ok(())
}

fn unavailable() -> Error {
    Error::new(
        "CAPABILITY_UNAVAILABLE",
        "desktop adapter cannot satisfy the request",
    )
}

/// The target may have received input. Never replay this request automatically.
#[must_use]
pub fn uncertain() -> Error {
    Error::new("INPUT_UNCERTAIN", "desktop input may have been delivered")
}
