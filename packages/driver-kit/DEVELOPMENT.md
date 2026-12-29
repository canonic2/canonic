# Develop Driver Kit

Run Cargo here in `packages/driver-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and lints.

- `driver-kit` re-exports the public modules. Its integration tests exercise
  browser and device sessions against host transports.
- `driver-kit-core` owns [structured commands](docs/actions.md), elements,
  browser references, locators and errors. Keep the
  [Playwright attribution](crates/driver-kit-core/third-party/playwright/)
  beside the selector code. The optional `mcp` feature adds error conversion.
- `driver-kit-browser` owns pages, input and connection cleanup.
- `driver-kit-desktop` owns policy admission, process leases, tree selection,
  transport and the native helper sources in `native/`.
- `driver-kit-device` owns mobile apps, device cleanup, UI observations
  and semantic matching.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-driver-kit --all-features --test integration popups
cargo nextest run --locked -p canonic-driver-kit --test integration devices_serialize
cargo nextest run --locked -p canonic-driver-kit-device --lib ui::semantic
cargo nextest run --locked -p canonic-driver-kit --test integration desktop
```

The desktop tests use fake transports and real file leases. Unix tests
exercise private pipes with a Python 3 fixture. On macOS they
also build Swift helpers with the host SDK and execute a non-graphical
fixed-target relay. The other integration tests use
in-process backends with synthetic observations.
No browser, simulator or attached device is needed. Check native launch,
signing, installation and screenshot delivery separately in a host with
an explicitly selected target.

On an explicitly authorized interactive macOS 15+ test desktop with Accessibility,
`cargo nextest run --locked -p canonic-driver-kit --test integration --run-ignored only desktop_live_acme_handoff`
creates temporary app and agent bundles, activates a test button through AX
and checks shutdown. A failed test may show a window or Dock entry. A passing
run cannot prove the absence of sub-sample flashes or compatibility with other apps.

To prepare the macOS helpers for a host, compile the two sources separately
with the macOS 15+ SDK and Swift 5 language mode. From the package root run
`swiftc -swift-version 5 crates/driver-kit-desktop/native/macos/Owner.swift -o target/desktop-owner`
and `swiftc -swift-version 5 crates/driver-kit-desktop/native/macos/Agent.swift -o target/desktop-agent`.
Package the latter as the executable of a dedicated agent bundle with
the keys in the [host guide](docs/desktop.md). Sign the completed helper bundles
under the host's own identity before distribution. Leave the target untouched.

## Build and verify

Use the pinned Rust 1.102 nightly with edition 2024. Install cargo-nextest,
cargo-deny, cargo-llvm-cov and cargo-sweep for their respective commands.
Choose each check independently.

| Command | Purpose |
| --- | --- |
| `cargo build --locked --all-features` | Build the library |
| `cargo fmt --all` or `cargo fmt --all --check` | Apply or check formatting |
| `cargo clippy --locked --all-targets --all-features` | Check types and lints including pedantic, with warnings denied |
| `cargo nextest run --locked --all-features` | Run ordinary tests across all features |
| `cargo test --doc --locked --all-features` | Run Rust documentation examples |
| `cargo doc --locked --all-features --no-deps --document-private-items` | Build local API documentation |
| `cargo deny check` | Check advisories, sources and licenses |
| `cargo llvm-cov nextest --locked --all-features --html` | Generate an HTML coverage report |
| `cargo package --list --locked` | Inspect each member’s archive contents |
| `cargo sweep --time 3` | Remove build output unused for more than three days |

Nextest runs the remaining tests after a failure. It reports slow tests
every 30 seconds and stops a test after four intervals. Run cargo-sweep
only while the target directory is idle.

CI checks formatting, lint, tests, doctests and archive contents. The
release workflow builds the archive against crates.io dependencies.
The manual starts at [docs/README.md](docs/README.md).
