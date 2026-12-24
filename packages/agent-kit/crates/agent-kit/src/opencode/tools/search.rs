//! File discovery and regular expression search using a host-selected
//! `ripgrep` executable. No shell expression is built from model input.
use super::Error;
use crate::opencode::{approval::Check, definitions::Resource};
use std::{
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Clone, Copy)]
pub enum Query<'a> {
    Glob(&'a str),
    Grep {
        pattern: &'a str,
        literal: bool,
        case_sensitive: bool,
        include: Option<&'a str>,
    },
}

/// The working directory is an independently authorized search root.
pub struct Search<'a> {
    pub query: Query<'a>,
    pub hidden: bool,
    pub limit: usize,
    pub bytes: usize,
    pub timeout: Duration,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Hit {
    pub path: PathBuf,
    pub line: Option<u64>,
    pub preview: Option<String>,
}

impl<'a> Search<'a> {
    pub const DEFAULT_LIMIT: usize = 100;
    /// Opt in to the documented result and deadline limits. Set an independent
    /// byte limit for the child's complete output, including protocol frames.
    #[must_use]
    pub fn opencode(query: Query<'a>, bytes: usize) -> Self {
        Self {
            query,
            hidden: false,
            limit: Self::DEFAULT_LIMIT,
            bytes,
            timeout: Duration::from_secs(30),
        }
    }

    /// Check directory boundaries separately from the model's pattern.
    #[must_use]
    pub fn check(&self) -> Check<'a> {
        let (action, pattern) = match self.query {
            Query::Glob(pattern) => ("glob", pattern),
            Query::Grep { pattern, .. } => ("grep", pattern),
        };
        Check {
            action,
            resource: Resource::Literal(pattern),
            remember: None,
        }
    }

    /// Build an isolated argument list. The host may set explicit environment
    /// entries or wrap the command in an OS sandbox before launch.
    ///
    /// # Errors
    /// Refuses relative launch paths, unusable bounds and invalid strings.
    pub fn command(&self, program: &Path, directory: &Path) -> Result<Command, Error> {
        if !program.is_absolute()
            || !directory.is_absolute()
            || self.limit == 0
            || self.bytes == 0
            || self.timeout.is_zero()
        {
            return Err(Error::Input);
        }
        let mut command = Command::new(program);
        command.current_dir(directory).env_clear().args([
            "--no-config",
            "--no-follow",
            "--no-ignore-parent",
            "--no-ignore-global",
            "--color=never",
            "--threads=1",
        ]);
        if self.hidden {
            command.arg("--hidden");
        }
        match self.query {
            Query::Glob(pattern) => {
                command
                    .args(["--files", "--null"])
                    .arg(format!("--glob={pattern}"));
            }
            Query::Grep {
                pattern,
                literal,
                case_sensitive,
                include,
            } => {
                command
                    .args(["--json", "--line-number"])
                    .arg(format!("--max-count={}", self.limit));
                if literal {
                    command.arg("--fixed-strings");
                }
                command.arg(if case_sensitive {
                    "--case-sensitive"
                } else {
                    "--ignore-case"
                });
                if let Some(filter) = include {
                    command.arg(format!("--glob={filter}"));
                }
                command.arg(format!("--regexp={pattern}"));
            }
        }
        // A positive glob can override normal hidden-file filtering.
        if !self.hidden {
            command.args(["--glob=!**/.*", "--glob=!**/.*/**"]);
        }
        command.args(["--", "."]);
        if command
            .get_args()
            .any(|s| s.as_encoded_bytes().contains(&0))
        {
            return Err(Error::Input);
        }
        Ok(command)
    }

    /// Execute one search with private pipes and process cleanup after
    /// the application has checked both the pattern and the prepared command.
    ///
    /// # Errors
    /// Denial, timeout, backend errors or invalid output yield no results.
    #[cfg(feature = "sessions")]
    pub async fn run(
        &self,
        program: &Path,
        directory: &Path,
        admit: impl FnOnce(Check<'_>, &mut Command) -> bool,
    ) -> Result<Vec<Hit>, Error> {
        use crate::sessions::{Limits, NativeProcess};
        let mut command = self.command(program, directory)?;
        if !admit(self.check(), &mut command) {
            return Err(Error::Target);
        }
        let bytes = u64::try_from(self.bytes).map_err(|_| Error::Limit)?;
        let process = NativeProcess::spawn(command.into()).map_err(|_| Error::Backend)?;
        let (status, output) = process
            .capture(
                vec![],
                Limits {
                    output_bytes: bytes,
                    record_bytes: bytes,
                    timeout: Some(self.timeout),
                },
            )
            .await
            .map_err(|_| Error::Backend)?;
        self.decode(status.code().ok_or(Error::Backend)?, &output)
    }

    /// Decode complete output from an equivalent host-managed launch. Retain
    /// relative, normalized text paths. Non-UTF-8 path spellings fail closed.
    ///
    /// # Errors
    /// Incomplete, oversized or inconsistent output is not a successful search.
    pub fn decode(&self, status: i32, bytes: &[u8]) -> Result<Vec<Hit>, Error> {
        if !matches!(status, 0 | 1) {
            return Err(Error::Backend);
        }
        if bytes.len() > self.bytes || self.limit == 0 {
            return Err(Error::Limit);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Binary)?;
        let mut hits = Vec::new();
        let mut matched = false;
        let mut emit =
            |path: &str, line: Option<u64>, preview: Option<&str>| -> Result<(), Error> {
                matched = true;
                let path = Path::new(path);
                let path = path.strip_prefix(".").unwrap_or(path);
                if path.as_os_str().is_empty()
                    || path
                        .components()
                        .any(|p| !matches!(p, Component::Normal(_)))
                    || path.as_os_str().as_encoded_bytes().contains(&0)
                {
                    return Err(Error::Backend);
                }
                if hits.len() >= self.limit
                    || (!self.hidden
                        && path
                            .components()
                            .any(|s| s.as_os_str().as_encoded_bytes().first() == Some(&b'.')))
                {
                    return Ok(());
                }
                hits.push(Hit {
                    path: path.to_owned(),
                    line,
                    preview: preview.map(|s| s.trim_end_matches(['\r', '\n']).into()),
                });
                Ok(())
            };
        match self.query {
            Query::Glob(_) => {
                if !text.is_empty() && !text.ends_with('\0') {
                    return Err(Error::Backend);
                }
                for path in text.split_terminator('\0') {
                    emit(path, None, None)?;
                }
            }
            Query::Grep { .. } => {
                let mut summary = false;
                for record in text.lines() {
                    if summary {
                        return Err(Error::Backend);
                    }
                    let item = crate::document::parse_json_value(record, true)
                        .map_err(|_| Error::Backend)?;
                    match item["type"].as_str() {
                        Some("match") => {
                            let data = &item["data"];
                            let path = data["path"]["text"].as_str().ok_or(Error::Binary)?;
                            let line = data["line_number"]
                                .as_u64()
                                .filter(|n| *n > 0)
                                .ok_or(Error::Backend)?;
                            let preview = data["lines"]["text"].as_str().ok_or(Error::Binary)?;
                            emit(path, Some(line), Some(preview))?;
                        }
                        Some("begin" | "end" | "context") => {}
                        Some("summary") => summary = true,
                        _ => return Err(Error::Backend),
                    }
                }
                if !summary {
                    return Err(Error::Backend);
                }
            }
        }
        if (status == 0) != matched {
            return Err(Error::Backend);
        }
        Ok(hits)
    }
}
