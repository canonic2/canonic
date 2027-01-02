# Driver Kit changelog

## Unreleased

- **Breaking:** `cdp::events::EventItem::Gap` carries a `scope: GapScope` field,
  `EventItem::CompactedEvent` carries oversized WebSocket frames with their
  original `payload_encoded_bytes`, and `har::SocketEvent::Frame` takes
  `truncated: bool` so compacted frames count as dropped in HAR exports.
- Raise Chrome CDP critical-event capacity to 2,048, filter unconsumed page
  frame/lifecycle noise and deduplicate queued lifecycle milestones, compact
  WebSocket frames above 1 MiB (up to 8 MiB) without triggering a source gap,
  scope diagnostic source gaps and evictions per kind with `historyLossObserved`
  and `gapThroughSequence`, reflect transport loss immediately in browser status,
  and report owned process exit/signal status in `processExit` on transport loss.
- Control a macOS desktop with `desktop::Controller`: pointer, keyboard,
  screenshots, MP4 recordings and live H.264 streams, with system and microphone
  sound when you grant them. Grant one application or the whole desktop.
  For one application, input can leave the operator's pointer and keyboard
  alone. `Input::Press` also works in background apps that ignore clicks.
  `Controller::set_pointer` adds natural movement between actions and a drawn
  cursor with your own color and label. See
  [Control a desktop](docs/desktop-control.md).
- Use a mouse on Android and iPad: hover, left, right and middle clicks, modifiers,
  drags and scrolling. Plan an action with `pointer::Mouse`, then play it with
  `android::Android::play` or `ios::Runner::play`. Natural movement and
  `pointer::natural_swipe` are optional. See
  [Actions and selectors](docs/actions.md#use-a-mouse-on-android-and-ipad).
- **Breaking:** `device::Action` has a `Mouse` variant, and `Action::Swipe` a
  `natural` field. Set it to `false` to keep a plain swipe. The simulator's
  `input::protocol::Action` has a `Path` variant.
- Plan natural pointer movement for any target with `motion::natural`, and
  follow it with `motion::Journey`.
- Move the mouse naturally between browser actions with the context option
  `pointerMotion: "natural"`. It is off by default and adds no wait then. See
  [Actions and selectors](docs/actions.md#move-the-mouse-naturally-in-a-browser).
- A Chrome drag that fails on its way now releases the button where it stopped
  instead of dropping on the target.
- Show any live H.264 source in private viewers with `Media::video_preview`.
- **Breaking**. Applications own their tool catalogs, CLI translation, playback
  schemas, batch policy, UI pages and diagnostic plans. Migrate callers of
  `canonic-driver-kit-device-tools` and the browser tool API to the host's
  adapters. Use the non-generic `DeviceRequest` for native capabilities.
  Android's `recording_limit` returns `None` when the host chooses the limit.
- Use `DeviceSession` with a device backend, `browser::Owners::start` with a
  typed receipt, or `media::Recording` for cancellable capture. Configure
  process defaults through `host::environment::configure` before first use.

- Build selectors directly in Rust with `Selector::new("button").named("Save").element()?`.
  Use `within`, `in_frame` and `nth` to narrow a selection. Literal selectors
  also serialize to the same JSON shape they accept.
- Import `Selector`, `Element`, `Locator`, `BrowserRequest` and, with the
  `device` feature, `DeviceRequest` from `canonic_driver_kit`. Both request
  types offer `validate()`. Browser validation runs the platform's preflight
  checks. The engine still checks live references, support and authorization.
- Use the platform entry points with the corresponding features. These include
  `android::{Android, Device}`, `browser::{Owners, Request}`,
  `control::{Authority, Credential, Owner}`, `http::{Contexts, Fetch, Options, Reply}`,
  `ios::{Runner, Runners, SimulatorSource, SimulatorSources}`,
  `media::{Frame, Media, Preview}` and `program::{Process, Terminal, McpClient}`.
- Use `ui::Query::prepare()` to reuse compiled matchers. Searches and readiness
  polls during app launch reuse patterns and reject empty criteria. Search cursors follow the
  actual query. Restart without a cursor if the query changes.
- Reject duplicate or clipped reference identities, incomplete traversal, invalid gesture targets,
  duplicate key modifiers and invalid viewer identities before acting. Saved
  references omit protected values and stale centers.
- Reject unsupported media packet kinds and discard malformed frames before
  advancing the viewer's sequence.

## 0.4.0

- **Breaking:** The optional `mcp` feature requires MCP Kit 0.39.
- Added desktop application sessions for macOS, Windows and Linux through the `desktop` module and the new `canonic-driver-kit-desktop` crate. Launch or attach to an authorized app, observe its accessibility tree and act on selected controls without moving the pointer or simulating global keystrokes. Input stops when the app breaks the session's presentation policy, such as staying in the background. See the [desktop sessions guide](https://github.com/canonic2/canonic/blob/driver-kit/v0.4.0/packages/driver-kit/docs/desktop.md).
- Added `Element::parts` and `Name::as_literal` so hosts can match selectors against their own accessibility trees.

## 0.3.0

- **Breaking:** Browser backends implement typed startup, submission, receipt polling and dialog handling, and pages use generation-scoped references. Device backends implement connection, installation, observation, capture, validation and action methods. See the [host guide](docs/README.md).
- **Breaking:** The optional `mcp` feature requires MCP Kit 0.38.
- Share page and native input validation, browser transfers, device inspection, media, network control and diagnostic operations across hosts.
- Refuse inconclusive absence and truncated selections. Validate replacement support before focus changes and allow a fresh query after focus.

## 0.2.0

- **Breaking:** the optional `mcp` feature requires MCP Kit 0.37. Its `From<canonic_mcp_kit::page::Error>` conversion for `Error` uses MCP Kit's pagination error type, so callers enabling `mcp` must depend on MCP Kit 0.37 as well.

## 0.1.0

- Use `canonic-driver-kit` or depend directly on
  `canonic-driver-kit-core`, `canonic-driver-kit-browser` and `canonic-driver-kit-device`.
- Manage browser pages, popups and mobile apps through host-supplied
  backends. Track which connections each run owns during cleanup.
- Decode structured operations, resolve selectors and check display and
  element references against current observations.
- Distinguish refused input from an uncertain outcome so callers can
  avoid repeating actions. Enable `mcp` to convert driver errors to MCP errors.
