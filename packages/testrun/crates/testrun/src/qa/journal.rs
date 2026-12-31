//! Private durable command outcomes for retained CLI sessions; never restores input authority.
use super::Server;
use super::arguments::{field, session_ref};
use crate::error::{Error, Result};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use std::fs;
#[cfg(all(test, unix))]
use std::path::PathBuf;

pub(crate) use canonic_driver_kit_host::archive::Archive;
impl Server {
    pub(super) fn journal_archive(&self, session: &str) -> Option<Archive> {
        self.sessions
            .get(session)
            .and_then(|session| session.archive.clone())
            .or_else(|| self.archive.clone())
    }
    #[cfg(any(unix, test))]
    pub(crate) fn archive_outcomes(&mut self, archive: Archive) {
        self.archive = Some(archive);
    }
    pub(super) fn record_command(
        &mut self,
        session: &str,
        command: String,
        signature: Value,
        status: Value,
    ) -> Result<()> {
        if let Some(archive) = self.journal_archive(session) {
            archive.record(&command, &status)?;
        }
        self.sessions
            .get_mut(session)
            .ok_or_else(|| Error::new("SESSION_NOT_FOUND", "Session ended"))?
            .journal
            .insert(command, (signature, status));
        Ok(())
    }
    pub(super) fn record_batch(
        &mut self,
        session: &str,
        command: String,
        signature: Value,
        status: Value,
    ) -> Result<()> {
        if let Some(archive) = self.journal_archive(session) {
            archive.record(&command, &status)?;
        }
        if let Some(session) = self.sessions.get_mut(session) {
            session.batches.insert(command, (signature, status));
        }
        Ok(())
    }
    pub(super) fn command_status(&self, args: Value) -> Result<Value> {
        let reference = session_ref(&args)?;
        let session = self.session(&reference)?;
        if let Some(archive) = self.journal_archive(&reference.session_id) {
            return archive.status(field(&args, "commandId")?);
        }
        session
            .journal
            .get(field(&args, "commandId")?)
            .or_else(|| {
                session
                    .batches
                    .get(args["commandId"].as_str().unwrap_or(""))
            })
            .map(|(_, status)| status.clone())
            .ok_or_else(|| Error::new("NOT_FOUND", "Command is not in this session journal"))
    }
}

#[cfg(test)]
mod tests;
