# Developing Shield

The `canonic-shield` package provides the `shield` library and executable. Its
Cargo workspace owns the dependency lockfile and includes the internal
`shield-shell-syntax` crate and `xtask` development commands. Rust
nightly-2026-11-09 (rustc 1.102) is pinned with rustfmt, Clippy and llvm-tools.
Run `cargo xtask --help` to list the development commands.

## Fast iteration

Build from this package directory so Cargo loads the reviewed
`SHIELD_MAIN_ML_DSA_65_SPKI_HEX` value in `.cargo/config.toml`. The value
is a hexadecimal DER SubjectPublicKeyInfo. For key rotation, independently
verify the new public key and the live `catalog.ml-dsa-65.sig` before
changing the pin. The built-in registry requires both signatures.

From this package directory, where rustup selects the pinned toolchain:

```sh
cargo build --locked
cargo nextest run --locked --lib 'policy::'
# Select integration tests explicitly when needed:
cargo nextest run --locked --test integration 'selected_test_name'
```

`cargo build` writes an incremental build to `target/debug/shield`; run it
directly to try changes. Give nextest a substring filter, with `--lib` for
library tests. Replace the integration example's placeholder with a real test
name; nextest fails if nothing matches.

To enroll a throwaway temporary project without a terminal during QA or local
development, development builds (`debug_assertions` enabled) expose
`__internal test-init`:

```sh
HOME=/tmp/shield-qa/home target/debug/shield __internal test-init --project /tmp/shield-qa/project --agent claude
```

Both `--project` and `HOME` (on Windows, `LOCALAPPDATA` and `USERPROFILE`) must
resolve strictly inside the system temporary folder; anything outside is refused
with the interactive `shield init` route. Standard release builds omit
`test-init` and keep controlling-terminal confirmation as the enrollment
boundary (note that `[profile.diagnostic]` also enables `debug-assertions`).

For a pack-add timeout, run the five-second MCP regression with an immutable
public pack artifact. The fixture copies its rules into test-owned releases;
it never modifies the artifact or an enrolled project:

```sh
SHIELD_PACK_PROFILE_ARTIFACT=/path/to/pack.yml cargo nextest run --locked --lib development_pack_proposals_complete
```

Keep `target/` between iterations to reuse Cargo's cache. Use release builds
for performance measurements.

The `find -exec` policy fixture checks traversal and child decisions against
the reviewed baseline artifacts in the registry checkout.

```sh
SHIELD_FIND_TEST_REGISTRY=/path/to/shield-registry cargo nextest run --locked --lib --run-ignored only reviewed_baselines_check_find_exec_through_their_wc_rule
```

Shield yields Baseline's unclassified-command refusal to directory options,
`cd`, checked reads and `find -exec` only for Baseline rules it has reviewed.
`crates/shield-policy/src/policy/baseline.rs` recognizes them by content in a pack that declares
itself `canonic/baseline`, from the release that introduced each behavior on,
so a Baseline release that keeps those rules needs no Shield change. The first fixture runs every published Baseline from 0.21.3 on with
the Git pack. The second checks that each published release keeps exactly
the behaviors Shield reviewed for it, and fails when a release changes a rule
Shield relies on. Run both before releasing Shield and after a Baseline
release.

```sh
SHIELD_BASELINE_TEST_REGISTRY=/path/to/shield-registry/public cargo nextest run --locked --lib --run-ignored only published_baselines_keep_git_directory_options_and_checked_find_exec
SHIELD_BASELINE_TEST_REGISTRY=/path/to/shield-registry/public cargo nextest run --locked --lib --run-ignored only published_baselines_keep_exactly_their_reviewed_behaviors
SHIELD_BASELINE_TEST_REGISTRY=/path/to/shield-registry/public cargo nextest run --locked --lib --run-ignored only reviewed_baselines_keep_checked_reader_globs_order_invariant
SHIELD_BASELINE_TEST_REGISTRY=/path/to/shield-registry/public cargo nextest run --locked --lib --run-ignored only baseline_0_21_4_retries_directory_options_and_cd
```

To check the in-place upgrade of a pre-continuity checkpoint written by a
separately retained executable:

```sh
SHIELD_PREVIOUS_BINARY=/path/to/previous/shield cargo nextest run --locked --test integration --run-ignored only previous_binary_unreceipted_checkpoint
```

This opt-in fixture initializes through that previous binary in an isolated
project and home. It verifies that status reports the pending upgrade without
changing the record, and that the first ordinary command keeps the project ID,
converts the checkpoint once to runtime state without a copy of the policy, and
that later reads leave it unchanged. The supplied binary must predate the
policy-files format.

## Native Linux development

GNU/Linux builds support x64 and ARM64 with the pinned Rust toolchain, a GNU C
compiler and ordinary Unix file permissions, terminal leases and native hooks.
Shield includes MCP Kit, Registry Kit and TUI Kit; Supervisor Kit is not used.
The CLI needs no Node installation. Interactive commands require terminal
stdin/stdout and a cursor-capable `TERM`; hooks and MCP stdio remain noninteractive.

From this package directory, `cargo build --locked` builds `target/debug/shield`.
For a portable archive, run the Linux release task from this package directory.
It builds Shield from a snapshot of this checkout in pinned Docker containers,
so it requires Docker on Linux and the ability to execute the selected
architecture in Docker. Prepare the images once per recipe change:

```sh
cargo xtask linux-release setup builder x64
cargo xtask linux-release setup verifier x64
cargo xtask linux-release release x64 --output dist --cache /tmp/canonic-linux-release-cache
```

Use the builder matching the Docker host. Select an `arm64` verifier and release
to cross-build from x64 and check ARM64 startup through native execution or
configured emulation. The task publishes
`shield-<version>-<target>.tar.gz` to the selected output directory with SHA-256
and Linux verification sidecars. It refuses existing output names. The build
remaps publisher paths in Rust and C code and checks the executable for leaks.
The packager includes Canonic's license,
resolved normal/build dependency notices and Rust standard-library notices.
It normalizes archive ownership and indexes notices in `BUILD.json`, alongside
the executable checksum, versioned glibc symbol requirements and a conservative
minimum glibc baseline at least as new as the selected compiler's target libc.
The task locates `libc.so.6` through that compiler, checks its architecture
and reads its release version without executing it. The release gate rejects
glibc requirements newer than 2.35. Both images come from the shared recipe in
`tools/docker/linux-release/`. Its Node verifier runs in a separate Ubuntu 22.04
image, checks the archive's dependencies and runs Shield's version command and
skills-only MCP initialization from the packaged bytes.
These are workspace candidates without source-revision attestation.

