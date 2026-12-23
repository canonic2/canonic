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
cargo fmt --check
cargo clippy --locked --all-targets --all-features
```

Use loopback only for transport fixtures. The default `native` feature
links platform stores. `test-support` also exposes a disposable macOS
keychain fixture to integration tests. Ignored native tests create and
delete OS credentials or keychains. Run them only with explicit permission.
On Linux, native builds need a C toolchain and pkg-config for vendored
D-Bus dependencies.

CI checks formatting, all-feature lint, tests and package contents. Use
`cargo package --list --locked` to inspect the source archive before
publishing. The manual starts at [docs/README.md](docs/README.md).
