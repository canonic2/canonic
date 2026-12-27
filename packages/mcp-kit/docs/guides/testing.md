# Test a server in memory

Use `testing::Host` to send JSON-RPC messages through your stdio handler
inside a Rust test. The host starts the same driver, worker lanes and session
you use in production. It uses private pipes and leaves stdin and stdout alone.

## Send a request

Given the `Acme` handler and `catalog` from the [quick start](../getting-started.md),
enable modern requests and ask the server to list its tools.

```rust,ignore
use canonic_mcp_kit::{ModernOptions, ServerInfo, modern, stdio::Options, testing::Host};
use serde_json::json;
use std::{sync::Arc, time::Duration};

let wait = Duration::from_secs(10);
let mut options = Options::default();
options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
let host = Host::start(Arc::new(Acme), Arc::new(catalog), options)?;
host.request(json!(1), "tools/list", json!({
    "_meta": {
        modern::VERSION_KEY: modern::PROTOCOL_VERSION,
        modern::CAPABILITIES_KEY: {}
    }
}))?;
let reply = host.recv(wait)?;
assert_eq!(reply["id"], 1);
assert_eq!(reply["result"]["tools"][0]["name"], "acme_status");
assert!(host.finish(wait)?.is_empty());
```

For a legacy client, send `initialize`, check the result, then use
`host.send` to send the `notifications/initialized` message. The host
never sends a handshake on its own.

## Check the conversation

- `recv` returns the next message in wire order. Check its method or ID.
  Protocol errors arrive as ordinary replies. A wait timeout leaves the
  connection open.
- To test cancellation, supply a progress token, wait for the matching
  notification, then call `host.cancel(id)` while the handler is active.
  Wait for the handler to observe cancellation before checking the next reply.
- For an `input_required` result, inspect the requested input and send a
  fresh request ID with the original arguments, returned state and any
  answers. The test decides when to retry.
- `close` ends the input while keeping the output readable. `finish` closes
  input, waits for the driver and returns unread replies or the terminal
  driver error. If the wait expires, the host drops its pipes. A handler
  that ignores cancellation can keep running.

Each direction queues up to 32 frames. The configured input and output
limits apply to each frame. Drain replies as the test progresses. A full
input queue refuses the new message with `HostError::Full`. A full output
queue ends serving with a write error, reported by `finish`. No test thread
waits for another thread to make space in a pipe.

See [stdio](stdio.md) for cancellation and disconnect rules and
[the HTTP exchange](http.md#use-your-own-http-server) for testing HTTP
requests without a listener.
