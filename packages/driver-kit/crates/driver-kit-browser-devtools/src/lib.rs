//! Developer tool requests and analysis independent of the running engine.
use canonic_driver_kit_host::artifacts;
#[cfg(test)]
use canonic_driver_kit_host::schema;

pub mod audits;
pub mod debugging;
pub mod heap;
pub mod performance;
pub mod profiling;
