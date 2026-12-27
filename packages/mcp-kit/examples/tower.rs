//! Mount a service and drive it in-process. The host supplies Tokio and HTTP.
use canonic_mcp_kit::{
    Catalog, Content, ModernOptions, ServerInfo, Tool, ToolResult,
    http::{
        EndpointPolicy, HttpOptions,
        tower::{AsyncHandler, McpService},
    },
    modern, rpc,
    stdio::{Options, Outcome},
};
use http::Request;
use http_body::Body as _;
use serde_json::json;
use std::{error::Error, future::poll_fn, pin::Pin, sync::Arc};
use tokio::runtime::{Builder, Handle};
use tower_service::Service;

async fn serve() -> Result<(), Box<dyn Error>> {
    let catalog = Catalog::new(vec![Tool::new(
        "status",
        "Check Acme availability.",
        json!({"type":"object"}),
    )])?;
    let identity = ServerInfo::new("acme", "1");
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(identity.clone()));
    let handler = AsyncHandler::new(Handle::current(), identity, async |_, context| {
        let _ = context.progress(1.0, Some(1.0), Some("Checking Acme"));
        tokio::task::yield_now().await;
        Outcome::Tool(ToolResult::success(vec![Content::text("Acme is ready.")]))
    });
    let policy = EndpointPolicy {
        allowed_hosts: vec!["acme.example".into()],
        ..EndpointPolicy::default()
    };
    let (mut service, server) = McpService::start(
        Arc::new(handler),
        Arc::new(catalog),
        HttpOptions::default(),
        options,
        policy,
    )?;

    let call =
        |host: &str| {
            Request::post("/mcp")
        .header("Host",host)
        .header("Content-Type","application/json")
        .header("Accept","application/json, text/event-stream")
        .header("MCP-Protocol-Version",modern::PROTOCOL_VERSION)
        .header("Mcp-Method","tools/call")
        .header("Mcp-Name","status")
        .body(rpc::request(json!(1),"tools/call",json!({"name":"status","_meta":{
            modern::VERSION_KEY:modern::PROTOCOL_VERSION, modern::CAPABILITIES_KEY:{},
            "progressToken":"acme-check"
        }})).to_string())
        };
    let denied = service.call(call("other.example")?).await?;
    println!("Other host received {}", denied.status());
    let response = service.call(call("acme.example")?).await?;
    println!("Acme received {}", response.status());
    let mut body = response.into_body();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        if let Ok(bytes) = frame?.into_data() {
            print!("{}", std::str::from_utf8(&bytes)?);
        }
    }
    server.shutdown().await?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(serve())
}
