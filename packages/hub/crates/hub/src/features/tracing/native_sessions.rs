//! Native session receipts are metadata correlation, never agent authority.

use super::{Span, derived_id, storage::Store};
use crate::{
    execution::process::{model::Native, native},
    workspaces::Result,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) owner: String,
    pub(super) project: String,
    pub(super) process: Native,
}

fn process_key(process: &Native) -> String {
    derived_id(&format!(
        "native-process\0{}\0{}\0{}",
        process.pid, process.birth_seconds, process.birth_micros
    ))
}

/// Match the actual executable image and process birth to the installed host.
/// Program display names and command-line text do not establish this binding.
pub(super) fn claude_process() -> Option<Native> {
    let expected = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .find_map(|directory| directory.join("claude").canonicalize().ok())
    })?;
    let own = native::identity(std::process::id()).ok()??;
    native::ancestry(&own)
        .processes
        .into_iter()
        .find(|process| {
            let path = i32::try_from(process.pid)
                .ok()
                .and_then(|pid| libproc::proc_pid::pidpath(pid).ok());
            path.is_some_and(|path| Path::new(&path) == expected)
                && native::matches(process).unwrap_or(false)
        })
}

pub(super) fn bind(store: &Store, owner: &Span, process: Native) -> Result<()> {
    let binding = Binding {
        owner: owner.id.clone(),
        project: owner.project_id.clone(),
        process,
    };
    store.write_index("native-process", &process_key(&binding.process), &binding)?;
    store.write_index("native-span", &owner.id, &binding)
}

pub(super) fn active(store: &Store, owner: &str) -> Result<bool> {
    let binding: Option<Binding> = store.index("native-span", owner)?;
    let Some(binding) = binding else {
        return Ok(false);
    };
    let current: Option<Binding> = store.index("native-process", &process_key(&binding.process))?;
    Ok(binding.owner == owner
        && current.is_some_and(|current| current.owner == owner)
        && native::running(&binding.process).unwrap_or(false))
}

pub(super) fn parent(root: &Path, process: Option<&Native>) -> Result<Option<String>> {
    let Some(process) = process else {
        return Ok(None);
    };
    let Some(store) = Store::open(root, false)? else {
        return Ok(None);
    };
    for ancestor in native::ancestry(process).processes {
        let binding: Option<Binding> = store.index("native-process", &process_key(&ancestor))?;
        if let Some(binding) = binding
            && binding.process == ancestor
            && let Some(owner) = store.read(&binding.owner)?
            && owner.project_id == binding.project
            && owner.outcome == super::Outcome::Incomplete
        {
            return Ok(Some(owner.id));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_birth_binds_only_its_current_native_session() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let process = native::identity(std::process::id()).unwrap().unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "claude",
            super::super::Source::Native,
        );
        {
            let store = Store::open(&root, true).unwrap().unwrap();
            store.write(&owner).unwrap();
            bind(&store, &owner, process.clone()).unwrap();
            assert!(active(&store, &owner.id).unwrap());
        }
        assert_eq!(
            parent(&root, Some(&process)).unwrap(),
            Some(owner.id.clone())
        );
        let wrong_birth = Native {
            birth_micros: process.birth_micros + 1,
            ..process.clone()
        };
        assert_eq!(parent(&root, Some(&wrong_birth)).unwrap(), None);
        let next = Span {
            id: "d".repeat(32),
            trace_id: "d".repeat(32),
            ..owner.clone()
        };
        {
            let store = Store::open(&root, false).unwrap().unwrap();
            store.write(&next).unwrap();
            bind(&store, &next, process.clone()).unwrap();
            assert!(!active(&store, &owner.id).unwrap());
        }
        assert_eq!(parent(&root, Some(&process)).unwrap(), Some(next.id));
    }
}
