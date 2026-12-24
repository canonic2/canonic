//! Static shell analysis and explicit launch planning. A scan is a best-effort
//! permission input. The application still enforces its own sandbox and
//! validates the executable, environment, resolved paths and approved source.
mod scan;
use super::Error;
use crate::opencode::{
    approval::{Check, Target},
    definitions::Resource,
};
pub use scan::{Command, scan};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Posix,
    Bash,
    Zsh,
    PowerShell,
}

pub struct Scope<'a> {
    pub location: &'a Path,
    pub worktree: Option<&'a Path>,
    pub home: &'a Path,
}

/// The host resolves identities on the filesystem where the command will
/// run. For an argument, return its containing directory or the directory
/// itself if it designates a directory. Include nonexistent write targets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Resolve {
    WorkingDirectory,
    ChangeDirectory,
    Argument,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub command: String,
    pub workdir: Option<PathBuf>,
    /// Milliseconds. Absent timeout accepts the host's foreground limit.
    pub timeout: Option<u64>,
    #[serde(default)]
    pub background: bool,
    pub description: Option<String>,
}

struct Part {
    text: String,
    proposal: Option<String>,
}

pub struct Plan {
    input: Input,
    cwd: PathBuf,
    location: PathBuf,
    targets: Vec<Target>,
    parts: Option<Vec<Part>>,
    timeout: Option<Duration>,
}

fn absolute(path: &Path, base: &Path, home: &Path) -> Result<PathBuf, Error> {
    if let Ok(rest) = path.strip_prefix("~") {
        return Ok(home.join(rest));
    }
    if path
        .to_str()
        .is_none_or(|s| s.is_empty() || s.starts_with('~') || s.contains('\0'))
    {
        return Err(Error::Input);
    }
    Ok(base.join(path))
}

fn path_argument(arg: &str) -> Option<&Path> {
    let arg = if arg.starts_with('-') {
        arg.split_once('=').map_or(arg, |(_, v)| v)
    } else {
        arg
    };
    if arg.contains("://") {
        return None;
    }
    (arg.contains(['/', '\\']) || matches!(arg, "~" | ".." | ".")).then_some(Path::new(arg))
}

fn target(path: &Path, scope: &Scope<'_>) -> Result<Target, Error> {
    Target::directory(path, scope.location, scope.worktree).map_err(|_| Error::Input)
}

// Only suggest a simple literal prefix. Never interpolate model-provided
// wildcard characters into an approval rule.
fn proposal(command: &Command<'_>) -> Option<String> {
    let prefix = match command.words.as_slice() {
        [name, sub, operation, ..]
            if name == "opencode"
                && sub == "api"
                && !operation.is_empty()
                && operation
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c)) =>
        {
            format!("{name} {sub} {operation}")
        }
        [name, sub, ..]
            if matches!(name.as_str(), "git" | "cargo" | "npm" | "pnpm" | "bun")
                && sub.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && !sub.starts_with('-')
                && !sub.is_empty() =>
        {
            format!("{name} {sub}")
        }
        _ => return None,
    };
    (command.source == prefix
        || command
            .source
            .strip_prefix(&prefix)
            .is_some_and(|s| s.starts_with(' ')))
    .then(|| format!("{prefix} *"))
}

impl Input {
    #[must_use]
    pub fn schema() -> Value {
        json!({"type":"object","additionalProperties":false,"required":["command"],
            "properties":{"command":{"type":"string","minLength":1},"description":{"type":"string"},
            "workdir":{"type":"string","minLength":1},"timeout":{"type":"integer","minimum":1},
            "background":{"type":"boolean"}}})
    }

    /// Parse model arguments. Caller-selected inputs can also be assembled
    /// directly. No argument is interpolated into the source.
    ///
    /// # Errors
    /// Refuses invalid types or unknown options.
    pub fn parse(value: Value) -> Result<Self, Error> {
        if value
            .as_object()
            .is_none_or(|fields| fields.values().any(Value::is_null))
        {
            return Err(Error::Input);
        }
        serde_json::from_value(value).map_err(|_| Error::Input)
    }

