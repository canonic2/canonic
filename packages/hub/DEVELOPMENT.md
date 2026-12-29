# Development

The `canonic-hub` Cargo package provides the `hub` executable.
`rust-toolchain.toml` pins Rust nightly-2026-11-09 (rustc 1.102) with rustfmt, Clippy and llvm-tools.
Cargo.lock pins the dependencies; rustfmt uses its defaults. Run Cargo from
this package, where rustup selects the pinned toolchain. Every build
needs nightly, because `.cargo/config.toml` passes `-Zthreads`. On Windows, Hub
also enables Supervisor Kit's `owned-command` feature, which uses an unstable
standard-library API to run stdio MCP servers in a job.

The root `Cargo.toml` defines the Cargo workspace, including its members,
shared package settings, shared dependencies, lints and profiles.

| Crate | Folder | Owns |
| --- | --- | --- |
| `canonic-hub` | `crates/hub/` | The `hub` and `hub-proxy-connector` executables, the library, build scripts, unit tests and the `tests/` integration binary with its fixtures |
| `canonic-hub-checkout` | `crates/hub-checkout/` | Installed Git and Gate providers, revision/base selection, native receipts and continuity, branch/discard operations, checkout copy effects and provider tests |
| `canonic-hub-execution` | `crates/hub-execution/` | Execution graph, references and scheduling, native launch inputs and checked command construction, process identity and observation, readiness probes and sandbox effects |
| `canonic-hub-foundation` | `crates/hub-foundation/` | Shared error and filesystem identity contracts, indexed persistent record families, lexical path joining, SHA-256 identifiers and the process-wide trace recorder |
| `canonic-hub-configuration` | `crates/hub-configuration/` | Project configuration parsing, overlays, legacy conversion, provenance, schemas, static graph selection, hook/secret declarations and bounded tag/path/token values |
| `canonic-hub-skills` | `crates/hub-skills/` | Skill manifests, resolution, bounded HCL evaluation, Agent Kit skill rendering and bundle-relative file admission |
| `canonic-hub-proxy-protocol` | `crates/hub-proxy-protocol/` | The connector wire format |
| `xtask` | `xtask/` | Development tasks listed by `cargo xtask --help` |

Plain Cargo commands from this folder select `canonic-hub` alone. Add
`--workspace` or `--package` to select other members. Paths such as
`src/lib.rs`, `build.rs` and `tests/fixtures/` in this guide are relative to
`crates/hub/`. The guides in
`docs/`, the bundled skills in `skills/` and the editor schemas in `config/`
stay at the package root.

Checkout providers depend on configuration and foundation, never on Hub's
registry, manager, CLI or MCP server. Hub's `src/checkout/` owns registry source
selection, preparation retries, hooks and the `git_coordination.rs`,
`gate_coordination.rs` and `copy_coordination.rs` transactions. Provider APIs
take owned intents, receipts and filesystem observations; they neither admit
workspace requests nor write the registry. Receipt serde attributes and native
effect checks are part of the boundary.

Execution depends only on configuration and foundation. It owns the graph's
`Book`, `Execution` and `Instance` values and their transitions, plus frozen
native command inputs and effects. Hub retains registry admission and
transactions, generation plan/report publication, guard coordination, Compose,
secrets, hooks and CLI/MCP adapters. No `Engine` or full registry crosses this
boundary. Native command construction verifies the saved working directory and
executable identity before returning the child command.

Foundation's `records` module owns `Records`, `Indexed` and `Tag`, including
ordered serialization, first-touch tracking and lookup indexes. Hub and
execution implement classification for the record values they own. The
`test-support` feature shares scan counters and test-only helpers; execution's
same-named feature also exposes its native process fixtures to Hub's tests.

Foundation's recorder is shared by Hub and providers, including nested spans.
`src/interface/trace.rs` supplies command names and native process-birth metadata
when writing the report. The optional `mcp-errors` feature implements MCP Kit
pagination-error conversion for Hub; checkout alone does not enable it.
The checkout `test-support` feature shares disposable Git fixtures and the
thread-local Gate executable override with Hub's coordination unit tests. It
is enabled only as a development dependency. The provider pipe fixture lives
in `crates/hub-checkout/tests/fixtures/`; manager fixtures stay in Hub.

