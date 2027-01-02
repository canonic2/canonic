# Development and checks

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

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
| Focused tests | `cargo nextest run --locked -p canonic-agent-kit-registration --all-features --lib ownership_conflicts` |
| Documentation examples | `cargo test --doc --locked --all-features` |
| API reference HTML | `cargo doc --locked --all-features --no-deps --document-private-items` |
| Dependency audit | `cargo deny check` |
| Archive contents | `cargo package --list --locked` |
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

Run `node --test crates/agent-kit/tests/workflow-source.test.mjs` with
Node 26 for TypeScript reloads, nested dependencies, cancellation and
source limits. To pass two revisions from the embedded loader to the
Rust store, set `AGENT_KIT_LIVE_RUNTIME` to the absolute Node 26 executable
and run `cargo nextest run --locked -p canonic-agent-kit --features relay --test hosted --run-ignored only a_reloaded_helper`.
Both checks use temporary trees with local files and no model calls.

Use the package's unoptimized development profile for routine tests. Cargo's
test profile inherits its optimization settings. Optimizing dependencies
adds substantial compile time on a fresh target for a small saving on a warm
test run. When investigating a slow test, compare its time in the full suite
with a focused run before profiling it. Assess any profile change using
warm test runs, incremental rebuilds and fresh-target builds.

[Registration tests](crates/agent-kit-registration/src/tests/) group cases by behavior.
The [shared fixtures](crates/agent-kit-registration/src/tests.rs) create isolated contexts,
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
foldhash (Zlib), option-ext 0.2.0 (MPL-2.0), encoding_rs (BSD-3-Clause),
ring and untrusted (ISC), zstd and zstd-safe (BSD-3-Clause), and
zstd-sys (BSD-2-Clause and BSD-3-Clause).

The `opencode-ai` feature selects the upstream SDK's provider and media
groups, catalog and experimental APIs. Its Bedrock provider pulls in ring
and a second line of getrandom and windows-sys. Keep the SDK's default
network features off. Verify the scoped inventory and in-memory transport
with `cargo nextest run --locked -p canonic-agent-kit --features opencode-ai --test opencode_catalog`.

[Agent Kit documentation](docs/README.md) covers using the library.

## Check a server operation catalog

To check the JavaScript client, install `@opencode/client@2.7.0` under
an isolated fixture directory. Run
`node crates/agent-kit/tests/opencode-client.test.mjs /absolute/path/to/fixture`.
The client uses an in-memory HTTP transport with synthetic session and
event responses. It needs no credentials or listening server.
Append the absolute path of `tests/opencode/operations.json` or the
corresponding 2.7.0 OpenAPI document to verify the mapping for all 216
operations. The test checks the
exact exceptions and dispatches representative calls. Method resolution
alone cannot confirm that the server accepts them.

For a real plugin runtime check, prepare an isolated dependency directory
with `effect@4.0.1` installed in its local `node_modules`. Run
`node crates/agent-kit/tests/opencode-effect.test.mjs /absolute/path/to/fixture`
from this package. The test starts two Node processes and exercises setup,
scoped event delivery, tool validation, callbacks and finalizers. To use
the published plugin constructor, install `@opencode/plugin@2.7.0` and its
matching `effect@4.1.0` in a separate fixture and append `--opencode` to
the command. Neither mode requires a provider or network client. For the Rust host run
`cargo nextest run --locked -p canonic-agent-kit --features sessions,relay --test opencode_plugin_events`.

For local conversation handling run
`cargo nextest run --locked -p canonic-agent-kit --features opencode-images --test opencode_compaction --test opencode_inputs --test opencode_attachments`.
The fixtures use in-memory histories, authorized snapshots and synthetic
images. The optional decoder enables PNG, JPEG, WebP and GIF only.

For tool history and model compatibility run
`cargo nextest run --locked -p canonic-agent-kit --features opencode --test opencode_tool_updates --test opencode_compatibility --test opencode_planning --test opencode_reasoning`.
The provider suite checks the same reasoning cases against the
published package and inspects synthetic HTTP requests.

For Git origins and workspace resolution run
`cargo nextest run --locked -p canonic-agent-kit --features opencode-projects --test opencode_identity --test opencode_remote_projects`.

For the in-memory transcript index run
`cargo nextest run --locked -p canonic-agent-kit --features opencode-search --test opencode_search`.

For tool behavior run
`cargo nextest run --locked -p canonic-agent-kit --features opencode-web,opencode-execute --test opencode_web --test opencode_execute`.
The optional JavaScript runtime compiles QuickJS with a native C compiler.
The fixtures use local source strings and host-provided responses with
no external network or account. They cover per-call authority, simultaneous
requests, time limits, redirect approval and bounded retention.

Use a trusted local OpenAPI 3.1 JSON document supplied for the selected
OpenCode server version. From this package run
`cargo run --locked -p canonic-agent-kit --features opencode --example opencode_routes -- /absolute/path/openapi.json`.
The example prepares each method and path with sample parameters, then checks
inbound operation identity and captures. It performs no network requests.
For the full document with V2 events, RPC, space sync and account schemas,
run `cargo run --locked -p canonic-agent-kit --features opencode,relay --example opencode_routes -- /absolute/path/openapi.json --contracts`.
This compiles each JSON or empty-response operation contract and reports
binary and streaming operations separately. It checks selected request,
response and event samples against local JSON Schema definitions without
contacting a server.

