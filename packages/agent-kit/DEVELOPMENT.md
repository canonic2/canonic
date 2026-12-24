# Development and checks

Agent Kit uses Rust 2024 and a committed `Cargo.lock`. Run these commands from
`packages/agent-kit/`, where rustup selects nightly-2026-11-09 (Rust 1.102).
Select verification categories individually.

| Task | Command |
| --- | --- |
| Incremental build | `cargo build --locked --all-features` |
| Release build | `cargo build --release --locked --all-features` |
| Apply formatting | `cargo fmt --all` |
| Check formatting | `cargo fmt --all --check` |
| Strict Clippy and type checking | `cargo clippy --locked --all-targets --all-features` |
| Tests | `cargo nextest run --locked --all-features` |
| Focused tests | `cargo nextest run --locked -p canonic-agent-kit --all-features --lib ownership_conflicts` |
| Documentation examples | `cargo test --doc --locked --all-features` |
| API reference HTML | `cargo doc --locked --all-features --no-deps --document-private-items` |
| Dependency audit | `cargo deny check` |
| Coverage HTML | `cargo llvm-cov nextest --locked --all-features --html` |
| Free disk space | `cargo sweep --time 3`, while no build or test uses `target/` |
| Resolve the lockfile from the local cache | `cargo generate-lockfile --offline` |

Install cargo-nextest, cargo-deny and cargo-llvm-cov for tests, dependency
auditing and coverage respectively. Rustfmt, Clippy and the LLVM tools needed
for coverage are pinned toolchain components.
The repository's documented tool versions can be installed from this package:

```sh
cargo install --locked cargo-nextest@0.9.146 cargo-deny@0.20.2 cargo-llvm-cov@0.9.1
```

`cargo install --locked cargo-sweep` adds `cargo sweep`. Add `--offline` to a
command to use cached dependencies. Preserve `target/` between runs. API docs go to `target/doc/` and
coverage to `target/llvm-cov/`.

Tests run under nextest, one process per test, with fail-fast disabled and a
bounded slow-test timeout in `.config/nextest.toml`. A focused run takes a
test-name substring; `--lib` selects library tests and `--test <name>` selects an integration target. No additional test framework is needed for the
current fixtures.

Use the package's unoptimized development profile for routine tests. Cargo's
test profile inherits its optimization settings. Optimizing dependencies
adds substantial compile time on a fresh target for a small saving on a warm
test run. When investigating a slow test, compare its time in the full suite
with a focused run before profiling it. Assess any profile change using
warm test runs, incremental rebuilds and fresh-target builds.

[Registration tests](crates/agent-kit/src/tests/) group cases by behavior.
The [shared fixtures](crates/agent-kit/src/tests.rs) create isolated contexts,
options and hook commands. `storage.rs` has a kernel-lock lifetime regression. Fixtures own
temporary project, home and state roots. Unix cases exercise permissions,
symlinks, FIFOs and trusted catalog-check child processes; use host access when
the sandbox restricts those operations. These fixtures do not establish live
agent connection or terminal UI acceptance, or cross-platform verification.

Cargo.toml forbids unsafe code, warns on unreachable public items, denies
broken/private rustdoc links, and enables Clippy's pedantic, unwrap and
self-named module rules. `.cargo/config.toml` denies warnings, so Cargo fails on them. `clippy.toml`
permits unwrap in tests; production code returns errors. `deny.toml` checks
dependency advisories, sources and licenses, with crate-scoped exceptions for
foldhash (Zlib), option-ext 0.2.0
(MPL-2.0), and encoding_rs (BSD-3-Clause), matching existing consumer policies.

[Agent Kit documentation](docs/README.md) covers using the library.

## Workspace boundaries

The workspace root holds the lockfile, shared dependency versions, profiles
and lint settings. Each member lives under `crates/`. Local consumers point to
`packages/agent-kit/crates/agent-kit` for the facade.

| Crate | Owns |
| --- | --- |
| [canonic-agent-kit](crates/agent-kit/src/lib.rs) | Registration, configuration, publication, coding agent runtime, terminals, relays, control and public feature exports |
| [canonic-agent-kit-core](crates/agent-kit-core/src/lib.rs) | `Scope` and host IDs and names used in more than one crate |
| [canonic-agent-kit-sessions](crates/agent-kit-sessions/src/lib.rs) | Model connections, discovery, Messages codecs, conversation leases and private CLI profiles |
| [canonic-agent-kit-skills](crates/agent-kit-skills/src/lib.rs) | Rendering and selecting native skill files and readers |
| [canonic-agent-kit-lint](crates/agent-kit-lint/src/lib.rs) | Discovery, parsing, diagnostics and limits for agent files |

