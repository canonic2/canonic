//! Plan native `OpenCode` operations without choosing a binary, profile,
//! credential, working directory, prompt, transport or permission policy.
//! Treat arguments and command output as private.
mod call;
mod configuration;
mod control;
mod interactive;
mod management;
mod records;
mod server;

pub use call::{Call, Route};
pub use configuration::{Pairing, Transfer};
pub use control::{Mcp, Plugin, Service, Tool};
pub use interactive::{MiniOptions, RunOptions, Terminal, Worktree};
pub use management::{Detail, Inspection, Machine, Period, Statistics, Target};
pub use records::Records;
pub use server::{Listener, Notice, Password, Pipe, Registered, Registration, Running, Startup};

use std::{
    ffi::{OsStr, OsString},
    path::Path,
    process::Command,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid OpenCode argument")]
    Argument,
    #[error("unexpected OpenCode server endpoint")]
    Endpoint,
    #[error("invalid OpenCode output")]
    Output,
    #[error("OpenCode output exceeded its budget")]
    Limit,
}

/// Omit connection options, request a private server, or use a reviewed URL.
#[derive(Clone, Copy, Default)]
pub enum Connection<'a> {
    #[default]
    Configured,
    Standalone,
    Server(&'a str),
}

#[derive(Clone, Copy, Default)]
pub enum Conversation<'a> {
    #[default]
    New,
    Latest,
    Resume(&'a str),
}

#[derive(Clone, Copy, Default)]
pub enum Format {
    #[default]
    Native,
    Json,
}

/// Only the explicit `Auto` choice requests automatic approval.
#[derive(Clone, Copy, Default)]
pub enum Permissions {
    #[default]
    Configured,
    Auto,
}

#[derive(Default)]
pub struct Run<'a> {
    pub connection: Connection<'a>,
    pub conversation: Conversation<'a>,
    pub model: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub files: &'a [&'a Path],
    pub format: Format,
    pub permissions: Permissions,
    pub archived: bool,
    /// A single literal argument. Omit to let the host supply stdin.
    pub prompt: Option<&'a str>,
    /// Trusted application flags. These can change any native policy.
    pub extra: &'a [OsString],
}

#[derive(Default)]
pub struct Mini<'a> {
    pub conversation: Conversation<'a>,
    pub model: Option<&'a str>,
    pub prompt: Option<&'a str>,
}

pub enum Session<'a> {
    List {
        max_count: Option<usize>,
        format: Format,
    },
    Delete(&'a str),
    Export {
        id: &'a str,
        sanitize: bool,
    },
    /// The source can be a file or an application-approved URL.
    Import {
        source: &'a OsStr,
        directory: Option<&'a Path>,
    },
}

pub enum Account<'a> {
    List(Format),
    Login {
        provider: &'a str,
        method: Option<&'a str>,
    },
    Switch {
        provider: &'a str,
        account: &'a str,
    },
    Logout {
        provider: &'a str,
        account: &'a str,
    },
}

/// A plan is inert until the host applies it. No shell is involved.
#[derive(Default)]
pub struct Arguments(Vec<OsString>);

impl Arguments {
    /// Use existing native process tooling or append further trusted flags.
    #[must_use]
    pub fn into_vec(self) -> Vec<OsString> {
        self.0
    }

    pub fn apply(self, command: &mut Command) {
        command.args(self.0);
    }

    /// Capture a one-shot command with private, bounded diagnostics.
    /// Check the exit status, stdin delivery and truncation independently.
    /// Treat both streams as sensitive and redact before sharing.
    ///
    /// # Errors
    /// Rejects invalid commands or limits, timeouts and oversized stdout.
    #[cfg(feature = "sessions")]
    pub async fn capture_with_tail(
        self,
        mut command: Command,
        input: Vec<u8>,
        limits: crate::sessions::Limits,
        stderr_bytes: usize,
    ) -> Result<crate::sessions::Captured, crate::sessions::Error> {
        self.apply(&mut command);
        crate::sessions::NativeProcess::capture_with_tail(
            command.into(),
            input,
            limits,
            stderr_bytes,
        )
        .await
    }

    /// Dispatch a bounded one-shot operation with the supplied stdin. The
    /// caller chooses how to interpret nonzero exit status and output.
    /// Use a terminal for interactive login and a supervisor for servers.
    ///
    /// # Errors
    /// Requires an absolute program and working directory. Reports process
    /// failures, timeout and output limits without disclosing the arguments.
    #[cfg(feature = "sessions")]
    pub async fn capture(
        self,
        mut command: Command,
        input: Vec<u8>,
        limits: crate::sessions::Limits,
    ) -> Result<(std::process::ExitStatus, Vec<u8>), crate::sessions::Error> {
        self.apply(&mut command);
        crate::sessions::NativeProcess::spawn(command.into())?
            .capture(input, limits)
            .await
    }

    fn words(&mut self, words: &[&str]) {
        self.0.extend(words.iter().map(OsString::from));
    }

    fn value(&mut self, value: &OsStr) -> Result<(), Error> {
        let bytes = value.as_encoded_bytes();
        if bytes.is_empty() || bytes.starts_with(b"-") || bytes.contains(&0) {
            return Err(Error::Argument);
        }
        self.0.push(value.to_owned());
        Ok(())
    }

