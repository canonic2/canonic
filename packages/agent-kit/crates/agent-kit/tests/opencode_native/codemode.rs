//! Run the installed Code Mode interpreter with local tools and a private store.
use super::*;

#[test]
#[ignore = "requires a disposable host with AGENT_KIT_LIVE_CODEMODE and pinned runtime"]
fn isolated_cells_restore_bindings_and_resume_one_pending_read() {
    let (status, output) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let (_temp, provider) =
                oauth::launch_with("AGENT_KIT_LIVE_CODEMODE", Network::ClientLoopback);
            provider
                .capture(Vec::new(), prompt::limits())
                .await
                .expect("finish private interpreter")
        });
    let last = std::str::from_utf8(&output)
        .unwrap_or_default()
        .lines()
        .last();
    if !status.success() || last != Some("complete") {
        let stage = match last {
            Some(
                s @ ("evaluation" | "unloading" | "restore" | "suspend" | "resume" | "handles"
                | "read-slice" | "transfer" | "download" | "disconnect" | "stream" | "partial"
                | "rollback" | "retry" | "revocation" | "legacy" | "checkpoint" | "reopen"),
            ) => s,
            _ => "child",
        };
        panic!("Code Mode failed at {stage}");
    }
}
