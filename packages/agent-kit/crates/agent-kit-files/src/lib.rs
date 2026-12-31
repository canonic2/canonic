//! Configuration formats, document editing and durable native file publication.
pub mod document;
pub mod storage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Json,
    Jsonc,
    Toml,
    Yaml,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    /// An unknown agent, or one this scope cannot configure automatically.
    #[error("{0}")]
    InvalidSelection(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    ConfirmationRequired(String),
    #[error("{0}")]
    CatalogCheck(String),
    #[error(
        "Setup stopped: {source}. Completed: {completed:?}. Pending: {pending:?}. Retry setup for the selected agents to repair pending changes; review externally edited entries manually."
    )]
    Partial {
        completed: Vec<String>,
        pending: Vec<String>,
        #[source]
        source: Box<Error>,
    },
    #[error("{0}")]
    Io(#[from] std::io::Error),
}
impl Error {
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
    #[must_use]
    pub fn selection(message: impl Into<String>) -> Self {
        Self::InvalidSelection(message.into())
    }

    /// Stable classification for product error adapters.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Conflict(_) => "agent_setup_conflict",
            Self::ConfirmationRequired(_) => "agent_setup_confirmation_required",
            Self::CatalogCheck(_) => "agent_setup_catalog_check",
            Self::Partial { .. } => "agent_setup_partial",
            Self::Invalid(_) => "agent_setup",
            Self::InvalidSelection(_) => "agent_setup_invalid_selection",
            Self::Io(_) => "agent_setup_io",
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;
