# Actions and selectors

[Desktop sessions](desktop.md) accept the same structured selector through
`Selector::element()` and use a dedicated `desktop::Action` for input.
The operation table below covers browser and mobile workflows.

Use `Surface::supports` to check an operation name before evaluating its
arguments. Pass the resolved JSON object to `Surface::decode`. Dispatch the
returned `Command` with the authorized session. Decoding has no side effects.

## Select an element

```json
{
  "element": {
    "role": "button",
    "name": "Ship",
    "within": [{"role": "row", "name": "Order 42"}],
    "nth": 1
  }
}
```

`role` takes a supported accessibility role or `text`, `field` or `testid`.
Use `name` for a literal label. The latter three selector kinds require a
name. A slash in a name stays literal. Supply enclosing entries nearest first.
For a browser frame, add `frame` with a frame name or title. `nth` starts at
one. Without it, wait for a single match before acting.

`Selector::element()` validates the selector. `Element::locator()` builds a
browser locator. `Element::mobile()` builds native queries and rejects
browser-only selectors. A host that supports patterns directly must validate
them before it calls `Name::pattern`.

## Operation arguments

Every operation takes an object. Use `{}` when no parameters are needed.
Unknown fields fail. Names, engines, keys and artifact paths receive their
final platform checks in the host.

| Surface | Operation | Fields |
| --- | --- | --- |
| Browser | `open` | `url`, optional `engine` and `name` |
| Device | `open` | `target`, `app`, optional `install` and `name` |
| Both | `on`, `close` | `name` for selection, no arguments to close |
| Both | `goto` | `url` for navigation or a device link |
| Browser | `click` | `element` |
| Device | `tap` | `element` |
| Both | `fill` | `element` and `value` |
| Both | `press` | `keys` as an array of strings |
| Both | `expect` | `element` and optional `state`, default `visible` |
| Both | `read` | `element` |
| Both | `screenshot` | `name` |
| Browser | `url`, `reload` | No arguments |
| Browser | `expect_url` | `url` |
| Browser | `popup` | `name` |
| Browser | `dialog` | Boolean `accept`, optional `contains` and `prompt` |
| Browser | `upload` | `element` and `paths` |
| Browser | `download` | `element` and `path` |
| Device | `relaunch` | No arguments |
| Device | `swipe`, `scroll_to` | `direction` and, for scrolling, `element` |

State is one of `visible`, `gone`, `enabled`, `disabled`, `on`, `off`
or an object such as `{"value":"Ada"}`. Directions are `up`, `down`, `left`
and `right`. Device `open` decodes as `Command::Launch` and `tap` decodes
as `Command::Click`. Keep the chosen surface with the command so one
session can never receive another surface's operation.

A download needs a successful listing before the click. If several new
files appear, the step returns `AMBIGUOUS_DOWNLOAD`. Choose a control that
starts one download. A failure after the click leaves delivery uncertain.

## Native requests

The command table covers workflow operations. A host can also submit
`browser::Request` for HTTP and network interception, frames, storage,
evaluation, capture, debugging, tracing and profiling. Native keyboard,
pointer and touch batches use `browser::input::Action`. Page conditions and
capture settings live in `browser::page`.

For example, a host can request recording on the selected app's device.

```rust
use canonic_driver_kit::{capability::{Capabilities, Request}, device::{Devices, Refusal}};

async fn record<B: Capabilities>(apps: &Devices<B>) -> Result<B::Output, Refusal> {
    apps.request(Request::RecordingStart { max_duration_ms: Some(30_000) }).await
}
```

See [Connect a driver](README.md) for lifecycle and cleanup.
