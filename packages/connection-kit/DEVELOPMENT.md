# Develop Connection Kit

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

Run Cargo here in `packages/connection-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and lints.

- `connection-kit` binds accounts and dispatches authorized requests. It
  exports the components as `oauth` and `store`. The optional `providers` feature adds the provider catalog, host resource interface and credential broker. Enable `native` for OS password lookup. Tests use synthetic host resources and fixture executables.
- `connection-kit-oauth` implements the [OAuth client](docs/oauth.md) and
  bearer challenge parsing. The host owns session metadata.
- `connection-kit-store` owns memory and native stores. Platform adapters
  live in its `src/` directory. Preserve stored item encodings and service
  names. Forward `native` and `test-support` through the main library.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-connection-kit --all-features --test integration binding_is_exact
cargo nextest run --locked -p canonic-connection-kit-oauth --lib tests::exchange
cargo nextest run --locked -p canonic-connection-kit-store --no-default-features --lib memory_store
```

Use loopback only for transport fixtures. The default `native` feature
links platform stores. `test-support` also exposes a disposable macOS
keychain fixture to integration tests. Ignored native tests create and
delete OS credentials or keychains. Run them only with explicit permission.
On Linux, native builds need a C toolchain and pkg-config for vendored
D-Bus dependencies.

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
