# Development

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

Rust nightly-2026-11-09 (rustc 1.102) and edition 2024 are pinned. Cargo.lock pins dependencies. Run
these commands from `packages/supervisor-kit/`, where rustup selects the pinned
toolchain.

| Command | Purpose |
| --- | --- |
| `cargo build --locked --all-features` | Incremental development build |
| `cargo nextest run --locked --all-features --test integration 'lifecycle::'` | Focused acceptance |
| `cargo nextest run --locked --all-features` | All non-documentation tests |
| `cargo fmt` / `cargo fmt --check` | Apply / check rustfmt |
| `cargo clippy --locked --all-targets --all-features` | Clippy, with warnings denied by `.cargo/config.toml`; type-checks all targets |
| `cargo test --doc --locked --all-features` | Compile documentation examples |
| `cargo doc --locked --all-features --no-deps --document-private-items` | Generate local rustdoc HTML |
| `cargo deny check` | cargo-deny advisory, license and source checks |
| `cargo package --list --locked` | Inspect the crate archive contents |
| `cargo llvm-cov nextest --locked --all-features --html` | LLVM coverage through cargo-llvm-cov and nextest |
| `cargo sweep --time 3` | Delete build output unused for more than three days (from cargo-sweep) |

Nextest continues after failures and reports slow tests every 30 seconds.
It stops a test after four intervals.

Run `cargo sweep` on its own, to free space, while no build or test run uses
`target/`.

These commands are independent. Tests use one integration binary, temporary
Acme roots, real sockets and locks, and the test binary itself for process
fixtures. Socket/process/signal tests require host access when sandboxed.
Preserve Cargo caches. Never use default user roots, a product's login
registrations or another user's resources in tests.

`services::registered_service_starts_a_ready_manager_and_leaves_no_registration`
checks activation through the host's real service manager: launchd, a systemd
user manager or Task Scheduler. It is ignored by default because it creates a
registration in your login. The registration has a unique name, points at a
temporary root and is removed when the test ends:

```sh
cargo nextest run --locked --all-features --test integration --run-ignored only 'services::'
```

The `owned-command` feature holds the only code that uses an unstable
standard-library API. Keep unstable APIs out of the default features, so
applications can build the library with stable Rust.
