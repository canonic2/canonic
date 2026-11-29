//! Debug-only, explicitly enabled barriers inside a fixture-owned user root.
use super::{Context, POLL, PathBuf};

fn folder() -> Option<PathBuf> {
    if std::env::var_os("HUB_TEST_MCP_FAULTS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    Some(PathBuf::from(std::env::var_os("HUB_TEST_USER_DIR")?).join("mcp-faults"))
}

pub(super) fn mark(action: &str, id: &str) {
    let Some(folder) = folder() else {
        return;
    };
    let _ = super::process::endpoint::prepare_directory(&folder).and_then(|_| {
        std::fs::write(folder.join(format!("{action}-{id}")), b"observed").map_err(Into::into)
    });
}

pub(super) fn take(action: &str, id: &str) -> bool {
    let Some(folder) = folder() else {
        return false;
    };
    let path = folder.join(format!("{action}-{id}"));
    let selected = crate::integrations::mcp_project::read_bounded(
        &folder,
        std::path::Path::new(&format!("{action}-{id}")),
        32,
    )
    .ok()
    .flatten();
    if selected.as_deref() != Some(b"once") || std::fs::remove_file(path).is_err() {
        return false;
    }
    mark("used", &format!("{action}-{id}"));
    true
}

pub(super) fn held(action: &str, id: &str) -> bool {
    let key = format!("{action}-{id}");
    if folder().is_some_and(|folder| folder.join(format!("hold-{key}")).is_file()) {
        mark("held", &key);
        true
    } else {
        false
    }
}

pub(super) fn hold(name: &str, context: &Context) {
    if take("stderr", name) {
        use std::io::Write;
        mark("blocked", name);
        let _ = std::io::stderr().write_all(&vec![b'x'; 2 * 1024 * 1024]);
    }
    if !take("hold", name) {
        return;
    }
    mark("held", name);
    context.progress(1.0, None, Some("Waiting at fixture barrier"));
    while context.check().is_ok()
        && folder().is_some_and(|folder| !folder.join(format!("release-{name}")).exists())
    {
        std::thread::sleep(POLL);
    }
    mark("settled", name);
}
