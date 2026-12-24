//! Provider-compatible private storage keys. These are opaque strings,
//! not paths. Keep separate storage namespaces per principal and endpoint.
use super::{Invalid, valid};

pub struct Keys(String);

impl Keys {
    /// # Errors
    /// Rejects ambiguous session identifiers.
    pub fn new(session: &str) -> Result<Self, Invalid> {
        if !valid(session) || session.contains([':', '/', '\\']) {
            return Err(Invalid);
        }
        Ok(Self(format!("sessions/{session}")))
    }

    /// # Errors
    /// Rejects empty profile names and control characters.
    pub fn key(&self, profile: Option<&str>) -> Result<String, Invalid> {
        match profile {
            None => Ok(self.0.clone()),
            Some(dir)
                if !dir.is_empty() && dir.len() <= 4096 && !dir.chars().any(char::is_control) =>
            {
                Ok(format!("{}:{dir}", self.0))
            }
            _ => Err(Invalid),
        }
    }

    #[must_use]
    pub fn profile_prefix(&self) -> String {
        format!("{}:", self.0)
    }

    /// Verify every result of a private store's prefix scan before
    /// removing a session across all its profiles.
    #[must_use]
    pub fn contains(&self, candidate: &str) -> bool {
        candidate == self.0
            || candidate
                .strip_prefix(&self.0)
                .and_then(|s| s.strip_prefix(':'))
                .is_some_and(|dir| !dir.is_empty())
    }
}