`cargo generate-lockfile` regenerates the package lockfile when dependency
changes require resolution; `cargo update --offline --package canonic-hub`
resolves only the changed package's graph from the local cache, and the same
command without `--offline` lets Cargo refresh the registry when a selected
release is not cached. `rustfmt --edition 2024 crates/hub/src/interface/cli.rs` formats
the named files and every module they declare in a separate file, so naming
`crates/hub/src/lib.rs` formats the whole crate.

`mcp setup` uses `canonic-agent-kit` for host codecs, ownership, review and recovery,
independently of runtime/workspace startup. `src/integrations/agent_setup.rs` and
`src/integrations/agent_setup/` hold Hub's options, policy and confirmation.

`crates/hub/build.rs` calls `canonic_mcp_kit::docs::build::embed_into` to validate and bundle the
Markdown guides under the package's `docs/`.
The shared helper tracks the docs tree for Cargo and writes the compressed
bundle to `OUT_DIR`. `src/interface/mcp/documentation.rs` embeds it with `include_docs!`
and adapts the shared documentation tools to Hub's result envelope. The
library prepares the bundle lazily in memory and reuses it across docs calls,
without reading a workspace or starting runtime resources. The `canonic-mcp-kit`
documentation guide describes the build and runtime contract.

## Release candidates

Run the **Hub Release** workflow on the public repository's `main` branch.
Provide the full commit SHA and the version in `packages/hub/crates/hub/Cargo.toml`.
The workflow uploads an archive for each x64 and ARM64 target on Linux, macOS
and Windows. Each archive contains the CLI, license notices and build metadata.
The workflow runs the extracted executable's `--version`, checks the Linux
archives against Ubuntu 22.04, and uploads SHA-256 checksums.

## Fast iteration

From this package directory:

```sh
cargo build --locked
cargo nextest run --locked -p canonic-hub-configuration --lib
cargo nextest run --locked -p canonic-hub-skills --lib
# Configuration filesystem/runtime adapter tests remain in Hub:
cargo nextest run --locked --lib 'configuration::'
# Select integration tests explicitly when needed:
cargo nextest run --locked --test integration 'selected_test_name'
```

`cargo build` uses Cargo's incremental development build, writing
`target/debug/hub`. It does not install a command or build a release. Pass
`--lib` with a substring filter to avoid unrelated integration and binary test
targets.
Use a real test name in the integration example; nextest fails when nothing matches.
Keep this package's `target/` directory between iterations; Cargo checks source
freshness on every run. Dependency, toolchain, profile and feature changes may
require a longer rebuild. Run the development executable directly to try edits. Use release builds
for performance measurements. Select completion/release verification categories
individually. Existing build, installation and acceptance commands retain their
behavior.

Install the same check tools used by the other Rust packages:

```sh
cargo install --locked cargo-nextest@0.9.146 cargo-deny@0.20.2 cargo-llvm-cov@0.9.1 cargo-insta@1.49.0 cargo-sweep@0.8.0
```

Opt-in acceptance campaigns, each run on its own from this package:

