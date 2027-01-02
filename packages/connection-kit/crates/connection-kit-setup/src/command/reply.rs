//! What a command reports. No reply has room for a username or a password.

use crate::{
    Error, Login, Result, Saved, State,
    login::Source,
    manager::{Manager, STORE},
};
use serde::Serialize;

/// The result of one command, for structured output or as [text](Self::text).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Reply {
    /// A login was saved, or was already set up and was left as it is.
    Saved(Row),
    /// One page of logins, and the position to continue after. An application
    /// with its own cursor format encodes the position and decodes it again for
    /// [`Command::List`](crate::Command::List).
    Page {
        logins: Vec<Row>,
        #[serde(rename = "next_cursor")]
        next: Option<String>,
    },
    /// A login could be read.
    Tested {
        name: String,
        #[serde(flatten)]
        parts: Parts,
    },
    /// A login is gone. `existed` is false when there was nothing to remove.
    Removed { name: String, existed: bool },
    /// One outcome for each login, in the order the command named them.
    Several {
        total: usize,
        succeeded: usize,
        failed: usize,
        results: Vec<Outcome>,
    },
}

/// What happened to one of several logins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// The login's name.
    pub item: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Reply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}

/// An [`Error`] in a reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// The same name as [`Error::code`].
    pub code: &'static str,
    pub message: String,
}

/// One saved login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub name: String,
    /// The only site it may be used on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Who keeps the password, such as `1Password`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    pub state: State,
}

/// The parts a login has besides its password.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Parts {
    pub username: bool,
    /// A one-time code.
    pub code: bool,
}

impl Parts {
    pub(super) fn describe(self) -> &'static str {
        match (self.username, self.code) {
            (true, true) => "username, password and one-time code",
            (true, false) => "username and password",
            (false, true) => "password and one-time code",
            (false, false) => "password",
        }
    }
}

impl Source {
    /// Who keeps the password.
    pub(super) fn keeper(&self) -> &'static str {
        self.manager().map_or(STORE, Manager::label)
    }
}

impl Row {
    pub(super) fn new(name: &str, login: &Login, state: State) -> Self {
        Self {
            name: name.to_owned(),
            site: Some(login.origin()),
            source: Some(login.source.keeper()),
            state,
        }
    }

    /// Describe a saved login, or `None` if it was removed in the meantime.
    pub(super) fn read(saved: &Saved, name: &str) -> Result<Option<Self>> {
        match saved.login(name) {
            Ok(None) => Ok(None),
            Ok(Some(login)) => Ok(Some(Self::new(name, &login, saved.state(name, &login)?))),
            // One file that can't be read must not hide the other logins.
            Err(Error::Unreadable(_) | Error::Storage(_)) => Ok(Some(Self {
                name: name.to_owned(),
                site: None,
                source: None,
                state: State::Unreadable,
            })),
            Err(error) => Err(error),
        }
    }

    fn line(&self) -> String {
        let state = match self.state {
            State::Ready => "ready",
            State::NotSetUp => "not set up on this computer",
            State::Changed => "changed since you approved it",
            State::Unreadable => "can't be read, damaged or from a newer version",
        };
        [Some(self.name.as_str()), self.site.as_deref(), self.source]
            .into_iter()
            .flatten()
            .chain([state])
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

impl Outcome {
    pub(super) fn new(item: String, result: Result<Reply>) -> Self {
        let ok = result.is_ok();
        let (data, error) = match result {
            Ok(reply) => (Some(reply), None),
            Err(error) => {
                let failure = Failure {
                    code: error.code(),
                    message: error.to_string(),
                };
                (None, Some(failure))
            }
        };
        Self {
            item,
            ok,
            data,
            error,
        }
    }

    fn line(&self) -> String {
        match (&self.data, &self.error) {
            (Some(reply), _) => reply.text(),
            (None, Some(error)) => format!("{}: {}", self.item, error.message),
            (None, None) => self.item.clone(),
        }
    }
}

impl Reply {
    pub(super) fn several(results: Vec<Outcome>) -> Self {
        let total = results.len();
        let succeeded = results.iter().filter(|outcome| outcome.ok).count();
        Self::Several {
            total,
            succeeded,
            failed: total - succeeded,
            results,
        }
    }

    /// The result in words, with one line for each login in a list.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Saved(row) => format!("The login `{}` is ready to use.", row.name),
            Self::Page { logins, .. } if logins.is_empty() => "No saved logins.".to_owned(),
            Self::Page { logins, .. } => {
                let lines: Vec<_> = logins.iter().map(Row::line).collect();
                lines.join("\n")
            }
            Self::Tested { name, parts } => {
                format!("Found the {} for `{name}`.", parts.describe())
            }
            Self::Removed {
                name,
                existed: true,
            } => format!("Removed the login `{name}`."),
            Self::Removed { name, .. } => format!("There is no login called `{name}`."),
            Self::Several { results, .. } => {
                let lines: Vec<_> = results.iter().map(Outcome::line).collect();
                lines.join("\n")
            }
        }
    }
}
