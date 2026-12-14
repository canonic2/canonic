//! Native simulator capture/input and source lifecycle. Discovery and boot policy remain with the product.
pub use canonic_testrun_foundation::{error, hex, keyboard, lease, ui};
pub use canonic_testrun_host::process;
pub use canonic_testrun_native as ffi;
pub mod native;
pub mod simulator;
mod targets {
    pub use canonic_testrun_foundation::target::*;
}
