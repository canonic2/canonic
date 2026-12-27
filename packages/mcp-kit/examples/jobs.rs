//! Run an admitted task independently of the request that returned its ID.
use canonic_mcp_kit::{
    Catalog, Content, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool,
    ToolResult,
    jobs::{RECORD_BYTES, Store},
    modern, rpc,
    task::{self, State, TaskOptions, TaskResult},
};
use serde_json::json;
use std::{io, sync::Arc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let policy = TaskOptions {
        max_records: 8,
        max_bytes: 8 * RECORD_BYTES,
        max_running: 2,
        max_input_rounds: 1,
        execution_timeout: Some(Duration::from_secs(30)),
    };
    let catalog = Arc::new(Catalog::new(vec![Tool::new(
        "report",
        "Prepare an Acme report.",
        json!({"type":"object"}),
    )])?);
    let store = Store::memory(policy.clone(), catalog.clone())?;
    let mut session = Session::try_new(
        catalog,
        SessionOptions {
            tasks: Some(policy),
            modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
            ..SessionOptions::default()
        },
    )?;

    // This local example serves one trusted owner. Shared servers derive
    // that key from their own authenticated identity on every operation.
    let owner = "acme-local";
    let request = rpc::request(
        json!(1),
        "tools/call",
        json!({
            "name":"report","_meta":{modern::VERSION_KEY:modern::PROTOCOL_VERSION,
            modern::CAPABILITIES_KEY:{"extensions":{task::EXTENSION:{}}}}
        }),
    );
    let Inbound::Tool { id, .. } = session.receive_value(request) else {
        return Err("expected report".into());
    };
    let context = session
        .request_context(&id)
        .ok_or("missing request context")?;
    let error = |e: canonic_mcp_kit::RpcError| io::Error::other(e.message);
    let job = store.create(owner, &context, 60_000).map_err(error)?;
    let snapshot = job.initial().clone();
    let worker = job.spawn(|job| {
        if job.stop_requested() {
            return State::Cancelled;
        }
        State::Completed(ToolResult::success(vec![Content::text("Report prepared.")]))
    })?;
    let reply =
        context.encode_task(
            &id,
            &TaskResult::Created(snapshot.clone()),
            4096,
            &|| Ok(()),
        )?;
    if session.finish(&id) {
        println!("{}", String::from_utf8(reply)?);
    }

    // At shutdown, join independently of the RPC that created the job.
    worker
        .join()
        .map_err(|_| "report worker panicked")?
        .map_err(error)?;
    let result = store.get(owner, snapshot.metadata().id()).map_err(error)?;
    println!("{}", result.status());
    Ok(())
}
