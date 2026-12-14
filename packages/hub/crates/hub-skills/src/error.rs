//! Skill language diagnostics converted by Hub at its publication boundary.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{file}{}: {message}", if field.is_empty() { String::new() } else { format!(" at {field}") })]
    Invalid {
        file: String,
        field: String,
        message: String,
    },
    #[error("{0}")]
    CapabilityUnavailable(String),
}
impl Error {
    pub fn invalid(
        file: impl Into<String>,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Invalid {
            file: file.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;
