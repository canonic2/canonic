//! Use only a new offline SDK process with an empty private profile.
//! Never attach to an existing process or read the diagnostic file.
use super::*;
use canonic_agent_kit::opencode::api::server::Diagnostic;
use std::{fs, os::unix::fs::PermissionsExt};

pub(super) async fn compare(mut node: Command, module: &Path, project: &Path) {
    // Record the runtime identity before importing the SDK. No server,
    // provider, existing database or user configuration is passed in.
    let identity = project.join("identity.mjs");
    fs::write(
        &identity,
        r#"import { writeFileSync } from "node:fs"
import { isMainThread } from "node:worker_threads"
if (isMainThread) writeFileSync("pid", String(process.pid), { flag: "wx", mode: 0o600 })
"#,
    )
    .expect("identity module");
    node.arg("--import").arg(identity);
    let mode = Mode::EmbeddedWithOptions {
        plugins: &[],
        options: &json!({"models":{"fetch":false},"database":{"path":project.join("test.db")}}),
        transport: None,
    };
    let mut host = Host::open(node, module, mode, 1, limits())
        .await
        .expect("empty host");
    let pid = fs::read_to_string(project.join("pid"))
        .expect("identity")
        .parse()
        .expect("process ID");
    let dest = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(project)
        .expect("private output");
    let query = json!({"directory":dest.path()});
    let ticket = host
        .start(
            Target::Operation("debug.heapDump"),
            Input::Json(&query),
            &Headers::new(),
        )
        .await
        .expect("local diagnostic");
    let state = host.poll(&ticket, 15_000).await.expect("diagnostic reply");
    observe(&ticket, &state);
    let Poll::Complete(Output::Json(body)) = state else {
        panic!("missing diagnostic receipt");
    };
    let receipt = Diagnostic::from_sdk(pid, &body).expect("same process");
    assert_eq!(receipt.memory.as_object().expect("metrics").len(), 5);
    assert!(receipt.memory["rss"].as_u64().is_some_and(|rss| rss > 0));
    let file = Path::new(body["path"].as_str().expect("diagnostic path"));
    assert!(file.parent() == Some(dest.path()));
    let meta = fs::symlink_metadata(file).expect("private file");
    assert!(meta.is_file() && meta.len() > 0);
    assert_eq!(meta.permissions().mode() & 0o077, 0);
    dest.close().expect("dispose private output");
    host.close().await.expect("dispose host");
}