| Campaign | Command |
| --- | --- |
| Installed CLI and MCP setup preview | `cargo nextest run --locked --test integration --no-capture --run-ignored only installed_cli_and_new_mcp_session` compares the installed executable on PATH to its fresh server in a disposable project. It never applies setup. |
| Gate interoperability | `cargo nextest run --locked --test integration --run-ignored only -E 'test(workspaces::gate::)'` |
| Spec Kit | `cargo nextest run --locked --test integration --run-ignored only -E 'test(plugins::speckit_real)'` |
| Docker Compose | `cargo nextest run --locked --run-ignored only -E 'test(workspaces::runtime::compose) - test(workspaces::runtime::compose::proxy::)' --test-threads 1` |
| Browser gateway | `cargo nextest run --locked --run-ignored only -E 'test(workspaces::runtime::routing::browser_)' --test-threads 1` |
| Stacks and the maximum graph | `cargo nextest run --locked --run-ignored only -E 'test(workspaces::runtime::stacks) \| test(a_maximum_size_graph)' --test-threads 1` |
| Manager handover releases | `node scripts/check-handover-releases.mjs` |
| Workspace MCP with a pre-0.48 manager | `cargo nextest run --locked --test integration --run-ignored only --config 'env.HUB_TEST_HANDOVER_PREDECESSOR="/path/to/older/target/debug/hub"' workspace_mcp_launches_setup_entries_with_a_pre_048_manager` |
| MCP worker updates | `node scripts/check-mcp-updates.mjs` |
| Long-lived MCP prompts | `cargo nextest run --locked --test integration --run-ignored only human_input_lifetime_hub_answers_after_the_former_five_minute_limit` |
| Workspace agent parity with real hosts | [macOS Claude Code and Codex acceptance](#workspace-agent-parity) |
| Format 20 to current handover and MCP reconnect | `node scripts/check-mcp-updates.mjs --state-upgrade-from-20` |
| Format 19 to current handover and MCP reconnect | `node scripts/check-mcp-updates.mjs --state-upgrade-from-19` |
| Format 18 to current handover and MCP reconnect | `node scripts/check-mcp-updates.mjs --state-upgrade` |
| Format 17 to current handover and MCP reconnect | `node scripts/check-mcp-updates.mjs --state-upgrade-from-17` |
| Coverage | `cargo llvm-cov nextest --locked --workspace --exclude xtask --run-ignored all --test-threads 1 --fail-under-lines 90 --html -E 'all() - test(hub_proxy_connector_delivers_) - test(hub_proxy_reuses_) - test(hub_proxy_relays_) - test(workspaces::runtime::compose::proxy::managed::) - test(=workspaces::agent_parity::live::workspace_agent_tool_parity_real_hosts)'` |

Coverage requires at least 90% line coverage and writes the HTML report under
`target/llvm-cov/html/`.

## Workspace agent parity

Run the deterministic check from `packages/hub/` on macOS or Linux. It uses a
disposable Git project, a disposable home and Hub state, and fixture executables.

```sh
cargo nextest run --locked --test integration -E 'test(=workspaces::agent_parity::workspace_agent_tool_parity)'
```

The check uses `hub setup` at the project root and MCP `workspace_create`. It
requires the fixture's single MCP server and its hook in the native files of
both checkouts for Claude Code and Codex. It also checks that MCP `agent_start`
starts each fixture on macOS before publication and returns a terminal
handoff on other platforms. The fixture disables the default Hub MCP entry so the native listing
commands probe only the local test server.

Run real-host acceptance only after approval for the macOS host, the disposable
test account, and the two model API accounts. Use a dedicated macOS test login
or VM with no developer agent configuration or credentials in its keychain.
Install Claude Code and Codex CLI on its `PATH` and make `/usr/bin/python3`
available for the fixture MCP server. Supply `HUB_AGENT_PARITY_CLAUDE_TOKEN`
with a Claude Code OAuth token provisioned for the test account and
`HUB_AGENT_PARITY_CODEX_KEY` with an OpenAI API key provisioned for the test
account. Inject the values through the runner's secret environment. Codex
logs in through stdin and stores its credential in the fixture home. Claude
Code receives the test token through its environment.

```sh
cargo nextest run --locked --test integration --no-capture --run-ignored only -E 'test(=workspaces::agent_parity::live::workspace_agent_tool_parity_real_hosts)'
```

The fixture marks Claude Code onboarding complete and records trust for the
main checkout in both hosts. It leaves the fresh checkout's trust and both
checkouts' project MCP approvals unset. The test starts each kind through MCP
`agent_start`, requires a response to the startup prompt, and compares the
native `claude mcp list` and `codex mcp list --json` results against the main
checkout. It reports login, folder-trust and MCP-approval screens as failures
and stops the terminals. If a host lists the script by its absolute path, the
check resolves that difference against the checkout being inspected.

The test prints the disposable fixture directory before provisioning
credentials. Normal teardown removes that directory, including the project,
home, Hub state, and `home/.codex/auth.json`. A forced stop, including a runner
timeout that kills the test process, can skip teardown and leave the Codex
test key in that file. After a forced stop, verify the fixture processes have
exited, remove the printed directory, and rotate the Codex test key.

The focused test selection `-E 'test(workspace_agent_tool_parity)'` exercises
the native prompt and listing parsers on macOS without credentials or real
agents. In particular, the Codex "Trust this folder?" screen from issue #98 and
Claude Code's project MCP approval screen from issue #83 each fail the startup
check. These fixtures verify detection independently of a real-host run.

## Other acceptance campaigns

The long-lived prompt fixture runs legacy and modern stdio sessions in
disposable projects and waits once in parallel. Routine tests use controlled
scheduler time and short execution budgets.

The workspace MCP regression needs a pre-0.48 debug build that speaks IPC 23,
such as Hub 0.45.3. The standalone `hub-proxy-connector` binary is a
development entry point for the seeded relay. `cargo xtask install` installs
only `hub`. Hosted proxy acceptance runs separately from public coverage.

The manager handover campaign is macOS native acceptance. It builds one base and two
newer semantic fixture releases from a copied maintained source tree, keeps their
cache under `target/handover-releases/` and replaces an executable only inside a
disposable project. It verifies automatic selection from pinned installation
images, an older attached client, retained gateway traffic and successor stop
control through two upgrades.
The initial copied dependency build is slower than focused checks. These builds
share the current codecs; they do not certify historical published releases.

The focused macOS regression for a historical path refusal uses a compatible
historical debug build that still requires exact path equality, such as Hub
0.47.0. The fixture checks that the binary honors the test-owned user directory,
then copies it into a disposable installation and runs the newer CLI against the
pinned manager while a service is active.

```sh
cargo nextest run --locked --test integration --run-ignored only \
  --config 'env.HUB_TEST_HANDOVER_PREDECESSOR="/path/to/older/target/debug/hub"' \
  handover_legacy_pinned_manager_serves_new_cli_shell
```

The MCP worker update campaign independently builds three semantic fixture releases under
`target/mcp-update-releases/` and publishes them into a disposable installation.
It retains one real MCP connection through repeated native workers, legacy
confirmation deferral, a modern single-use confirmation retry and, on macOS,
a foreground service and manager attachment. For edits only to the fixture,
`node scripts/check-mcp-updates.mjs --reuse` reuses those existing binaries. Implementation,
dependency or resident-contract changes require the default fresh builds.
The focused `mcp_updates` integration filter also checks ordinary native
dispatch, cancellation/progress, a lost effect reply, unread worker output,
startup selection races and authenticated owner loss. Debug-only fault controls
require `HUB_TEST_MCP_FAULTS=1` and a test-owned `HUB_TEST_USER_DIR`; release builds
contain no active barriers. Fixtures own their installation, user
root and project; they never update the developer's installed command.

The macOS format-upgrade campaign builds two independent fixture binaries, one
for the selected source format (17, 18, 19 or 20) and one for the current format.
It exercises deferral with a detached service and with a foreground execution,
conversion after the runtime settles, and recovery through a new MCP connection.

The focused `handover::failures` fixtures use debug-only, attempt-bound barriers
inside fixture-owned state. They run with real native births and signals;
post-fence loss tests wait for the actual planned-loss deadline. Release builds
contain no active barriers. Browser acceptance uses disposable headless Chrome
profiles, including one page kept open across two replacements; it never opens
the user's browser profile.

Individual checks, run from `packages/hub/`:

```sh
cargo fmt --check
cargo clippy --locked --workspace --all-targets
cargo nextest run --locked --workspace --exclude xtask
cargo test --doc --locked --workspace --exclude xtask
cargo doc --locked --no-deps --document-private-items
cargo deny check
```

`cargo build --release --locked` builds the release binary without installing
it. `cargo xtask install` builds and installs `hub` into `~/.local/bin`;
`--prefix DIR` changes the installation root. It publishes the immutable image
and bounded MCP update receipt after installation and macOS signing. In-use
images are retained while frontends, workers or managers can re-execute them;
a later installation collects unused images. Cargo options after `--` reach
`cargo install`, such as `cargo xtask install -- --offline` when the locked
dependencies are cached.

The root manifest's `[workspace.lints]` levels, which `canonic-hub` inherits, deny unsafe code outside narrow native adapters (Seatbelt,
volume UUID, `clonefile` and tagged socket metadata) and enable pedantic Clippy,
`unwrap_used`, `mod_module_files` and `unreachable_pub`. Doc links to missing
or private items are denied. `clippy.toml` permits unwraps in tests.
`.config/nextest.toml` reports all failures and terminates a slow test after
four 30-second periods. `deny.toml` checks advisories, licenses and sources.

