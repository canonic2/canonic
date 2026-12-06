//! Read-only compatibility with legacy launcher receipts and saved closes.

use super::super::{
    model::{Error, Result},
    storage,
};
use crate::execution::process::model::Native;
use crate::execution::process::native;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn directory(root: &Path, workspace: &str) -> PathBuf {
    root.join("commands").join(workspace)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    launcher: Native,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    program: Option<Native>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Close {
    delete_checkout: bool,
    #[serde(default)]
    discard_changes: bool,
    confirm: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claimed {
    close: Close,
    runner: Native,
}

fn live(root: &Path, workspace: &str) -> Result<Vec<Session>> {
    let entries = match std::fs::read_dir(directory(root, workspace)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut sessions = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let Ok(session) = storage::decode::<Session>(&storage::read(&path)?) else {
            continue;
        };
        // Unknown births preserve the compatibility barrier.
        if native::matches(&session.launcher).unwrap_or(true)
            || session
                .program
                .as_ref()
                .is_some_and(|program| native::matches(program).unwrap_or(true))
        {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

pub(crate) fn orphaned(root: &Path, workspace: &str) -> Result<bool> {
    Ok(live(root, workspace)?
        .iter()
        .any(|session| !native::matches(&session.launcher).unwrap_or(true)))
}

pub(crate) fn refuse_legacy(root: &Path, workspace: &str) -> Result<()> {
    let sessions = live(root, workspace)?;
    if !sessions.is_empty() {
        let mut error = Error::new(
            "runtime_active",
            "a session launched by an older Hub must exit first; then retry workspace removal",
        );
        error
            .context
            .insert("sessions".into(), serde_json::json!(sessions));
        return Err(error);
    }
    Ok(())
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(Some(storage::decode(&storage::read(path)?)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn saved(root: &Path, workspace: &str) -> Result<Option<Close>> {
    for path in [root.join("commands"), directory(root, workspace)] {
        match std::fs::symlink_metadata(&path) {
            Ok(_) => storage::private_directory(&path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    if let Some(close) = read(&directory(root, workspace).join("close.json"))? {
        return Ok(Some(close));
    }
    Ok(read::<Claimed>(&directory(root, workspace).join("closing.json"))?.map(|claim| claim.close))
}

pub(crate) fn pending(root: &Path, workspace: &str) -> Result<Option<Close>> {
    let close = saved(root, workspace)?;
    let runner_alive = read::<Claimed>(&directory(root, workspace).join("closing.json"))?
        .is_some_and(|claim| native::matches(&claim.runner).unwrap_or(true));
    Ok(close.filter(|_| {
        runner_alive || live(root, workspace).map_or(true, |sessions| !sessions.is_empty())
    }))
}

pub(crate) fn observation(root: &Path, workspace: &str) -> Result<Option<serde_json::Value>> {
    if let Some(close) = saved(root, workspace)? {
        return Ok(Some(
            serde_json::json!({"state":"blocked", "delete_checkout":close.delete_checkout,
            "retry_required":true, "message":"Legacy closure is not executed by this Hub; exit the old session and retry workspace removal."}),
        ));
    }
    Ok(
        read::<serde_json::Value>(&directory(root, workspace).join("close-outcome.json"))?
            .filter(|outcome| outcome["state"].is_string()),
    )
}

pub(crate) fn forget(root: &Path, workspace: &str) {
    let _ = std::fs::remove_dir_all(directory(root, workspace));
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn legacy_sessions_refuse_without_saving_an_unexecutable_close() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        storage::directory(&root.join("commands")).unwrap();
        storage::directory(&directory(root, "acme")).unwrap();
        let path = directory(root, "acme").join("session.json");
        let mut session = Session {
            launcher: native::identity(std::process::id()).unwrap().unwrap(),
            terminal: false,
            program: None,
        };
        storage::atomic(&path, &storage::encode(&session).unwrap()).unwrap();
        assert_eq!(
            refuse_legacy(root, "acme").unwrap_err().code,
            "runtime_active"
        );
        assert!(saved(root, "acme").unwrap().is_none());
        session.launcher.birth_seconds += 1;
        storage::atomic(&path, &storage::encode(&session).unwrap()).unwrap();
        refuse_legacy(root, "acme").unwrap();
        session.program = native::identity(std::process::id()).unwrap();
        storage::atomic(&path, &storage::encode(&session).unwrap()).unwrap();
        assert!(orphaned(root, "acme").unwrap());
        assert_eq!(
            super::super::exclusive(root, "acme").unwrap_err().code,
            "runtime_active"
        );
        session.program = None;
        storage::atomic(&path, &storage::encode(&session).unwrap()).unwrap();
        let close = Close {
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
        };
        storage::atomic(
            &directory(root, "acme").join("close.json"),
            &storage::encode(&close).unwrap(),
        )
        .unwrap();
        assert!(pending(root, "acme").unwrap().is_none());
        assert_eq!(
            observation(root, "acme").unwrap().unwrap()["retry_required"],
            true
        );
    }
}
