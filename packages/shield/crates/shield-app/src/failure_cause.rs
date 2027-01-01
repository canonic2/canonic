//! Owns the bounded, path-free explanation of why Shield could not use its own
//! state: the stage that failed and the operating-system cause, with the step
//! that resolves it. Hook refusals and doctor share these words.
use std::io::{self, ErrorKind};

/// Whether the operating system refused access as a process sandbox does.
/// Ordinary file permissions fail with `EACCES`; a macOS sandbox fails with
/// `EPERM`, which says nothing about the file or the project's setup.
pub(crate) fn sandboxed(error: &io::Error) -> bool {
    const EPERM: i32 = 1;
    cfg!(unix) && error.raw_os_error() == Some(EPERM)
}

/// What to do when [`sandboxed`] holds for a command. Hooks and the MCP server
/// run outside an agent's sandbox, so their refusals don't say this.
pub(crate) const OUTSIDE_SANDBOX: &str = "In a sandboxed agent session, use Shield's MCP tools or a terminal outside the sandbox. Otherwise restore access to the file, then retry.";

/// The part of a decision, or of doctor's probe, that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Opening the project's Shield state.
    ProjectOpen,
    /// Loading the policy snapshot and runtime state.
    RuntimeLoad,
    /// Reading policy source files.
    PolicyFiles,
    /// Confirming that the decided policy is still the current one.
    Authorization,
    /// Reading the default-mode and auto mode review settings.
    NativeSettings,
    /// Checking or recording a text-read approval.
    ReadApproval,
    /// Checking this session's grants.
    SessionGrant,
    /// Confirming the host's bound MCP server configuration.
    McpBinding,
    /// Handing the request off under the current policy.
    Handoff,
    /// Writing a file in the project's Shield state folder.
    StateWrite,
}

impl Stage {
    fn action(self) -> &'static str {
        match self {
            Self::ProjectOpen => "open its project state",
            Self::RuntimeLoad => "load its project state",
            Self::PolicyFiles => "read the policy files",
            Self::Authorization => "confirm the current policy",
            Self::NativeSettings => "read its agent mode settings",
            Self::ReadApproval => "check the read approval",
            Self::SessionGrant => "check this session's grants",
            Self::McpBinding => "verify the MCP configuration",
            Self::Handoff => "hand off the request under the current policy",
            Self::StateWrite => "write its project state",
        }
    }
}

/// A failure's explanation: what Shield could not do and why, then what
/// resolves it. Neither part names a path or request content.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cause {
    /// For example "Shield could not load its project state: the disk is full."
    pub(crate) summary: String,
    /// The step that resolves it, ending with when to retry.
    pub(crate) recovery: &'static str,
}

impl Cause {
    const DOCTOR: &str = "Run Shield doctor to find the cause, then retry.";

    pub(crate) fn diagnosed(stage: Stage, why: &str) -> Self {
        Self::resolved(stage, why, Self::DOCTOR)
    }

    /// A diagnosed failure whose fix is known, so doctor has nothing to add.
    pub(crate) fn resolved(stage: Stage, why: &str, recovery: &'static str) -> Self {
        Self {
            summary: format!(
                "Shield could not {}: {}.",
                stage.action(),
                why.trim_end_matches('.')
            ),
            recovery,
        }
    }

    /// Explain a failure at `stage`, from its I/O error when one is known.
    pub(crate) fn new(stage: Stage, error: Option<&io::Error>) -> Self {
        let action = stage.action();
        let Some(kind) = error.map(io::Error::kind) else {
            return Self {
                summary: format!("Shield could not {action}."),
                recovery: Self::DOCTOR,
            };
        };
        let (why, recovery) = match kind {
            ErrorKind::StorageFull => ("the disk is full".into(), "Free disk space, then retry."),
            ErrorKind::QuotaExceeded => (
                "the storage quota is exceeded".into(),
                "Free space counted against the quota, or have the quota raised, then retry.",
            ),
            ErrorKind::ReadOnlyFilesystem => (
                "the file system is read-only".into(),
                "Make the project's .shield folder writable, then retry.",
            ),
            ErrorKind::PermissionDenied if stage == Stage::PolicyFiles => (
                "permission was denied".into(),
                "Restore access to the configured policy files, then retry.",
            ),
            ErrorKind::PermissionDenied => (
                "permission was denied".into(),
                "Restore access to the project's .shield folder, then retry.",
            ),
            // `ErrorKind`'s description is fixed text, never the OS message,
            // which can name a path.
            kind => (kind.to_string(), Self::DOCTOR),
        };
        Self {
            summary: format!("Shield could not {action}: {why}."),
            recovery,
        }
    }

    /// The summary and its recovery as one message.
    pub(crate) fn message(&self) -> String {
        format!("{} {}", self.summary, self.recovery)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_names_the_stage_and_the_disk_without_the_os_text() {
        // ENOSPC from the OS carries the same kind as a synthetic error.
        let full = io::Error::new(
            ErrorKind::StorageFull,
            "/srv/acme/.shield/state/history: No space left on device",
        );
        let cause = Cause::new(Stage::RuntimeLoad, Some(&full));
        assert_eq!(
            cause.message(),
            "Shield could not load its project state: the disk is full. Free disk space, then retry."
        );
        assert!(!cause.message().contains("/srv/acme"));
    }

    #[test]
    fn each_cause_keeps_its_stage_and_a_recovery() {
        let denied = io::Error::from(ErrorKind::PermissionDenied);
        let cause = Cause::new(Stage::Handoff, Some(&denied));
        assert!(cause.summary.contains("hand off the request"));
        assert!(cause.summary.contains("permission was denied"));
        assert!(cause.recovery.contains("Restore access"));
        // A quota is not the whole disk: freeing unrelated space may not help.
        let quota = io::Error::from(ErrorKind::QuotaExceeded);
        let cause = Cause::new(Stage::StateWrite, Some(&quota));
        assert!(cause.summary.contains("quota is exceeded"));
        assert!(!cause.summary.contains("disk is full"));
        assert!(cause.recovery.contains("quota"));
        let other = io::Error::other("acme detail");
        let cause = Cause::new(Stage::NativeSettings, Some(&other));
        assert!(cause.summary.contains("agent mode settings"));
        assert!(!cause.message().contains("acme detail"));
        assert!(cause.recovery.contains("doctor"));
        let cause = Cause::new(Stage::SessionGrant, None);
        assert_eq!(
            cause.summary,
            "Shield could not check this session's grants."
        );
    }
}
