//! Copied checkout paths: `checkout.copy` patterns and the copies `hub workspace create`
//! makes of ignored source paths.

#[cfg(target_os = "macos")]
mod clone;
pub(crate) mod coordination;
pub(crate) mod patterns;
pub(crate) mod run;
