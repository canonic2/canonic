//! Website logins a person sets up once and applications use by name.
//!
//! [`Saved`] keeps each login in two places. The settings folder holds the
//! sign-in page and where the password is, never the password, so it can be
//! synced. The system credential store holds this computer's approval of those
//! exact settings and anything the person typed. A login whose settings were
//! edited, or arrived from another computer, is refused until the person
//! approves it again.
//!
//! [`Command`] is the `credential` command that applications add to their own
//! command line. Adding a login signs in once in the application's [`Browser`],
//! so a login that was saved is one that worked.

mod browser;
mod command;
mod login;
mod manager;
mod saved;

pub use browser::{Browser, PRINCIPAL, SignInPage, Window};
pub use command::{Command, Failure, Outcome, Parts, Reply, Row, run};
pub use login::{Form, Login};
pub use saved::{App, Saved, State};

use canonic_connection_kit_store::StoreError;

/// Why a login could not be saved, read or used. Messages never hold a secret.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "invalid login name {0:?}: use at most 48 lowercase letters, digits and `-`, starting \
         with a letter"
    )]
    InvalidName(String),
    #[error("name each login once, and at most 64 in one command")]
    InvalidNames,
    /// The address is left out of the message because it may hold a password.
    #[error("use the https address of the sign-in page, without a username or password in it")]
    InvalidPage,
    #[error("there is no login called `{name}`; run `{command}`")]
    NotFound { name: String, command: String },
    /// The settings exist, but nobody approved them on this computer, or the
    /// password manager's tool isn't where it was.
    #[error("the login `{name}` isn't set up on this computer; run `{command}`")]
    NotSetUp { name: String, command: String },
    /// The settings differ from the ones approved on this computer.
    #[error(
        "the settings of `{name}` changed since you approved them; review them with `{command}`"
    )]
    Changed { name: String, command: String },
    #[error("the settings of `{0}` are damaged or from a newer version")]
    Unreadable(String),
    /// A password manager or the credential store could not supply a value.
    #[error("{0}")]
    Source(String),
    /// The sign-in page could not be used, or refused the login.
    #[error("{0}")]
    SignIn(String),
    /// A person has to answer, and no terminal is attached.
    #[error("run `{0}` in a terminal: a person has to answer its questions")]
    NeedsTerminal(String),
    #[error("removing a login needs a terminal or `--yes`")]
    NeedsConfirmation,
    #[error("cancelled; no login was changed")]
    Cancelled,
    #[error("the terminal prompt failed: {0}")]
    Terminal(#[from] std::io::Error),
    #[error(transparent)]
    Storage(#[from] canonic_storage_kit::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Error {
    /// A stable name for this failure, for structured output.
    #[must_use]
    pub fn code(&self) -> &'static str {
        use canonic_storage_kit::Error as Storage;
        match self {
            Self::InvalidName(_)
            | Self::InvalidNames
            | Self::InvalidPage
            | Self::Storage(Storage::InvalidName(_) | Storage::InvalidLimit(_)) => {
                "invalid_argument"
            }
            Self::NotFound { .. } => "credential_not_found",
            Self::NotSetUp { .. } => "credential_not_set_up",
            Self::Changed { .. } => "credential_changed",
            Self::Unreadable(_) => "credential_unreadable",
            Self::Source(_) => "credential_source_failed",
            Self::SignIn(_) => "credential_sign_in_failed",
            Self::NeedsTerminal(_) | Self::NeedsConfirmation => "credential_needs_person",
            Self::Cancelled => "setup_cancelled",
            Self::Terminal(_) => "terminal_failed",
            Self::Storage(_) => "credential_settings_failed",
            Self::Store(_) => "credential_store_failed",
        }
    }
}

/// Result of a login operation.
pub type Result<T> = std::result::Result<T, Error>;
