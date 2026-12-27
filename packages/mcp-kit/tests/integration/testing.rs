//! The test connection uses the public driver, including its wire lifecycle.

use crate::fixture::{Events, Latch, Script, WAIT, catalog, text};
use canonic_mcp_kit::{
    json::EncodeError,
    rpc,
    stdio::{Options, ServeError},
    testing::{Host, HostError},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[test]
fn cancel_after_progress_then_drain_on_disconnect() -> Result<(), HostError> {
    let events = Events::new();
    let worker = events.clone();
    let block = Latch::default();
    let script = Script::new(move |_, context| {
        assert!(context.progress(1.0, Some(2.0), None));
        assert!(!block.wait(context));
        worker.record("cancelled");
        text("late")
    });
    let mut host = Host::start(Arc::new(script), catalog(), Options::default())?;
    assert!(matches!(host.recv(Duration::ZERO), Err(HostError::Timeout)));
    host.request(
        json!(1),
        "initialize",
        json!({
            "protocolVersion":"2025-11-25", "capabilities":{},
            "clientInfo":{"name":"acme-host","version":"1"}
        }),
    )?;
    assert_eq!(host.recv(WAIT)?["result"]["serverInfo"]["name"], "acme");
    host.send(&rpc::notification("notifications/initialized", json!({})))?;
    host.request(
        json!("job"),
        "tools/call",
        json!({"name":"acme_change","arguments":{},"_meta":{"progressToken":"work"}}),
    )?;
    let progress = host.recv(WAIT)?;
    assert_eq!(progress["method"], "notifications/progress");
    assert_eq!(progress["params"]["progressToken"], "work");
    host.cancel(json!("job"))?;
    assert_eq!(events.next(), "cancelled");
    host.request(json!(2), "ping", json!({}))?;
    host.close();
    assert!(matches!(host.cancel(json!(2)), Err(HostError::Closed)));
    assert_eq!(
        host.finish(WAIT)?,
        vec![json!({"jsonrpc":"2.0","id":2,"result":{}})]
    );
    Ok(())
}

#[test]
fn oversized_message_never_enters_the_connection() -> Result<(), HostError> {
    let mut options = Options::default();
    options.session.max_message_bytes = 128;
    let script = Script::new(|_, _| panic!("no call expected"));
    let host = Host::start(Arc::new(script), catalog(), options)?;
    assert!(matches!(
        host.send(&json!("x".repeat(128))),
        Err(HostError::Encode(EncodeError::TooLarge { limit: 128 }))
    ));
    host.request(json!(3), "ping", json!({}))?;
    assert_eq!(host.recv(WAIT)?["id"], 3);
    assert_eq!(host.finish(WAIT)?, Vec::<serde_json::Value>::new());
    Ok(())
}

#[test]
fn shutdown_preserves_the_original_driver_error() -> Result<(), HostError> {
    let mut options = Options::default();
    options.lanes.clear();
    let script = Script::new(|_, _| panic!("no call expected"));
    let host = Host::start(Arc::new(script), catalog(), options)?;
    assert!(matches!(
        host.finish(WAIT),
        Err(HostError::Server(ServeError::Options(_)))
    ));
    Ok(())
}
