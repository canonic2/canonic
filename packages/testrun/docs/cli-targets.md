# Test command-line programs

Testrun can test a command-line program end to end: a one-shot command, an
interactive terminal program or an MCP server. Each run gets a fresh,
isolated directory seeded from fixtures you declare. Write checks as
[YAML workflows](workflows.md). Run them from your terminal, from CI
or through the `suite_run` MCP tool.

Use it when you want to check what a user of your CLI sees: exit codes,
output, files the program writes, a full-screen terminal UI, or the tools
your MCP server publishes.

## Before you start

- Testrun installed on `PATH` ([Distribution](distribution.md)).
- A program to test that your project can build. The examples use a fictional
  `acme` CLI built into `target/acme`.
- macOS or Linux for the write guard. On Windows, runs use environment
  isolation only (see [Isolation](#isolation)).

## Try a program directly

On macOS or Linux, try `testrun connect --kind command --program /bin/echo -- hello`.
Read the output and exit status, then run `testrun disconnect --target TARGET_ID`
with the returned ID. No goal or project file is required.

Through MCP send `connect` with
`{"kind":"command","program":"/bin/echo","args":["hello"],"compact":true}`.
Commands wait up to one second by default. Use `waitMs` from 0 to 10000
(`--wait-ms` on the CLI). A running command returns a `wait` suggestion.
Check the exit code even when the tool succeeds. Follow the output cursor
with `observe` for more text. For an interactive prompt use `kind: "terminal"`
and wait for its text before typing. For `kind: "mcp"`, inspect the handshake
then send an `mcp_list` action with `what: "tools"`.

## Write your first goal

1. Declare the program and a fixture in `testrun.yml` at the project root:

   ```yaml
   version: 2
   projects:
     acme:
       root: .
       kind: cli
       cli:
         binaries:
           acme:
             path: target/acme
             build:
               command: [cargo, build, --bin, acme]
             version: [--version]
         fixtures:
           repo:
             files:
               README.md: "Acme\n"
             setup:
               - command: [acme, init, demo]
   ```

   `binaries.acme` is the program under test. Testrun runs its build command
   once per run, records its path, SHA-256 and version, and puts it first on
   `PATH` inside each run. The `repo` fixture starts from one file and runs
   `acme init demo` once; later runs reuse the result.

2. Save a version 1 workflow as `goals/init.yml`.

   ```yaml
   version: 1
   name: Initialize a project
   use: [repo]
   permissions: [fixture, run, snapshot]
   steps:
     - id: version
       run: [acme, --version]
     - id: help
       run: [acme, --help]
     - id: output
       snapshot: help
       value: ${{ steps.help.result.stdout }}
   ```

3. Run `testrun suite run`. The first run writes a pending snapshot.
   Read it, then run `testrun snapshot accept` and rerun the suite.

Testrun scans `goals/` recursively for `.yml` and `.yaml` files.
Keep unrelated YAML outside the selected directories. An explicitly
selected file must have a workflow extension. Use the [workflow guide](workflows.md)
for inputs, secrets, conditions, scripts and reviews.

## Snapshots

Choose exactly what to compare with `value`. The example above compares
stdout. To include the exit code and stderr, use `${{ steps.help.result }}`.
Testrun writes `goals/snapshots/init.yml/help.snap.pending` when a snapshot
is new or changes. Accepting it promotes it to `help.snap`. Commit accepted
snapshots with the workflow. Remove snapshots when no step uses them.

Before comparing, Testrun replaces changing values with placeholders: run
paths with `[ROOT]`, `[CWD]`, `[HOME]` and `[TMP]`, your own home directory
with `[HOST_HOME]`, timestamps with
`[TIME]` and loopback addresses with `[LOCALHOST]`. On Windows, `\`
becomes `/` and the `.exe` suffix is dropped, so write `acme[EXE]` to match
on every OS. In expected text, `[..]` matches any text within a line and a
`...` line matches any number of lines. Add project placeholders under
`cli.redact`.

```yaml
       redact:
         "[VERSION]": '\d+\.\d+\.\d+'
```

`--update-snapshots` writes changes in place for local work. It is refused in
CI (when `CI` is set) with `SNAPSHOT_UPDATE_REFUSED` and exit status 2, the
status for invalid arguments, so CI never updates a snapshot.

## Test a terminal program

Use `terminal: open` for a program that needs a pseudo-terminal. Wait
for the prompt with `expect`, then send input. Pin the exit code with
`wait_exit` when the program should finish.

```yaml
version: 1
steps:
  - id: start
    terminal: open
    with: {argv: [acme, ui], cols: 80, rows: 24}
  - id: ready
    terminal: expect
    with: {text: Projects}
    timeout_ms: 5000
  - id: select
    terminal: press
    with: {keys: [Down, Enter]}
  - id: selected
    terminal: expect
    with: {text: Selected}
  - id: picture
    terminal: screenshot
    with: {name: selection}
  - id: check
    review: Is the selected project clearly marked?
```

## Capture terminal evidence

On an existing terminal or command, run
`testrun --target TARGET_ID observe --screenshot`. Through MCP use
`observe` with `{"targetId":"terminal:…","screenshot":true}`. Wait for the
text you expect before taking the picture. The reply keeps the observation
and adds `screenshot.path` for a PNG and `screenshot.framePath` for a
version 1 JSON frame. Agents also receive an image attachment. Large
attachments use a smaller preview. Both original files stay in Testrun's
private data directory after disconnect. A new capture removes terminal
artifacts older than seven days. Copy evidence you need to keep.
`missingGlyphs` counts symbols the bundled fonts could not draw. The
frame retains the original Unicode text.

In a workflow, a named screenshot saves a PNG and a JSON frame under the
goal's evidence directory. A review refers to the latest screenshot.
Testrun also tries to capture the grid on a terminal failure.
It omits program pictures in workflows with
secrets or custom redactions. Those goals also omit terminal recordings.
A goal skips pictures that show the host home path, including run folders
under that path. Look in the transcript for a skipped failure capture.
Use non-sensitive fixtures. Images, recordings
and cell text can reveal any visible data.

The frame records where its contents came from.

| Source | What the image shows |
| --- | --- |
| `emulated` | The live pseudo-terminal's visible grid, including styled blank cells and the cursor |
| `synthetic` | An 80 × 24 console drawing of piped command output. It uses up to the last 16 KiB of stdout followed by the last 16 KiB of stderr, skipping a partial first line when possible. `truncated` indicates clipped output or scrollback. |
| `replayed` | The visible grid reconstructed from a local asciinema v2 recording |

To capture command output, use `terminal: screenshot` with
`with: {name: output, output: true}` after a `run` step. Piped command
output can differ from what a terminal shows. An MCP server has no screen.

To inspect a recording at 1.5 seconds, run
`testrun snapshot render terminal-1.cast --at-ms 1500`. Omit `--at-ms` to
render its end. A program that has exited may already have cleared its
alternate screen. Playback uses only recorded output and resize events,
never launches the program, and accepts files up to 32 MiB.

### Configure the grid

Testrun renders with bundled DejaVu Sans Mono, using DejaVu Sans for
missing symbols. Complex scripts and unsupported characters can differ
from your desktop terminal. To match a terminal's geometry and defaults,
set `cli.terminal` in the project or its local overlay.

```yaml
terminal:
  cell_width: 8
  cell_height: 16
  font_size: 13
  foreground: [204, 204, 204]
  background: [0, 0, 0]
```

Dimensions are pixels. You can also set `palette` to an array of 16 RGB
triples. The emulator answers foreground, background and pixel size queries
using this profile. Captures support up to 65,536 cells, 8,192 pixels per
axis and 12 million pixels in total. Resize a larger terminal first.

## Test an MCP server

Start a local server and check its structured result. A tool error fails
the step. See [MCP calls](workflows.md#call-an-mcp-tool-or-http-endpoint)
for protocol requests and named test connections.

```yaml
version: 1
steps:
  - id: server
    mcp_start: [acme, mcp]
  - id: greeting
    mcp: local.greet
    with: {name: Ada}
  - id: check
    assert: steps.greeting.result.greeting == "Hello Ada"
```

## Test a page in a browser

Use [browser steps](workflows.md#drive-a-browser-device-or-terminal)
to start a fresh profile. Select elements by role and name. Use
`within` to narrow a match to a container or `nth` to choose an occurrence.
Use `browser: read` to pass a field's value to the next step.
Handle a dialog or popup immediately after the action that opens it.
Upload and download paths are relative to the isolated working directory.

## Test an app on a phone

Pass the exact target ID and app identifier to a device workflow. Only
install on a disposable target. One goal at a time can own a device.
Use `scroll_to` to reveal a control before tapping it. See the
[driver operations](workflows.md#drive-a-browser-device-or-terminal)
for platform limits.

```yaml
version: 1
inputs:
  device: {type: string}
  app: {type: string}
steps:
  - id: start
    device: open
    with: {target: '${{ inputs.device }}', app: '${{ inputs.app }}'}
  - id: ready
    device: expect
    with: {element: {role: text, name: Acme ready}}
    timeout_ms: 20000
  - id: done
    device: close
```

## Drive a program from an agent or the CLI

The same targets work interactively through `connect`. From the CLI:

```console
$ testrun connect --kind terminal --program acme --fixture repo -- ui
```

`connect` prints the target ID, such as
`terminal:6f1c2a4e-…`. Pass it to the next commands with `--target`; here
`$TARGET` holds it:

```console
$ testrun --target "$TARGET" wait '{"text":"Projects"}'
$ testrun --target "$TARGET" act '{"action":"press","keys":["Down","Enter"]}'
$ testrun --target "$TARGET" observe
$ testrun --target "$TARGET" disconnect --save-goal goals/explored.yml
```

`connect` also returns the run's environment, the binary's digest
and version, the fixture digest and the isolation that applied. Paths under
your home directory, such as entries of the inherited `PATH`, appear as
`[HOST_HOME]` in `connect` and `status` results, even when you run Testrun
with `HOME` set elsewhere. `observe`
returns output since a cursor, or the terminal screen. `wait` waits inside
Testrun for exactly one of `text`, `regex`, `idleMs`, `exit` or an MCP
`message` and says whether the program `settled`, is `still_running` or was
`killed`.

A `wait` returns the newest output that no earlier `connect`, `observe` or
`wait` result returned. Everyone using the target shares that position. To
read output again, call `observe`, which returns the newest output, or set
`cursor` to an earlier `nextCursor` to get what follows it. In both tools,
`truncatedBefore` says older output was left out. Two more fields keep a
`wait` result small:

- `limit` caps the bytes of output, up to 65536.
- `compact: true` returns a terminal's screen without styles or raw output,
  and another program's output text without the separate `entries`.

```console
$ testrun --target "$TARGET" wait '{"text":"Projects","compact":true}'
```

A program that was already running when you updated Testrun keeps the `wait`
behavior of the version that started it. Connect it again to use these
fields.

When an `act` action is refused, the error names the failed action's `index`,
the results of the actions before it in `completed`, and whether the failed
action may have sent input in `dispatched`. Refusals such as `MOUSE_DISABLED`
or `PROGRAM_EXITED` send nothing and report `dispatched: false`.

Use `--save-goal` or MCP `saveGoal` with a new `.yml` or `.yaml` path.
Review the workflow before committing it. It can contain command arguments,
stdin, observed output, typed text and tool arguments. A command records its stdin and exit code. Add assertions about stable
output yourself. A terminal action can use an explicit text wait or the last observed prompt as its condition.

Saving fails if the session cannot be represented, for example with a
signal, regex wait, elicitation answer, remote connection, custom working
directory, fixture parameters, a command output wait, a failed MCP request
or an isolation finding. The session stays open. Disconnect without
saving to discard the recording.

Through MCP, agents use the `connect` tool with `kind` (`command`,
`terminal` or `mcp`), then `act`, `observe`, `wait`, `status` and
`disconnect`, and `suite_run` and `snapshot_accept` for goals.

## Fixtures

A fixture is the starting state of a goal's working directory:

| Field | Meaning |
| --- | --- |
| `tree` | A directory, relative to the project root, copied in first |
| `files` | Inline files: path → contents |
| `setup` | Commands run once, in isolation, to finish the fixture |
| `extends` | Another fixture to start from |
| `params` | Defaults for `{{name}}` in setup arguments, environment and file contents. Workflows use the defaults. Interactive `connect` accepts a `params` override |
| `env` | Variables every program in the goal receives |
| `service` | A helper server instead of files (below) |

Testrun stores a prepared fixture under a digest of everything that went into
it: files, setup commands, parameters, platform and, for fixtures with setup,
every declared binary. Setup finds declared binaries first on `PATH`, as goals
do. When nothing changed, goals reuse the fixture without running setup again;
rebuilding `acme` prepares fixtures with setup again. Each goal gets a
copy-on-write clone (APFS `clonefile`, btrfs/XFS reflinks, otherwise a copy),
so goals never see each other's changes. Prepared fixtures unused for 14 days
are removed.

A service fixture starts a helper, such as a mock API, once per suite run on a
free port:

```yaml
         fixtures:
           api:
             service:
               command: [target/acme-mock, --port, "{port}"]
               env_var: ACME_API_URL
```

Goals that `use: [api]` receive its URL in `ACME_API_URL`, and the URL is
written as `[LOCALHOST]` in compared output. The URL is
`http://127.0.0.1:{port}` unless you set `url`, for example to add a path.

Testrun waits up to 30 seconds for the service to accept connections on its
port. Set `ready_timeout_ms` (100 to 600000) for a service that starts more
slowly.

## Isolation

Every run gets its own run root with a fresh `HOME`, XDG directories,
`TMPDIR` and working directory. The environment starts empty except for
`PATH` and predictable defaults: `TZ=UTC`, a UTF-8 locale,
`SOURCE_DATE_EPOCH`, `TERM`, and Git settings that keep Git inside the run
root. Commands and MCP servers also get `COLUMNS=80` and `LINES=24`; a
terminal program reads its size from its PTY, as in a real terminal, so it
sees the new size after a `resize`. Add variables with `environment.env`, or pass named
host variables through with `environment.inherit_env`. Set
`environment.home: strict` to make `HOME` a path that doesn't exist.

Each run is its own process group (a job object on Windows). Processes still
running after the program exits are reported as leftovers and stopped.

On macOS and Linux a write guard is on by default (`isolation: auto`):

- Writes outside the run root fail. On macOS each blocked write becomes a
  finding naming the path, and the goal fails at the line of the program that
  tried it.
  Allow extra paths with `environment.writable`.
- Network access goes through a Testrun proxy that allows only the hosts in
  `environment.network.allow` (exact, or `*.example.com`). Other hosts become
  `network` findings.
- On macOS, the keychains and other programs' Unix sockets (such as
  `docker.sock` or an SSH agent) are out of reach; an attempt becomes a
  `keychain` or `network` finding.
- On macOS, and on Linux kernels with Landlock ABI 4 or later, a guarded
  program can connect only to the proxy and service fixtures on loopback, so it cannot reach a local server it started itself on another
  port. Declare such a server as a service fixture instead.
- On Linux the guard uses Landlock, or bubblewrap where Landlock is missing.
  Linux cannot report what it blocked, so findings appear only on macOS, and
  bubblewrap applies neither the network allowlist nor the loopback limit.

Set `isolation: guard` to refuse hosts without a guard, or `environment` to
skip it. Windows has no write guard; `auto` uses environment isolation there
and says so in the result.

For untrusted programs or hermetic Linux runs, `isolation: container` runs
each program in a Docker or Podman container:

```yaml
       environment:
         isolation: container
         container:
           image: debian:stable-slim
```

The binary must run inside that image, so on macOS and Windows it must be a
Linux build. Containers have no network unless `environment.network.allow`
lists a host; any entry turns on the runtime's ordinary network for every
host, without the proxy or `network` findings.

Programs started with `launchctl` on macOS run outside the run and are not
reported.

## Run suites in CI

```console
$ testrun suite run --shard 1/4 --retries 1 --report-dir test-results
```

| Flag | Effect |
| --- | --- |
| `--shard INDEX/TOTAL` | Run one stable part of the goals |
| `--jobs N` | Goals at once; default: up to 8 |
| `--retries N` | Retry failed goals, 0 to 5 times; a goal that passes on retry is reported as flaky |
| `--tag NAME`, `--filter TEXT` | Select goals by tag or path |
| `--arg NAME=VALUE` | Give goals an argument; a name no goal declares is refused |
| `--report-dir DIR` | Write `junit.xml`, `ctrf.json`, `summary.json` and evidence for goals that failed, need a review or took a screenshot |
| `--no-keep-failed` | Remove failed goals' run roots too |

The evidence for a goal holds each program's arguments and
environment, the variables it did not receive, the working directory's added,
changed and removed files, findings, leftovers, terminal recordings and a
transcript of program output. Evidence is redacted like snapshots, and no
evidence file or finding shows your home directory: paths under it appear as
`[HOST_HOME]`. The summary names the shard only when you ran one.

You can use the same report directory again. Each run replaces the reports and
the evidence of the goals it ran. Evidence of goals it didn't run stays, and so
do files you added.

Goals are reported by their path relative to the project root, whether you
named them relatively or with an absolute path, so the baseline matches
either way. JUnit has no "fixed" or "review" status, so it reports a `fixed`
goal as a failure and a `review` goal as skipped, with its questions.

`suite run` exits 1 when the suite fails. With `--json` it prints only the
suite report; read `state` and each goal's `outcome` from it.

Under GitHub Actions, failures also appear as annotations on the failing goal
line and in the job summary, which counts each outcome, including `fixed`.

Suite settings in `cli.suite`:

| Setting | Effect |
| --- | --- |
| `retries`, `jobs`, `timeout_ms` | Defaults for the flags and the per-goal timeout (default 300 s) |
| `fail_on_flaky` | Fail the suite when a goal is flaky |
| `baseline` | A file listing goals expected to fail, one path per line. They report `known`; one that passes reports `fixed` and fails the suite until you remove it |
| `keep_failed_days` | Days to keep failed run roots (default 7) |

Tag a goal with `tags: [quarantine]` to run it without letting it fail the
suite.

Goals live in `goals/` at the project root. To keep them elsewhere, or to add
other files, set `goals.paths` in `testrun.yml`:

```yaml
    goals:
      paths: [goals, checks/smoke.yaml]
```

## Troubleshooting

| Problem | Fix |
| --- | --- |
| `GOALS_NOT_FOUND` | Testrun found no goal to run. Create `goals/` with a goal in it, name a goal file or directory, or set `goals.paths` in `testrun.yml` |
| Workflow syntax error | Check the reported line against the [workflow format](workflows.md) |
| `BINARY_NOT_DECLARED` | Declare the program under `cli.binaries`, pass a path such as `./target/acme`, or set `path_lookup: true` to test the copy on `PATH` |
| `BINARY_BUILD_FAILED` | The result holds the build command's last output; fix the build or its command |
| A goal fails with a `write` finding | The program wrote outside its run root. Fix the program or allow the path with `environment.writable` |
| `WRITE_GUARD_UNAVAILABLE` | Use `isolation: auto` or `environment`, or run on macOS or Linux |
| `SNAPSHOT_UPDATE_REFUSED` (exit status 2) | Run `testrun snapshot accept` locally and commit the snapshots |
| A terminal goal times out on `expect` | Open the kept run root and the `.cast` recording from `--report-dir` to see the screen |
| A step says an element `matches 2 elements` | Narrow the selector with `within` or `nth` |
| `The page shows no …`, or an element `is on the page but hidden` | Check the name and its capital letters in the failure's page text. If something hides the element, do what reveals it first, such as opening its menu |
| `Cannot start chrome: Browser launch requires …` | Check the [supported hosts](browser.md) and CPU architecture. On Linux, use x86_64 and check the [browser prerequisites](browser.md#linux-prerequisites) |
| `The page showed no dialog …` or `The page opened no new page …` | Put `dialog` or `popup` right after the step that opens it, and increase `timeout_ms` if the page takes longer |
| `The screen shows no …` in an app | The element may be off the screen: add `device: scroll_to` first. Compare its name with the labels the failure lists |
| `another goal used DEVICE until the goal's time ran out` | Another goal held the device the whole time. Give each goal its own device, or run them with `--jobs 1` |

Related: [Configure several projects](configuration.md),
[CLI output](cli.md), [AI agents (MCP)](mcp.md).
