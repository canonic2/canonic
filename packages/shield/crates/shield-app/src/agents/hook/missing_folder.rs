//! Requests from a session whose working folder was deleted.
use super::Request;
use serde_json::Value;
use std::{io::ErrorKind, path::Path};

/// Decide a request that doesn't depend on its deleted working folder from the
/// project root. Any other request keeps the folder and is refused.
pub(super) fn settle(root: &str, request: &mut Request<'_>) {
    if !request.event.post()
        && is_gone(&request.cwd)
        && request
            .operation
            .as_ref()
            .is_some_and(|operation| independent(operation, &request.cwd))
    {
        request.cwd = root.to_owned().into();
    }
}

/// Whether the reported working folder no longer exists.
pub(in crate::agents) fn is_gone(cwd: &str) -> bool {
    let cwd = Path::new(cwd);
    cwd.is_absolute()
        && std::fs::metadata(cwd).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// The nearest folder left of a deleted working folder, when the project
/// holds it. A host that loaded files from every folder down to its working
/// folder still runs with the ones in the folders that remain.
pub(in crate::agents) fn surviving(root: &Path, cwd: &str) -> Option<String> {
    if !is_gone(cwd) {
        return None;
    }
    let folder = Path::new(cwd).ancestors().find(|folder| folder.is_dir())?;
    let root = root.canonicalize().ok()?;
    let held = folder.canonicalize().ok()?.starts_with(root);
    held.then(|| folder.to_str().map(str::to_owned)).flatten()
}

/// Adapters report file paths as absolute, and web and MCP calls use no working
/// folder. A search without a path reports the working folder itself. A command
/// has to enter an existing folder before it does anything.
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
    use super::independent;
    use serde_json::json;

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
}
