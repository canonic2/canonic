# Develop Storage Kit

Run Cargo here in `packages/storage-kit/`. Use rustup with the toolchain
pinned in `rust-toolchain.toml`, rustfmt, Clippy and cargo-nextest. Keep
`Cargo.lock` current and use the package's `.cargo/config.toml`.

| Command | Purpose |
| --- | --- |
| `cargo nextest run --locked --all-features --test integration 'files::'` | Run a focused group of tests |
| `cargo nextest run --locked --all-features` | Run all tests except documentation examples |
| `cargo fmt` / `cargo fmt --check` | Apply or check formatting |
| `cargo clippy --locked --all-targets --all-features` | Lint and type-check every target, with warnings denied |
| `cargo test --doc --locked --all-features` | Run the documentation examples |
| `cargo doc --locked --all-features --no-deps --document-private-items` | Build local API documentation |
| `cargo deny check` | Check advisories, sources and licenses |
| `cargo package --list --locked` | Inspect the archive contents |
| `cargo llvm-cov nextest --locked --all-features --html` | Generate an HTML coverage report |
| `cargo sweep --time 3` | Remove build output unused for more than three days, while no build or test uses `target/` |

Each command is independent. Tests keep their files in temporary folders they
own. Tests of the real per-user locations only compare paths and never create
them, and no test looks at a real synced folder.

The code is one crate:

- `storage.rs` maps each kind of file to a folder on each platform.
- `settings.rs` finds settings where they are now, with moves in
  `settings/moving.rs` and second copies in `settings/conflicts.rs`.
- `services.rs` finds the folders that sync services keep.
- `command.rs` is the `storage` command, behind the `command` feature.
- `folder.rs` reads, writes, lists and removes files.
- `lock.rs` holds locks between processes.
- `page.rs` bounds lists of files.
- `name.rs` decides which names work on every platform.

The manual starts at [docs/README.md](docs/README.md).
