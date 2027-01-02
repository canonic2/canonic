# Develop Workflow Kit

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

Run Cargo here in `packages/workflow-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

## Source layout

The virtual workspace keeps its lockfile and common settings at the root.
Each member lives in `crates/` and inherits the version and lints.

- `workflow-kit` re-exports the public API and forwards optional runner
  features. Its examples and integration tests use the same imports as hosts.
- `workflow-kit-engine` owns the version 1 compiler, schema and execution engine.
  Keep the [language](docs/format.md), [schema](crates/workflow-kit-engine/src/workflow.schema.json)
  and examples aligned. The compiler and executor share a private plan.
- `workflow-kit-core` defines the concrete host actions and checks JSON data
  budgets. The engine and script adapters share these types.
- `workflow-kit-runner` drives the engine directly with Tokio. Its adapters
  use Agent Kit, Connection Kit and Driver Kit after host admission.
  Only the `programs` feature needs the script library.
- `workflow-kit-scripts` prepares literal scripts and separate inputs and
  checks the return protocol. Hosts own interpreter selection and I/O.

## Focused checks

Choose commands for the behavior under development.

```sh
cargo nextest run --locked -p canonic-workflow-kit --test integration preflight
cargo nextest run --locked -p canonic-workflow-kit --test integration only_known_transient
cargo nextest run --locked -p canonic-workflow-kit-engine --lib
cargo nextest run --locked -p canonic-workflow-kit-scripts --test returns
cargo nextest run --locked -p canonic-workflow-kit-runner --all-features
cargo test --locked -p canonic-workflow-kit --example host portable_scripts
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
