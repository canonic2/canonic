//! Interactive and one-shot options for native commands.
use super::{Arguments, Connection, Conversation, Error, Permissions};
use std::path::Path;

pub enum Worktree<'a> {
    Automatic,
    Named(&'a str),
}

#[derive(Default)]
pub struct RunOptions<'a> {
    pub fork: bool,
    pub worktree: Option<Worktree<'a>>,
    /// An empty title asks the CLI to derive one from the message.
    pub title: Option<&'a str>,
    pub thinking: bool,
}

#[derive(Default)]
pub struct MiniOptions<'a> {
    pub connection: Connection<'a>,
    pub fork: bool,
    pub agent: Option<&'a str>,
    pub replay: Option<bool>,
    pub replay_limit: Option<u32>,
}

/// Plan a full terminal. An absolute directory avoids ambiguity with
/// subcommands. Supply the working directory via the process otherwise.
#[derive(Default)]
pub struct Terminal<'a> {
    pub connection: Connection<'a>,
    pub conversation: Conversation<'a>,
    pub directory: Option<&'a Path>,
    pub prompt: Option<&'a str>,
    pub permissions: Permissions,
}

impl Arguments {
    pub(super) fn attached(&mut self, name: &str, value: Option<&str>) -> Result<(), Error> {
        if let Some(value) = value {
            if value.contains('\0') {
                return Err(Error::Argument);
            }
            self.0.push(format!("{name}={value}").into());
        }
        Ok(())
    }

    fn fork(&mut self, conversation: Conversation<'_>, fork: bool) -> Result<(), Error> {
        if fork {
            if matches!(conversation, Conversation::New) {
                return Err(Error::Argument);
            }
            self.words(&["--fork"]);
        }
        Ok(())
    }
}

impl RunOptions<'_> {
    pub(super) fn append(
        self,
        args: &mut Arguments,
        conversation: Conversation<'_>,
    ) -> Result<(), Error> {
        args.fork(conversation, self.fork)?;
        if let Some(worktree) = &self.worktree {
            if !matches!(conversation, Conversation::New) {
                return Err(Error::Argument);
            }
            match worktree {
                Worktree::Automatic => args.words(&["--worktree"]),
                Worktree::Named("") => return Err(Error::Argument),
                Worktree::Named(name) => args.attached("--worktree", Some(name))?,
            }
        }
        args.attached("--title", self.title)?;
        if self.thinking {
            args.words(&["--thinking"]);
        }
        Ok(())
    }
}

impl MiniOptions<'_> {
    pub(super) fn append(
        self,
        args: &mut Arguments,
        conversation: Conversation<'_>,
    ) -> Result<(), Error> {
        args.connection(self.connection)?;
        args.fork(conversation, self.fork)?;
        args.option("--agent", self.agent)?;
        if let Some(replay) = self.replay {
            args.words(&[if replay { "--replay" } else { "--no-replay" }]);
        }
        if let Some(limit) = self.replay_limit {
            args.words(&["--replay-limit", &limit.to_string()]);
        }
        Ok(())
    }
}

impl Terminal<'_> {
    /// # Errors
    /// Rejects invalid arguments, relative directories and invalid server URLs.
    pub fn arguments(&self) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.connection(self.connection)?;
        args.conversation(self.conversation)?;
        args.attached("--prompt", self.prompt)?;
        if matches!(self.permissions, Permissions::Auto) {
            args.words(&["--auto"]);
        }
        if let Some(directory) = self.directory {
            if !directory.is_absolute() {
                return Err(Error::Argument);
            }
            args.value(directory.as_os_str())?;
        }
        Ok(args)
    }
}
