//! Attempt/root-bound debug fixtures; release builds perform no fault-file I/O.
use super::super::{home::Home, private_state};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{
    path::Path,
    time::{Duration, Instant},
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fault {
    id: String,
    stage: String,
    action: String,
}
fn fault(home: &Home, path: &Path) -> Result<Option<Fault>> {
    match private_state::read(home, path) {
        Ok(fault) => Ok(Some(fault)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
pub(in crate::integrations::mcp_auth) fn point(
    home: &Home,
    id: &str,
    stage: &str,
    until: Instant,
) -> Result<()> {
    if !cfg!(debug_assertions)
        || super::super::home::Overrides::from_environment()
            .user_dir
            .is_none()
    {
        return Ok(());
    }
    let path = home.run().join("auth-fault.json");
    let Some(fault) = fault(home, &path)? else {
        return Ok(());
    };
    if fault.id != id || fault.stage != stage {
        return Ok(());
    }
    ensure!(
        matches!(fault.action.as_str(), "pause" | "fail"),
        "Invalid auth fixture action"
    );
    private_state::write(
        home,
        &home.run().join("auth-checkpoint.json"),
        &serde_json::json!({"id":id,"stage":stage,"pid":std::process::id()}),
    )?;
    if fault.action == "fail" {
        std::fs::remove_file(&path)?;
        anyhow::bail!("Injected auth checkpoint failure");
    }
    while let Some(current) = self::fault(home, &path)? {
        ensure!(
            Instant::now() < until,
            "Auth fixture reached the original phase deadline"
        );
        if current.id != id || current.stage != stage {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
