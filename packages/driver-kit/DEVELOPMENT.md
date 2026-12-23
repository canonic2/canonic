# Develop Driver Kit

Run Cargo here in `packages/driver-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

- `src/browser.rs` and `src/device.rs` keep run ownership and call trusted
  backends. `src/command.rs` decodes [structured requests](docs/actions.md).
- `src/element.rs` maps one selector to browser and native queries.
  `src/locator.rs` builds browser selectors. Retain the attribution in
  [third-party/playwright](third-party/playwright/).
- `src/browser_reference.rs`, `src/ui.rs` and `src/ui/semantic.rs` handle
  references, normalized observations and matching.
- Enable `mcp` for conversion between driver errors and MCP errors.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked --all-features --test integration popups
cargo nextest run --locked --test integration devices_serialize
cargo nextest run --locked --lib ui::semantic
```

The integration suite uses in-process backends with synthetic observations.
No browser, simulator or attached device is needed. Check native launch,
signing, installation and screenshot delivery separately in a host with
an explicitly selected target.

## Build and verify

Use the pinned Rust 1.102 nightly with edition 2024. Install cargo-nextest,
cargo-deny, cargo-llvm-cov and cargo-sweep for their respective commands.
Choose each check independently.

| Command | Purpose |
| --- | --- |
| `cargo build --locked --all-features` | Build the library |
| `cargo fmt` or `cargo fmt --check` | Apply or check formatting |
| `cargo clippy --locked --all-targets --all-features` | Check types and lints including pedantic, with warnings denied |
| `cargo nextest run --locked --all-features` | Run ordinary tests across all features |
| `cargo test --doc --locked --all-features` | Run Rust documentation examples |
| `cargo doc --locked --all-features --no-deps --document-private-items` | Build local API documentation |
| `cargo deny check` | Check advisories, sources and licenses |
| `cargo llvm-cov nextest --locked --all-features --html` | Generate an HTML coverage report |
| `cargo package --list --locked` | Inspect the crate archive contents |
| `cargo sweep --time 3` | Remove build output unused for more than three days |

Nextest runs the remaining tests after a failure. It reports slow tests
every 30 seconds and stops a test after four intervals. Run cargo-sweep
only while the target directory is idle.

CI checks formatting, lint, tests, doctests and archive contents. The
release workflow builds the archive against crates.io dependencies.
The manual starts at [docs/README.md](docs/README.md).
