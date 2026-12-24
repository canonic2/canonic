//! Local T3 Code thread commands. The application selects the trusted binary,
//! working directory, environment, transport, timeout and project permissions.

pub mod approvals;
#[cfg(feature = "t3-attachments")]
pub mod attachments;
pub mod handoff;
#[cfg(feature = "t3-inbox")]
pub mod inbox;
#[cfg(feature = "t3-links")]
pub mod links;
#[cfg(feature = "workflow-sqlite")]
pub mod notices;
pub mod policy;
pub mod preferences;
pub mod project;
pub mod remote;
pub mod runs;
pub mod schedule;
pub mod terminal;
pub mod tiers;
pub mod tools;
mod workflow;
pub use workflow::Workflow;

use crate::{
    dispatch::ParentUpdates,
    relay::{Result, error},
};
use std::{ffi::OsString, path::Path};

/// Authenticated source of a new message to a finished delegated child.
/// Treat a linked sender as linked even if it has the same local thread ID.
pub enum Followup<'a> {
    User,
    LocalThread(&'a str),
    LinkedThread,
}

impl Followup<'_> {
    /// Choose T3's notification behavior for this follow-up. Apply it to
    /// a new task with [`crate::dispatch::Tasks::delegate_with`].
    ///
    /// # Errors
    /// Rejects missing or malformed local identities. Do not infer a user
    /// message from absent sender authentication.
    pub fn parent_updates(&self, parent_thread: &str) -> Result<ParentUpdates> {
        let valid =
            |id: &str| !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control);
        if !valid(parent_thread) {
            return Err(invalid());
        }
        match self {
            Self::User => Ok(ParentUpdates::Notify),
            Self::LocalThread(sender) if !valid(sender) => Err(invalid()),
            Self::LocalThread(sender) if *sender == parent_thread => Ok(ParentUpdates::Notify),
            Self::LocalThread(_) | Self::LinkedThread => Ok(ParentUpdates::ObserveOnly),
        }
    }
}

/// Explicit options for starting or reconfiguring a thread.
#[derive(Default)]
pub struct Selection<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub options: &'a [(&'a str, &'a str)],
}

/// Title policy selected by the host when starting a thread.
#[derive(Default, Clone, Copy)]
pub enum Title<'a> {
    #[default]
    Default,
    Set(&'a str),
    Generate,
}

