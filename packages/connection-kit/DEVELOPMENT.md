# Develop Connection Kit

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

Run Cargo here in `packages/connection-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and lints.

- `connection-kit` re-exports account types at the root, plus `oauth` and
  `store`. Its integration tests exercise the public paths across components.
- `connection-kit-accounts` owns account identity, alias binding and
  authorized HTTP and MCP requests. It uses OAuth and storage.
- `connection-kit-credentials` owns bindings, delegation, expiry,
  revocation, the one-operation mutual TLS channel and mediated browser
  handoff. It uses provider references and OAuth's loopback check.
- `connection-kit-providers` owns the catalog, host resource interface and
  vendor adapters. It uses the OAuth client's TLS configuration. Tests
  supply synthetic host resources and fixture executables.
- `connection-kit-oauth` implements the [OAuth client](docs/oauth.md) and
  bearer challenge parsing. The host owns session metadata.
- `connection-kit-store` owns memory and native stores. Platform adapters
  live in its `src/` directory. Preserve stored item encodings and service
  names. Forward `native` and `test-support` through the main library.

The facade's optional `providers` feature selects the provider and credential
crates together. Its default `native` feature enables platform storage and
forwards native password access only when providers are selected. Disabling
default features keeps both paths free of native stores. Components never
depend on the facade.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-connection-kit --all-features --test integration binding_is_exact
cargo nextest run --locked -p canonic-connection-kit-credentials --lib revocation_while_resolving
cargo nextest run --locked -p canonic-connection-kit-credentials --lib remote::
cargo nextest run --locked -p canonic-connection-kit-providers --all-features --lib directory::
cargo nextest run --locked -p canonic-connection-kit-providers --lib vendor_tools_receive_only
cargo nextest run --locked -p canonic-connection-kit-oauth --lib tests::exchange
cargo nextest run --locked -p canonic-connection-kit-store --no-default-features --lib memory_store
```

Use loopback only for transport fixtures. The default `native` feature
links platform stores. `test-support` also exposes a disposable macOS
keychain fixture to integration tests. Ignored native tests create and
delete OS credentials or keychains. Run them only with explicit permission.
On Linux, native builds need a C toolchain and pkg-config for vendored
D-Bus dependencies.

## Disposable acceptance

With approval, select one test at a time. The macOS process check
requires Google Chrome in Applications and `sandbox-exec`. A separate
child attempts shell and file access to synthetic controller artifacts
and a connection to the isolated Chrome debugger. The parent confirms
that the debugger answers and headless Chrome captured its local fixture.
The child receives a single mutual TLS outcome. This test does not
certify an unrestricted shell on the same account or a deployed VM.

```sh
cargo nextest run --locked -p canonic-connection-kit-credentials --lib --run-ignored only sandboxed_process_receives_only_an_outcome
cargo nextest run --locked -p canonic-connection-kit-providers --features keepass-db --lib --run-ignored only disposable_database_supports_discovery
cargo nextest run --locked -p canonic-connection-kit-store --all-features --lib --run-ignored only native_keychain_recovers_headless_fragment_collisions
```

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