For a local Pi CLI with offline RPC and session forking, use
`cargo run --locked -p canonic-agent-kit --features relay,sessions --example pi_offline -- /absolute/path/to/node /absolute/path/to/pi/dist/bundle/cli.js`.
Supply trusted local executables. The example uses an empty temporary
home, synthetic Pi v3 files, no tools, no project context and no
provider requests. It checks full and historical copies with the
source child still running, then reopens both copies in the new workspace.
It also checks rollback on the original process, reopening the result,
switching back to the original, cloning and starting an empty session.
The last child loads the local extension and a same-named prompt template
for one command. It checks the command list, menu precedence, extension
arguments and history boundary, then declines a fork through a native
extension dialog and verifies the original session.

For the request hook, run
`cargo run --locked -p canonic-agent-kit --features relay,sessions --example pi_extension -- /absolute/path/to/node /absolute/path/to/pi/dist/index.js`.
Use a trusted local Pi SDK. It loads the generated extension in an empty
temporary profile and dispatches synthetic request payloads through the
SDK's extension runner. It does not start a model or contact an endpoint.

To exercise real file search, set `AGENT_KIT_TEST_RIPGREP` to a trusted
absolute ripgrep executable. Run
`cargo nextest run --locked -p canonic-agent-kit --features opencode,sessions --test opencode_tools --run-ignored only isolated_ripgrep_search`.
The test creates and searches a temporary directory and needs child process
and signal support.

On Unix, `cargo nextest run --locked -p canonic-agent-kit --features opencode,sessions --test opencode_sdk`
exercises the embedded and network SDK bridges with a private Node fixture.
It starts no server. For separately authorized offline macOS verification,
select an absolute runtime with `AGENT_KIT_LIVE_RUNTIME` and an absolute
reviewed SDK entry module exporting `OpenCode` with `AGENT_KIT_LIVE_SDK`.
Both and their dependencies must be outside the home directory. Record
their versions and run
`cargo nextest run --locked -p canonic-agent-kit --features opencode,sessions --test opencode_sdk --run-ignored only isolated_embedded_session_persists_across_private_sdk_hosts`.
The isolated case reopens a session in a second embedded host, with a
private project, no prompt and outbound connections denied.

For the offline Claude fork case set `AGENT_KIT_LIVE_RUNTIME` to an
absolute Node 26 executable and `AGENT_KIT_CLAUDE_SDK` to a reviewed
`@anthropic-ai/claude-agent-sdk/sdk.mjs` with `forkSession`. On Unix run
`cargo nextest run --locked -p canonic-agent-kit --features relay --test claude_fork --run-ignored only`.
The fixture uses Node permissions, a synthetic parent and two disposable
profiles. It runs local fork and read operations without a model query.

Set `AGENT_KIT_COPILOT_SDK` to the absolute path of the reviewed
`@microsoft/copilot-sdk` entry module (`dist/index.js`). Run
`node --test crates/agent-kit/tests/copilot-sdk.test.mjs`. The fixture
uses the SDK's JSON-RPC dependency and a private loopback peer with an
ephemeral connection token. It starts no CLI and uses no GitHub login.
An unset path skips the tests.

On macOS, to run Copilot against a scripted loopback model, additionally
select absolute paths to Node in `AGENT_KIT_LIVE_RUNTIME` and the matching
`copilot-runtime` in `AGENT_KIT_LIVE_BINARY`. All three installations must
be outside the home directory. Run
`cargo nextest run --locked -p canonic-agent-kit --features relay,sessions --test processes --run-ignored only offline_copilot_child_follows_the_later_parent_turn`.
It uses a disposable project and home with one allowed loopback port.

Run `node --test crates/agent-kit/tests/cursor-turns.test.mjs` for local
turn handling with a controlled SDK peer. For native store interoperability,
set `AGENT_KIT_CURSOR_MODULES` to the absolute directory containing a
reviewed `@cursor/sdk` installation's `dist/esm/index.js` and `sqlite.js`
(the `dist/esm` directory itself). With Node 24, run
`node --test crates/agent-kit/tests/cursor-sdk.test.mjs`. It uses temporary
SQLite data and no model request. An unset path skips these cases.

To check the Muse Session Protocol helper, set `AGENT_KIT_MUSE_SDK` to the
absolute path of a trusted `@muse-code/sdk` entry module and run
`node --test crates/agent-kit/tests/muse-sdk.test.mjs`. The suite uses the
SDK's real connection with a private in-memory peer. It starts no provider,
sends no model request and skips the cases when the entry is unset.

For a selected standalone Codex macOS binary, set `AGENT_KIT_LIVE_BINARY`
to its absolute path and use
`cargo nextest run --locked -p canonic-agent-kit --features codex-mcp,sessions,history-zstd --test processes --run-ignored only --success-output immediate installed_codex_`.
Use a Node runtime outside the user home. These cases run in temporary
profiles with outbound access denied and the original home hidden except
for the selected binary. They check signed-out status, a refused quota
probe, model paging, native settings, local skills and MCP through a new
ephemeral thread. They send no turn or login request.

For archive recovery and history import only, use the same binary with
`cargo nextest run --locked -p canonic-agent-kit --features codex-mcp,sessions,history-zstd --test processes --run-ignored only --success-output immediate installed_codex_restart_`.
These cases archive threads in temporary profiles. One restarts the
app-server and checks the archived index and recovery calls. The other
injects two synthetic messages and reads the archived file after exit.
Neither starts a model turn.