    fn option(&mut self, name: &str, value: Option<&str>) -> Result<(), Error> {
        if let Some(value) = value {
            self.words(&[name]);
            self.value(value.as_ref())?;
        }
        Ok(())
    }

    fn format(&mut self, format: Format) {
        if matches!(format, Format::Json) {
            self.words(&["--format", "json"]);
        }
    }

    fn connection(&mut self, connection: Connection<'_>) -> Result<(), Error> {
        match connection {
            Connection::Configured => {}
            Connection::Standalone => self.words(&["--standalone"]),
            Connection::Server(url) => {
                server::validate(url)?;
                self.words(&["--server", url]);
            }
        }
        Ok(())
    }

    fn conversation(&mut self, selection: Conversation<'_>) -> Result<(), Error> {
        match selection {
            Conversation::New => {}
            Conversation::Latest => self.words(&["--continue"]),
            Conversation::Resume(id) => self.option("--session", Some(id))?,
        }
        Ok(())
    }
}

impl Run<'_> {
    /// # Errors
    /// Rejects ambiguous option values, embedded NULs and credential-bearing
    /// or non-HTTP server URLs. Review trusted extra flags independently.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        self.arguments_with(RunOptions::default())
    }

    /// Plan an optional fork, worktree, title or reasoning display.
    ///
    /// # Errors
    /// Refuses invalid arguments, incompatible continuation and worktree
    /// choices, and more than 100 attachments.
    pub fn arguments_with(&self, options: RunOptions<'_>) -> Result<Arguments, Error> {
        if self.files.len() > 100 {
            return Err(Error::Argument);
        }
        let mut args = Arguments::default();
        args.words(&["run"]);
        args.connection(self.connection)?;
        args.conversation(self.conversation)?;
        options.append(&mut args, self.conversation)?;
        args.option("--model", self.model)?;
        args.option("--agent", self.agent)?;
        args.format(self.format);
        if matches!(self.permissions, Permissions::Auto) {
            args.words(&["--auto"]);
        }
        if self.archived {
            args.words(&["--archived"]);
        }
        for file in self.files {
            args.words(&["--file"]);
            args.value(file.as_os_str())?;
        }
        for extra in self.extra {
            if extra.as_encoded_bytes().contains(&0) {
                return Err(Error::Argument);
            }
            args.0.push(extra.clone());
        }
        if let Some(prompt) = self.prompt {
            if prompt.contains('\0') {
                return Err(Error::Argument);
            }
            if prompt.starts_with('-') {
                args.words(&["--"]);
            }
            args.words(&[prompt]);
        }
        Ok(args)
    }
}

impl Mini<'_> {
    /// # Errors
    /// Rejects empty or option-like model and session IDs and embedded NULs.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        self.arguments_with(MiniOptions::default())
    }

    /// # Errors
    /// Refuses invalid operands, invalid server URLs and forks without a source.
    pub fn arguments_with(&self, options: MiniOptions<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["mini"]);
        options.append(&mut args, self.conversation)?;
        args.conversation(self.conversation)?;
        args.option("--model", self.model)?;
        args.attached("--prompt", self.prompt)?;
        Ok(args)
    }
}

impl Session<'_> {
    /// # Errors
    /// Rejects empty or option-like operands and embedded NULs.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        self.arguments_with(Connection::Configured)
    }

    /// Select a private or explicit server for the session operation.
    /// Use a connection mode supported by the chosen CLI version.
    ///
    /// # Errors
    /// Rejects ambiguous operands and invalid server URLs.
    pub fn arguments_with(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["session"]);
        match *self {
            Self::List { max_count, format } => {
                args.words(&["list"]);
                if let Some(count) = max_count {
                    if count == 0 {
                        return Err(Error::Argument);
                    }
                    args.words(&["--max-count", &count.to_string()]);
                }
                args.format(format);
            }
            Self::Delete(id) => {
                args.words(&["delete"]);
                args.value(id.as_ref())?;
            }
            Self::Export { id, sanitize } => {
                args.words(&["export"]);
                args.value(id.as_ref())?;
                if sanitize {
                    args.words(&["--sanitize"]);
                }
            }
            Self::Import { source, directory } => {
                args.words(&["import"]);
                args.value(source)?;
                if let Some(path) = directory {
                    args.words(&["--directory"]);
                    args.value(path.as_os_str())?;
                }
            }
        }
        args.connection(connection)?;
        Ok(args)
    }
}

impl Account<'_> {
    /// # Errors
    /// Rejects empty or option-like IDs and embedded NULs. The host must
    /// review the target profile and arrange interactive login separately.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        self.arguments_with(Connection::Configured)
    }

    /// # Errors
    /// Refuses invalid operands and server URLs. Review the selected profile
    /// and arrange interactive login separately.
    pub fn arguments_with(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["auth"]);
        match *self {
            Self::List(format) => {
                args.words(&["list"]);
                args.format(format);
            }
            Self::Login { provider, method } => {
                args.words(&["login"]);
                args.value(provider.as_ref())?;
                args.option("--method", method)?;
            }
            Self::Switch { provider, account } | Self::Logout { provider, account } => {
                args.words(&[if matches!(self, Self::Switch { .. }) {
                    "switch"
                } else {
                    "logout"
                }]);
                args.value(provider.as_ref())?;
                args.value(account.as_ref())?;
            }
        }
        args.connection(connection)?;
        Ok(args)
    }
}
