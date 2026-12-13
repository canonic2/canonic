//! Pinned Playwright and CDP protocol transports and resource indexing.
pub mod attachment;
pub mod automation_debugger;
pub mod cdp;
pub mod connection;
pub mod dispatcher;
pub mod error;
pub mod events;
pub mod frames;
pub mod objects;
pub mod preparation;
pub mod schema;
pub mod transport;
pub mod contract {
    pub use canonic_testrun_foundation::browser_reference::*;
}
pub const DRIVER_VERSION: &str = "1.64.1";
pub const FIXTURE_FRAME_BYTES: usize = 6 * 1024 * 1024;
