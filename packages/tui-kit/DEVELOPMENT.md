# Development

See [Rust kit checks](../../.github/CONTRIBUTING.md#rust-kit-checks) for tool
installation and CI coverage.

This is one Cargo package, published as `canonic-tui-kit`, with optional `gallery` feature and
`tui-gallery` binary. Rust nightly-2026-11-09 (rustc 1.102), Rust 2024, Cargo.lock, rustfmt, strict Clippy,
nextest, doctests, rustdoc, cargo-deny, insta and proptest.

Run Cargo from this package directory, where rustup selects the pinned
toolchain. `cargo build --release --locked --all-features` builds a release
gallery. `cargo llvm-cov nextest --locked --all-features --html` writes a
coverage report to `target/llvm-cov/`. There is no coverage percentage gate.
Add `--offline` to use cached dependencies. `cargo gallery` opens the
component selector; it is an alias in `.cargo/config.toml` for
`cargo run --quiet --locked --features gallery --bin tui-gallery --`, so gallery
options follow it.

## Rendered regression fixtures

The gallery test `rendered_profiles_match_gallery` compares the component output
against the JSON in `tests/fixtures/rendered/`. It runs in the all-features test
job. For intentional changes, regenerate from this directory and review the
affected scenarios and color profiles before committing the files.

```sh
cargo gallery --export-presets tests/fixtures/rendered
cargo nextest run --locked --all-features --lib rendered_profiles_match_gallery
```

Each file records a component, a runnable scenario, the height in rows and the
mapping from `columns/theme/colors/symbols` to a grid index and a palette index.
Grids use the same styled runs as `--export`. Wide positions are zero-based
row-major offsets. Equal grids and palettes share indices within each file.
Terminal-default ink and paper stay unspecified until display.

## Fast iteration

From this package directory:

```sh
cargo build --locked --all-features
cargo nextest run --locked --all-features --test integration 'picker::'
```

`cargo build` uses Cargo's incremental development build, writing
`target/debug/tui-gallery`. It does not install a command or build a release.
`--test integration` selects the binary where this package keeps its component
tests, with a substring filter; `--lib` selects library tests. Building with all
features keeps gallery fixtures available. Nextest fails when no tests match the
filter.
Keep this package's `target/` directory between iterations; Cargo checks source
freshness on every run. Dependency, toolchain, profile and feature changes may
require a longer rebuild. Run the development executable directly to try edits. Use release builds
for performance measurements. Select completion/release verification categories
individually. Existing build, installation and acceptance commands retain their
behavior.

Missing development tools can be installed at the pinned versions:

```sh
cargo install --locked cargo-nextest@0.9.146 cargo-deny@0.20.2 cargo-llvm-cov@0.9.1 cargo-insta@1.49.0
```

Modules under src/ own reusable components, rendering, text normalization and
terminal lifetime. gallery.rs owns fixture composition and the application loop;
main.rs stays thin. All components accept caller-owned events and frames. Add a
component to the gallery's selector and fixtures when it is implemented.

`runtime/inline.rs` owns cursor anchoring, fixed live rows, normal-screen output,
alternate borrowing and released foreground tokens under the shared terminal
lease. `inline_composition.rs` is a pure bounded print ledger; hosts acknowledge
exact batches only after output acceptance. `gallery/inline.rs` composes existing
views and deterministic host data. Its native loop is opt-in through `--inline`;
plain fallback is a fixture host adapter, not an implicitly enabled consumer CLI.
The native host uses the components' height APIs and `Chat::inline_height`, then
updates `InlineSession::set_height` as content or width changes. Pure measurement
and terminal fitting remain separate owners. The shared `tests/fixtures/inline_pty.py`
harness replies to cursor reports, tracks normal/alternate buffers and checks
cooked input plus original termios
after restoration. `gallery/job_control.rs` owns Unix Ctrl-Alt-Z and externally
delivered SIGTSTP for both native gallery hosts. It registers an atomic flag,
then releases modes and stops from the host loop. `inline_suspend.py` owns a shell-like
controlling session and another process group to exercise background continuation.
It verifies cooked input while stopped and failed resume. `full_suspend.py`
checks full-screen draft/caret/undo, background return and restored shell input.
Signals stay outside component/runtime APIs; signal-hook's dispatch shim has the
gallery CLI's process lifetime. It does not establish real emulator reflow or
Windows support.

`tool_call_card.rs` owns call/group state and opaque effects; its model/view
submodules hold safe snapshots and bounded semantic row projection. Chat's tools
adapter owns message/part routing and stable group-member anchors. The dedicated
gallery host simulates retry, clipboard and searchable output inspection. Its
77 states and tests exercise lifecycle, concurrent folding, output coalescing,
stale tickets, draft preservation, responsive profiles and Unix PTY restoration.
`run_activity.rs` owns whole-run snapshots, cancellation deduplication and opaque
host effects. Chat's run adapter preserves the draft and routes independent
connection status. The gallery holds cancellation until F7 acknowledges it,
F5 completes first or F6 reports a cancellation failure.

`composer.rs` and its modules own submission, queue, history/stash, payloads,
completion, autosave snapshots and editor conflicts. `editor/atoms.rs` carries
lossless chips through transactions; `composer/codec.rs` encodes caller-owned
streams. The foreground editor adapter is invoked explicitly by a host and
wrapped in `TerminalSession::handoff`. `gallery/composer.rs` simulates those host
ports with 99 named scenarios. See [composer workflows](docs/usage.md#composer-workflows).

`theme/tokens.rs` defines semantic color/symbol/cell contracts; `theme.rs`
resolves profiles and reusable styles. `ui.rs` owns the labeled rule primitive.
Views consume those tokens/primitives; palette literals stay out of components.

`editor.rs` owns draft/selection/viewport state; `editor/history.rs` owns grouped
transactions and `editor/input.rs` maps editor keys. `editor/layout.rs` derives
word-wrapped source/cell rows and printable controls. `editor/view.rs` owns
presentation and explicit host props. `Editor::tick` advances injected time;
component code owns no timers, environment reads or terminal queries.
`focus.rs` owns instance-local focus orders and modal return scopes; hosts dispatch
input only to the active target. `gallery/editor.rs` composes those public APIs
into twelve design states and a two-editor/modal fixture.
Editor tests include rendered cursor/style checks, a reviewed snapshot, Unicode
properties and history/limit behavior. The PTY test also exercises bracketed
multiline paste, focus switching and modal input before resize/restoration.

`picker/model.rs` owns validated choices, safe display fields and deterministic
matching. `picker/choice.rs` owns selection/marks/query/status; its `input.rs`
returns stable-ID intents and its `view.rs` owns compact geometry, groups and
viewport hints. Filtering reuses `Editor` with `EditorView.chrome=false`.
`gallery/option_picker.rs` owns fourteen fixtures, placement, focus and the
independent host draft. Components perform no discovery, retries or execution.
The original `Picker`/`Action` API stays intact for index-based callers/catalog.
Rich picker tests cover identity refresh, disabled/danger defaults, query undo,
hidden marks, physical-row paging, Unicode, narrow styles and a reviewed snapshot.

`dialog.rs` owns a generic bounded modal stack, scoped focus, opening tickets,
validation and dismissal records. It wraps `Focus` rather than duplicating return
scope logic. `dialog/view.rs` owns measured centered panels, background
fading, surface/box fallbacks and shared-rule chrome.
Bodies receive caller frames/events and own their state/scrolling. Stack dispatch
never sends unhandled modal events to background views; hosts cancel work from
returned dismissal records. `dialog/timing.rs` owns injected arrival/guard/notices
and attention intents; `dialog/confirmation.rs` owns local caution qualification.
`gallery/dialogs.rs` composes 36 named scenarios and
three independent base drafts, including a fixed dock composer;
`gallery/dialog_body.rs` supplies editors, choice
pickers and a fixture-only read-only text body. A general content renderer is a
later slice. Measurement/render callbacks exist only during rendering; no retained
callback, timer, terminal acquisition or process belongs to a layer.
Dialog tests cover nested routing/focus repair, atomic validation, stale/foreign
tickets, outside pointer isolation, measured growth, Unicode caret cells, tiny
geometry, color fallbacks and reviewed snapshots. A
separate macOS PTY scenario tests nested paste, parent preservation and restoration.

`commands.rs` owns sanitized descriptors, recent/grouped ranked search and palette/
keys projections. `commands/view.rs` renders command columns using shared tokens
and rules; `commands/bindings.rs` validates dispatch and explicit pending timing.
`commands/remaps.rs` resolves ordered overrides with retained conflict/source
evidence. Hosts supply scope maps, load bindings and execute returned intents.
`gallery/commands.rs` owns docked palette/full-screen keys composition, timed
Dialog input policy and delayed
hint strips; its fixtures supply deterministic commands and remaps. Tests cover
reserved/conflicting maps, source inspection, scoped search, key spelling, 400 ms
hints, 3-second timeout, draft isolation and reviewed palette/keys snapshots.

State and rendering tests run without a terminal. TestBackend supplies terminal
dimensions; insta captures the selector, with behavioral assertions alongside
snapshots. Review generated snapshots with `cargo insta review`; do not accept
unexpected changes automatically. Property tests cover selection bounds.

Presentation tests cover terminal-default colors, ANSI/indexed/RGB/no-color
selection, ASCII, host labels/placeholder/footer, copy-safe rows and notice
expiry.

The Unix PTY integration test needs Python 3. It verifies selector navigation,
picker confirmation, chat submission, resize, Ctrl-C and terminal mode restoration.
Request host access in an agent sandbox before PTY/process-signal tests or tools
writing protected caches/agent outputs. Run process-heavy suites separately.
The terminal guard also restores on Rust unwinding; forced termination and
Windows terminal behavior need separate acceptance. Components remain useful in
pure tests even when no real terminal is available.

Crossterm uses its `use-dev-tty` polling backend. The macOS PTY regression showed
pending input becoming unread after resize with the default backend; the polling
backend passes resize, modal input, Ctrl-C and post-exit canonical line handling.
This is native macOS evidence; Windows and Linux acceptance remain separate.

The library emits no logs or terminal input on import. Gallery fixture errors are
display-only; product logging stays with the host. Review changes in each
owning repository and run its `git diff --check`.

## Individual Rust verification

Run Rust verification categories individually and select only those needed for
the task. A request for tests does not also request formatting, lint, type
checking, doctests, API docs, dependency auditing or coverage. Name the selected
commands before running them; there is no aggregate Rust check target.
`docs` generates browsable HTML API reference in `target/doc/`; `doctest`
executes Rust documentation examples. Run either as its own explicit category.
Rustdoc can recheck dependencies even with `--no-deps`, which only suppresses
their generated reference pages. Keep Cargo caches between runs.

| Category | Command from this package |
| --- | --- |
| Apply formatting | `cargo fmt` |
| Verify formatting | `cargo fmt --check` |
| Strict Clippy and type checking | `cargo clippy --locked --all-targets --all-features` |
| Tests | `cargo nextest run --locked --all-features` |
| Documentation examples | `cargo test --doc --locked --all-features` |
| API reference HTML | `cargo doc --locked --all-features --no-deps --document-private-items` |
| Dependency audit | `cargo deny check` |
| Archive contents | `cargo package --list --locked` |
| Free disk space | `cargo sweep --time 3` (from cargo-sweep), while no build or test uses `target/` |
