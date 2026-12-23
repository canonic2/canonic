# Develop Workflow Kit

Run Cargo here in `packages/workflow-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

- `src/plan.rs` and `src/plan/step.rs` compile the
  [language](docs/format.md). Keep the [schema](src/workflow.schema.json),
  bundled examples and compiler in sync.
- `src/expression.rs` and `src/template.rs` implement typed references and
  interpolation. `src/execution.rs` and `src/execution/lane.rs` manage the
  clock, scopes, branches, tickets and receipts.
- `src/script.rs` prepares scripts with language wrappers and a separate
  input channel. Hosts perform all process and network I/O.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked --all-features --test integration preflight
cargo nextest run --locked --test integration only_known_transient
cargo test --locked --example host portable_scripts
cargo fmt --check
cargo clippy --locked --all-targets --all-features
```

The example test requires Node.js on PATH as `node` and Python 3 as
`python3` (`python` on Windows). It runs two trusted, bundled scripts in
temporary directories. Use `cargo run --locked --example host` to see the
typed output. The example accepts no external workflow files.

CI checks formatting, all-feature lint, tests and package contents. Use
`cargo package --list --locked` to inspect the source archive before
publishing. The manual starts at [docs/README.md](docs/README.md).