Runtime integration tests share `tests/integration/main.rs` and use
assert_cmd and predicates. assert_fs and proptest support filesystem fixtures
and property tests.
Add tests for actual behavior rather than scaffold or documentation text.

Unix integration tests require Python 3 on PATH as `python3`. The MCP setup
terminal test invokes the shared agent-setup PTY fixture with Python's standard
library to exercise confirmation, installation, repeat setup and removal in
disposable agent settings. It requires native host access for PTYs and child
processes.

The configuration language lives in `crates/hub-configuration/src/`; its typed
models generate editor schemas. `src/features/configuration/files.rs` in the
product crate retains loading, starter writes and ignored-file approval checks.
Language tests and their configuration fixtures belong to the language crate;
filesystem/runtime adapter tests remain in Hub. From this package,
refresh artifacts after model/schema changes:

```sh
cargo xtask schema
```

Schema-consumer tests compare shipped/generated artifacts and validate actual
instances. Semantic rules such as cycles/resource references remain Hub checks
in addition to JSON Schema validation.

Workspace tests include real private Unix sockets, concurrent CLI processes and
manager termination/restart in owned temporary projects. Debug builds read
`HUB_TEST_USER_DIR` in place of `~/.hub/`, so manager endpoints of test projects
stay in a test-owned folder; release builds ignore it. On Unix,
`hub setup --scope user` then uses `HOME` as the home folder and refuses the
account's real one, so set both variables. It also refuses `CODEX_HOME` and
similar variables that point into the real home. Run these tests with native
host access. `.cargo/config.toml` gives every test a short `TMPDIR` and empties
the variables a hosting Hub session sets, so the suite also runs from a Hub
terminal or agent. A debug `hub` started outside Cargo still inherits them;
run it with `env -u _HUB_SESSION_OWNER`. Nextest runs four tests concurrently;
acceptance tests create their own concurrent clients to exercise actual
registration races.

