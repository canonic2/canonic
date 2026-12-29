# Quick start

Build a program with a background manager and a client that starts it, sends an
echo request and prints the reply.

## Before you begin

You need Rust 1.102 or newer on macOS, Linux or Windows 10 version 1803 or
later, and a Rust application named `acme`. Until Rust 1.102 reaches the stable
channel, build with a nightly toolchain such as `nightly-2026-11-09`.

## 1. Add the library

```sh
cargo add canonic-supervisor-kit serde_json
```

## 2. Write the manager and client

The program uses an explicit root passed to both modes. Its internal
`manager-internal` mode serves requests; its ordinary mode explicitly chooses to
start an absent manager. Production CLI parsing should hide the internal mode.
Save it as `src/main.rs`:

```rust,no_run
use canonic_supervisor_kit::{Result, client, core::{Admission, IdleGrace},
    endpoint::{Lease, Root}, launch::Spawn, protocol::{Identity, Request},
    server::{self, Context, Handler}};
use serde_json::{Value, json};
use std::{fs::OpenOptions, path::Path, sync::Arc, time::Duration};

struct Acme;
impl Handler for Acme {
    fn call(&self, request: &Request, _context: &Context<'_>)
        -> std::result::Result<Value, canonic_supervisor_kit::protocol::ProductError> {
        Ok(json!({"echo": request.payload}))
    }
}

fn main() -> Result<()> {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let path = std::env::args_os().nth(2).expect("pass a private root");
    let root = Root::explicit(Path::new(&path))?;
    if mode == "manager-internal" {
        let lease = Lease::acquire(&root, Duration::from_secs(15))?;
        let identity = Identity::new("1.0.0".into(), 1, vec!["echo_v1".into()])?;
        return server::serve(lease, identity, Admission::new(), Arc::new(Acme),
            &IdleGrace(Duration::from_secs(30)), server::Options::default());
    }
    root.prepare()?;
    let launch = Spawn {
        args: vec!["manager-internal".into(), root.path().into()],
        environment: vec![],
        directory: root.path().into(),
        log: OpenOptions::new().create(true).append(true)
            .open(root.path().join("acme.log"))?,
    };
    let options = client::Options::default();
    let identity = client::connect_versioned(&root, &launch, "1.0.0", &options)?;
    identity.require(1, &["echo_v1".into()])?;
    let reply = client::call(&root, &Request { protocol: 1,
        request_id: "acme-unique-request-1".into(), requires: vec!["echo_v1".into()],
        payload: json!("hello") }, &options)?;
    println!("{}", reply.data);
    Ok(())
}
```

## 3. Run the client

Build the application, then run `acme client /short/private/root` from the built
application's directory. The reply contains `{"echo":"hello"}`. The manager exits
after its 30-second empty grace.

## Adapt it to your application

Each real mutation needs a unique request ID and product-owned deduplication
against that ID and its content.

The versioned connection compares the client's release with the running
manager's `Identity::build`. A newer client replaces an empty older manager;
a busy older manager keeps its work and retires when it becomes empty. Use a
complete semantic version for both, typically `env!("CARGO_PKG_VERSION")`.
See [version handoff](reference.md#version-handoff) for ordering and inspection.

For a default per-user root, use
`Root::for_user(Path::new(".acme/run"), Home::Account)`. This ignores `HOME`.
`Home::Environment` is an explicit alternative. Inspection uses
`client::connect(&root, None, &options)` and does not prepare a root or start
anything. Treat `Error::Absent` as stopped for non-launching stop/drain commands.

For a resource that outlives a reply, acquire `context.permit.hold()?` before
publishing it and keep the returned `Hold` with that resource. Release it only
after cleanup finishes. `Admission::hold()` supports initial resources loaded
before readiness. During drain, already admitted mutations can transfer their
responsibility; new work cannot acquire a hold.

## Next steps

- [API reference](reference.md) to add controls and choose a launch path.
- [Build a live manager handover](live-handover.md) to keep resources running
  through an update.
- [Replace workers behind a stable frontend](worker-replacement.md) to keep a
  host connection open through an update.