    /// The standard preset chooses two minutes in the foreground and no
    /// background deadline unless supplied. Set other host defaults with
    /// [`Plan::with_timeout`] before admitting a launch.
    ///
    /// # Errors
    /// Refuses invalid source or an unresolvable path. Unanalyzed syntax
    /// creates an explicit whole-command and external-directory review.
    pub fn prepare(
        self,
        scope: &Scope<'_>,
        dialect: Dialect,
        mut resolve: impl FnMut(&Path, Resolve) -> Result<PathBuf, Error>,
    ) -> Result<Plan, Error> {
        if self.command.trim().is_empty() || self.command.contains('\0') || self.timeout == Some(0)
        {
            return Err(Error::Input);
        }
        let path = self.workdir.as_deref().unwrap_or(scope.location);
        let cwd = resolve(
            &absolute(path, scope.location, scope.home)?,
            Resolve::WorkingDirectory,
        )?;
        let mut targets = vec![target(&cwd, scope)?];
        let timeout = self
            .timeout
            .map(Duration::from_millis)
            .or_else(|| (!self.background).then_some(Duration::from_secs(120)));
        let mut parts = None;
        if let Some(commands) = scan(&self.command, dialect) {
            let mut resolved = Vec::new();
            let mut base = cwd.clone();
            for command in commands {
                if command.changes_directory(dialect) {
                    let dest = Path::new(command.destination().ok_or(Error::Input)?);
                    base = resolve(
                        &absolute(dest, &base, scope.home)?,
                        Resolve::ChangeDirectory,
                    )?;
                    targets.push(target(&base, scope)?);
                } else {
                    for path in command.words.iter().filter_map(|word| path_argument(word)) {
                        let dir = resolve(&absolute(path, &base, scope.home)?, Resolve::Argument)?;
                        targets.push(target(&dir, scope)?);
                    }
                }
                resolved.push(Part {
                    text: command.source.to_owned(),
                    proposal: proposal(&command),
                });
            }
            parts = Some(resolved);
        }
        Ok(Plan {
            input: self,
            cwd,
            location: scope.location.into(),
            targets,
            parts,
            timeout,
        })
    }
}

impl Plan {
    #[must_use]
    pub fn input(&self) -> &Input {
        &self.input
    }
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.cwd
    }
    #[must_use]
    pub fn location(&self) -> &Path {
        &self.location
    }
    #[must_use]
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }
    #[must_use]
    pub fn with_timeout(mut self, limit: Option<Duration>) -> Self {
        self.timeout = limit;
        self
    }

    /// Review the canonical directories first, followed by each raw command.
    /// Preserve the returned resource kinds when placing these into the
    /// project approval queue. Recheck identities immediately before dispatch.
    #[must_use]
    pub fn checks(&self) -> Vec<Check<'_>> {
        let mut checks = self
            .targets
            .iter()
            .filter_map(Target::external)
            .collect::<Vec<_>>();
        if let Some(parts) = &self.parts {
            checks.extend(parts.iter().map(|part| Check {
                action: "shell",
                resource: Resource::Literal(&part.text),
                remember: part.proposal.as_deref(),
            }));
        } else {
            checks.push(Check {
                action: "external_directory",
                resource: Resource::AnyDirectory,
                remember: None,
            });
            checks.push(Check {
                action: "shell",
                resource: Resource::UnparsedCommand(&self.input.command),
                remember: None,
            });
        }
        checks
    }

    /// Append just the approved source to an application-owned command
    /// after it has selected the interpreter, flags and environment.
    pub fn configure(&self, command: &mut std::process::Command) {
        command.current_dir(&self.cwd).arg(&self.input.command);
    }

    /// Bind to the server's shell service. Select the server's configured
    /// interpreter when scanning. Store the returned ID before waiting for
    /// a foreground completion or notifying the session in the background.
    ///
    /// # Errors
    /// Refuses a changed location, denied input, mismatched receipt or
    /// timeout not expressible as positive whole milliseconds.
    #[cfg(feature = "relay")]
    pub fn start<'a>(
        &self,
        location: &crate::opencode::api::Location<'a>,
        approve: impl FnOnce(&Self) -> bool,
        send: impl FnOnce(
            crate::opencode::api::Request,
        )
            -> Result<crate::opencode::api::Response, crate::opencode::api::Error>,
    ) -> Result<crate::opencode::api::terminal::Shell<'a>, crate::opencode::api::Error> {
        use crate::opencode::api::Error as ApiError;
        let cwd = self.cwd.to_str().ok_or(ApiError::Parameters)?;
        let mut body = json!({"command":self.input.command,"cwd":cwd});
        if let Some(limit) = self.timeout {
            let millis = u64::try_from(limit.as_millis()).map_err(|_| ApiError::Parameters)?;
            if millis == 0 || Duration::from_millis(millis) != limit {
                return Err(ApiError::Parameters);
            }
            body["timeout"] = millis.into();
        }
        if self.location != Path::new(location.directory()) || !approve(self) {
            return Err(ApiError::Parameters);
        }
        let shell = location.start_shell(body, send)?;
        if shell.info()["command"] != self.input.command || shell.info()["cwd"] != cwd {
            return Err(ApiError::Response);
        }
        Ok(shell)
    }
}