Docker acceptance is opt-in through its campaign and required for Compose
changes. It uses the explicit `desktop-linux` context, Docker Compose and
Linux containers. Recorded native acceptance used Compose 5.5.1; the adapter
validates resolved models without requiring that version. The fixtures acquire
`busybox:1.37.0` and `traefik:v3.7.15`,
build disposable images, and remove only their verified containers, networks and
volumes. Image/build caches remain borrowed. Run this campaign separately from
other process-heavy suites.

The opt-in offline model fixture uses installed Compose without contacting an
engine or starting containers:

```sh
cargo nextest run --locked --lib --run-ignored only installed_compose_resolves_auxiliary_inputs
```

It checks includes with their own interpolation defaults, extends, service env
files and private secrets/config snapshots. The saved model must still resolve
after the original auxiliary files are removed.

Gateway fixtures use real loopback listeners, Node fixture servers and raw
WebSocket clients in the default suite. Browser acceptance is opt-in through
its campaign: it drives Google Chrome at its standard macOS location in
disposable headless profiles over the DevTools protocol, using
`tests/fixtures/routing/browser.mjs`. Full coverage includes the Docker and
browser fixtures and requires both prerequisites.

Stack acceptance is opt-in through its campaign. It runs the
[representative stack](docs/stacks.md) in disposable workspaces, which needs installed
PHP and `rustc`, plus the Docker prerequisites above for its hybrid configuration. The
same target runs the maximum-size graph test, a 128-service configuration of guarded
processes. A narrower nextest filter selects one named case within a campaign.

Listener attribution keeps its one-second native socket-inventory budget and Docker calls keep
their ten-second budgets. On a heavily loaded host these can expire and refuse
startup safely; run campaigns with one test thread on a quiet host rather than
changing budgets.

Git fixtures use installed Git and disposable repositories/worktrees. The
fixtures pin Git's global configuration to `tests/xdg/git/config`. Hub uses the
test-owned `HUB_GIT` launcher in `tests/xdg/git/run.sh` to select that file after
scrubbing `GIT_*` variables. Runtime services and host tools inherit HOME.
The fixture configuration disables detached Git maintenance. Native acceptance
currently uses Git 2.56.0 on Darwin x86_64; capability refusals and
the selected flag floor are documented in [Git worktrees](docs/checkouts.md).
Recovery tests retain receipts at provider boundaries and exercise actual Git
administration failures without touching developer repositories or projects.

Process-runtime acceptance currently runs on Darwin x86_64. It exercises real
process groups, birth identities, descendants, readiness listeners, concurrent
finite commands, cancellation, forced cleanup, manager loss and log rotation in owned
temporary projects. Other hosts refuse native execution until their identity
adapter has native acceptance. The macOS adapter uses libproc; Unix signal and
guard handling use nix and signal-hook. Guards and test managers are reaped by
their fixture owners; no developer project or unowned process is a cleanup target.

Review the package diff and run a scoped `git diff --check`.

## Find where a command spends its time

Set `HUB_TRACE=1` on any `hub` call to print, when it exits,
how long each phase took and how often it ran:

