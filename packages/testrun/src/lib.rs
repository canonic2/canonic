//! Testrun composition: mobile adapters, owned QA state and MCP transport.
#![deny(rustdoc::broken_intra_doc_links)]

mod agent_setup;
pub mod android;
mod app_lifecycle;
mod applications;
mod artifacts;
pub mod browser;
mod builds;
mod capture;
mod catalog;
pub mod cli;
mod configuration;
mod control;
mod device;
pub mod device_media;
mod device_setup;
mod diagnostics;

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
pub mod error;
mod fixture;
mod goal;
mod grants;
#[doc(hidden)]
pub mod hex;
#[cfg(target_os = "macos")]
mod hid;
mod host_setup;
#[cfg(test)]
#[path = "../tests/fixtures/browser_http.rs"]
mod http_fixtures;
mod interactive;
mod isolation;
mod keyboard;
mod lease;
pub(crate) mod managed;
pub mod media;
mod mobile;
mod native;
#[cfg_attr(
    windows,
    allow(
        dead_code,
        reason = "Android network mutations use the Unix retained controller"
    )
)]
mod network;
mod pagination;
#[cfg_attr(
    windows,
    allow(
        dead_code,
        reason = "Mobile playback mutations use the Unix retained controller"
    )
)]
mod playback;
pub mod process;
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
pub(crate) mod tls;
pub mod ui;
pub mod usbmux;
#[cfg(windows)]
mod windows_ipc;
