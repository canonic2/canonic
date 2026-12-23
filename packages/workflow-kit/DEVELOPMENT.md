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
```

The example test requires Node.js on PATH as `node` and Python 3 as
`python3` (`python` on Windows). It runs two trusted, bundled scripts in
temporary directories. Use `cargo run --locked --example host` to see the
typed output. The example accepts no external workflow files.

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
