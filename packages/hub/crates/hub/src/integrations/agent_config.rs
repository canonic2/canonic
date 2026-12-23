//! Agent configuration: the `.hub/` source layout, strict schemas, project
//! discovery, shared/local resolution with provenance, privacy admission and
//! reviewed native publication through `hub setup`. The project configuration
//! (`hub.yml`) and workspace state are owned elsewhere.

pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod directory_access;
pub(crate) mod discovery;
pub(crate) mod identity;
pub(crate) mod init;
pub(crate) mod layout;
pub(crate) mod managed_catalog;
pub(crate) mod model;
mod onboarding;
mod permissions;
pub(crate) mod privacy;
pub(crate) mod publication;
pub(crate) mod remote;
pub(crate) mod resolve;
pub(crate) mod skills;
pub(crate) mod sources;
pub(crate) mod summary;
pub(crate) mod workspace_server;
pub(crate) mod yaml;

use std::path::PathBuf;

/// A refusal with a stable code, the affected object and a safe next step.
/// Messages never echo source values.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// A source file is malformed or violates the schema.
    #[error("{file}{}: {message}", if field.is_empty() { String::new() } else { format!(" at {field}") })]
    Invalid {
        file: String,
        field: String,
        message: String,
    },
    /// No configuration marker was found; `hub setup` creates it.
    #[error(
        "No Hub agent configuration found from {}; run `hub --project {} setup` to create one",
        start.display(),
        suggestion.display()
    )]
    NotConfigured { start: PathBuf, suggestion: PathBuf },
    /// A `.hub/` folder exists without a usable configuration.
    #[error("{message} in {}", root.display())]
    Incomplete { root: PathBuf, message: String },
    /// Nothing to publish or withdraw for the selection.
    #[error("{0}")]
    SelectionEmpty(String),
    /// An unknown agent, or one the selected scope cannot configure.
    #[error("{0}")]
    InvalidSelection(String),
    /// Applying setup needs a terminal choice or --yes.
    #[error("{0}")]
    ConfirmationRequired(String),
    /// A selected host cannot represent a required setting.
    #[error("{0}")]
    CapabilityUnavailable(String),
    /// An existing native value is neither owned nor desired.
    #[error("{0}")]
    OwnershipConflict(String),
    /// Previously published hooks are missing and need reviewed restoration.
    #[error(
        "{count} Hub-published hooks were removed from {destinations}. Review setup with --adopt to restore them."
    )]
    OwnedHooksRemoved {
        count: usize,
        destinations: String,
        root: PathBuf,
    },
    /// Inputs changed after review.
    #[error("{0}")]
    Stale(String),
    /// An accepted publication is incomplete.
    #[error("{0}")]
    RecoveryRequired(String),
    /// Another Hub writer holds the configuration.
    #[error("{0}")]
    Busy(String),
    /// A retained record does not exist.
    #[error("{0}")]
    RecordUnavailable(String),
    /// A workspace checkout's link doesn't lead to a project this build can use.
    #[error("{}", .0.message)]
    Project(crate::workspaces::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Error {
    pub(crate) fn invalid(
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

    /// The stable code for JSON results and tests.
    pub(crate) fn code(&self) -> &str {
        match self {
            Self::Invalid { .. } => "configuration_invalid",
            Self::NotConfigured { .. } => "project_not_configured",
            Self::Incomplete { .. } => "configuration_incomplete",
            Self::SelectionEmpty(_) => "selection_empty",
            Self::InvalidSelection(_) => "agent_setup_invalid_selection",
            Self::ConfirmationRequired(_) => "agent_setup_confirmation_required",
            Self::CapabilityUnavailable(_) => "capability_unavailable",
            Self::OwnershipConflict(_) | Self::OwnedHooksRemoved { .. } => "ownership_conflict",
            Self::Stale(_) => "candidate_stale",
            Self::RecoveryRequired(_) => "recovery_required",
            Self::Busy(_) => "configuration_busy",
            Self::RecordUnavailable(_) => "record_unavailable",
            Self::Project(error) => &error.code,
            Self::Other(_) => "configuration_error",
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Other(error.into())
    }
}

pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

impl From<canonic_hub_skills::Error> for Error {
    fn from(error: canonic_hub_skills::Error) -> Self {
        match error {
            canonic_hub_skills::Error::Invalid {
                file,
                field,
                message,
            } => Self::Invalid {
                file,
                field,
                message,
            },
            canonic_hub_skills::Error::CapabilityUnavailable(message) => {
                Self::CapabilityUnavailable(message)
            }
        }
    }
}