For a standalone Antigravity CLI on macOS, set `AGENT_KIT_LIVE_BINARY`
to the absolute path of the trusted `agy` executable and run
`cargo nextest run --locked -p canonic-agent-kit --features relay,sessions --test processes --run-ignored only --success-output immediate installed_provider_negotiates_in_an_empty_offline_profile`.
The handshake uses a temporary profile with the original home hidden
except for the binary. It denies outbound connections, sends no login
or prompt, and reports the parsed version and capability flags.

For an offline Claude ACP handshake on macOS, set `AGENT_KIT_ACP_MODULE`
to an absolute path to a reviewed `@agentclientprotocol/claude-agent-acp`
`dist/index.js` outside the home directory. Version 0.120.1 supports
both protocol settings. Run
`cargo nextest run --locked -p canonic-agent-kit --features relay,sessions --test processes --run-ignored only --success-output immediate installed_claude_acp_negotiates_and_lists_empty_local_sessions`.
The test uses a new profile for each negotiation. It offers v2 to an
auto-selecting peer and a v1-only peer, lists local sessions, then
closes the pipe. No sign-in or model request is made.

For the native Claude Code stop check on macOS, point
`AGENT_KIT_LIVE_BINARY` at a trusted standalone executable and run
`cargo nextest run --locked -p canonic-agent-kit --features relay,sessions --test processes --run-ignored only --success-output immediate offline_claude_stops_one_native_background_command`.
The disposable sandbox permits a private loopback model fixture. It
requests only a foreground `sleep 12` command. The test moves the tool
to the background and checks the native stop response and outcome on
the same stream.

For offline sessions, install the adapter with its matching native Claude
Agent SDK binary for this host. Run
`cargo nextest run --locked -p canonic-agent-kit --features relay,sessions --test processes --run-ignored only installed_claude_acp_opens_with_an_offline_stdio_mcp_server`
with the same `AGENT_KIT_ACP_MODULE`. The test opens disposable v1 and v2
sessions with a local stdio MCP server. It resumes the active v2 session
with a different server. Each server must receive a tool listing request.
The fixture records only a fixed marker. No model prompt is sent.

Run the ACP extension fixtures with
`cargo nextest run --locked -p canonic-agent-kit --features opencode,relay,sessions --test opencode_acp`.
The Unix fixture launches Node over private pipes. For a separately
authorized macOS offline check, point `AGENT_KIT_LIVE_BINARY` at a trusted,
standalone OpenCode executable. Record its version. Use a disposable
host where the child may connect to local TCP listeners. Set
`AGENT_KIT_LIVE_ACP_LOOPBACK=1` for
`cargo nextest run --locked -p canonic-agent-kit --features opencode,relay,sessions --test opencode_native --run-ignored only isolated_opencode_acp_session_survives_process_replacement`.
This check needs host access to Seatbelt and child signals. OpenCode
selects an ephemeral port for the private server behind its stdio ACP
protocol. The test permits TCP loopback and denies other outbound
connections. It supplies a synthetic provider and a private configuration,
creates and deletes temporary sessions and hides the original home
except for the executable if installed there. It sends no model prompts.

The separate ignored case
`prompt::isolated_opencode_acp_turn_replays_cancels_and_resumes`
requires the same disposable environment and `AGENT_KIT_LIVE_RUNTIME`
outside the home directory. It launches the local streaming model in
`tests/fixtures/opencode-model.mjs` with outbound access denied. A fresh
token authorizes synthetic prompts over TCP loopback. The case checks
context visibility, the project instruction, usage, private history
replay, cancellation and a subsequent turn on the same session.

With those same settings, run
`content::isolated_acp_resolves_resources_and_images` and
`content::isolated_acp_lists_commands_and_routes_slash_input`.
The former creates two local text files and a PNG in the private project.
The latter checks command discovery, an unknown slash prompt and a
skill invocation. Run `content::isolated_acp_command_supersedes_the_same_named_skill`
to verify expansion in the next model input and exclusion of the shadowed
skill's content. The model checks the
received content without printing requests. Test its refusal cases alone
with `node --test crates/agent-kit/tests/opencode-model.test.mjs`.

Use the same setup for `content::isolated_acp_permission_diffs_and_saved_grants`
and `content::isolated_acp_question_includes_reviewed_custom_choices`.
The permission case accepts only a single expected change in the temporary
project. Check the files after allowing once, rejecting, saving a grant
and using it again. The question case submits two synthetic answers
and checks the tool result on the private provider. Run
`content::isolated_acp_cancel_keeps_a_sibling_permission_live` to open
two sessions on one pipe. Wait for both diffs, cancel the first prompt,
check its final response, then grant the second edit once. Only the
second file should appear.

### OpenCode offline CI

The offline runner also prepares four macOS arm64 formatter binaries
from SHA-256-pinned release archives. The optional
`AGENT_KIT_LIVE_FORMATTERS` directory must be the canonical `probes`
sibling of `AGENT_KIT_LIVE_PAGES`. Only enable this on a disposable
machine with the reviewed releases listed in `tests/opencode/native/formatters.mjs`.
The SDK case runs help commands inside its existing offline sandbox.

The Agent Kit pull request job `Test / OpenCode offline` uses a fresh
Apple Silicon VM. It installs the lockfile in `tests/opencode/native`
outside the home directory, with lifecycle scripts disabled. It selects
the standalone OpenCode 2.7.0 executable and Bun 1.3.14 directly from
their platform packages. The SDK entry re-exports the installed
`@opencode/sdk` host. Neither executable needs a global install.

