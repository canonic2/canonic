# Develop Driver Kit

Run Cargo here in `packages/driver-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and release policy.

- `driver-kit` re-exports the component APIs behind opt-in Cargo features
  (`desktop` and `device` by default; `browser`, `android`, `ios`, `program`,
  `host`, `native`, `media`, `control`, `browser-wire`, `http`, `mcp`, `full`).
- `driver-kit-core` owns selectors, locators, browser request types, errors,
  keys and target identities. Keep the
  [Playwright attribution](crates/driver-kit-core/third-party/playwright/)
  beside the selector code. The optional `mcp` feature adds error conversion.
- `driver-kit-build` owns build input enumeration, fingerprinting and artifact
  caches for native crates.
- `driver-kit-host` owns bounded process execution, private artifacts, leases,
  TLS, pagination, schema validation and local IPC.
- `driver-kit-native` owns native FFI compilation and bundled sources in
  `crates/driver-kit-native/native/`.
- `driver-kit-media` owns media framing, image capture/settling, audio probes
  and feed/viewer WebSocket transport.
- `driver-kit-control` owns exclusive viewer input authority and handoff channels.
- `driver-kit-browser-wire` owns pinned browser wire schemas and transport lanes.
- `driver-kit-http` owns HTTP contexts, cookies, proxy/TLS/SOCKS transport and
  client certificate handling.
- `driver-kit-browser` owns the native Rust Chrome CDP and Playwright
  Firefox/WebKit engines, sessions, routing, storage, tracing and capture.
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

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-driver-kit --test integration desktop
cargo nextest run --locked -p canonic-driver-kit-device --lib ui::semantic
cargo nextest run --locked -p canonic-driver-kit-program --lib terminal::tests
cargo nextest run --locked -p canonic-driver-kit-browser --lib
```

Building `canonic-driver-kit-android` requires JDK 17+ and Android SDK platform
36 with Build Tools 36.0.0 (`ANDROID_HOME`). Building `canonic-driver-kit-native`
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
| `cargo package --list --locked --workspace` | Inspect each member's archive contents |
| `cargo sweep --time 3` | Remove build output unused for more than three days |

The manual starts at [docs/README.md](docs/README.md).