pub enum Action<'a> {
    List,
    Show(&'a str),
    Start {
        project: &'a Path,
        worktree: Option<&'a str>,
        selection: Selection<'a>,
        prompt: &'a str,
        wait: bool,
    },
    Send {
        thread: &'a str,
        prompt: &'a str,
        fresh: bool,
        wait: bool,
    },
    Configure {
        thread: &'a str,
        selection: Selection<'a>,
    },
    Settle(&'a str),
    Unsettle(&'a str),
}

/// Literal arguments after the program name. Write the exact prompt to stdin
/// and close it. Never use a shell or automatically replay a lost launch.
pub struct Invocation<'a> {
    pub argv: Vec<OsString>,
    pub stdin: Option<&'a str>,
}

#[cfg(feature = "sessions")]
impl Invocation<'_> {
    /// Append the prepared arguments to a host-configured command. Supply
    /// an absolute executable, absolute cwd and an explicit environment.
    /// Inspect the exit status before using stdout, including exit 2 for wait.
    ///
    /// # Errors
    /// Refuses invalid launches, timeouts, pipe failures and excess output.
    pub async fn run(
        &self,
        mut command: std::process::Command,
        limits: crate::sessions::Limits,
    ) -> std::result::Result<(std::process::ExitStatus, Vec<u8>), crate::sessions::Error> {
        command.args(&self.argv);
        crate::sessions::NativeProcess::spawn(command.into())?
            .capture(self.stdin.unwrap_or_default().as_bytes().to_owned(), limits)
            .await
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Wait {
    Completed,
    NeedsInput,
    Failed,
}

impl Wait {
    /// Interpret the exit of a command submitted with `wait: true`.
    #[must_use]
    pub fn from_exit(code: Option<i32>) -> Self {
        match code {
            Some(0) => Self::Completed,
            Some(2) => Self::NeedsInput,
            _ => Self::Failed,
        }
    }
}

fn invalid() -> crate::relay::Error {
    error("invocation", "Invalid T3 Code thread selection")
}

fn argument(text: &str) -> Result<OsString> {
    if text.trim().is_empty() || text.starts_with('-') || text.contains('\0') {
        return Err(invalid());
    }
    Ok(text.into())
}

impl Selection<'_> {
    fn append(&self, argv: &mut Vec<OsString>) -> Result<()> {
        for (flag, value) in [("--provider", self.provider), ("--model", self.model)] {
            if let Some(value) = value {
                argv.extend([flag.into(), argument(value)?]);
            }
        }
        for (id, value) in self.options {
            if id.contains('=') || id.trim().is_empty() {
                return Err(invalid());
            }
            argv.extend(["--option".into(), argument(&format!("{id}={value}"))?]);
        }
        Ok(())
    }
}

impl<'a> Action<'a> {
    /// Prepare a start with an explicit title policy. Set `local` to use the
    /// project folder even when this project normally creates a worktree.
    ///
    /// # Errors
    /// Refuses other actions, conflicting placements or invalid arguments.
    pub fn prepare_start(&self, local: bool, title: Title<'_>) -> Result<Invocation<'a>> {
        let Self::Start { worktree, .. } = self else {
            return Err(invalid());
        };
        if local && worktree.is_some() {
            return Err(invalid());
        }
        let mut invocation = self.prepare()?;
        if local {
            invocation.argv.push("--local".into());
        }
        match title {
            Title::Default => {}
            Title::Generate => invocation.argv.push("--generate-title".into()),
            Title::Set(text) => invocation.argv.extend(["--title".into(), argument(text)?]),
        }
        Ok(invocation)
    }

    /// Prepare a local operation. A send may answer a pending question.
    /// The host must check the destination and authorize the message first.
    ///
    /// # Errors
    /// Rejects relative projects and ambiguous identifiers or option arguments.
    pub fn prepare(&self) -> Result<Invocation<'a>> {
        let mut argv = vec![OsString::from("thread")];
        let mut input = None;
        match self {
            Self::List => argv.push("list".into()),
            Self::Show(id) => argv.extend(["show".into(), argument(id)?, "--json".into()]),
            Self::Settle(id) => argv.extend(["settle".into(), argument(id)?]),
            Self::Unsettle(id) => argv.extend(["unsettle".into(), argument(id)?]),
            Self::Configure { thread, selection } => {
                argv.extend(["configure".into(), argument(thread)?]);
                selection.append(&mut argv)?;
            }
            Self::Start {
                project,
                worktree,
                selection,
                prompt,
                wait,
            } => {
                if !project.is_absolute() {
                    return Err(invalid());
                }
                #[cfg(unix)]
                if let Some(path) = project.to_str() {
                    use project::folder::{self, Origin, Style};
                    folder::check(path, Origin::Picked, Style::Posix)?;
                }
                argv.extend(["start".into(), project.as_os_str().to_owned(), "-".into()]);
                if let Some(branch) = worktree {
                    argv.extend(["--worktree".into(), argument(branch)?]);
                }
                selection.append(&mut argv)?;
                input = Some((*prompt, *wait));
            }
            Self::Send {
                thread,
                prompt,
                fresh,
                wait,
            } => {
                argv.extend(["send".into(), argument(thread)?, "-".into()]);
                if *fresh {
                    argv.push("--fresh".into());
                }
                input = Some((*prompt, *wait));
            }
        }
        if let Some((_, wait)) = input {
            argv.push("--json".into());
            if wait {
                argv.push("--wait".into());
            }
        }
        Ok(Invocation {
            argv,
            stdin: input.map(|(text, _)| text),
        })
    }
}