The job runs the isolated SDK and ACP cases above and
`server::isolated_server_with_local_session_routes`. The latter uses
an ephemeral authenticated loopback listener. Set `AGENT_KIT_LIVE_PAIR=1`
only on a disposable host to include one JSON pairing and a second
identity check. Keep HTTP tracing disabled. Discard the code, token and
server state with the test. It also checks the refusal to fork empty history and
records an agent change before forking. The SDK test supplies a private
database file. Each restart test reopens a session after replacing the
process. Each child has a private profile under Seatbelt. The ACP, CLI
and client MCP children can connect to local TCP ports. The SDK and foreground server children
have no outbound access. No provider account is involved.

The case `cli::isolated_cli_resumes_exports_and_restores_a_private_session`
requires the disposable host, `AGENT_KIT_LIVE_BINARY`, `AGENT_KIT_LIVE_RUNTIME`
and `AGENT_KIT_LIVE_CLI_LOOPBACK=1`. It uses a private model and temporary
profile for a literal prompt, continuation over stdin, filtered export,
deletion and import into a second directory. Check the command status
and transcript independently. Never publish the raw output or diagnostics.
The same private profile checks model and account discovery, agents,
statistics and a session lookup by operation and by HTTP path. The
provider has a per-process synthetic token. Import two synthetic keys,
switch the active one, repeat the import and remove the inactive one.
After the last server launch write and inspect project MCP settings.
Never log account exports. Check CLI argument plans with
`cargo nextest run --locked -p canonic-agent-kit --features opencode,sessions --test opencode_cli`.

For `server::isolated_client_mcp_registers_calls_and_retires_on_disconnect`,
set `AGENT_KIT_LIVE_CLIENT_LOOPBACK=1` and `AGENT_KIT_LIVE_CLIENT_MCP`
to the reviewed `client-mcp.mjs` next to the installed client and Agent
Kit's `client.mjs` adapter. Supply the same isolated runtime and binary.
The foreground server uses a fresh password and one session. The Bun
child receives its temporary credentials on stdin. Inspect successful
and refused calls, disconnect and re-registration with a new ticket.

For `server::isolated_browser_attachment_ends_on_socket_close`, use
the same client loopback scope with `AGENT_KIT_LIVE_BROWSER_SOCKET`
pointing to the reviewed `browser-socket.mjs` next to the staged
`sdk/browser.mjs` and the pinned browser plugin. The server enables
`browser_stream_tunnel` in its temporary profile. Start the control,
obtain a ticket, exchange a protocol ping and pong on one local
WebSocket, close it and require the matching control reply. The child
opens no browser and requests no destination. For data, flow control,
concurrency and cancellation run
`node --test tests/opencode/native/browser-streams.test.mjs` with the
installed native comparison packages. Both endpoints use the published
multiplexer. Only a private in-memory echo stream can be opened.

The ACP model selection and compaction cases use the same private
provider. They check an alternate model and its variant overrides,
reset to the original model, manual compaction, replay after closing
the session and the next prompt's context.

Run `node --test crates/agent-kit/tests/opencode-cells.test.mjs` to
check admission, revocation, record validation and suspension refusal.
Run `node --test crates/agent-kit/tests/opencode-checkpoints.test.mjs`
on Node 24 for SQLite ticket consumption, explicit release, shared
blobs, size limits and rollback after failed saves.
The offline CI case
`codemode::isolated_cells_restore_bindings_and_resume_one_pending_read`
uses the installed interpreter with a private blob store and two local
tools. It checks closure state, unloading, a resumed read and the number
of completed writes. It also opens a private SQLite file twice and
checks the restored closure and release of unloaded bindings.
Only the isolated job supplies `AGENT_KIT_LIVE_CODEMODE`.

The offline MCP OAuth case runs `McpOAuth.connectProvider` from
`@opencode/core` against a private in-memory credential service and
an injected HTTP client. Only the pinned CI fixture supplies the
runtime and `AGENT_KIT_LIVE_MCP_OAUTH` module.
The sign-in cases use OpenCode's temporary loopback listener and
submit synthetic callbacks through its paste API. The discovery,
registration and exchange requests stay in memory.
The separate `AGENT_KIT_LIVE_MCP_HTTP` case exercises the installed
MCP client with an in-memory service, including direct-tool negotiation,
method errors, session expiry, release and changed header mappings.
It also checks event discovery, argument validation, replay parameters,
streamed notifications and payload filtering.
The unmodified npm pair has no event delivery. A second comparison
forwards the observed request ID to the core callback in the disposable
child, then checks actual delivery and filtering. Keep those results
separate when updating the pinned client.
The HTTP case also checks pinned and automatic handling of HTTP 408
and 429 during discovery, a pinned retry after 503, two transient list
failures, HTTP 501 and a failed tool call. Inspect the complete method
sequence and IDs within the connected client.

`isolated_embedded_warming_discards_proposals_and_stops_on_a_cache_miss`
uses the real warming plugin and an offline Messages transport. A normal
turn stays busy across the first interval. Check the transient request,
discarded write proposal, hit and miss counts, history and project files.

`isolated_embedded_local_model_catalogs_match_all_three_plugins` sends
the same synthetic records to the Rust inventory and the installed
Ollama, LM Studio and vLLM plugins. Check the selected URL prefix,
synthetic authorization, model and family IDs, input and output
capabilities, loaded limits, and the decision model package. The
transport keeps all requests in the disposable SDK process.