Keep Sessions independent. Skills and Lint share only Core within this
workspace. The facade enables Core's `cli` feature and selects each optional
component by its feature name. Keep new dependencies in the member that uses
them. A host ID shared by multiple members belongs in `HostIdentity`. Each
component decides independently which hosts it supports.

### Where to make changes

- **Registration** starts in [workflow.rs](crates/agent-kit/src/workflow.rs).
  Its [submodules](crates/agent-kit/src/workflow/) reconcile servers, permissions
  and hooks against ownership records. Prompts collect choices, reports describe
  a plan, and publication rechecks the files under lock before writing.
- **Document edits** go in the [codec for that format](crates/agent-kit/src/document/).
  The shared document API dispatches reads and edits against the same snapshot.
- **Sessions** keeps provider rules in `connection.rs`, HTTPS request construction
  in `direct.rs`, and model aliases in `models.rs`. Conversation leases live in
  `conversations.rs`. `process.rs` owns bounded native exchanges. Claude Code
  configures launches in `claude/launch.rs` and decodes events in `claude/turn.rs`.
- **Skills** selects hosts and capabilities in `lib.rs`. Native rendering belongs
  in `render.rs`, portable file checks in `output.rs`, and install paths and
  readers in `destinations.rs`.
- **Lint** walks files in `discover.rs` and classifies their paths in
  `discover/layout.rs`. Each host has its own budget checks under `limits/`.

### Focused tests

Use the public integration target to test the facade. Select individual
members to test them without features contributed by other members.

```sh
cargo nextest run --locked -p canonic-agent-kit --test components
cargo nextest run --locked -p canonic-agent-kit --features full --test components
cargo nextest run --locked -p canonic-agent-kit-skills --test rendering
cargo nextest run --locked -p canonic-agent-kit-lint --test diagnostics
cargo nextest run --locked -p canonic-agent-kit-sessions --lib -E 'test(/^(claude|direct|process)::/)'
cargo nextest run --locked -p canonic-agent-kit --features opencode --lib opencode::
```

## Add a host adapter

Start with [Cursor](crates/agent-kit/src/agents/cursor.rs) for MCP configuration,
[Qwen](crates/agent-kit/src/agents/qwen.rs) for an interactive CLI or
[Antigravity](crates/agent-kit/src/agents/agy.rs) for a CLI with an ACP relay.

1. Create `crates/agent-kit/src/agents/<name>.rs`. Define `SURFACE` with the canonical ID,
   display name, unambiguous discovery programs, files and scope restrictions.
   Give an explicit refusal reason for each unsupported scope. Declare shared
   project files on both hosts.
2. Define `HOST` over `&SURFACE`. List only capabilities with reviewed
   evidence. Select the wire formats from [entries.rs](crates/agent-kit/src/entries.rs).
   A schema describes how to write a setting. Only the capability evidence
   allows the checked API to use it. Keep unusual path precedence or tool
   rules in the adapter. Leave `tool_rules` and `launch` empty unless supported.
3. Declare the module and add it to `catalog!` in [agents.rs](crates/agent-kit/src/agents.rs).
   This sets the order of both public catalogs. Update `hosts::REVISION`
   when destinations, encodings or capability claims change.
4. For interactive launches, declare the program, arguments, model flag and
   prompt syntax in `Launch`. For a foreground provider, define `PROVIDER`,
   reuse `PROVIDER.launch` in `HOST` and add the variant to `providers!` in
   [terminal/provider.rs](crates/agent-kit/src/terminal/provider.rs). Specify client names,
   trust, resume, observation and relay protocol explicitly. Keep authorization
   in the caller. The runtime shares the protocol pump and input checks between
   local and externally supervised launches.
5. Add a native entry fixture and a refusal case in
   [hosts/tests.rs](crates/agent-kit/src/hosts/tests.rs). For CLI and relay adapters, check
   exact arguments, client identity and supported interactions in
   [terminal/tests.rs](crates/agent-kit/src/terminal/tests.rs) and [relay/tests.rs](crates/agent-kit/src/relay/tests.rs).

Check the registration path without optional features. Include the relevant
feature tests for adapters that also launch a CLI or relay a turn.

```sh
cargo nextest run --locked -p canonic-agent-kit --lib -E 'test(/^(hosts|entries|permissions)::/)'
cargo nextest run --locked -p canonic-agent-kit --features runtime --test runtime
cargo nextest run --locked --all-features --lib -E 'test(/^(terminal|relay)::/)'
```