```sh
HUB_TRACE=1 hub workspace show -w acme
```

The report starts with total elapsed time and the Hub PID, then lists `time`,
`calls` and `phase` columns, followed by any `counts`. Only phases exercised by
that process appear. An offline status read can show `state.snapshot`,
`journal.replay` and `registry.validate`; a request to a running manager shows
`ipc.request` instead. Timings, counts and nesting depend on the selected path.

Nested phases are indented under the phase that ran them, and a phase's time
includes its nested phases. `state.snapshot` reads the workspace registry; a second
read in the same command reuses the first while nothing was committed, so it
has no `journal.replay`. The journal is compacted once the deltas after its
opening checkpoint outgrow that checkpoint and 1 MiB, so `journal.bytes` stays
within about twice `journal.registry_bytes` in old project state. `spawn <program>` names a
subprocess Hub started; long-lived helpers and supervised programs are counted
without timing their lifetime as a spawn phase. A session's program runtime is
not a separate trace phase. Standard output and the exit status do not
change. Set `HUB_TRACE` to an absolute file path instead to append one JSON
line per Hub process, including a manager or guard the command starts. The
path must name a regular file; a FIFO or other special file receives nothing.

For shell startup, use the same absolute trace path when starting the manager
and opening the shell. The client times admission and terminal connection. The
manager times guard authorization, and the guard times receipt publication and
PTY attachment. The terminal helper writes its own report just before the
application's sandbox and exec, so its `us` ends before shell initialization.
In a JSON report, `started_at_unix_us` anchors the process clock, which starts
before argument parsing, and on macOS `before_main_us` is how long the process
existed before that clock started, from its spawn through program loading. Add a phase's
`first_start_us` or `last_end_us` offset to compare its boundaries with another
process. Multiple calls contribute their first and last boundaries and their
total `us`. The trace setting stays private to Hub's processes.

Costs that grow with history or size only show on state built up by real use.
`tests/fixtures/scaling/aged-project.sh` builds a project with ordinary Git workspace
worktrees and aged project state with recorded commands;
The [scaling fixture guide](crates/hub/tests/fixtures/scaling/README.md) describes it.
The scaling tests (`cargo nextest run --locked --test integration scaling`)
compare traced commands on fresh and aged project state.

## Individual Rust verification

Run Rust verification categories individually and select only those needed for
the workspace. A request for tests does not also request formatting, lint,
doctests, API docs, dependency auditing or coverage. Clippy also type-checks
every target. Name the selected commands before running them; there is no
aggregate Rust check command. `cargo doc` generates browsable HTML API
reference in `target/doc/`; `cargo test --doc` executes Rust documentation
examples. Run either as its own explicit category. Rustdoc can recheck
dependencies even with `--no-deps`, which only suppresses their generated
reference pages. Keep Cargo caches between runs.

| Category | Command from this package |
| --- | --- |
| Apply formatting | `cargo fmt` |
| Verify formatting | `cargo fmt --check` |
| Strict Clippy and type checking | `cargo clippy --locked --workspace --all-targets` |
| Tests | `cargo nextest run --locked --workspace --exclude xtask` |
| Documentation examples | `cargo test --doc --locked --workspace --exclude xtask` |
| API reference HTML | `cargo doc --locked --no-deps --document-private-items` |
| Dependency audit | `cargo deny check` |
| Free disk space | `cargo sweep --time 3` (from cargo-sweep), while no build or test uses `target/` |

## Spec Kit adapter verification

`src/features/plugins.rs` defines the adapter contract and compiled registry. Each plugin
has its own file under `src/features/plugins/`, starting with `speckit.rs`. Shared modules
there own configuration, binding/context orchestration and durable operations.
Reader guides follow the same per-plugin organization under [plugins](docs/plugins/README.md).

`cargo nextest run --locked --lib plugins` covers the compiled adapter boundary,
configuration, content binding and operation invariants. Use
`--test integration` instead of `--lib` for CLI execution, review gates, uncertain
outcomes, disabled recovery and check evidence using the deterministic native
tool fixture. Runtime fixtures need host access for child processes and IPC.

