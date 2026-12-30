//! Reviewed values stay outside the thread, task log, and serialization.
//! The host authenticates the user, binds the live run, and decides whether
//! a request may offer file delivery. Only publish the status to the agent.
pub mod onepassword;
pub mod provider;
mod request;
mod values;

pub use request::{Answer, Delivery, Field, Owner, Request, Status};
pub use values::{Files, Values};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid secret reference or request")]
    Invalid,
    #[error("Secret request unavailable")]
    Unavailable,
    #[error("Secret answer does not match the requested fields")]
    Fields,
    #[error("Secret provider unavailable")]
    Provider,
    #[error("Private file delivery unavailable")]
    Files,
    #[error("Secret request limit exceeded")]
    Limit,
}

/// A host-only value. No debug, serialization or implicit conversion.
/// Drop values as soon as the authorized operation finishes.
pub struct Secret(String);

impl Secret {
    /// Preserve meaningful whitespace. Reject empty or oversized answers.
    ///
    /// # Errors
    /// Returns a content-free error on whitespace alone or over 16 MiB.
    pub fn new(value: String) -> Result<Self, Error> {
        if value.len() as u64 > crate::storage::LIMIT {
            return Err(Error::Limit);
        }
        if value.trim().is_empty() {
            return Err(Error::Invalid);
        }
        Ok(Self(value))
    }

    /// Access the bytes for an authorized sink only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}