`isolated_embedded_gateway_sign_in_rotates_and_revokes_a_private_grant`
uses the installed LiteLLM plugin with a synthetic proxy and private
credential store. The plugin creates its loopback listener. Submit a
synthetic callback through its paste API. The transport checks the
challenge, team lookup, renewal before catalog access and revocation
on removal. Keep the trace limited to stage names.

`isolated_embedded_gateway_catalogs_match_native_pages_and_metadata`
compares the installed Portkey, Bifrost and Kong integrations against
`Gateway::opencode`. Check five requests, header conventions, page
boundaries, unique model IDs, metadata, costs and cache hints. Only
the synthetic transport can answer the discovery requests.

`isolated_embedded_instruction_deltas_survive_restart_and_retire_removed_sources`
drives six synthetic turns with a restart and manual compaction.
Check the project guide on the wire, system notices in session history,
canonical hashes, unchanged values, the promoted baseline and removal.

`isolated_embedded_skill_catalog_reuses_and_replaces_files_across_restarts`
runs three embedded processes over the same private disk cache. Compare
the request paths with the Rust cache and check root manifests, a new
companion, a changed version and explicit manual activation. The
catalog and companion responses stay inside the injected transport.

`isolated_embedded_subagent_reports_twice_to_the_same_parent` drives
the installed subagent tool with two fixed requests. Switch the child's
role and model on the second request. Compare the session, latest answer
and synthetic metadata with the reporting policy. The fixture uses a
private model transport and no live account.

`isolated_embedded_joined_subagent_recovers_held_work_after_restart`
holds a child result while a nested model request waits in the local
transport. Drop that private SDK process, reopen its database and check
for one parent notification containing both child answers. Neither
process can reach a provider.

`isolated_embedded_roles_match_ordered_permissions_and_visibility`
compares built-in and custom role metadata against the installed
`agent.list` operation, including global and local rules, a primary
override, a custom step limit and the Code Mode grant.

`isolated_embedded_code_mode_returns_a_checked_worker_value` uses the
same offline endpoint with a fixed script. It compares a one-step
child's structured result and closed metadata with Agent Kit, then
checks that the parent received the returned array.

`isolated_embedded_code_mode_reuses_a_worker_and_generates_without_history`
checks a second turn on a worker, job listing, stopping, repeated
closure and a separate request with an explicit system prompt.

`isolated_embedded_program_keeps_data_and_console_output_separate`
compares one fixed program with no tools in the installed host and
QuickJS. Run `opencode_execute` for local input block coverage.

The native selection also pairs `skills.mjs` with an in-process MCP Kit
session. Set `AGENT_KIT_LIVE_MCP_SKILLS` to the copied fixture alongside
the pinned runtime for
`skills::isolated_skill_client_reads_bundled_and_generated_files`.
The installed client sends discovery, list, get and read requests over
private pipes. Check the bundled document, an escaped supporting link
and an explicitly unverified generated report.

`config::isolated_config_conversion_preserves_review_and_native_priority`
uses the copied `config/normalize.mjs` runner at
`AGENT_KIT_LIVE_NORMALIZE` with the pinned installation. Compare the
native conversion, diagnostic categories and retained source. The SDK
project reload also checks that language server entries round-trip
through `config.get`.

The Git plugin comparison uses the SDK's Node resolver. The CI fixture
copies its Node 24 executable into the disposable root and supplies
`AGENT_KIT_LIVE_PACKAGE_NODE`. The child has the same offline policy
and private home as the other embedded SDK cases.

For `server::isolated_local_terminal_resizes_and_replays_by_cursor`,
use the same client loopback scope and `AGENT_KIT_LIVE_LOCAL_PTY`
pointing to the reviewed `terminal.mjs` beside Agent Kit's `port.mjs`.
The private foreground server launches a fixed shell program that reads
two lines, reports its size and exits with status seven. The test reads
the retained tail after reconnecting and checks exit and removal.

For `server::isolated_persistent_terminal_replays_transfers_control_and_exits`,
set `AGENT_KIT_LIVE_PERSISTENT` to the reviewed `persistent.mjs`
beside the same port module and use the pinned Solid client dependencies.
Use the client loopback scope and the private `AGENT_KIT_LIVE_PTY`
daemon executable. The test uses a short private directory under
`/private/tmp` for the daemon socket. Allow time for the server's
20-second keepalive between reconnect and exit.

Use the same daemon with `isolated_embedded_terminal_survives_sdk_handoff`.
It starts two disposable SDK hosts in succession, keeps one shell
process alive across the transfer and verifies its screen before
shutting down the daemon.

For `server::accounts::isolated_server_switches_the_active_provider_across_restarts`,
use the same private binary, runtime and client loopback scope.
The test creates two synthetic accounts, switches the active one
and starts a replacement server with the same private state.
The model reports which account made each request without returning
the key. Keep request bodies and service registrations out of logs.

The case `isolated_embedded_credentials_reconcile_across_hosts` uses
synthetic key values with the private SDK database and no provider
environment token. It checks first-account activation, a duplicate ID,
renaming, switching, recovery in a new process and active removal.
Keep SDK response logging disabled.

For `isolated_compaction_thresholds_match_the_native_calculator`, set
`AGENT_KIT_LIVE_CEILINGS` to the absolute path of `ceilings.mjs` in
the isolated runtime directory. It imports the pinned core module and
compares token limits with the Rust policy. The automatic compaction
and overflow cases use the same embedded SDK with private model
responses. Check the retained input, active checkpoint and full history.

