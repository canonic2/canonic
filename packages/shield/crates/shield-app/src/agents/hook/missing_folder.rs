//! Requests from a session whose working folder was deleted.
use super::Request;
use serde_json::Value;
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// Settle a pre-tool request that doesn't depend on its deleted working folder
/// onto an existing folder in the project, returning the host-reported folder
/// so history still records what the host reported and completions keep
/// joining. An MCP call uses the nearest remaining folder inside the project
/// (or the project root when none remains there) so hosts that layer MCP files
/// down to the working folder keep reading the folders that remain. Any other
/// independent request uses the project root; requests that depend on the
/// deleted folder keep it and are refused. Completions stay untouched.
pub(super) fn settle(root: &str, request: &mut Request<'_>) -> Option<String> {
    if request.event.post() {
        return None;
    }
    let operation = request.operation.as_ref()?;
    let root = Path::new(root);
    let folder = if operation["kind"] == "mcp" {
        mcp_folder(root, &request.cwd)
    } else {
        (is_gone(&request.cwd) && independent(operation, &request.cwd)).then(|| root.to_path_buf())
    };
    let settled = folder.and_then(|path| path.into_os_string().into_string().ok())?;
    Some(std::mem::replace(&mut request.cwd, settled.into()).into_owned())
}

/// Whether the reported working folder no longer exists.
pub(super) fn is_gone(cwd: &str) -> bool {
    let cwd = Path::new(cwd);
    cwd.is_absolute()
        && std::fs::metadata(cwd).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// When `cwd` was deleted, the folder an MCP observation reads from: the
/// nearest remaining folder inside `root`, or `root` itself.
pub(in crate::agents) fn mcp_folder(root: &Path, cwd: &str) -> Option<PathBuf> {
    is_gone(cwd).then(|| surviving(root, cwd).unwrap_or_else(|| root.to_path_buf()))
}

/// The nearest canonical UTF-8 folder left of a deleted working folder, when
/// the project holds it. A host that loaded files from every folder down to its
/// working folder still runs with the ones in the folders that remain.
fn surviving(root: &Path, cwd: &str) -> Option<PathBuf> {
    let folder = Path::new(cwd)
        .ancestors()
        .skip(1)
        .find(|folder| folder.is_dir())?;
    let root = root.canonicalize().ok()?;
    let canonical = folder.canonicalize().ok()?;
    (canonical.starts_with(root) && canonical.to_str().is_some()).then_some(canonical)
}

/// Adapters report file paths as absolute, and web and MCP calls don't run in
/// the working folder. A search without a path reports the working folder
/// itself. A command has to enter an existing folder before it does anything.
fn independent(operation: &Value, cwd: &str) -> bool {
    match operation["kind"].as_str() {
        Some("batch") => operation["operations"]
            .as_array()
            .is_some_and(|operations| operations.iter().all(|item| independent(item, cwd))),
        Some("shell") => {
            let dialect = serde_json::from_value(operation["dialect"].clone());
            operation["source"]
                .as_str()
                .zip(dialect.ok())
                .and_then(|(source, dialect)| crate::shell::leading_folder(source, dialect))
                .is_some_and(|folder| folder.is_dir())
        }
        Some("file" | "read-text") => {
            operation["path"]
                .as_str()
                .map(Path::new)
                .is_some_and(|path| {
                    path.is_absolute() && (operation["recursive"] != true || path != Path::new(cwd))
                })
        }
        Some("web" | "mcp") => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{independent, mcp_folder, settle};
    use crate::{
        agents::{Event, Request},
        enforcement::protocol::NativeApproval,
    };
    use serde_json::{Value, json};

    fn request(event: Event, cwd: String, operation: Option<Value>, input: &Value) -> Request<'_> {
        Request {
            event,
            event_name: "PreToolUse",
            tool: "acme",
            input,
            tool_id: Some("acme-call"),
            shield_tool: None,
            session: "acme-session",
            cwd: cwd.into(),
            operation,
            approval: NativeApproval::Prompt,
            context_complete: true,
            working_files: None,
            harmless: false,
            session_mode: crate::review::session_modes::Mode::Default,
        }
    }

    #[test]
    fn a_batch_is_independent_only_when_every_operation_is() {
        let root = assert_fs::TempDir::new().unwrap();
        let folder = root.path().to_str().unwrap();
        let gone = root.path().join("deleted");
        let gone = gone.to_str().unwrap();
        let write = json!({"kind":"file","action":"write","path":root.path().join("note.txt")});
        let search = json!({"kind":"file","action":"read","path":gone,"recursive":true});
        let shell = |source: String| json!({"kind":"shell","dialect":"bash","source":source});
        let enters = shell(format!("cd '{folder}' && acme read"));
        for (last, expected) in [
            (&enters, true),
            (&shell("acme read".into()), false),
            (&search, false),
            // Writing a file where the folder was doesn't run in it.
            (&json!({"kind":"file","action":"write","path":gone}), true),
        ] {
            let batch = json!({"kind":"batch","operations":[write, last]});
            assert_eq!(independent(&batch, gone), expected, "{batch}");
        }
    }

    #[test]
    fn settle_keeps_nearest_surviving_folder_for_mcp_and_skips_completions() {
        let project = assert_fs::TempDir::new().unwrap();
        let outside = assert_fs::TempDir::new().unwrap();
        let root = project.path().canonicalize().unwrap();
        let root_str = root.to_str().unwrap();
        let app = root.join("app");
        std::fs::create_dir(&app).unwrap();
        let app_str = app.to_str().unwrap();
        let deep_deleted = app.join("sub/deleted").to_str().unwrap().to_owned();
        let outside_deleted = outside.path().join("deleted").to_str().unwrap().to_owned();
        let input = json!({});
        let mcp = json!({"kind":"mcp","alias":"acme","tool":"status","arguments":{}});
        let web = json!({"kind":"web","action":"search","query":"acme","url":null});
        let dependent = json!({"kind":"shell","dialect":"bash","source":"acme read"});

        let cases = [
            (deep_deleted.clone(), &mcp, app_str, true),
            (outside_deleted, &mcp, root_str, true),
            (deep_deleted.clone(), &web, root_str, true),
            (
                deep_deleted.clone(),
                &dependent,
                deep_deleted.as_str(),
                false,
            ),
            (app_str.to_owned(), &mcp, app_str, false),
        ];

        for event in [Event::Before, Event::Permission] {
            for (cwd, operation, expected, changed) in &cases {
                let mut settled = request(event, cwd.clone(), Some((*operation).clone()), &input);
                let reported = settle(root_str, &mut settled);
                assert_eq!(settled.cwd.as_ref(), *expected, "{cwd} {operation}");
                assert_eq!(reported.as_deref(), changed.then_some(cwd.as_str()));
            }
        }
        for event in [Event::Completed, Event::Failed] {
            let mut post = request(event, deep_deleted.clone(), Some(mcp.clone()), &input);
            assert_eq!(settle(root_str, &mut post), None);
            assert_eq!(post.cwd.as_ref(), deep_deleted);
        }

        assert_eq!(mcp_folder(&root, root_str), None);
        assert_eq!(mcp_folder(&root, outside.path().to_str().unwrap()), None);
    }

    #[cfg(unix)]
    #[test]
    fn mcp_folder_canonicalizes_surviving_links_and_blocks_escapes() {
        let project = assert_fs::TempDir::new().unwrap();
        let outside = assert_fs::TempDir::new().unwrap();
        let root = project.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir(&app).unwrap();
        let link_in = root.join("app-link");
        std::os::unix::fs::symlink(&app, &link_in).unwrap();
        let link_out = root.join("outside-link");
        std::os::unix::fs::symlink(outside.path(), &link_out).unwrap();
        let linked_deleted = link_in.join("deleted").to_str().unwrap().to_owned();
        let escaped_deleted = link_out.join("deleted").to_str().unwrap().to_owned();

        assert_eq!(mcp_folder(&root, &linked_deleted), Some(app));
        assert_eq!(mcp_folder(&root, &escaped_deleted), Some(root));
    }
}
