# Connect a driver

A host supplies a trusted transport. Driver Kit keeps the current page or
app, scopes requests to that session and translates [structured selectors
and operations](actions.md). Use a Tokio runtime. The host must authorize
each target, executable, app identifier, installation and artifact path.
Make timeouts and cancellation part of the transport contract.

## Open browser pages

Implement `browser::Backend`. Its `Engine` type identifies a browser the host
can start. The backend owns the actual processes, profile storage and native
protocol. It receives a distinct pool ID for each `Browsers` and a UUID
for each new connection.

```rust
use canonic_driver_kit::browser::{Backend, Browsers};
use std::{path::Path, time::Duration};

async fn open<B: Backend>(
    runtime: B,
    engine: B::Engine,
    directory: &Path,
) -> Result<Browsers<B>, String> {
    let mut pages = Browsers::new(runtime);
    pages.open("home", engine, directory, Duration::from_secs(20)).await?;
    Ok(pages)
}
```

- `connect` starts a fresh browser with a private profile under the supplied
  directory. `active` reports whether the pool has any live connections.
- `call` handles `browser_status` and `browser_send`. During startup,
  `browser.phase` must reach `ready` and `browser.selectedPage` must contain
  the first page reference. A send returns `operation.id`. Status requests
  use `operationId` and `waitMs` to obtain `operation.settled`,
  `operation.outcome` and `operation.result`. Include a stable error code
  and dispatch evidence when input might have reached the page.
- `close_connection` terminates one owned browser. `close` releases the
  whole pool, including connections left by an interrupted startup.

Use `page()` to get the selected reference. `send` adds the page to a request.
`act` waits for a unique visible match before sending input. `press` checks
the current input observation. `read`, `text`, `url` and `screenshot` capture
evidence. `attach` gives a popup its own name on an existing connection.
`close_page` releases the connection when its last named page closes.
Call `close().await` and check its result before deleting the profile directory.

## Open mobile apps

Implement `device::Backend::call` for the manager's JSON requests. Create
`Devices::new(manager)` for one run. `open` acquires an in-process lock and
sends `connect` with `targetId`. Use stable, canonical target identifiers
across runs. The manager must arbitrate between processes and report a
resolved `targetId` and whether the connection was `reused`.

Pass `None` for the installation path to launch an existing app. An explicit
installation requests uninstall and replacement, which can erase app data.
Only grant this on an appropriate test target. The manager also handles
`act`, `ui_snapshot`, `observe` and `disconnect`. Successful actions return
a batch with `status: completed`. Snapshot and screenshot results name
host-verified local artifacts.

`look` reads a screen. `device::find` resolves a mobile selector against its
accessibility tree. `poll` repeats observation until its predicate succeeds
or the deadline passes. Inspect the returned boolean and match count before
acting. `close_app` transfers connection ownership to another remaining app
on the device. `close().await` disconnects connections the run owns.
Connections borrowed from the host stay available. Missing ownership
information stops startup. Check close results. When more than one device
needs releasing, the driver attempts all of them and reports the first
failure.

## Lost responses

Use `Refusal::uncertain` to decide whether you can safely repeat input.
A stale document only permits another attempt when `replaced()` confirms
no dispatch. Do not replay uncertain input. Capture new evidence and let
the host decide what the next action should be.

Explicit asynchronous cleanup is the normal path. Dropping a live driver
can only schedule best-effort cleanup on a current Tokio runtime. The host
owns recovery after runtime shutdown and must enforce its overall deadline.
