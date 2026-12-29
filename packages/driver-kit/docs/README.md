# Connect a driver

For application launch, attachment and background controls on a desktop,
see [Desktop sessions](desktop.md).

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
- `ready` returns a `Page` with the connection, resource ID and generation.
  Return `None` while startup is pending.
- `submit` receives a typed `Request<Self::Platform>` and returns a receipt.
  `poll` returns `None` while the operation runs and a `Reply` on success.
  Supply a refusal with dispatch evidence when an operation fails. The host
  verifies resource ownership on every call, including nested requests.
- `dialogs` lists pending dialogs for the exact page. `dialog_response`
  converts an answer into the runtime's callback type.
- `close_connection` terminates one owned browser. `close` releases the
  whole pool, including connections left by an interrupted startup.

Use `page()` to get the selected reference. `navigate`, `wait_page` and
`expect` handle navigation and conditions. `act` waits for a unique visible
match before input. `press` obtains a fresh input observation. `value`
refuses truncated text. To follow an unnamed page, call `popup` and then
`attach` with a free name. Inspect a pending `dialog` before calling `answer`.
Register each host-approved upload with `register` before `upload`. A
`download` takes a baseline, clicks once and returns the new artifact.
The host decides where it can be saved.

Use `request` for the full browser API. Choose `browser::Portable` for
pass-through extension values, or implement `browser::Platform` for native
types, context defaults, key bindings and URL matching. Unsupported operations
must return `CAPABILITY_UNAVAILABLE` before dispatch. Implement
`browser::Management` for discovery, cancellation, history and input control.
`close_page` releases the last page's connection. Check `close().await`
before deleting the profile directory.

## Open mobile apps

Implement `device::Backend` and create `Devices::new(manager)` for each run.
The host chooses how to connect, prepare a device and start an app.
`connect` returns a canonical target ID and whether the connection is
borrowed. Use stable identifiers across runs and arbitrate between processes.
Pass `None` for the installation path to launch an existing app. Authorize
explicit installation only on a suitable test target. It may erase app data.

Return a `device::Screen` from `observe`, including the tree, display,
coverage and traversal truncation. Missing matches on partial trees cannot
prove absence. A truncated traversal cannot prove a unique target. Use
`expect`, `tap`, `read`, `swipe` and `scroll_to` on the selected app.
The backend supplies a replacement mode and validates each `Action`
before `perform`. `fill` checks replacement support before tapping.
For `FreshQuery`, resolve the query again after focus changes and check
the field's identity, focus and editability before replacement.

Implement `capability::Capabilities` to handle typed `capability::Request`
operations, including recording, preview, network, playback, volume,
diagnostics and input control. The host chooses its diagnostic options,
output type and evidence storage. The driver validates portable options
before handing an operation to the selected device. Check availability
before applying changes and report `CAPABILITY_UNAVAILABLE` for unsupported
features.

`close_app` transfers connection ownership to another remaining app on
the device. `close().await` attempts every owned disconnect, preserves
borrowed connections and reports the first failure.

## Lost responses

Use `Refusal::uncertain` to decide whether you can safely repeat input.
A stale document only permits another attempt when `replaced()` confirms
no dispatch. Do not replay uncertain input. Capture new evidence and let
the host decide what the next action should be.

Explicit asynchronous cleanup is the normal path. Dropping a live driver
can only schedule best-effort cleanup on a current Tokio runtime. The host
owns recovery after runtime shutdown and must enforce its overall deadline.
