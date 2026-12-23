# Develop Connection Kit

Run Cargo here in `packages/connection-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

- `src/account.rs` binds account IDs and operation permissions.
  `src/request.rs` issues one request per grant.
- `src/oauth.rs` and `src/oauth/challenge.rs` implement the
  [OAuth client](docs/oauth.md). The host owns session metadata.
- `src/store.rs` implements memory storage and the native storage API.
  Platform adapters live under `src/store/`. Preserve the on-disk and
  native item encodings used by hosts.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked --all-features --test integration binding_is_exact
cargo nextest run --locked --lib oauth::tests::exchange
cargo nextest run --locked --no-default-features --lib memory_store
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