The two `isolated_embedded_checkpoint` tests select the published
Responses adapters with a local fetch implementation. Confirm the
checkpoint survives a process restart and stays out of requests to
another model. The standalone account test also exercises both text
generation routes after each change.

The discovery case and
`isolated_embedded_git_package_updates_reactivate_and_persist` each use a
private Git fixture with two branches. Both map the example remote to the
adjacent local repository and permit only Git file transport. Keep external
network access disabled. Discovery checks the selected branch and its
contents. The package case installs one server extension, advances the
branch and requests an update. Compare the reported plugin ID and revision
before and after the update and after a process restart.
Set `AGENT_KIT_LIVE_PACKAGE_SDK` to the copy of `packages.mjs` beside the
SDK. It records only fixed installation error categories.

In the native run, look under each passed SDK test for
`SDK observations`. Each pair contains an operation ID and one observed
outcome. A completed call or stream, a stream item and a failed poll
have distinct markers. A failed poll alone does not identify the
remote status. Pending reads and unobserved calls contribute no pairs.

The origin case runs a fixed `/bin/echo` command after checking the
discovered method. Its fetch module serves a synthetic manifest and
two command definitions. It tests the cached settings after replacing
the module with one that refuses both endpoints and then checks logout.
Keep the SDK database private and discard the entire profile after the run.

For file tools, the native run imports the pinned core's read and model
policy functions in a separate offline child. Two further cases run the
SDK tool loop with a synthetic model. The fixed inputs operate in the
temporary project. They exercise the supplied ripgrep and compare file
contents with the host's in-memory preview.
The two `isolated_model_formats_` cases repeat the edit, write and
patch operations with a formatter chain in the same private child
environment. The first command declines, the second changes the file
and the last must never run. Compare the recorded paths and complete
UTF-8 bytes, including byte order marks.
The reader comparison in `pages.mjs` also inspects the installed
formatter registry. It supplies synthetic project evidence, empty
executable markers and process results for capability checks. No
formatter executable runs in that comparison. Compare the selected
presets and package names on three projects, including shadowed Python
files and split manifests. Separately, the Unix `opencode_formatters`
test with `opencode,sessions` uses the package toolchain's rustfmt
component to format a disposable Rust file with a local indentation
setting. It requires rustup on PATH.

The SDK cases `isolated_embedded_forms_reconcile_answers_and_cancellation`
and `isolated_embedded_permissions_reconcile_sessions_and_grants`
exercise the pending queues without a model. The latter changes only
the disposable project's grants. The case
`isolated_embedded_mcp_reconnects_and_routes_app_calls` enables MCP Apps
in that SDK instance and starts the local `opencode-mcp-app.mjs` peer
twice with the selected Bun executable under the same OS restrictions.
It uses stdio and no remote servers.

The case `isolated_embedded_events_filter_cancel_and_reconnect` checks
subscriptions sharing a live feed and a fresh subscription after both
cancel. The case `isolated_embedded_inbox_recovers_after_stream_and_process_loss`
enables event persistence and reopens the database after breaking a log
read. It compares the queue,
cancelled message and outcome of a new offline turn.

The following SDK cases exercise directory binding in the same offline scope.
`isolated_embedded_binary_files_round_trip` writes a temporary file,
checks the index and reads the changed bytes between watch and unwatch.
Supply the absolute path to the pinned ripgrep executable outside the
home directory in `AGENT_KIT_LIVE_RIPGREP`. Only this case sets
`OPENCODE_RIPGREP_PATH` for the SDK. The temporary project has no VCS.
`isolated_embedded_artifacts_stay_local` uses the local audience and
provider for a disposable artifact. The case
`isolated_embedded_shell_output_resumes_by_cursor` runs `/bin/echo example`
in the temporary directory and reads two pages of output.

For application-controlled Markdown export run
`cargo nextest run --locked -p canonic-agent-kit --features opencode --test opencode_transcript`.
The case `isolated_embedded_turn_reopens_in_effect` uses
the Promise SDK to run a synthetic turn. The selected fetch module
answers the provider request entirely in memory and rejects unexpected
destinations. The test then reopens the transcript with the Effect SDK.
That case needs `AGENT_KIT_LIVE_EFFECT_SDK` as well as the Promise
module and runtime. See the CI script for the required exports.

The Rust alternative, `isolated_embedded_turn_uses_rust_transport`,
uses the same SDKs and test provider. The parent receives and checks the
HTTP request, answers over the private pipe and verifies a distinct
reply through Effect after restarting.

`isolated_embedded_turn_dispatches_an_application_tool` registers a
tool at one temporary location, verifies the invocation in Rust and
returns progress and a value. The local transport checks the value
on the following model request before returning the final answer.

These Promise SDK cases exercise disposable projects.
`isolated_embedded_project_resolves_catalog_and_assets` reads the
configured environment binding, the model recommendation and local
agent, command and skill declarations. It invokes none of the assets.
`isolated_embedded_project_activates_skills_and_runs_commands` reads
a supporting file, writes and removes a session instruction, activates
a local skill, executes a local Markdown command with a plain text
template and checks the transcript, prompt measurements and statistics.
`isolated_embedded_reload_preserves_projects_and_private_scratch` opens
a private legacy scratch directory, changes flags in the test home
and reloads the host. Check project listings, flags and obsolete handles.
`isolated_embedded_history_reverts_only_the_reviewed_branch` forks
between two turns. It checks message details, a transient generation,
list cursors, staged history changes, cancellation and commit. The
test leaves file restoration disabled.
With `relay`, the case
`isolated_embedded_timer_retains_one_manual_delivery_after_restart`
pauses, edits, resumes and runs a private timer. It checks the saved state
and synthetic message after restart and deletes the timer.
`isolated_embedded_event_watch_resumes_from_the_accepted_delivery`
uses the installed scheduler, a private stdio publisher and an offline
model. It creates the watch via a session tool, pauses and resumes it,
then compares both deliveries with the Rust event projections. Run
`opencode_automations` with `opencode,relay` for the local controls,
escaping and output budget.

