//! T3 Code's optional registry-agent permission preflight. A suggestion
//! never authorizes an operation, installs a sandbox or answers the agent.
//! Use only with trusted local roots on the same filesystem as the agent.
use super::Mode;
use crate::acp::permission::{Call, Kind};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Inherit,
    Ask,
    Never,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    Inherit,
    ReadOnly,
    WorkspaceWrite,
    FullAccess,
    External,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Allow,
    Ask,
    Deny,
}

/// Use the effective mode after checking managed limits. Supply absolute
/// trusted folders, including any additional writable roots. Calls that
/// require a folder check may access filesystem metadata.
pub struct Policy<'a> {
    pub mode: Mode,
    pub approval: Approval,
    pub sandbox: Sandbox,
    pub cwd: Option<&'a Path>,
    pub roots: &'a [PathBuf],
}

impl Policy<'_> {
    fn asks(&self) -> bool {
        match self.approval {
            Approval::Inherit => self.mode == Mode::ApprovalRequired,
            Approval::Ask => true,
            Approval::Never => false,
        }
    }

    /// Use only after independently identifying an approval from the
    /// host's own authenticated MCP endpoint. Never apply to user input.
    #[must_use]
    pub fn hosted_mcp_tool(&self) -> Disposition {
        if self.asks() {
            Disposition::Ask
        } else {
            Disposition::Allow
        }
    }

    /// Preflight a client terminal creation. The host still reviews the
    /// entire command, environment and working directory.
    #[must_use]
    pub fn command(&self) -> Disposition {
        self.evaluate(Kind::Execute, None)
    }

    /// Supply the independently verified operation and all evidence for
    /// this call. Missing or contradictory classification cannot confer
    /// read privileges. Do not use this for a vendor question.
    #[must_use]
    pub fn assess(&self, call: &Call, verified: Kind) -> Disposition {
        if call.kind() != Some(verified) {
            return Disposition::Deny;
        }
        self.evaluate(verified, Some(call))
    }

    fn evaluate(&self, kind: Kind, call: Option<&Call>) -> Disposition {
        if self.sandbox == Sandbox::Unsupported {
            return Disposition::Deny;
        }
        if matches!(kind, Kind::Read | Kind::Search | Kind::Think) {
            return Disposition::Allow;
        }
        if self.asks() {
            return Disposition::Ask;
        }
        let local_edit = || {
            matches!(kind, Kind::Edit | Kind::Delete | Kind::Move)
                && call.is_some_and(|call| self.inside(call))
        };
        match self.sandbox {
            Sandbox::ReadOnly | Sandbox::Unsupported => Disposition::Deny,
            Sandbox::WorkspaceWrite => {
                if local_edit() {
                    Disposition::Allow
                } else {
                    Disposition::Deny
                }
            }
            Sandbox::Inherit if self.mode == Mode::ApprovalRequired => Disposition::Deny,
            Sandbox::Inherit
                if self.mode == Mode::AutoAcceptEdits && self.approval == Approval::Inherit =>
            {
                if local_edit() {
                    Disposition::Allow
                } else {
                    Disposition::Ask
                }
            }
            Sandbox::Inherit | Sandbox::FullAccess | Sandbox::External => Disposition::Allow,
        }
    }

    fn inside(&self, call: &Call) -> bool {
        let Some(paths) = call.paths().filter(|paths| !paths.is_empty()) else {
            return false;
        };
        if call.kind() == Some(Kind::Move) && paths.len() < 2 {
            return false;
        }
        let roots: Vec<_> = self
            .cwd
            .into_iter()
            .chain(self.roots.iter().map(PathBuf::as_path))
            .filter(|path| path.is_absolute() && path.is_dir())
            .filter_map(|path| path.canonicalize().ok())
            .collect();
        !roots.is_empty()
            && paths.iter().all(|text| {
                resolve(self.cwd, text)
                    .is_some_and(|file| roots.iter().any(|root| file.starts_with(root)))
            })
    }
}

// Resolve existing ancestors before considering a new suffix. Never strip
// a dangling symlink, a parent component or a permission failure.
fn resolve(cwd: Option<&Path>, text: &str) -> Option<PathBuf> {
    let path = Path::new(text);
    let mut candidate = if path.is_absolute() {
        path.to_owned()
    } else {
        if text.starts_with('~')
            || text.contains(':')
            || (cfg!(unix) && text.contains('\\'))
            || path.has_root()
        {
            return None;
        }
        cwd.filter(|p| p.is_absolute())?.join(path)
    };
    if candidate.components().count() > 256
        || candidate
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        || candidate
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink())
    {
        return None;
    }
    let mut tail = Vec::new();
    loop {
        match candidate.canonicalize() {
            Ok(mut actual) => {
                if !tail.is_empty() && !actual.is_dir() {
                    return None;
                }
                actual.extend(tail.into_iter().rev());
                return Some(actual);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && candidate
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                tail.push(candidate.file_name()?.to_owned());
                if !candidate.pop() {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}
