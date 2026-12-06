# Scaling fixtures

Generators for the state that ordinary use leaves behind. Fresh single-workspace
projects and small repositories cannot show costs that grow with history or
size, so performance labs and scaling tests measure these next to fresh
fixtures. Each generator defaults to writing only inside the new directory it
is given and prints how to trace a command against the result.

| Generator | Builds | Default size |
| --- | --- | --- |
| `aged-project.sh` | An ordinary Git repository as a Hub project, workspace checkouts, and aged project state holding a history of manager-routed `process exec` commands | 3 workspaces, 300 commands |

The generator requires a debug build: run `cargo build --locked` from `packages/hub/` and
pass `--hub target/debug/hub`. Release builds ignore the `HUB_TEST_USER_DIR`
override and use the account's real Hub state. Use `--help` for the generator's
options. Running 300 commands takes
a few minutes, since each one starts and records a command through the
manager.

```sh
crates/hub/tests/fixtures/scaling/aged-project.sh --dir DIR --hub target/debug/hub
HUB_TEST_USER_DIR=DIR/u HUB_TRACE=1 target/debug/hub --project DIR/source shell --workspace acme-1 -- /usr/bin/true
```

`DIR` is a new folder the generator creates. It holds `source/`, the project,
whose state is in `source/.hub/local/state`, and `workspaces/`, the checkouts.
The script defaults `HUB_TEST_USER_DIR` to the absolute `DIR/u` for per-user
state and manager endpoints; an existing nonempty override is preserved. Keep
`DIR` and any override short enough for the host's Unix socket path limit.
`HUB_TRACE=1` prints the command's phases, calls and times to standard error.
`HUB_TRACE=/absolute/file` appends one JSON line per Hub process instead,
including a manager or guard the command starts. The workspace scaling tests run
`aged-project.sh` at a small size and compare those counts.
