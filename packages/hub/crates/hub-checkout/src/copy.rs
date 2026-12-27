//! Copied checkout paths: `checkout.copy` patterns and the copies `hub workspace create`
//! makes of ignored source paths.

#[cfg(target_os = "macos")]
mod clone;
pub use canonic_hub_configuration::copy_patterns as patterns;
pub mod lockfiles;
mod run;
pub use run::{
    Copy, MAX_MATCHES, Outcome, Stopped, copy, discard, discard_within, expand, rename_noreplace,
    temporary,
};