`cargo nextest run --locked --test integration --run-ignored only -E 'test(plugins::speckit_real)'`
opts into Spec Kit 1.3.1 acceptance with the `specify` on `PATH`, or the one
`HUB_TEST_SPECIFY=/path/to/specify` names,
in disposable directories. It initializes the native Codex integration, runs a
shell-only workflow, preserves a review gate, resumes the same native run without
repeating steps, applies reviewed Hub setup/sync while preserving Spec Kit skills,
and upgrades native assets while preserving Hub MCP entries.
It invokes no agent/model and uses no user project. The selected CLI and its
initialization prerequisites must already be installed; initialization may read
upstream assets. This fixture is separate from live agent and managed Git/Gate
acceptance.

## Gate checkout integration

`canonic-hub` builds independently of Gate. Its optional Gate provider invokes
the installed CLI's `worktree add`, `worktree list`, `worktree status`,
`worktree remove`, `status` and batch `explain` commands with JSON results.
Gate owns repository policy, native locking and its own retained preparation.
Hub owns workspace registration, copy patterns, runtime resources and cleanup choices.
Failure tests use a disposable CLI fixture. On macOS,
`cargo nextest run --locked --test integration --run-ignored only -E 'test(workspaces::gate::)'`
runs acceptance against the installed Gate CLI in temporary two-repository workspaces
with isolated Git configuration and an owned Hub project and manager. It covers
creation, copied files, guarded Git writes, cleanup across manager restart,
pre-existing branches and preservation of dirty/staged source files. Run it
only when installed-Gate acceptance is requested; it is separate from ordinary
tests, browser and Docker acceptance. Neither suite imports Gate or opens user
projects. Branch cleanup and sandbox setup use public Git entries reported by
Gate; missing public capabilities refuse instead of deriving private paths.

## Managed MCP integration development

`src/integrations/mcp_options.rs` dispatches `config`, `host` and the `mcp` CLI groups.
`src/integrations/agent_config.rs` and `agent_config/` own agent configuration: the `.hub/`
layout (`layout.rs`), strict YAML (`yaml.rs`) and schemas (`model.rs`),
discovery, source capture (`sources.rs`), resolution with provenance
(`resolve.rs`), privacy, connection identity and credential references
(`identity.rs`), conversion, initialization, catalog probes (`probe.rs`),
publication with receipts and journals (`publication/`) and the CLI frontend
(`commands.rs`). `src/integrations/hosts.rs` exposes Agent Kit's shared host
catalog and native entry encoder to both the publisher and `agent_setup`.
Agent Kit also supplies the native skill renderers, tool permission formats,
CLI adapters, terminal observers and relay protocols. Hub owns the workspace
and process lifecycle, review decisions, and durable receipts.
[Connection Kit](../connection-kit/README.md) owns native credential access,
OAuth exchanges and bearer challenge parsing. Hub supplies its own credential
service name, HTTP configuration and session records. `src/integrations/mcp_auth.rs`
and `mcp_auth/` own the refresh schedule, login policy and
loopback HTTP passthrough (`integrations/mcp_auth/passthrough/`: the local authorization
server agents log in to, request forwarding and the same-user peer check),
local grants, the `hub mcp auth headers` helper and the per-user credential
manager on Supervisor Kit. `src/integrations/mcp_config.rs` and `mcp_config/` own passthrough
entries, including reading earlier stdio bridge entries. They use Agent Kit's
native configuration and login helpers. `src/integrations/mcp_project.rs` owns bounded project file publication, flushes
and writer leases. `src/integrations/native_client.rs` names the clients app provisioning
supports; `src/interface/console.rs` owns guided prompts. `src/integrations/app_creation.rs` and
`app_creation/` coordinate Slack review, checkpoints, HTTP requests and native
OAuth handoffs, and publish through `agent_config`.

The credential manager is separate from each project's runtime manager:
stored logins keep it alive, and draining it finishes requests in flight.
Its controls are `hub mcp auth manager status|stop|drain`. Tests use
`HUB_TEST_*` overrides for temporary resources, a memory/file credential store
and a simulated browser. Release builds ignore those overrides. Integration
fixtures under `tests/integration/mcp_fixtures/` own authorization and MCP
listeners; the app fixtures use native-command and PTY substitutes.
They create no live Slack apps and do not establish native OAuth acceptance.

Run focused cases with `cargo nextest run --locked --lib mcp_auth::` or
`cargo nextest run --locked --lib app_creation::`. Use `--test integration`
instead of `--lib` for executable/manager/terminal cases.
These fixtures need host access for listeners, PTYs and child-process signals.
On Windows they exercise native TCP peer ownership, private directory ACLs,
manager startup, login, forwarding and shutdown. To exercise the real Windows
Credential Manager with uniquely scoped fixture entries, run the first
command from `packages/connection-kit/` and the second from `packages/hub/`.

