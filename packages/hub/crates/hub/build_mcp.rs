//! Bind resident policy and connection-owned bundles to the actual build inputs.
pub(crate) fn fingerprint() -> Result<(), Box<dyn std::error::Error>> {
    let fingerprint = canonic_mcp_kit::build::resident_fingerprint(&[
        "src/interface",
        "src/interface.rs",
        "src/lib.rs",
        "src/integrations",
        "src/integrations.rs",
        // The skill compiler was part of integrations before extraction.
        "../hub-skills/src",
        "../hub-skills/Cargo.toml",
        // Shared identities, errors, hashes and trace recording are resident inputs.
        "../hub-foundation/src",
        "../hub-foundation/Cargo.toml",
        // Execution contracts and native effects used by agent terminals.
        "../hub-execution/src",
        "../hub-execution/Cargo.toml",
        "src/features/agents.rs",
        "src/features/agents",
        // The active worker serves documentation; its content can change
        // without changing the resident contract.
        "../../skills",
        "../../../mcp-kit/src",
        "../../../supervisor-kit/src",
        "../../../connection-kit/crates/connection-kit-oauth/src",
        "../../../connection-kit/crates/connection-kit-oauth/Cargo.toml",
        "../../../connection-kit/crates/connection-kit-store/src",
        "../../../connection-kit/crates/connection-kit-store/Cargo.toml",
        "../../../connection-kit/Cargo.toml",
        "src/workspaces/model.rs",
        "src/workspaces/client.rs",
        "src/workspaces/client/agent_terminal.rs",
        "src/workspaces/client/agent_terminal",
        "src/workspaces/client/relay.rs",
        // State codecs run in the replaceable command implementation and
        // manager. Their on-disk version is independent of the MCP wire.
        "src/workspaces/manager/transport/upgrade.rs",
        "src/workspaces/manager/transport.rs",
        "build_mcp.rs",
    ])?;
    println!("cargo:rustc-env=HUB_MCP_RESIDENT={fingerprint}");
    Ok(())
}
