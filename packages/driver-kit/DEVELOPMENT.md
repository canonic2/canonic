# Develop Driver Kit

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

Run Cargo here in `packages/driver-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Runtime boundary

A caller can operate a target without loading a workflow or publishing tools.
Keep native setup, target identity, observation, matching, input safety,
timeouts, cancellation and evidence capture here. A host chooses which target
and app to use, when to act, which evidence to keep and how to explain a
failure. It supplies client identity, executables and cache roots with
`host::environment::configure` before the first driver starts.

- Borrow an authorized backend with `DeviceSession::new`. Direct callers and
  workflow steps share `wait_for`, `tap`, `fill`, `read` and `screenshot`.
  [The integration test](crates/driver-kit/tests/integration/session.rs)
  exercises the session without a product or device.
- Use `browser::Owners::start` once. Pass the returned receipt to `poll` or
  `cancel` on the same pool. An uncertain result never authorizes a replay.
- Use `media::Recording` to own capture through finalization. A short wait
  can return pending. Keep the same handle for the next poll.

Tool catalogs, CLI aliases, batch defaults, page presentation, recovery
commands and workflow scheduling belong to the calling application. Native
protocol identifiers and persisted format tags stay with their codecs.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and release policy.

- `driver-kit` re-exports the component APIs behind opt-in Cargo features
  (`desktop` and `device` by default; `browser`, `android`, `ios`, `program`,
  `host`, `native`, `media`, `control`, `browser-wire`, `http`, `mcp`, `full`).
- `driver-kit-core` owns errors, keys, grants and target identities. Its
  default `browser` feature re-exports the browser contracts. The optional
  `mcp` feature adds error conversion. Keep the
  [Playwright attribution](crates/driver-kit-selectors/third-party/playwright/)
  beside the selectors.
- `driver-kit-selectors` owns elements, locators, selectors and browser references.
- `driver-kit-browser-contracts` owns typed browser requests, pages and input.
- `driver-kit-browser-regexp` owns ECMAScript matching for HTTP and browser routes.
- `driver-kit-browser-media` owns native browser capture and encoding bridges.
- `driver-kit-browser-preparation` owns pinned downloads, verification and cached browser bundles.
- `driver-kit-browser-network` owns request routing, network activity, diagnostics and HAR.
- `driver-kit-browser-devtools` owns debugging, heap snapshots, profiling, performance and audits.
- `driver-kit-browser-runtime` owns shared session state, input ownership and browser action validation.
- `driver-kit-browser-cdp` owns Chrome and Chromium sessions over CDP.
- `driver-kit-browser-playwright` owns Firefox and WebKit sessions through Playwright.
- `driver-kit-build` owns build input enumeration, fingerprinting and artifact
  caches for native crates.
- `driver-kit-host` owns bounded process execution, private artifacts, leases,
  TLS, pagination, schema validation and local IPC.
- `driver-kit-native` owns device media and video verification in
  `crates/driver-kit-native/native/`.
- `driver-kit-media` owns media framing, image capture/settling, audio probes
  and feed/viewer WebSocket transport.
- `driver-kit-control` owns exclusive viewer input authority and handoff channels.
- `driver-kit-browser-wire` owns pinned browser wire schemas and transport lanes.
- `driver-kit-http` owns HTTP contexts, cookies, proxy/TLS/SOCKS transport and
  client certificate handling.
- `driver-kit-browser` selects the engine and owns connections. Both engines
  use the runtime for shared policy and own their protocol-specific actions.
- `driver-kit-device` owns mobile actions, capability requests, lifecycle
  bounds, UI observations and semantic matching.
- `driver-kit-android` owns Android ADB transport, UI hierarchy, input, capture,
  network control, playback helper and bundled sources in
  `crates/driver-kit-android/helper/android/`.
- `driver-kit-ios` owns iOS Simulator and physical iOS device automation,
  usbmux, HID input, continuous media streaming, playback buttons and bundled
  XCTest runner sources in `crates/driver-kit-ios/runner/ios/`.
- `driver-kit-desktop` owns desktop policy admission, process leases, tree
  selection, transport and bundled helpers in `crates/driver-kit-desktop/native/`.
- `driver-kit-program` owns isolated CLI command, PTY/`vt100` terminal and MCP
  client target drivers, terminal frame rendering and process isolation.

## Focused checks

Run `cargo run --locked -p canonic-driver-kit --example selection` for a
standalone example of the Rust selector API. It prints a browser locator
ending in `visible=true >> nth=1` and the second button's mobile center
`(0.8, 0.5)`. It uses an in-memory observation and opens no targets.

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-driver-kit --test integration desktop
cargo nextest run --locked -p canonic-driver-kit --features diagnostics --test integration desktop::diagnostics
cargo nextest run --locked -p canonic-driver-kit-device --lib ui::semantic
cargo nextest run --locked -p canonic-driver-kit-program --lib terminal::tests
cargo nextest run --locked -p canonic-driver-kit-browser --lib
cargo nextest run --locked -p canonic-driver-kit-browser-network --lib routing
```

On macOS, the `diagnostics` tests need Xcode and an administrator account. They
build a small program and inspect only that.

Building `canonic-driver-kit-android` requires JDK 17+ and Android SDK platform
36 with Build Tools 36.0.0 (`ANDROID_HOME`). Building `canonic-driver-kit-browser-media`
on Linux requires `pkg-config`, `libgstreamer1.0-dev` and
`libgstreamer-plugins-base1.0-dev`.

## Build and verify

Use the pinned Rust 1.102 nightly with edition 2024. Choose each check
independently.

| Command | Purpose |
| --- | --- |
| `cargo build --locked --workspace` | Build all driver crates |
| `cargo fmt --all --check` | Check formatting across the workspace |
| `cargo clippy --locked --workspace --all-targets` | Check types and lints with warnings denied |
| `cargo nextest run --locked --workspace` | Run ordinary tests across all driver crates |
| `cargo test --doc --locked --workspace` | Run Rust documentation examples |
| `cargo doc --locked --workspace --no-deps --document-private-items` | Build local API documentation |
| `cargo deny check` | Check advisories, sources and licenses |
| `cargo llvm-cov nextest --locked --workspace --html` | Generate an HTML coverage report |
| `cargo package --list --locked --workspace` | Inspect each member's archive contents |
| `cargo sweep --time 3` | Remove build output unused for more than three days |

Driver Kit checks all workspace members with their default features. The
native crates have platform-specific dependencies. Windows lints the whole
workspace and runs the facade, Windows browser profile and terminal tests.
Linux and macOS run the full workspace test suite.

The workspace enables Clippy's `all` and `too_many_lines` lints and denies
implicit unsafe operations in unsafe functions. The facade, core, device
and desktop crates also enable `pedantic` and `unwrap_used` and forbid unsafe
code. Cargo denies warnings for every crate.

The manual starts at [docs/README.md](docs/README.md).
