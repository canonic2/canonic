//! One versioned workflow format for tests and automations.
//!
//! Parse and validate the whole document before offering any work to the
//! host. A [`Run`] advances on host time, emitting scoped, typed requests.
//! File contents, account tokens, clocks and I/O stay with the host.
//!
//! Enable `runner` for the Tokio host loop. Each adapter feature also
//! enables the runner.
pub use canonic_workflow_kit_engine::*;
#[cfg(feature = "runner")]
pub use canonic_workflow_kit_runner as runner;
pub use canonic_workflow_kit_scripts as script;
