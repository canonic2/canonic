//! Optional execution over a host-approved file after publication.
use super::{Entry, Error, Formatters};
use crate::{
    opencode::tools::{edit::Change, local},
    sessions::{Limits, NativeProcess},
};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Unavailable,
    Failed,
    Formatted,
}

pub struct Attempt<'a> {
    pub name: &'a str,
    pub status: Status,
}

/// Refreshed private file contents and ordered outcomes. No process output.
pub struct Report<'a> {
    pub content: Option<String>,
    pub attempts: Vec<Attempt<'a>>,
}

impl Formatters {
    /// Run the selected formatter chain under the application's writer
    /// lock. After success, restore the published UTF-8 byte order mark
    /// policy with a checked replacement if the formatter changed it.
    /// The report includes the bytes used for the next snapshot.
    ///
    /// # Errors
    /// Propagates [`Self::after`] failures. Reconcile the file if the
    /// checked replacement fails, including if another writer changed it.
    pub async fn after_native<'a>(
        &'a self,
        change: &Change,
        limits: Limits,
        prepare: impl FnMut(&Entry) -> Result<Option<Command>, Error>,
    ) -> Result<Report<'a>, Error> {
        let mut report = self.after(change, limits, prepare).await?;
        if report
            .attempts
            .last()
            .is_some_and(|a| a.status == Status::Formatted)
        {
            let marked = change
                .after
                .as_deref()
                .ok_or(Error::Conflict)?
                .starts_with(crate::opencode::tools::edit::BOM);
            let text = report.content.as_deref().ok_or(Error::Conflict)?;
            report.content = Some(local::sync_mark(&change.path, text, marked)?);
        }
        Ok(report)
    }

    /// Run after a successful publish under the same writer lock. Authorize
    /// the read first. The callback verifies the project, dependency and
    /// executable, and returns a reviewed, confined command. Return Ok(None)
    /// for unavailable commands or Err to stop the chain. Dropping this
    /// future cancels an active launch. Reconcile the file on interruption.
    ///
    /// # Errors
    /// Stops on admission errors, stale content, uncertain process state
    /// or a failed formatter that may have changed the file.
    pub async fn after<'a>(
        &'a self,
        change: &Change,
        limits: Limits,
        mut prepare: impl FnMut(&Entry) -> Result<Option<Command>, Error>,
    ) -> Result<Report<'a>, Error> {
        let mut report = Report {
            content: None,
            attempts: Vec::new(),
        };
        let Some(expected) = change.after.as_deref() else {
            return Ok(report);
        };
        if limits.record_bytes == 0
            || !(1..u64::MAX).contains(&limits.output_bytes)
            || limits
                .timeout
                .is_some_and(|t| t.is_zero() || std::time::Instant::now().checked_add(t).is_none())
        {
            return Err(Error::Limit);
        }
        report.content = local::text(&change.path)?;
        if report.content.as_deref() != Some(expected) {
            return Err(Error::Conflict);
        }
        if change.before == change.after {
            return Ok(report);
        }
        for entry in self.matching(&change.path) {
            let Some(command) = prepare(entry)? else {
                report.attempts.push(Attempt {
                    name: &entry.name,
                    status: Status::Unavailable,
                });
                continue;
            };
            if local::text(&change.path)?.as_deref() != Some(expected) {
                return Err(Error::Conflict);
            }
            let process = NativeProcess::spawn(command.into()).map_err(|_| Error::Backend)?;
            let (exit, _) = process
                .capture(Vec::new(), limits)
                .await
                .map_err(|_| Error::Backend)?;
            report.content = local::text(&change.path)?;
            if report.content.is_none()
                || (!exit.success() && report.content.as_deref() != Some(expected))
            {
                return Err(Error::Conflict);
            }
            let status = if exit.success() {
                Status::Formatted
            } else {
                Status::Failed
            };
            report.attempts.push(Attempt {
                name: &entry.name,
                status,
            });
            if exit.success() {
                break;
            }
        }
        Ok(report)
    }
}
