//! Testrun composition: QA workflows, managed sessions, CLI and MCP transport over Driver Kit.
#![deny(rustdoc::broken_intra_doc_links)]

mod agent_setup;
pub mod android;
mod app_lifecycle;
mod applications;
pub(crate) mod batch;
pub use canonic_driver_kit_browser::browser;
pub use canonic_driver_kit_host::artifacts;
mod builds;
mod capture;
mod catalog;
pub mod cli;
mod configuration;
use canonic_driver_kit_control::control;
pub use canonic_driver_kit_ios::{device, device_media, usbmux};
mod device_setup;
mod diagnostics;
pub mod drivers;

/// Runs the private bounded diagnostic decoder entry point, when selected.
#[doc(hidden)]
pub fn diagnostic_parser_entry() -> Option<std::process::ExitCode> {
    diagnostics::analysis::worker::entry()
}
/// Runs the hidden `guard-exec` helper, which applies the Linux write guard
/// to itself and executes the program under test, when selected.
#[doc(hidden)]
pub fn guard_exec_entry() -> Option<std::process::ExitCode> {
    // Inspect only the discriminator as an OsString: this preflight runs on
    // every invocation, and `std::env::args()` panics on a non-UTF-8 argument
    // (such as a Unix `--root` path) that Clap would otherwise parse or reject.
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("guard-exec")) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let mut args = Vec::new();
        for argument in std::env::args_os().skip(2) {
            match argument.into_string() {
                Ok(argument) => args.push(argument),
                Err(argument) => {
                    eprintln!("testrun guard-exec: argument is not valid UTF-8: {argument:?}");
                    return Some(std::process::ExitCode::from(2));
                }
            }
        }
        Some(isolation::landlock::exec(&args))
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("testrun guard-exec: the Landlock guard requires Linux");
        Some(std::process::ExitCode::from(2))
    }
}
mod documentation;
pub use canonic_driver_kit_core::error;
mod fixture;
mod goal;
#[doc(hidden)]
pub use canonic_driver_kit_core::hex;
#[cfg(target_os = "macos")]
use canonic_driver_kit_ios::hid;
mod host_setup;
mod interactive;
use canonic_driver_kit_core::keyboard;
pub use canonic_driver_kit_host::lease;
pub use canonic_driver_kit_program::isolation;
pub(crate) mod managed;
pub mod media;
mod mobile;
#[cfg_attr(
    windows,
    allow(
        dead_code,
        reason = "Android network mutations use the Unix retained controller"
    )
)]
use canonic_driver_kit_android::network;
pub mod pagination {
    //! Product pages, including device observations.
    pub use canonic_driver_kit_device_tools::observation as ui;
    pub use canonic_driver_kit_host::pagination::*;
}
// Product adapters also call the shared native bridge.
use canonic_driver_kit_ios::native;
use canonic_driver_kit_native as _;
#[cfg_attr(
    windows,
    allow(
        dead_code,
        reason = "Mobile playback mutations use the Unix retained controller"
    )
)]
mod playback;
pub use canonic_driver_kit_host::process;
mod program;
mod project;
pub mod protocol;
pub mod qa;
mod recording;
mod schema;
mod simulator;
mod skills;
mod snapshot;
mod suite;
mod targets;
pub use canonic_driver_kit_device::ui;
pub use canonic_driver_kit_host::tls;
#[cfg(windows)]
use canonic_driver_kit_host::windows_ipc;