`server::event_watch::isolated_server_resumes_the_watch_after_replacing_the_publisher`
uses the pinned 2.7.0 API document, standalone binary, confined runtime
and private loopback model. Pause after the first event. Replace both
the authenticated server and its stdio publisher. Check the saved watch
before resuming, require the original cursor and compare both messages.
Time the first resumed poll separately from delivery. A hard stop can
leave the 2.7.0 scheduler lease in place for 60 seconds, followed by
up to 30 seconds before the next election attempt.
The case
`isolated_embedded_background_job_cancels_only_the_selected_shell`
uses the offline model to request a fixed `/bin/sleep 18` command,
then cancels the job and checks the shell list.
The cases `isolated_embedded_blocking_shell_moves_to_the_background` and
`isolated_embedded_interrupt_stops_only_running_work` start the same
command in the foreground. Compare the shell ID across the transition
and check the state after interrupting a busy and then an idle session.
`isolated_embedded_transfer_checks_redaction_and_conflict` compares
private and sanitized exports and imports the original records into
a second database. The repeated import must fail without changing
the destination transcript.

The case `isolated_embedded_instances_share_and_restore_plugins`
uses a session-specific Promise plugin and the local model fixture.
Inspect the activation log for two separate sessions and a restart.
For `isolated_embedded_workspaces_recover_and_replace_bindings`, supply
`AGENT_KIT_LIVE_WORKSPACE` pointing to the reviewed `workspace.mjs`
beside the isolated Effect SDK installation. One driver records provisioning
and deletion in the temporary project. With `relay`, a second driver uses
the upstream memory filesystem for directory listings and file grants.

The plugin case `isolated_embedded_plugin_dispatches_typed_rpc`
uses the same private Promise SDK with a reviewed module at
`AGENT_KIT_LIVE_PLUGIN` and a matching RPC contract at
`AGENT_KIT_LIVE_RPC`. It loads a plugin, calls it at the disposable
project location, checks the projected error and makes another
successful request. It needs no model or external transport.

Run `cargo nextest run --locked -p canonic-agent-kit --features opencode --test opencode_plugins`
to check ordered plugin activation, restoration and stale handles.
The installed case
`isolated_embedded_plugin_replacement_preserves_the_admitted_callback`
uses the Effect SDK with four revisions staged alongside the RPC contract
by `tests/opencode/native/ci.mjs`. It compares registration order, holds
a call across replacement and sends a new call after failed setup.

The diagnostic receipt case
`isolated_embedded_diagnostic_restricts_the_disposable_process_receipt`
uses the private copy of Node at `AGENT_KIT_LIVE_PACKAGE_NODE` with the
embedded SDK. It starts a dedicated sandboxed child with an empty profile
and no credentials, network access, external server or session. The test
checks the process identity, the returned metrics and file metadata,
then removes the temporary output. Never collect, publish or inspect
the file contents. The eviction test checks refusal independently.