```sh
cargo nextest run --locked -p canonic-connection-kit-store --lib --run-ignored only native_credential_store_round_trips
cargo nextest run --locked --test integration --run-ignored only windows_credential_manager
```

The store fixture checks large-token chunking, replacement and deletion. The
manager fixture logs in, drains and restarts the manager, reuses the stored
login, then logs out to delete its credentials. Both clean up their own entries.
Run the real-store fixtures in a signed-in Windows user session. An SSH logon
can return `ERROR_NO_SUCH_LOGON_SESSION` even while that user's desktop has
an available Credential Manager store.

`node scripts/check-auth-handover.mjs` builds a base and two successor binaries and runs
the native auth-manager continuity and failure fixtures with a private RAM vault.
On Unix the builder makes its copied executable images owner-only, so a group-writable
development umask does not make them fail candidate-security validation.
After those builds, rerun one scenario without rebuilding the images:

```sh
node scripts/check-auth-handover.mjs --reuse --filter auth_handover_independent_releases_keep_one_transport_and_existing_grants
```

Historical readers use a separate fixture:

```sh
node scripts/check-auth-historical.mjs /absolute/path/to/historical/target/debug/hub
```

Build the selected historical source and its matching kit revisions unchanged in
an isolated directory. This check expects Hub 0.37.0. Use its debug build so its
fixture-home override remains active. An installed release ignores that override
and must never be used for this fixture. It checks protocol refusal and record
migration/downgrade separately from current-codec semantic-release continuity.

`node scripts/check-auth-handover.mjs --reuse --store` reuses the three images with dedicated native
credential entries, mock OAuth/MCP endpoints and successor logout. It requires
explicit acceptance scope for the host's real store. The native chunking unit
fixture above also runs on macOS and Linux. These checks do not contact live
OAuth providers or install Hub.
On macOS, this check signs the fixture images with one stable development
certificate and one fixture identifier before touching Keychain entries.
`SIGN_IDENTITY` selects the certificate fingerprint; an available Apple
Development identity is the default. Missing or failed signing stops the test
before login, so a new ad-hoc identity cannot turn the acceptance into repeated
Keychain approval prompts. Signing changes only the disposable fixture images.

`HUB_TRACE=/absolute/path/startup.jsonl` records nonsecret startup phases for
session-ownership transfer, writer acquisition, credential loading, transport
startup/adoption and client readiness. Use a fixture-owned trace path when
investigating readiness delays; the helper retains its original ten-second
budget regardless of tracing.

Windows MSVC builds reserve a 2 MiB main stack for the executable's Clap
command-tree construction. The default 1 MiB reservation overflows in debug
startup; worker threads retain Rust's own stack settings.

## Install a local build

Name a local build by setting `CANONIC_DEV_VERSION` to the next release's
version with a `-dev.N` suffix, such as `0.85.0-dev.1` after 0.84.0:

```sh
CANONIC_DEV_VERSION=0.85.0-dev.1 cargo xtask install
```

The build reports that version and no tracked file changes. Raise `N` for each
build you install: running MCP servers and managers move only to a newer
version. `0.85.0-dev.2` is newer than `0.85.0-dev.1` and older than `0.85.0`.

`cargo xtask install` uses the company signature on macOS and Linux when
signing is configured. Set `CANONIC_MACOS_SIGNING_IDENTITY` to the full Canonic
Inc. Developer ID Application name on macOS. On Linux, install Cosign 3.1.3 or
newer and set the Azure Key Vault URI in `CANONIC_LINUX_SIGNING_KEY` and the
independently trusted public PEM in `CANONIC_LINUX_SIGNING_PUBLIC_KEY`. The
installer verifies the signature before replacing the installed binary and
stops if signing fails. `--company-signed` requires a signature; `--unsigned`
installs without it.

Without the company signature, on macOS it uses an available Apple
Development identity to preserve Keychain grants across rebuilds, otherwise ad-hoc signing.
`--sign-identity ID` selects an explicit signing identity instead of either.
If signing with the selected identity fails, installation reports that failure.
Unlock or repair the signing key, or use `cargo xtask install --sign-identity -`
to choose ad-hoc signing; rebuilding with an ad-hoc signature can prompt for
Keychain access again.
