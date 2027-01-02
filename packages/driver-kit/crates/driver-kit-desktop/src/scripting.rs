//! `AppleScript` and JavaScript for Automation on macOS, through `osascript`.
//!
//! Driver Kit doesn't restrict scripts. A script starts with the host's own
//! rights, can run shell commands and can control other applications, subject
//! to the permissions macOS enforces. The host decides which scripts to run.
//! Call these functions on a Tokio runtime with I/O and time enabled.
#![cfg_attr(
    not(target_os = "macos"),
    allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Only macOS has anything to wait for"
    )
)]
#[cfg(target_os = "macos")]
mod macos;

use canonic_driver_kit_core::error::{Error, Result};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// How to compile plain text. A compiled script already has its language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    AppleScript,
    JavaScript,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Text(String),
    /// An absolute path to plain text or a compiled script.
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub source: Source,
    pub language: Language,
    /// Passed to the script's `run` handler as a list of text.
    pub arguments: Vec<String>,
    /// Return the value as source, with its quotes and braces, so a list or
    /// record stays unambiguous.
    pub literal: bool,
    pub timeout: Duration,
}

impl Script {
    /// A script from text, without arguments, that may run for 30 seconds.
    pub fn new(language: Language, text: impl Into<String>) -> Self {
        Self {
            source: Source::Text(text.into()),
            language,
            arguments: Vec::new(),
            literal: false,
            timeout: Duration::from_secs(30),
        }
    }

    /// Run the script and return its result as text.
    ///
    /// # Errors
    /// `SCRIPT_FAILED` carries the script's own `message` and, when it has one,
    /// its error `number` in the details. `TIMEOUT` stops the script and its
    /// shell commands. It can't stop a command that moved itself to another
    /// process group, or undo what an application was already asked to do.
    pub async fn run(&self) -> Result<String> {
        let (program, input) = match &self.source {
            Source::Text(text) => ("-", text.as_bytes()),
            Source::File(path) => {
                let program = absolute(path)?;
                if !path.is_file() {
                    return Err(Error::invalid("the script file does not exist"));
                }
                (program, &[][..])
            }
        };
        if self.arguments.iter().any(|value| value.contains('\0')) {
            return Err(Error::invalid("script arguments cannot contain NUL"));
        }
        #[cfg(target_os = "macos")]
        {
            macos::run(self, program, input).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (program, input);
            Err(crate::unavailable())
        }
    }
}

/// Read an application's scripting dictionary as `sdef` XML: the commands,
/// classes and properties its scripts can use. Needs Xcode.
///
/// # Errors
/// `PLATFORM_FAILED` when the application has no dictionary or Xcode is
/// missing. The details hold the tool's own `diagnostic`.
pub async fn dictionary(application: &Path, timeout: Duration) -> Result<String> {
    let application = absolute(application)?;
    #[cfg(target_os = "macos")]
    {
        macos::dictionary(application, timeout).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (application, timeout);
        Err(crate::unavailable())
    }
}

fn absolute(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.contains('\0'))
        .ok_or_else(|| Error::invalid("expected an absolute path"))
}