For the full-document server comparison, set `AGENT_KIT_LIVE_OPENAPI`
to the absolute path of the [2.7.0 document](https://raw.githubusercontent.com/anomalyco/opencode/970b8e7a32ed4846141088e528a2eba61fc5fb0a/packages/protocol/openapi.json).
The disposable job downloads it during provisioning. The server test
checks its SHA-256 digest and 216 routes, then verifies the binary
version before pairing. Use the matching archived 214-route document
only with the 2.6.7 binary.

## Workspace boundaries

The workspace root holds the lockfile, shared dependency versions, profiles
and lint settings. Each member lives under `crates/`. Local consumers point to
`packages/agent-kit/crates/agent-kit` for the facade.

| Crate | Owns |
| --- | --- |
| [canonic-agent-kit](crates/agent-kit/src/lib.rs) | Public imports, feature selection, examples and consumer tests |
| [canonic-agent-kit-files](crates/agent-kit-files/src/lib.rs) | Configuration codecs, file snapshots and durable replacement |
| [canonic-agent-kit-worktree](crates/agent-kit-worktree/src/lib.rs) | Git worktree evidence, checkpoint and review operations |
| [canonic-agent-kit-terminal](crates/agent-kit-terminal/src/lib.rs) | Native terminal observations, output and input encoding |
| [canonic-agent-kit-protocol](crates/agent-kit-protocol/src/lib.rs) | Coding agent protocol identities, errors and frame observations |
| [canonic-agent-kit-registration](crates/agent-kit-registration/src/lib.rs) | Native agent registration, host catalog and reviewed publication |
| [canonic-agent-kit-usage](crates/agent-kit-usage/src/lib.rs) | Agent usage, pricing, quota and trace reporting |
| [canonic-agent-kit-context](crates/agent-kit-context/src/lib.rs) | Portable conversation context, message selection and turn interruption |
| [canonic-agent-kit-acp](crates/agent-kit-acp/src/lib.rs) | Agent Client Protocol sessions and native transport |
| [canonic-agent-kit-mcp](crates/agent-kit-mcp/src/lib.rs) | Agent MCP connections, discovery, tools and event subscriptions |
| [canonic-agent-kit-codex](crates/agent-kit-codex/src/lib.rs) | Codex app-server operations, account and thread control |
| [canonic-agent-kit-dispatch](crates/agent-kit-dispatch/src/lib.rs) | Agent conversation scheduling, tasks and durable workflows |
| [canonic-agent-kit-claude](crates/agent-kit-claude/src/lib.rs) | Claude Code conversation, task and transcript adapters |
| [canonic-agent-kit-history](crates/agent-kit-history/src/lib.rs) | Native conversation history, discovery and Pi session continuity |
| [canonic-agent-kit-relay](crates/agent-kit-relay/src/lib.rs) | Foreground relays, process supervision and connected control |
| [canonic-agent-kit-t3](crates/agent-kit-t3/src/lib.rs) | T3 Code threads, projects and workflow integration |
| [canonic-agent-kit-opencode-config](crates/agent-kit-opencode-config/src/lib.rs) | OpenCode configuration, policy and local assets |
| [canonic-agent-kit-opencode-client](crates/agent-kit-opencode-client/src/lib.rs) | OpenCode server operations, model selection and native tools |
| [canonic-agent-kit-opencode](crates/agent-kit-opencode/src/lib.rs) | OpenCode SDK, CLI and agent integrations |
| [canonic-agent-kit-plugins](crates/agent-kit-plugins/src/lib.rs) | SDK bridges and hosted JavaScript plugins |
| [canonic-agent-kit-core](crates/agent-kit-core/src/lib.rs) | `Scope` and host IDs and names used in more than one crate |
| [canonic-agent-kit-sessions](crates/agent-kit-sessions/src/lib.rs) | Model connections, discovery, Messages codecs, conversation leases and private CLI profiles |
| [canonic-agent-kit-skills](crates/agent-kit-skills/src/lib.rs) | Rendering and selecting native skill files and readers |
| [canonic-agent-kit-lint](crates/agent-kit-lint/src/lib.rs) | Discovery, parsing, diagnostics and limits for agent files |

Keep Sessions independent. Skills and Lint share only Core within this
workspace. Registration enables Core's
`cli` feature. The facade assembles the public modules and forwards feature
choices. Domain crates never depend on it. Group code by role inside the
owning domain, keeping provider rules with that provider. Keep new dependencies in the member that uses
them. A host ID shared by multiple members belongs in `HostIdentity`. Each
component decides independently which hosts it supports.

### Where to make changes

- **Registration** starts in [workflow.rs](crates/agent-kit-registration/src/workflow.rs).
  Its [submodules](crates/agent-kit-registration/src/workflow/) reconcile servers, permissions
  and hooks against ownership records. Prompts collect choices, reports describe
  a plan, and publication rechecks the files under lock before writing.
- **Document edits** go in the [codec for that format](crates/agent-kit-files/src/document/).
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
cargo nextest run --locked -p canonic-agent-kit-opencode --lib opencode::
```

## Add a host adapter

Start with [Cursor](crates/agent-kit-registration/src/agents/cursor.rs) for MCP configuration,
[Qwen](crates/agent-kit-registration/src/agents/qwen.rs) for an interactive CLI or
[Antigravity](crates/agent-kit-registration/src/agents/agy.rs) for a CLI with an ACP relay.

1. Create `crates/agent-kit-registration/src/agents/<name>.rs`. Define `SURFACE` with the canonical ID,
   display name, unambiguous discovery programs, files and scope restrictions.
   Give an explicit refusal reason for each unsupported scope. Declare shared
   project files on both hosts.
2. Define `HOST` over `&SURFACE`. List only capabilities with reviewed
   evidence. Select the wire formats from [entries.rs](crates/agent-kit-registration/src/entries.rs).
   A schema describes how to write a setting. Only the capability evidence
   allows the checked API to use it. Keep unusual path precedence or tool
   rules in the adapter. Leave `tool_rules` and `launch` empty unless supported.
3. Declare the module and add it to `catalog!` in [agents.rs](crates/agent-kit-registration/src/agents.rs).
   This sets the order of both public catalogs. Update `hosts::REVISION`
   when destinations, encodings or capability claims change.
4. For interactive launches, declare the program, arguments, model flag and
   prompt syntax in `Launch`. For a foreground provider, define `PROVIDER`,
   reuse `PROVIDER.launch` in `HOST` and add the variant to `providers!` in
   [terminal/provider.rs](crates/agent-kit-registration/src/terminal/provider.rs). Specify client names,
   trust, resume, observation and relay protocol explicitly. Keep authorization
   in the caller. The runtime shares the protocol pump and input checks between
   local and externally supervised launches.
5. Add a native entry fixture and a refusal case in
   [hosts/tests.rs](crates/agent-kit-registration/src/hosts/tests.rs). For CLI and relay adapters, check
   exact arguments, client identity and supported interactions in
   [terminal/tests.rs](crates/agent-kit-registration/src/terminal/tests.rs) and [relay/tests.rs](crates/agent-kit-relay/src/relay/tests.rs).

Check the registration path without optional features. Include the relevant
feature tests for adapters that also launch a CLI or relay a turn.

```sh
cargo nextest run --locked -p canonic-agent-kit-registration --lib -E 'test(/^(hosts|entries|permissions)::/)'
cargo nextest run --locked -p canonic-agent-kit --features runtime --test runtime
cargo nextest run --locked --all-features --lib -E 'test(/^(terminal|relay)::/)'
```