### Linux installation and compatibility

Extract the archive, then copy its `shield` executable to a stable folder on PATH,
for example `~/.local/bin/shield`, with mode 755. Follow
[Install and update Shield](docs/installation.md) for verification, project setup,
updates, and removal.

The portable GNU/Linux release uses Ubuntu 22.04 and caps its glibc requirements
at 2.35. `BUILD.json` records the observed target toolchain and ELF requirements.
The bounded native runner additionally
requires a supported glibc 1.1 loader cache, readable kernel procfs, protected
system images and the exact commands in [native execution](docs/native-run.md#supported-contract).
Musl-only hosts are outside this GNU build target.

### Linux release signing

Install Cosign 3.1.3 or newer. Set `CANONIC_LINUX_SIGNING_KEY` to the signing
key reference and `CANONIC_LINUX_SIGNING_PUBLIC_KEY` to the trusted public PEM
path. From this package directory, check the configuration before a signed release:

```sh
cargo xtask linux-sign check
```

Add `--sign` to the release command to write a `.sigstore.json` bundle alongside
the archive. Verify the archive with its bundle and the trusted public PEM:

```sh
cargo xtask linux-sign verify <archive.tar.gz>
```

The signer skips the transparency log. The `verify` task already passes
`--insecure-ignore-tlog=true`. Supply that flag if you use `cosign verify-blob`
directly.

### Release candidates

The release workflow builds each target with its matching Rust host toolchain using
`cargo xtask release-build VERSION TARGET --output DIR`. It checks that
`Cargo.toml`, `Cargo.lock` and `CHANGELOG.md` are prepared for the version,
builds and smoke-tests the archive, and writes it with its `.sha256` and a
`candidate.json` naming the commit. `cargo nextest run --locked --package xtask`
runs the packaging tests.

After changing dependencies, run `cargo xtask check-notices`. It downloads the
locked crates and checks that every dependency of every release target has the
license notices its archive needs, without building Shield. Shield CI runs it on
every change. When `Cargo.lock`, `scripts/` or `xtask/` change, CI also builds
the Windows x64 distribution executable and checks it for publisher paths.

macOS jobs use fresh NoMac CI VMs. The Intel compiler, build task and archive
smoke checks run under Rosetta on Apple Silicon; this is not native Intel
hardware qualification. The ARM64 package builds and runs natively.

## Native Windows development

Use the pinned MSVC Rust toolchain and Visual Studio C++ build tools. From this
package directory in a Windows developer terminal:

```powershell
cargo build --locked
cargo test --locked --lib windows_opaque_shells_never_use_allow_fallback
```

Run strict native lint separately with
`cargo clippy --locked --all-targets`.

The development binary is `target/debug/shield.exe`. Windows acceptance covers
AMD64 source builds, enrollment, setup/repair/removal, native console ownership,
private ACLs, MCP stdio, and Registry installation/offline reproduction. Claude
Code 2.1.312 file and PowerShell tools pass Allow/Deny/Ask and missing/timeout-hook checks with
an isolated local provider. Codex 0.166.0 loads the generated project hooks:
native command Allow/Deny, configured Ask allowance and prefix-covered Ask
blocking pass with retained Shield decisions. Unsupported PowerShell source
is also withheld by the generated hook.

To prepare an AMD64 release binary from the same developer terminal, run:

```powershell
powershell -NoProfile -File scripts/build-windows.ps1
```

For ARM64, install the Visual Studio C++ ARM64 tools and ARM64 Windows SDK
libraries, add the pinned Rust target, and use an MSVC developer terminal targeting
ARM64 (for example, the **x64_arm64 Cross Tools Command Prompt**):

```powershell
rustup target add --toolchain nightly-2026-11-09 aarch64-pc-windows-msvc
powershell -NoProfile -File scripts/build-windows.ps1 -Architecture arm64
```

An x64 Windows host can cross-build ARM64; it does not need to run the ARM64
executable. Native ARM64 development hosts can use an ARM64 developer terminal.
Both builds include MCP Kit, Supervisor Kit, Registry Kit and TUI Kit.

The outputs are `target/x86_64-pc-windows-msvc/release/shield.exe` and
`target/aarch64-pc-windows-msvc/release/shield.exe`, respectively. The checked-in
release configuration requests static C runtime linkage for Shield and its
dependencies. The script adds neutral source/cache diagnostic paths through a
private temporary Cargo configuration, then runs the `cargo build-windows` or
`cargo build-windows-arm64` alias. It checks the MSVC terminal's target architecture
and the resulting executable's PE architecture.
It refuses Rust flag overrides that would replace the verified build settings.
The explicit target keeps those flags away from host build
scripts and procedural macros. Inspect the executable's imported DLLs with
`dumpbin /DEPENDENTS` before distributing it; the development build uses the
toolchain's default runtime linkage.

Verify the built executable in a temporary installation with spaces in its path:

```powershell
$env:SHIELD_WINDOWS_RELEASE_BINARY = Join-Path (Get-Location) 'target\x86_64-pc-windows-msvc\release\shield.exe'
cargo test --locked --test integration windows_release_binary_runs_from_owned_installation -- --ignored
```

This checks startup, confirmed offline enrollment, replacement after exit and
removal while preserving the enrolled project. It verifies the portable binary;
package-manager installation and migration between released versions need their
own acceptance.

### Portable Windows packages

After building, optionally [sign](../../release/windows/README.md)
`shield.exe`, then package that final executable from the same checkout and
toolchain:

```powershell
powershell -NoProfile -File scripts/package-windows.ps1 -Architecture x64
powershell -NoProfile -File scripts/package-windows.ps1 -Architecture arm64
```

Each command writes `dist/shield-<version>-<Rust target>.zip` and a `.sha256`
sidecar. `-OutputDirectory C:\Acme\shield-candidates` selects another directory;
existing outputs are refused. `CARGO_TARGET_DIR`, when set, selects the same
build directory for both scripts. The packager checks the binary architecture,
includes the product license, resolved normal/build dependency notices and Rust
standard-library notices, and indexes them in `BUILD.json`. Package metadata
describes a workspace candidate with no source-revision attestation; it is not
proof of a clean source checkout, a signature or native acceptance. Build again
after source or dependency changes before packaging.

The scripts do not sign or publish anything. Sign before packaging and compute
checksums after signing. ARM64 build/package execution has not been verified;
its implementation is accepted for this stage without native runtime acceptance.

See [manual installation](docs/installation.md#install-a-release-archive-manually)
to install the archive and verify the command.

### Supported Windows commands and acceptance

The Windows parsers admit literal native calls to `git`, `rg`, `node`, `rustc`,
`cargo`, `make`, `just` and `shield`, preserving each literal executable for policy.
PowerShell supports non-expanding quotes, semicolon/newline sequences and the
literal call operator `&`. Cmd supports `&` sequences and `&&`/`||` chains;
apostrophes stay literal there. Empty arguments, embedded quotes, ambiguous
trailing backslashes, expansions, redirections, cmdlets, batches and unverified
explicit shell overrides remain outside coverage. PowerShell chain operators
remain unclassified without a trusted version/mode contract. Reported versions
are retained as evidence and do not grant more syntax.
Native handoff refuses unclassified source under every mode, including when an
allowing mode runs ordinary policy Ask requests. Extended Windows sequence/cmd acceptance needs a
separately scoped native target; portable parser/hook fixtures do not establish it.
The [checked native runner](docs/native-run.md) also supports three bounded System32
leaf forms on AMD64 and ARM64 Windows, requiring matching native PE images.
Native AMD64 acceptance covers Allow/Deny/Ask, exact
one-time grants, replay refusal, timeout, Ctrl-Break and console restoration.
Checked Git inspections support a protected Git for Windows `2.56.0.windows.3`
ucrt64 installation on AMD64, or clangarm64 installation on ARM64. Native AMD64
acceptance covers helper suppression, index preservation,
exact grants and refusal of wrappers, local copies and unsupported argv.
ARM64 checked execution uses the same ACL, held-image, grant and Job contracts;
it refuses foreign-architecture executables/DLLs, including x64 Git under
emulation. ARM64 runtime behavior is assumed working for this stage, not tested.
There are no native ARM64 acceptance results.

The ignored native-host fixtures need Node 24+, Git for Windows and isolated
copies of Claude Code 2.1.312 and Codex 0.166.0. Install the pinned CLIs in an
owned directory outside the Windows temporary folder, then point
`SHIELD_WINDOWS_AGENTS_ROOT` at it:

```powershell
npm install --prefix C:\Acme\shield-agent-tests --no-save @anthropic-ai/claude-code@2.1.312 @openai/codex@0.166.0
$env:SHIELD_WINDOWS_AGENTS_ROOT = 'C:\Acme\shield-agent-tests'
cargo test --locked --test integration windows_agent_hosts_load_native_hooks_against_local_providers -- --ignored
cargo test --locked --test integration windows_agent_hosts_codex_loads_native_hooks_against_local_provider -- --ignored
```

Run these host checks separately. They use private ConPTY sessions, temporary
projects/profiles and scripted loopback providers. They make no external model
requests and do not change your ordinary agent profile. The public fixtures
include their provider implementation; no private SDK test package is needed.

With the protected Git version above installed in the default Program Files
location, run its isolated repository acceptance separately:

```powershell
cargo test --locked --test integration windows_git_inspections -- --ignored
```

## Cargo workspace

Run Cargo from `packages/shield/` to use the pinned toolchain, lockfile and
Cargo configuration. The virtual manifest supplies the release version,
shared dependency versions and lints. The product crates are the default
members. Use `--package` to select one crate and `--workspace` to include
development tooling.

Application tests enable fixture support in the policy and trace dependencies.
Switching between unit tests and a plain debug build can rebuild affected crates.
The fixture-enabled binary uses a separate resident MCP fingerprint. The
ordinary debug and release builds use process-wide configuration selection.

| Crate | Folder | Owns |
| --- | --- | --- |
| `canonic-shield` | `crates/shield/` | The `shield` executable and integration tests, including their CLI and compatibility fixtures |
| `shield-app` | `crates/shield-app/` | CLI routing, MCP and native hook adapters, enrolled project state, reviewed changes, approvals and persistence. The build script embeds docs and skills and computes the resident MCP fingerprint |
| `shield-policy` | `crates/shield-policy/` | Policy models and compiled evaluation, project policy source selection, shell analysis, and request-scoped resource observations |
| `shield-native` | `crates/shield-native/` | Platform executable binding, exact launch preparation, process ownership and Windows host file and console interfaces |
| `shield-json` | `crates/shield-json/` | Strict parsing, bounded JSON serialization and canonical digest input |
| `shield-trace` | `crates/shield-trace/` | Bounded event recording and request spans across threads |
| `shield-shell-syntax` | `crates/shield-shell-syntax/` | Bounded POSIX and Bash syntax, word decoding and source spans |
| `shield-test-support` | `crates/shield-test-support/` | Development-only home, Git, filesystem and trace fixtures |
| `xtask` | `xtask/` | Installation, release builds and targeted development commands |

## Source ownership

Shield separates policy decisions from filesystem observations, host adapters,
and operator workflows. Start with the module for the behavior you are changing:

| Area | Source |
| --- | --- |
| Operator commands and routing | `crates/shield-app/src/cli/public.rs`, `crates/shield-app/src/cli.rs`, `crates/shield-app/src/lib.rs` |
| Policy documents, schema and templates | `crates/shield-policy/src/policy.rs`, `crates/shield-policy/src/policy/model.rs` and `crates/shield-policy/src/policy/model/` |
| Pack setting declarations, values and `when` tests | `crates/shield-policy/src/policy/model/settings.rs` and `crates/shield-policy/src/policy/model/settings/` |
| Rule predicates, selectors and argv grammars | `crates/shield-policy/src/policy/rules.rs` and `crates/shield-policy/src/policy/rules/` |
| Typed requests and resource-evidence interface | `crates/shield-policy/src/policy/resolution/normalized.rs`, `crates/shield-policy/src/policy/rules/resources.rs` |
| Filesystem observations and supported command effects | `crates/shield-policy/src/location.rs`, `crates/shield-policy/src/location/directory.rs`, `crates/shield-policy/src/location/text.rs`, `crates/shield-policy/src/location/node.rs` |
| Bounded POSIX/Bash parsing, literal words and source spans | `crates/shield-shell-syntax/` |
| Shell policy evaluation, expansion, redaction, directory outcomes and PID provenance | `crates/shield-policy/src/shell.rs` and `crates/shield-policy/src/shell/` |
| Declared directory options | `crates/shield-policy/src/policy/rules/directories.rs` |
| Compiled plans, indexes, and policy comparison | `crates/shield-policy/src/policy/resolution.rs` and `crates/shield-policy/src/policy/resolution/` |
| Pack dependencies | `crates/shield-policy/src/policy/dependencies.rs` |
| Proved decision bounds in policy comparison | `crates/shield-policy/src/configuration/domain_comparison/bounds.rs` |
| Project composition, captured source, and evaluation | `crates/shield-policy/src/configuration.rs` and `crates/shield-policy/src/configuration/` |
| Shared project, policy and request inspection | `crates/shield-app/src/review/project.rs`, `crates/shield-app/src/review/history.rs`, `crates/shield-app/src/review/approvals.rs` |
| Pack discovery, acquisition and candidate preparation | `crates/shield-app/src/review/packs.rs`, `crates/shield-app/src/review/packs/`, `crates/shield-app/src/review/registries.rs` |
| Writing the policy files, writer lease and connection publication | `crates/shield-app/src/review/files/write.rs`, `crates/shield-app/src/review/publication.rs`, `crates/shield-app/src/review/publication/`, `crates/shield-app/src/review/changes/diff.rs` |
| CLI questions, reviews and confirmation | `crates/shield-app/src/review/operator/` |
| Agent configuration ownership and repair mechanics | `crates/shield-app/src/review/integrations.rs`, `crates/shield-app/src/review/integrations/` |
| Settings one native decision reads (default modes, auto-mode review) | `crates/shield-app/src/review/path_access.rs` |
| Approval clocks and request-specific grants | `crates/shield-app/src/review/clock.rs`, `crates/shield-app/src/review/read_approval.rs`, `crates/shield-app/src/review/run_approval.rs` |
| Following the policy files, disposable cache, and history | `crates/shield-app/src/review/files.rs`, `crates/shield-app/src/review/cache.rs`, `crates/shield-app/src/review/storage/history.rs`, `crates/shield-app/src/review/storage/history/correlation.rs` |
| Contained object directories | `crates/shield-app/src/review/storage/objects.rs` |
| Retained proposal report projections and MCP publication | `crates/shield-app/src/review/reports.rs`, `crates/shield-app/src/mcp/resources.rs` |
| Request-owned operation stages and MCP progress | `crates/shield-app/src/review/progress.rs`, `crates/shield-app/src/mcp/progress.rs` |
| Durable preparation, task storage and management | `crates/shield-app/src/review/changes/preparation.rs`, `crates/shield-app/src/review/preparation_tasks/`, `crates/shield-app/src/mcp/tasks.rs` |
| Agent payloads, setup codecs, and replies | `crates/shield-app/src/agents.rs`, `crates/shield-app/src/agents/claude_code.rs`, `crates/shield-app/src/agents/codex.rs`, `crates/shield-app/src/agents/setup.rs` |
| Shared hook dispatch and feedback | `crates/shield-app/src/agents/hook.rs`, `crates/shield-app/src/agents/feedback.rs`, `crates/shield-policy/src/agent_message.rs` |
| Host-specific MCP confirmation | `crates/shield-app/src/agents/review.rs`, `crates/shield-app/src/agents/*/review.rs` |
| MCP startup, transport handler, and output | `crates/shield-app/src/mcp_io.rs`, `crates/shield-app/src/mcp.rs`, `crates/shield-app/src/mcp/response.rs`, `crates/shield-app/src/mcp/messages.rs` |
| MCP tools, schemas, snapshots, and cursors | `crates/shield-app/src/review/mcp/` |
| Guided input plans and bounded form continuations | `crates/shield-app/src/review/mcp/elicitation.rs`, `crates/shield-app/src/review/mcp/elicitation/guided.rs`, `crates/shield-app/src/mcp/elicitation.rs` |
| Bundled Markdown guides | `crates/shield-app/build.rs`, `crates/shield-app/src/review/mcp/documentation.rs` |
| Runtime snapshots and protected handoff | `crates/shield-app/src/runtime.rs`, `crates/shield-app/src/review/runtime/consumer.rs`, `crates/shield-app/src/enforcement.rs` |
| Supported native launches and cleanup | `crates/shield-app/src/execution.rs` and `crates/shield-native/src/` |
| Document validation and pack fixtures | `crates/shield-app/src/application.rs` |
| Private process diagnostics | `crates/shield-app/src/diagnostics.rs` and `crates/shield-trace/src/` |

CLI and MCP map their inputs into shared review operations. History queries use
an application-owned query type; pack operations expose direct list, show, search,
info and preparation functions. Shared owners can read files and acquire registry
artifacts, including retaining verification checkpoints, without opening a terminal.
CLI prompts and host confirmation run before calling the common publication
workflow. MCP retains its own paging, diagnostic handles and response projection.

The policy core performs no filesystem I/O and contains no command permission
tables. Packs and custom rules supply permissions; `location/` supplies fresh
request facts. Shell analysis uses submitted source and available context,
without attesting execution.

`crates/shield-app/build.rs` checks bundled skill folders under `skills/` and calls `canonic-mcp-kit`'s
documentation build helper, which validates every guide under `docs/` and
writes one compressed bundle to `OUT_DIR`. An invalid guide, such as a symbolic
link or a page that is not UTF-8, fails the build with its relative path.

The `canonic-registry-kit` dependency handles registry identity, authentication,
acquisition, checkpoints, resolution, and UTC timestamps. Shield owns pack
declarations and the review that writes acquired artifacts into the policy. `canonic-mcp-kit`
handles framing, lifecycle, validation, cancellation, deadlines, and confirmation
requests; Shield's handler supplies its tools and limits. Its documentation
module also supplies the `docs_*` tool definitions and queries;
`crates/shield-app/src/review/mcp/documentation.rs` embeds the bundle and maps the library's
failures into Shield's result envelope.

Agent adapters translate vendor payloads and setup formats. They cannot bypass
core policy or approval checks. To add an agent, implement its adapter and
registry entry, then verify payload mapping, setup, and real host behavior.
CLI detection belongs in the adapter's `is_installed` method; it inspects PATH
without starting the tool.

`adapters/` contains private Node 24+ ESM modules: `process-transport/` handles
subprocess I/O and cancellation, `enforcement-response/` validates receipts,
and `claude-read-only/` maps SDK callbacks. `adapters/sdk-tests/` pins the SDK
dependencies. Rust CLI integration tests share `crates/shield/tests/integration/main.rs`.
The checkpoint fixtures in that crate also serve the application's upgrade tests.

## Check tools

Install the developer tools:

```sh
cargo install --locked cargo-nextest@0.9.146 cargo-deny@0.20.2 cargo-llvm-cov@0.9.1 cargo-insta@1.49.0 cargo-sweep@0.8.0
```

Tests use assert_cmd, assert_fs, predicates, insta, and proptest. Tool versions
and dependencies are pinned in the package configuration.

The retained interceptor's protocol regression runs with the Rust library tests.
Its JavaScript receipt-validator interoperability check is opt-in and requires
Node 24+:

```sh
cargo nextest run --locked --lib --run-ignored only historical_interceptor_receipts_pass_legacy_js_validator
```

## Checks

The default nextest profile runs four tests at a time. Run process-heavy Node,
SDK and Rust suites separately so fixture startup does not compete across runners.
Do not rebuild a shared executable while installation fixtures run: registrations
pin its digest, and replacing it changes the fixture's protection diagnostics.
In an agent sandbox, request host access before running integration checks:
PTY fixtures need controlling terminals and process signals, HTTP/TLS fixtures
need loopback listeners, and cargo-deny needs its advisory cache. A sandbox
permission refusal requires the same check with host access; product policy
changes cannot grant that access.

Run the [Make targets below](#individual-rust-verification) from this package
directory, where rustup selects the pinned toolchain.

`cargo test --locked` also runs the behavioral tests. `cargo llvm-cov nextest
--locked` produces a coverage report; it is not a coverage threshold. Cargo
nextest, deny, and llvm-cov are optional developer tools installed separately.
Use `--offline` only with a populated dependency cache.

| Area | Configuration and behavior |
| --- | --- |
| Lint | Manifest-owned unsafe-code prohibition, unreachable-public-item warnings, Clippy pedantic/unwrap/self-named-module checks; warnings fail the check |
| Test runner | nextest reports every failure; slow tests are flagged after 30 seconds and terminated after two minutes |
| CLI fixtures | assert_cmd/predicates check status/output; assert_fs owns temporary projects and cleanup |
| Property tests | proptest exercises unknown-command refusal and literal argv exact-match boundaries |
| Snapshots | insta records command help and settled human output under `crates/shield/tests/integration/` |
| API docs | `[lints.rustdoc]` in Cargo.toml: a doc comment linking to a missing or private item fails `cargo doc` |
| Dependencies | cargo-deny checks advisories, licenses, duplicate versions, and crates.io-only sources; wildcard versions fail |
| Coverage | cargo-llvm-cov reports line, region, and function coverage; no minimum threshold |

Clippy's `too_many_lines` remains enabled. Use narrow
`#[expect(..., reason = "...")]` annotations when justified. Public fallible APIs
must document their errors.

Failure fixtures control transport timing while keeping evaluation and subprocess
I/O real. Wait for readiness before measuring deadlines, and keep setup budgets
separate from cleanup assertions. SDK acceptance uses production deadlines.

## Output review and deeper testing

For intended output changes, run `cargo insta test`, then `cargo insta review`
and commit the reviewed snapshots. Snapshots complement status and filesystem
assertions; they do not replace them. Keep paths and secrets out of snapshots;
insta filters are available when context-dependent output is implemented.
Human-output fixtures drive the shared TUI in an owned terminal and snapshot
settled reviews, choices and results. Separate terminal tests verify live regions,
input safety and mode restoration.

To exercise Shield setup and Hub publication together on macOS, build Hub with
`cargo build --locked` from `packages/hub`, then run this focused fixture from
`packages/shield`:

```sh
cargo nextest run --locked --test integration --run-ignored only combined_setup_
```

The fixture uses the companion `packages/hub/target/debug/hub` by default.
Set `SHIELD_TEST_HUB_BINARY` to an absolute build path for a different target
directory. It uses the Python PTY harness, private temporary homes, and
the two CLI binaries and their MCP connections. The fixtures cover
publication from Shield and the reverse handoff from Hub, including the
separate Antigravity preference on repeat setup.

`cargo llvm-cov nextest --locked --html` writes a browsable report under
target/llvm-cov/html/. Generated API documentation is written to target/doc/. Reports and generated
docs remain under ignored target/.

## Local build and adapter checks

From this package:

```sh
cargo build --release --locked
npm --prefix adapters test
npm --prefix adapters/sdk-tests test
```

`cargo xtask install` builds `shield` and installs it into `~/.local/bin`;
`--prefix DIR` selects another root, and Cargo options after `--` reach
`cargo install`, such as `cargo xtask install -- --offline` to use cached
dependencies.

Name a local build by setting `CANONIC_DEV_VERSION` to the next release's
version with a `-dev.N` suffix, such as `0.84.0-dev.1` after 0.83.0:

```sh
CANONIC_DEV_VERSION=0.84.0-dev.1 cargo xtask install
```

The build reports that version and no tracked file changes. Raise `N` for each
build you install: running MCP servers move only to a newer version.
`0.84.0-dev.2` is newer than `0.84.0-dev.1` and older than `0.84.0`.

The build carries the company signature on macOS and Linux when signing is
configured. Without it, the installer says so and continues; macOS builds are
then signed ad hoc. Set `CANONIC_MACOS_SIGNING_IDENTITY` to the full Canonic
Inc. Developer ID Application name on macOS. On Linux, install Cosign 3.1.3 or
newer and set the Azure Key Vault URI in `CANONIC_LINUX_SIGNING_KEY` and the
independently trusted public PEM in `CANONIC_LINUX_SIGNING_PUBLIC_KEY`. The
installer verifies the signature before replacing the installed binary and
stops if signing fails. `--company-signed` requires a signature; `--unsigned`
installs without it.

A prerelease build such as `0.84.0-dev.1` counts as the release it leads to when
a pack's `engines.shield` range is checked.

For one adapter or local SDK regression against the current development binary,
use `cargo xtask adapter-test --file adapters/path/to/file.test.mjs --filter 'test name'`
from this package. It builds `target/debug/shield` and supplies that binary
through `SHIELD_TEST_BINARY`. For example:

```sh
cargo xtask adapter-test --file adapters/sdk-tests/action-approval.test.mjs --filter 'interactive SDK action approval'
```

This focused SDK case uses the installed pinned SDK, an owned loopback provider,
temporary projects and scripted elicitation answers; it makes no cloud model
requests. The application remains responsible for rendering its human form.

The Rust executable-discovery regression accepts a built registry artifact and
uses installed Claude and Codex with owned executable proxies:

```sh
SHIELD_TEST_RUST_PACK=/path/to/shield-registry/packs/canonic/rust/0.2.1/pack.yml cargo xtask adapter-test --file adapters/sdk-tests/rust-executable-native.test.mjs --filter 'installed .* discovers Rust proxies'
```

It checks fresh setup, reviewed repair, routine Cargo without command approval,
outside-output denial and an unbound executable named `cargo`. The fixture puts
the selected test binary on PATH because portable hooks and MCP entries launch
`shield` by name. It does not invoke real Cargo builds or cloud models.

### Generated Copilot/OpenCode acceptance on the selected Mac

The opt-in generated-callback fixture uses installed Copilot CLI **1.0.124** or
OpenCode V1 **1.14.27**, disposable projects and one isolated test-process home.
Inspect the installed version/offline contract first without building Shield or
starting a provider:

```sh
cargo xtask native-preflight --host copilot-cli
cargo xtask native-preflight --host opencode
```

A different version, missing offline route or missing CLI is a prerequisite
failure, not a reason to install or silently try a cloud provider. Once that
preflight passes, select one host:

```sh
cargo xtask native-acceptance --host copilot-cli
cargo xtask native-acceptance --host opencode
```

Each command builds the development binary without installing it, then checks
the generated project registration using native file reads for Allow, Deny and
Ask. Copilot disables the Shield MCP server through its documented client option
for these focused file-hook cells, leaving generated hooks active; this avoids
loading the unrelated MCP tool catalog into the fixture model's context budget.
It does not establish MCP tool acceptance. Copilot Ask is checked as withheld in
noninteractive prompt mode; OpenCode
uses its reviewed standing `deny-asks` default mode, not native Ask. Provider tool results
and Shield history independently establish the observed outcome. The OpenCode
target also attempts a later plugin argument mutation and requires evidence that
it actually ran after Shield before attributing the refusal to frozen arguments.

To reproduce against an already retained executable while other source work is
in progress, add `--binary` with that executable's absolute path to the same
`cargo xtask native-acceptance --host` command. It then does not compile or
install code. Record that executable's SHA-256 with the result and preserve it
for the entire run; its result describes that binary, not later source edits.
Optional `--filter` selects a named native case when reproducing a failure.

These targets need an owned loopback listener, operator-confirmation PTYs and
TERM/KILL of their owned child process groups. Native children inherit an
explicit credential-free environment, dummy provider keys, local-only provider
selection and the pinned host's update/telemetry/fetch disable flags. They do
not read a real account profile or publish global registrations. Environment
and provider configuration are not OS network confinement; no such isolation
claim is made. A host without the established local-only route must not run the
acceptance cells. Native children have a 40-second deadline, bounded output and
kill/reap cleanup. Run targets separately from Cargo checks and other native
campaigns; do not replace the binary while registrations pin it.

The fixture is excluded unless this explicit target selects its host, so the
ordinary SDK suite does not add this native campaign. Prepared fixtures alone
are not installed-host acceptance evidence. Interactive Ask acceptance/cancel,
other platforms, OpenCode 2 and hook/plugin startup failure protection remain
separate targets and limits.

Run Cargo from this package, so rustup selects the pinned toolchain.

## Debug builds and diagnostics

`cargo build --profile diagnostic --locked` builds `target/diagnostic/shield`
with release optimization, debug symbols, debug assertions and automatic JSONL
logging. Native hook deadlines also apply to diagnostic builds.
`cargo xtask install -- --profile diagnostic` installs that build into
`~/.local/bin`. `cargo xtask install` installs the release build, which has logging disabled by default. Replacing
the installed executable at the same path keeps existing registrations;
restart the agent to load the new build.

Automatic logs live in the OS temporary directory under
`shield-logs/shield-<timestamp>-<pid>.jsonl`. On macOS, inspect them with
`ls -lt "${TMPDIR%/}/shield-logs"`. Each native hook gets its own file; the MCP
server keeps a file for its process lifetime. Operator commands print their log
path on stderr. Native hooks and MCP omit that startup message so protocol output
and ordinary agent feedback remain clean.

MCP frame logging uses a separate worker with an eight-frame queue. The
dispatcher submits frames without waiting for parsing or file writes; a full
queue drops diagnostic frames. Tool names are cached once per process. The
logging worker drains accepted frames with a 5 ms shutdown allowance. An unfinished
drain or dropped frames produce a diagnostic stderr warning. Slow storage does
not block live ping or cancellation dispatch. Frame sizes remain bounded by the
MCP input and output limits. Frame records include `observed_us`, captured when
the observer receives the frame, before worker parsing or file writes.

Both builds accept `--debug-log-dir DIRECTORY` to enable logging into another
directory and `--no-debug-log` to disable it. `SHIELD_DEBUG_LOG_DIR` also selects
the directory for child processes that inherit it; export it before starting the
agent. Hosts can filter child environments. The CLI directory overrides the environment, and opt-out overrides the
environment and debug default. Shield uses a directory rather than a single
file because concurrent native callbacks start separate processes.

Files are uniquely created, use mode 0600 on Unix, and stop at 8 MiB with a limit
marker. Startup admission keeps Shield-owned logs within 32 files and 256 MiB,
reserving each live writer's full allowance and reclaiming oldest completed
logs. Live writers and unrelated files are preserved; exhausted capacity disables
optional logging. A logging failure reports a warning
on stderr and disables logging without changing authorization or transport output.

Records include elapsed milliseconds and PID/version/build type,
native agent/event/tool and session/turn/tool-call IDs, captured input bytes,
input validity and overflow, project/snapshot preparation, evaluation, native
handoff and history stage timings, policy decision/mode/disposition, completion
history status, response event/decision/context shape, and MCP method/tool/ID,
request/response sizes and error status. Commands, arguments, tool results,
policy content, project paths, credentials and raw error text are omitted. Large truncated hook
input cannot supply parsed IDs; its overflow and captured size are still recorded.
Pair input/output records by PID and MCP messages by request ID to inspect timing.
These logs are diagnostic evidence, separate from request history and execution
attestation. `RUST_BACKTRACE=1` enables panic backtraces on stderr; debug symbols
also support native debuggers.

Request trace records add monotonic microsecond offsets, a wall-clock anchor,
connection/request/trace IDs and fixed stage names. `request_span` durations are
inclusive of child spans; do not sum nested durations into a request total.
`request_end` reports work counters, outcome and total handler duration. Counters
initialized to zero name instrumented work; absent counters have no reported
observation and must not be interpreted as zero.
`request_incomplete` means a request link was dropped without completion, not that
its mutation rolled back. Fixed events and request records share a nonblocking
queue capped at 512 records of at most 32 KiB each. Loss appears as
`dropped_records`, `dropped_records_total`, `dropped_spans` or a diagnostic stderr
warning. Operator/MCP writer shutdown waits at most 5 ms before reporting an
unfinished drain. Native callbacks retain fixed hook-stage events without
creating request spans or waiting for an exit drain; recent events may be lost
at process exit. Disabled logging does not construct event fields.

The apply trace covers validation, policy preparation, writer-lock wait and hold,
checkpoint encoding, file writes, connection publication and durable sync
operations. `cache.load` measures persisted plan loading and integrity checks.
`cache.plan_bytes_read` counts bytes from those reads. Lock hold can overlap
other spans recorded while the writer owns the lock.

The focused `native_allow_reads_policy_sources` test attaches a request trace
to an ordinary native callback. `policy.source_files` and `settings.source_files`
measure file captures, while `cache.integrity` and `cache.admission` separate
validation of the saved plan bytes from loading its descriptors and effective
policy metadata. `authority.lock_backoff` measures time spent waiting to retry
inside `authority.lock_wait`. `authority.lock_hold` starts after acquisition.

For stdio, join a handler `trace_id` to `(connection, request)` through
`request_transport`. Match the `start` and `end` records in `mcp_transport` by
that pair, stage and assignment. These records cover decode, input validation
and routing, queueing, result checks, encoding and publication. Requests that
end before handler dispatch have transport records only. Transport offsets use
the same monotonic origin as handler spans. Frame summaries use the
`mcp_input` and `mcp_output` events. A bounded queue delivers them to an
off-thread parser. A separate bounded queue delivers transport timings. Both
feed the same private diagnostic file and report dropped records. Shutdown
reports an unfinished timing drain if the diagnostic writer is still busy.

Legacy form continuations retain their request trace and measure the input or
approval wait. Host permission obtained before Shield receives an MCP call is
outside this measurement. A validated modern retry or an owned preparation
worker gets its own trace, linked to the originating trace by `request_related`.
Explicit checked runs also record child process start and wait spans.
Proposal spans distinguish base capture, edits, next capture, comparison, plan
preparation, handle reservation and presentation. `policy.source_captures` counts
source validation independently of compiled-plan preparation, so re-parsing packs
cannot hide behind a zero preparation count. A process validates each exact set
of policy sources once: following the files, comparing them and rebuilding a
proposal's two sides reuse the snapshot of the same bytes, counted by
`policy.source_capture_reuses`. Changed bytes, and sources that failed, are
validated again.
Pack spans distinguish decoding, source validation, resolution and matcher
preparation. `pattern.compiled` and `pattern.reused` count newly built and exact
reused matcher programs. Rule/access-path proposal edits borrow matchers from the
preceding captured snapshot, while validating source and accounting the new
store's pattern bytes normally. Fresh compiled plans check their encoded layout
and retain source validation from typed construction, avoiding duplicate decoding
and semantic validation of just-encoded records. Untrusted full-image admission
remains covered separately by compiled-policy tests.
`handle.retain` and `source.identity` spans expose handle admission and canonical
candidate hashing. `handle.admission_encodings` counts new-handle size measurements;
cached handles skip them. `source.identity_encodings` counts candidate-identity
encodings, and `cursor.rows_copied` counts rows projected into a page. Shared JSON
size checks count encoded UTF-8 bytes without retaining an output string; source
hashing uses bounded scratch space and preserves existing compact-JSON digests.

Run the focused development regression with
`cargo nextest run --locked --lib --success-output immediate apply_request_trace_explains_work`.
It creates an isolated project, proposes and applies three batches through real
stdio, and prints timings and work counts. Optional
`SHIELD_APPLY_PROFILE_PROJECT=/path/to/enrolled-project` reads that project's immutable
pack artifacts into the temporary fixture. It does not copy settings, custom
rules, history or identity and does not write to the source project. This is a
local regression/profile fixture, not a cold-start or cross-platform latency
acceptance campaign.

`cargo nextest run --locked --lib --release --success-output immediate ordinary_request_sweep`
compares fresh and aged stores through retained MCP requests and the CLI inspection
owners. Optional `SHIELD_APPLY_PROFILE_PROJECT` selects immutable pack artifacts using
the read-only fixture described above. The test asserts source/preparation/history
work limits, including source capture counts, independent of unrelated retained proposals.
It prints inclusive stage timings as well as round trips. CLI-owner timings exclude
process startup and output; they are not full CLI latency measurements.

`cargo nextest run --locked --lib --success-output immediate registered_status_and_doctor_profile`
measures `status` and `doctor` with one and eight reviewed connections per
agent in an isolated Claude and Codex fixture. It reports warm MCP round trips
and traces for the CLI and MCP inspection owners. `integration.mcp_scopes`
covers competing-scope checks, and `integration.mcp_entry` covers reading and
comparing the project entry. The binary probe covers executable location and
receipt checks. Setup verifies the payload digest during registration.

Production state readers select authority metadata, current source, one proposal
or optional history explicitly. Current policy readers may reuse an authenticated
compiled plan after checking source integrity. When no cached plan is available,
`doctor` compiles the policy sources in memory to compare the integrations, and
`status` reports that comparison as unchecked. Full-source/history fixture readers are unavailable to production
code. CLI policy changes retain prepared evidence across review and commit, with
fresh authority and file checks at publication.

## Adapter and host checks

`adapters/sdk-tests/google-interactive.test.mjs` drives the installed terminal
UIs through the owned PTY helper. Gemini macOS checks on 0.67.0 and 0.73.0 used a
local provider to verify ordinary Ask acceptance and cancellation, and policy
apply refusal when the client omits form capability.
Antigravity cases require `SHIELD_LIVE_AGY=1`, real account access, workspace trust
and native MCP readiness before submitting a prompt. Run individual cases through
`--test-name-pattern`; these fixtures need host PTYs, loopback access and signals.

`adapters/sdk-tests/google-native.test.mjs` runs installed Gemini CLI against
a local scripted provider in an isolated trusted workspace. macOS checks on
0.67.0 and 0.73.0 cover
Allow, Ask and Deny plus headless policy-change refusal without using a cloud
account. `SHIELD_TEST_BINARY` can select an already-built development executable;
the default is the package release executable. Run this file independently with
`node --test packages/shield/adapters/sdk-tests/google-native.test.mjs`.
It needs loopback access and signals for its owned CLI children. Gemini 0.73.0
also loaded Shield's MCP server and intercepted calls through Hub-published
`.gemini/settings.json` on macOS. The Antigravity case is opt-in through
`SHIELD_LIVE_AGY=1` and uses bounded print requests against a logged-in CLI.
macOS checks include 1.5.1 and direct and Hub-published headless enforcement on
1.5.27. Select the case explicitly when authorizing live cloud acceptance.
Interactive prompts on 1.5.27 and other platforms need separate checks.

The dependency-free adapter suite requires the actual package release executable.
The SDK runner executes one test file at a time; each file retains its own
concurrency assertions and owns its host processes and loopback provider.
Codex fixtures disable plugin discovery in their isolated host so background
marketplace clones cannot race project cleanup. Their teardown closes the local
provider before removing the project, including after a failed assertion.
The SDK suite uses locked MCP SDK 1.32.1 and Claude Agent SDK 0.3.292 dependencies.
Its temporary projects and scripted loopback provider exercise canonical MCP
inspection/proposals, dense deadline/cancellation behavior, supported native reads,
exact retries, state/operator refusals, host discovery and completion privacy. Native command-hook fixtures also exercise
Claude native Ask permission callbacks (approval and refusal), policy Deny bypassing
ordinary approval, Codex approval-unavailable blocking, explicit denial, startup
failure, and the host's timeout continuation boundary. Confirmed automatic Ask
allowance has distinct history/dispatch assertions. Codex's unsupported Ask and
ignored approval-field rewrites have separate disposable marker probes.
PermissionRequest boundary tests cover complete-context Allow, Ask abstention,
Deny, missing IDs and workdir, mixed batches and event-pinned input failures.
Codex shell approval with an omitted workdir uses reported session cwd and follows
policy Allow, Ask or Deny. Missing context remains recorded independently of handoff.
Do not describe callback translation as a verified human approval flow.
`adapters/sdk-tests/claude-interactive.test.mjs` separately runs the installed
Claude CLI in an owned PTY with the ordinary terminal renderer. Its local provider
requests policy apply in `auto` and `bypassPermissions`; actual keyboard input
answers Accept, Decline and Escape. The fixture observes the host's permission
mode and verifies unchanged policy while input is withheld. It uses neither an
SDK elicitation callback nor an `Elicitation` hook. Run it independently with
`node --test --test-concurrency=1 packages/shield/adapters/sdk-tests/claude-interactive.test.mjs`
after `cargo build --release --locked` in `packages/shield`. It requires the installed `claude` command,
Python 3, PTYs, loopback access and permission to reap its owned child processes.
For a fresh checkout install SDK test dependencies with
`npm --prefix packages/shield/adapters/sdk-tests ci --ignore-scripts --no-fund --no-audit`.
These SDK and interactive host fixtures are verified on macOS. The separate
Windows native fixtures and their limits are described
[above](#native-windows-development). Linux uses focused platform checks and
owner-accepted shared behavior [described above](#native-linux-development).

## Individual Rust verification

Choose the checks needed for your change; there is no aggregate command.
`cargo doc` generates HTML in `target/doc/`; `cargo test --doc` runs
documentation examples. Rustdoc may recheck dependencies even with `--no-deps`,
which only suppresses their generated pages. Keep Cargo caches between runs.

| Category | Command from this package |
| --- | --- |
| Apply formatting | `cargo fmt --all` |
| Verify formatting | `cargo fmt --all --check` |
| Strict Clippy and type checking | `cargo clippy --locked --workspace --all-targets` |
| Tests | `cargo nextest run --locked` |
| Documentation examples | `cargo test --doc --locked` |
| API reference HTML | `cargo doc --locked --no-deps --document-private-items` |
| Dependency audit | `cargo deny check` |
| Free disk space | `cargo sweep --time 3` (from cargo-sweep), while no build or test uses `target/` |

`rustfmt --edition 2024 crates/shield-app/src/cli/public.rs` formats the named files and their
out-of-line child modules. Name only leaf files (files with no out-of-line child
modules) to keep edits limited to those files. Naming `crates/shield-app/src/agents.rs`
also formats its child modules.
