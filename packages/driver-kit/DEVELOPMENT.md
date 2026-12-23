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
cargo fmt --check
cargo clippy --locked --all-targets --all-features
```

The integration suite uses in-process backends with synthetic observations.
No browser, simulator or attached device is needed. Check native launch,
signing, installation and screenshot delivery separately in a host with
an explicitly selected target.

CI checks formatting, all-feature lint, tests and package contents. Use
`cargo package --list --locked` to inspect the source archive before
publishing. The manual starts at [docs/README.md](docs/README.md).
