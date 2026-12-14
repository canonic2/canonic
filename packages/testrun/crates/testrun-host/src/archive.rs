//! Private durable command outcomes, independent of session authority.
use crate::error::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
#[derive(Clone)]
pub struct Archive(PathBuf);
impl Archive {
    /// Raw MCP journals belong to run evidence, independently of a target lane.
    pub fn for_session(evidence: &Path, session: &str) -> Result<Self> {
        crate::artifacts::check_private_directory(evidence)?;
        let archive = Self::at(evidence);
        crate::storage::directory(&archive.0)?;
        archive.prepare_scoped(session)?;
        Ok(archive.scoped(session))
    }
    pub fn scoped(&self, session: &str) -> Self {
        Self(
            self.0
                .join(crate::hex::encode(&Sha256::digest(session.as_bytes()))),
        )
    }
    pub fn prepare_scoped(&self, session: &str) -> Result<()> {
        crate::artifacts::check_private_directory(&self.0)?;
        crate::artifacts::directory(&self.scoped(session).0)
    }
    #[cfg(any(unix, test, feature = "test-support"))]
    pub fn create(directory: &Path) -> Result<Self> {
        let archive = Self(directory.join("outcomes"));
        crate::artifacts::directory(&archive.0)?;
        Ok(archive)
    }
    pub fn at(directory: &Path) -> Self {
        Self(directory.join("outcomes"))
    }
    /// The session directory this archive persists into.
    pub fn session_directory(&self) -> Option<&Path> {
        self.0.parent()
    }
    fn path(&self, command: &str, batch: bool) -> PathBuf {
        self.0.join(format!(
            "{}-{}.json",
            if batch { "batch" } else { "action" },
            crate::hex::encode(&Sha256::digest(command.as_bytes()))
        ))
    }
    pub fn record(&self, command: &str, status: &Value) -> Result<()> {
        let temporary = self.0.join(format!("{}.partial", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(status)
            .map_err(|_| Error::new("JOURNAL_IO", "Cannot encode command outcome"))?;
        crate::artifacts::write(&temporary, &bytes)?;
        let result = fs::rename(
            &temporary,
            self.path(command, status.get("steps").is_some()),
        )
        .and_then(|()| crate::artifacts::sync(&fs::File::open(&self.0)?));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|_| Error::new("JOURNAL_IO", "Cannot publish durable command outcome"))
    }
    fn read(&self, command: &str, batch: bool) -> Result<Value> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let directory = fs::symlink_metadata(&self.0)
                .map_err(|_| Error::new("NOT_FOUND", "No archived journal is available"))?;
            // SAFETY: read-only query of this process's effective user identity.
            if !directory.is_dir()
                || directory.uid() != unsafe { libc::geteuid() }
                || directory.permissions().mode() & 0o077 != 0
            {
                return Err(Error::new(
                    "UNAUTHORIZED",
                    "Archived journal must be private and owned by this user",
                ));
            }
        }
        let path = self.path(command, batch);
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            Error::new(
                "NOT_FOUND",
                "No archived outcome; do not infer non-dispatch or replay",
            )
        })?;
        if !metadata.is_file() || metadata.len() > 1024 * 1024 {
            return Err(Error::new("JOURNAL_IO", "Invalid archived outcome file"));
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|file| file.take(1024 * 1024 + 1).read_to_end(&mut bytes))
            .map_err(|_| Error::new("JOURNAL_IO", "Cannot read archived outcome"))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::new("JOURNAL_IO", "Cannot decode archived outcome"))?;
        if bytes.len() > 1024 * 1024 || !value.is_object() {
            return Err(Error::new("JOURNAL_IO", "Invalid archived outcome"));
        }
        Ok(value)
    }
    pub fn command_status(&self, command: &str) -> Result<Value> {
        Ok(recovered(match self.read(command, false) {
            Err(error) if error.code == "NOT_FOUND" => self.read(command, true)?,
            result => result?,
        }))
    }

    pub fn status(&self, command: &str) -> Result<Value> {
        let mut status = self.command_status(command)?;
        if status.get("steps").is_some() {
            let mut outcomes = Vec::new();
            for index in 0..8 {
                match self.read(&format!("{command}:{index}"), false) {
                    Ok(outcome) => {
                        let mut outcome = recovered(outcome);
                        outcome["index"] = json!(index);
                        outcomes.push(outcome);
                    }
                    Err(error) if error.code == "NOT_FOUND" => {}
                    Err(error) => return Err(error),
                }
            }
            status["actionOutcomes"] = json!(outcomes);
        }
        Ok(status)
    }
}

fn recovered(mut status: Value) -> Value {
    if status["state"] == "dispatched" {
        status["state"] = json!("outcome_unknown");
        status["reason"] = json!("terminal_outcome_not_recorded");
    }
    status["journalSource"] = json!("archive");
    status
}
