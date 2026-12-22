//! Bind the trace reader to Hub's client identity.
use canonic_agent_kit::control::snapshot;
pub(super) use canonic_agent_kit::control::snapshot::Snapshot;
pub(super) fn observe(session: &str, history: bool) -> crate::workspaces::Result<Snapshot> {
    snapshot::observe(
        session,
        history,
        "canonic-hub-trace",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(crate::features::agents::protocol::host_error)
}
