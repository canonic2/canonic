# Test command-line programs

Testrun can test a command-line program end to end: a one-shot command, an
interactive terminal program or an MCP server. Each run gets a fresh,
isolated directory seeded from fixtures you declare, so tests never touch your
home folder or each other. You write the checks as goal files, which run the
same way from your terminal, from CI and from a coding agent through MCP.

Use it when you want to check what a user of your CLI sees: exit codes,
output, files the program writes, a full-screen terminal UI, or the tools
your MCP server publishes.

## Before you start

- Testrun installed on `PATH` ([Distribution](distribution.md)).
- A program to test that your project can build. The examples use a fictional
  `acme` CLI built into `target/acme`.
- macOS or Linux for the write guard. On Windows, runs use environment
  isolation only (see [Isolation](#isolation)).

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

2. Create `tests/goals/init.goal`:

   ```text
   use repo
   run acme --version
   stdout matches '^acme \d+\.\d+\.\d+$'
   file acme.toml == want.toml
   run acme init again
   stdout contains 'Initialized again'

   -- want.toml --
   name = "demo"
   ```

   Each line is a step. `use repo` seeds the working directory from the
   fixture, `run` starts the program, and the lines after it check what it
   did. A `run` whose exit you don't check must exit 0. The section after
   `-- want.toml --` is an inline file the goal compares against.

3. Run it:

   ```console
   $ testrun suite run
   ```

   Testrun builds `acme`, prepares the fixture, runs the goal in its own run
   root and prints each goal's outcome. The command exits 1 when a goal
   fails. A failing goal's run root is kept for inspection; its path is in the
   result.

## Snapshots

A snapshot keeps a command's whole result (command, exit code, stdout and
stderr) in a file beside the goal, so you don't write the expected text by
hand:

```text
snapshot as help acme --help
```

The first run fails because the snapshot is new, and writes
`tests/goals/snapshots/init/help.snap.pending`. Review it, then accept it:

```console
$ testrun snapshot accept
```

Later runs compare against `help.snap` and write a new pending file when the
output changes. A snapshot file the goal no longer uses also fails the goal.

Before comparing, Testrun replaces changing values with placeholders: run
paths with `[ROOT]`, `[CWD]`, `[HOME]` and `[TMP]`, your own home directory
with `[HOST_HOME]`, timestamps with
`[TIME]` and loopback addresses with `[LOCALHOST]`. On Windows, `\`
becomes `/` and the `.exe` suffix is dropped, so write `acme[EXE]` to match
on every OS. In expected text, `[..]` matches any text within a line and a
`...` line matches any number of lines. Add your own placeholders under
`cli.redact`:

```yaml
       redact:
         "[VERSION]": '\d+\.\d+\.\d+'
```

`--update-snapshots` writes changes in place for local work. It is refused in
CI (when `CI` is set) with `SNAPSHOT_UPDATE_REFUSED` and exit status 2, the
status for invalid arguments, so CI never updates a snapshot.

## Test a terminal program

A `terminal` step starts the program in a pseudo-terminal with a real
terminal emulator. Assertions read the emulated screen, not raw bytes:

```text
terminal --size 100x30 acme ui
wait text Projects within 5s
press Down Enter
wait text 'demo selected'
screen contains 'demo selected'
press Ctrl-C
wait exit
```

Always `wait` for what you expect instead of pausing for a fixed time. Keys
use names such as `Enter`, `Tab`, `Up`, `PageDown`, `F5`, single characters
and `Ctrl-`, `Alt-` or `Shift-` prefixes. `type` sends text, `paste` pastes
(bracketed when the program turned bracketed paste on), `resize 120x40`
resizes, `signal INT` signals the program
and `click 'Save'` clicks the first place that text appears on screen.

Failed terminal goals keep an asciinema recording of the session with the
evidence.

## Test an MCP server

An `mcp` step starts the server and keeps one MCP session for the rest of the
goal:

```text
mcp acme mcp serve
list tools -> snapshot tools
call greet '{"name":"Ada"}'
result contains 'Hello Ada'
expect notification notifications/progress within 5s
call greet '{}'
result error tool
```

Use `mcp --url https://mcp.example.com/mcp` for a server that is already
running over Streamable HTTP. Every exchange must succeed unless a
`result error` step expects it to fail. Failures have a class:

| Class | Meaning |
| --- | --- |
| `transport` | The server process or connection failed |
| `auth` | The HTTP server refused the credentials (401 or 403) |
| `protocol` | A JSON-RPC error response, including invalid parameters, which many servers return for an unknown tool |
| `tool` | The tool ran and returned `isError: true` |
| `schema` | The tool's structured result does not match its output schema |
| `timeout` | No answer in time |

 `expect notification`
asserts a message the server sent on its own, and `answer accept JSON`,
`answer decline` or `answer cancel` answers the server's next elicitation.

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
$ testrun --target "$TARGET" disconnect --save-goal tests/goals/explored.goal
```

`connect` also returns the run's environment, the binary's digest
and version, the fixture digest and the isolation that applied. Paths under
your home directory, such as entries of the inherited `PATH`, appear as
`[HOST_HOME]` in `connect` and `status` results, even when you run Testrun
with `HOME` set elsewhere. `observe`
returns output since a cursor, or the terminal screen. `wait` waits inside
Testrun for exactly one of `text`, `regex`, `idleMs`, `exit` or an MCP
`message` and says whether the program `settled`, is `still_running` or was
`killed`. It returns the newest output, or with `cursor` set to an earlier
`nextCursor`, only the output after it.

When an `act` action is refused, the error names the failed action's `index`,
the results of the actions before it in `completed`, and whether the failed
action may have sent input in `dispatched`. Refusals such as `MOUSE_DISABLED`
or `PROGRAM_EXITED` send nothing and report `dispatched: false`.

`--save-goal` writes everything you did as a goal file, with a `wait` before
each action in place of a pause, so you can replay the session. Where you
acted on what you observed rather than on a `wait`, the saved wait is the
terminal's cursor line, such as `wait text 'Name:'`. When the cursor line is
blank, it's the last line on screen without a leading prompt such as `>` or
`$`, because a replay can print that prompt elsewhere; a line that is only a
prompt becomes `wait idle 200ms`. Review the saved waits before you commit
the goal: your own `wait` steps are the most precise. Text given
with `connect --stdin` becomes the goal's stdin file, a terminal session ends
with its `wait exit CODE`, and each finding becomes a `violation` step, or
`violations none` when there were none.

Through MCP, agents use the `connect` tool with `kind` (`command`,
`terminal` or `mcp`), then `act`, `observe`, `wait`, `status` and
`disconnect`, and `suite_run` and `snapshot_accept` for goal files.

## Fixtures

A fixture is the starting state of a goal's working directory:

| Field | Meaning |
| --- | --- |
| `tree` | A directory, relative to the project root, copied in first |
| `files` | Inline files: path → contents |
| `setup` | Commands run once, in isolation, to finish the fixture |
| `extends` | Another fixture to start from |
| `params` | Defaults for `{{name}}` in setup arguments, environment and file contents; override with `use repo branch=dev` |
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

Goals that `use api` receive its URL in `ACME_API_URL`, and the URL is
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
running after the program exits are reported as leftovers and stopped; assert
none with `leftovers none`.

On macOS and Linux a write guard is on by default (`isolation: auto`):

- Writes outside the run root fail. On macOS each blocked write becomes a
  finding naming the path, and the goal fails at the line of the program that
  tried it unless a step expects it: `violation write /Users/acme/.acmerc`
  or, as saved goals write it, `violation write '[HOST_HOME]/.acmerc'`.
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
| `--report-dir DIR` | Write `junit.xml`, `ctrf.json`, `summary.json` and evidence for failed goals |
| `--no-keep-failed` | Remove failed goals' run roots too |

The evidence for a failed goal holds each program's arguments and
environment, the variables it did not receive, the working directory's added,
changed and removed files, findings, leftovers, the output transcript and
terminal recordings. Evidence is redacted like compared output, and no
evidence file or finding shows your home directory: paths under it appear as
`[HOST_HOME]`. The summary names the shard only when you ran one.

Goals are reported by their path relative to the project root, whether you
named them relatively or with an absolute path, so the baseline matches
either way. JUnit has no "fixed" status, so it reports a `fixed` goal as a
failure.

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

Tag a goal `tag quarantine` to run it without letting it fail the suite.

## Run README examples as tests

Markdown files with `console` blocks run as goals when they are under a goal
directory:

````markdown
```console
$ acme --version
acme [..]
$ acme init
? 2
usage: acme init NAME
```
````

`$` lines are commands; the lines after them are the expected output, and
`? CODE` the expected exit code (default 0). Mark a block `console,ignore` to
skip it, and add goal steps with comments such as `<!-- testrun: use repo -->`.

## Goal file reference

Words split on spaces; quote with `'…'` (literal) or `"…"` (with `\n`, `\t`,
`\e` and `\xHH` escapes). Start a line with conditions to run it only when
they hold, such as `[macos]`, `[!windows]`, `[exec:git]`, `[env:CI]`,
`[guard]`, `[net]` or `[container]`. `!` before an assertion negates it.

| Step | Effect |
| --- | --- |
| `tag NAME…`, `timeout DURATION` | Goal tags and time limit |
| `skip [REASON]` | Skip the goal, usually behind a condition: `[!exec:git] skip` |
| `use FIXTURE [NAME=VALUE…]` | Seed the working directory |
| `env NAME=VALUE`, `cd DIR` | Set a variable or the directory for later programs |
| `run [--stdin FILE] PROGRAM ARGS…` | Run a command to completion |
| `snapshot [as NAME] PROGRAM ARGS…` | Run a command and compare its whole result with a snapshot |
| `exit CODE`, `exit nonzero` | Check the last command's exit |
| `stdout`, `stderr`, `output`, `screen`, `result` + `contains TEXT`, `matches RE`, `== FILE`, `snapshot NAME`, `empty` | Check text |
| `file PATH` + the same checks or `exists` | Check a file in the working directory |
| `tree DIR == WANT_DIR` | Compare two directories |
| `json stdout /pointer == JSON` | Check a JSON value (also `stderr`, `result`, `file:PATH`) |
| `violations none`, `violation write PATH`, `violation network HOST`, `violation keychain SERVICE`, `leftovers none` | Check isolation findings |
| `terminal [--size COLSxROWS] PROGRAM ARGS…` | Start a terminal program |
| `wait text\|regex\|idle\|exit [CODE]\|notification … [within DURATION]` | Wait for a condition |
| `type`, `paste`, `press`, `resize`, `signal`, `click TEXT [nth N]`, `close` | Terminal input and stop |
| `mcp PROGRAM ARGS…`, `mcp --url URL` | Start an MCP session |
| `list tools\|resources\|templates\|prompts`, `call TOOL [JSON]`, `request METHOD [JSON]` | MCP requests; add `-> snapshot NAME` to snapshot the result |
| `result error [CLASS]`, `expect notification METHOD`, `answer …` | MCP assertions and elicitation answers |

Durations use `ms`, `s` or `m`.

## Troubleshooting

| Problem | Fix |
| --- | --- |
| `BINARY_NOT_DECLARED` | Declare the program under `cli.binaries`, pass a path such as `./target/acme`, or set `path_lookup: true` to test the copy on `PATH` |
| `BINARY_BUILD_FAILED` | The result holds the build command's last output; fix the build or its command |
| A goal fails with a `write` finding | The program wrote outside its run root. Fix the program, expect it with `violation write PATH`, or allow the path with `environment.writable` |
| `WRITE_GUARD_UNAVAILABLE` | Use `isolation: auto` or `environment`, or run on macOS or Linux |
| `SNAPSHOT_UPDATE_REFUSED` (exit status 2) | Run `testrun snapshot accept` locally and commit the snapshots |
| A terminal goal times out on `wait` | Open the kept run root and the `.cast` recording from `--report-dir` to see the screen |

Related: [Configure several projects](configuration.md),
[CLI output](cli.md), [AI agents (MCP)](mcp.md).
