//! Private transient payloads are never replayed and retire after every outcome.

use crate::features::task::storage::Reference;
use crate::workspaces::{Error, Result, storage};
use serde_json::json;

fn path(reference: &Reference, operation: &str) -> std::path::PathBuf {
    reference
        .directory
        .path
        .join(format!("agent-{operation}.outbox"))
}

pub(crate) fn write(
    reference: &Reference,
    operation: &str,
    prompt: Option<&str>,
    context: &str,
) -> Result<()> {
    storage::verify(&reference.directory)?;
    if !crate::workspaces::model::valid_id(operation)
        || prompt.is_some_and(|p| p.len() > super::capabilities::PROMPT_LIMIT)
        || context.len() > 16 * 1024
    {
        return Err(Error::new(
            "invocation",
            "agent request payload exceeds its private outbox bound",
        ));
    }
    storage::atomic(
        &path(reference, operation),
        &storage::encode(
            &json!({"schema_version":1,"operation_id":operation,"prompt":prompt,"context":context}),
        )?,
    )
}

pub(crate) fn retire(reference: &Reference, operation: &str) -> Result<()> {
    storage::verify(&reference.directory)?;
    if !crate::workspaces::model::valid_id(operation) {
        return Err(Error::new(
            "corrupt_state",
            "invalid outbox operation identity",
        ));
    }
    match std::fs::remove_file(path(reference, operation)) {
        Ok(()) => {
            storage::sync(&std::fs::File::open(&reference.directory.path)?).map_err(Into::into)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Retires every outbox a previous owner left; none is ever resent.
#[cfg(unix)]
pub(crate) fn recover(reference: &Reference) -> Result<()> {
    storage::verify(&reference.directory)?;
    for entry in std::fs::read_dir(&reference.directory.path)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(id) = name
            .strip_prefix("agent-")
            .and_then(|name| name.strip_suffix(".outbox"))
            .filter(|id| crate::workspaces::model::valid_id(id))
        {
            retire(reference, id)?;
        }
    }
    Ok(())
}
