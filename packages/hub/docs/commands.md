# Commands, exec and shells

Choose the command based on what you need to run in a registered workspace.

| Goal | Command | What it starts |
| --- | --- | --- |
| Use a target declared in `hub.yml` | [`hub process run test`](#explicit-targets) | The named target and its declared dependencies. |
| Run a one-off command | [`hub process exec -- /bin/pwd`](#exec) | That program in the current workspace. |
| Open a terminal | [`hub shell`](#shells) | An interactive session in the current workspace. |

Exec and shell can use the endpoints of
[an existing execution](#environment-and-binding).
Processes run with your user permissions. The optional
[write guard](sandbox.md) limits where they can write.

Supported manager handovers preserve foreground ownership, terminal input and
output, resize and command exit status. Closing the terminal or MCP connection
still cancels its owned work; command timeouts continue during replacement.
Attached clients without pause-safe handover support keep running under their
current manager and defer replacement.
On macOS, a newer Hub can request a handover after a compatible manager accepts
a command. If the handover defers, that manager keeps serving and `hub manager
status` shows the reason. Explicit `hub manager drain` stops work intentionally.

## Environment and binding

Ad hoc commands and shells receive workspace paths, configured environment and their own
generation ID; recorded ones also receive their execution ID. They are portless by default and start no service.
Use `--execution ID` to borrow that workspace's already-ready execution and its exact
service generations. Hub refuses a missing, stopped, unhealthy or unready
binding; it does not start or wait for it. The borrower holds independent
references, so the original owner's exit does not revoke its endpoints.

Named targets receive only their own ports and ports reachable through explicit
`ready` edges. An unavailable port token refuses before launch. `HUB_GENERATION_ID`
names the actual node instance; finite/ad hoc commands also receive
`HUB_EXECUTION_ID`. Shared services have no single execution ID.

## Explicit targets

A version 2 `hub.yml` puts long-running processes under `services` and finite work
under `commands`. Declare `depends_on: {api: ready}` when a command needs
a service that passed its readiness check. Use `completed` for a finite
prerequisite that must finish successfully and clean up its descendants.
See [a runnable example](run-a-service.md#try-a-command-that-depends-on-the-service)
that starts an HTTP server when a check needs it.

```yaml
version: 2
services:
  api:
    kind: process
    command: [node, api.mjs]
    ports:
      API_PORT: {protocol: tcp}
    ready:
      http: {url: "http://127.0.0.1:${hub.ports.API_PORT}/health"}
commands:
  test:
    command: [pnpm, test]
    depends_on: {api: ready}
    env:
      API_ORIGIN: "http://127.0.0.1:${hub.ports.API_PORT}"
```

In this example, `api.mjs` reads `API_PORT` and returns HTTP 200 on
`/health`. The project's test script reads `API_ORIGIN` to reach the API.

```sh
hub process run test -w feature
```

To run the API independently, use `hub process run api -w feature --detach`.
Keep its execution ID for `hub process stop --execution EXECUTION_ID`.

Target names are positional; `-w` (`--workspace`) selects a stable workspace ID,
name or `project#workspace`. Without it, Hub selects the registered checkout
containing the current directory. Select at least one target. Several roots form one
execution; failure of one cancels that execution's other work.

Other `hub process` commands take `-w` the same way, with three exceptions:
`stop` takes either `-w` or `--execution`, `forget` takes an execution ID, and
`gateway` acts on the whole project.

The foreground client owns its execution. Ctrl+C or a disconnected client
cancels it. A finite root releases its service references when it finishes.
Compatible executions share service instances; stopping one owner preserves
the others, and the final owner triggers dependent-first cleanup. Initialization
commands run once for a service instance; invoking a command explicitly runs it
fresh. Port tokens require an owned port or an explicit `ready` dependency.

`--detach` is available only when every root is a service. It returns the durable
execution and startup operation before readiness. Inspect the operation or workspace
to follow startup. `process stop --execution` targets one owner; workspace-wide `process stop` closes
admission until its current executions finish cleanup.

Repeat `--set-env NAME=VALUE` to override the project configuration's top-level `env` values for this
execution, as `hub config check` and `hub config plan` do:

```sh
hub process run test -w feature --set-env NODE_ENV=test
```

Duplicate, reserved or unsupported names refuse before anything starts.

To retry a run safely when its reply might be lost, pass `--request-id` with
32 lowercase hexadecimal digits. Repeating the same command with that ID returns
the original execution instead of starting another. The targets and overrides
belong to the request, so changing them under the same ID refuses. Without the
option, Hub generates an ID for each run.

A finite command runs until it exits or you stop it. Set `timeout_ms` to give
it a deadline in milliseconds. Services have no implicit lifetime timeout.

Build runners such as Turborepo can start tasks in separate process groups.
Hub follows observed descendants by default. Set `process_groups: strict`
on a command to require one group.

```yaml
commands:
  build:
    command: [pnpm, turbo, run, build]
```

The command waits for its tracked descendants to exit. Cancellation or a timeout
also stops those descendants. Hub tracks processes it can observe and verify by
their native identity. A child that detaches and loses its ancestry before Hub
observes it can fall outside that tracking.

## Record MCP tool discovery

Use `hub mcp catalog show NAME` to inspect recorded tool names offline.
Use `hub mcp catalog probe NAME` to discover a configured stdio server, which
Hub starts and stops, or an anonymous HTTP server, after confirming the launch
or endpoint. To save a complete `tools/list` capture made
by another client, run `hub mcp catalog import NAME --from FILE`. Recording
is optional: `hub setup` publishes the tool permissions in `.hub/mcp/` as
written. For HTTP connections Hub forwards, rerun `hub setup --server NAME`
after recording so Hub pauses approvals when the server's tools change.
Hub's own standard MCP launch uses its bundled tool catalog.
When a stdio launch passes `{agent}`, include `--agent NAME` with
`show`, `probe`, or `import`. Hub keeps a separate catalog for each agent.

## Exec

For builds and diagnostics inside an owned Compose container, use
`--execution ID --target TARGET --service SERVICE`; see
[build and restart one application](compose.md#build-and-restart-one-application).
These container operations can repair an unready group. Host exec retains the
ready-execution requirement described above.

```sh
hub process exec -w feature -- node scripts/seed.mjs --count 10
hub process exec -w feature --execution EXECUTION_ID -- node scripts/seed.mjs
```

Everything after `--` is passed exactly, with no shell and no token expansion.
The executable is found on the command's `PATH`. A workspace without a `hub.yml` can
still run exec with its workspace environment.

A command runs at the checkout root. To run it in another folder, pass `--cwd`
with a path relative to the checkout:

```sh
hub process exec -w feature --cwd packages/api -- pnpm test
```

The folder must exist inside the checkout. An absolute path, a path containing
`..`, or a link that leads outside refuses with `runtime_cwd` before the command
starts. `--cwd` does not apply to commands inside a Compose container. If the
project's manager was started by an earlier Hub, the command refuses with
`manager_upgrade_required`: run `hub manager drain` or let its work finish, then retry.

Every exec has a recorded execution and a native guard. Ordinary human execs
attach a PTY when stdin, stdout and stderr are all terminals. Redirecting any
stream uses separate input/output pipes, preserving stderr redirection.
Execs requested with `--json`, `--request-id` or `--execution` use the
recorded-output interface. Neither route has a deadline unless you pass
`--timeout-ms`, and neither starts configured services implicitly.
Hub stops owned background children and verifies cleanup before releasing the
workspace. `hub status` reports the hosting execution, and workspace stop
includes it, with the usual safeguard against stopping your own session.

Without a PTY, host exec follows verified descendants across process groups and
sessions, so a test runner such as `cargo nextest`, whose test processes finish
before it does, completes with its own exit status. The exec ends when its
program exits, and Hub stops descendants still running then, such as Git's
detached background maintenance. A piped exec returns the program's exit status;
a recorded-output exec, including MCP `process_exec`, reports
`job_descendants`. Cancellation and `--timeout-ms` also stop followed descendants.

### Commands that start background processes

When an exec's program exits, Hub stops the background processes it tracks, even
ones that detached into their own session. A process that detaches before Hub
observes it can keep running untracked, so don't use an exec to start one you
want to keep. Choose another way to run it:

- Declare a server or watcher as a service and start it with
  `hub process run NAME --detach`. You can then follow it with
  `hub process logs` and end it with `hub process stop`.
- When a tool starts a helper you don't need, such as a build daemon, use the
  tool's option to run without it.

Hub's own managers are the exception. A manager that a `hub` command starts
inside an exec keeps running after Hub verifies that it owns itself.

If a recorded exec reports `job_descendants`, its program succeeded and left
processes behind, which Hub stopped. `process_escaped` means that a process left
Hub's supervision. Hub releases the execution once that process exits. If it stays, follow
[when cleanup is blocked](processes.md#when-cleanup-is-blocked).

### Exec across one project

```sh
hub process exec --all-workspaces --dry-run -- git status --short
hub process exec --all-workspaces -- git status --short
hub --project /path/to/project process exec --all-workspaces --jobs 4 -- git status --short
```

Hub snapshots the selected project's registered workspaces, including the
registered project root and stopped workspaces. It skips registrations already
removed and checks each selected checkout again when its turn comes. A new
registration made during the run waits for the next invocation. Preview lists
the initial selection and marks unavailable checkouts without running the command.

Commands run one at a time by default, in workspace name order. Use `--jobs N`
to run up to N at once, capped by Hub's project execution limit. If other work
already holds an execution slot that the batch needs, Hub reports the refusal
for that workspace and continues. Each command uses its
own checkout, a closed stdin, the ordinary exec environment and any configured
write guard. These commands start no configured services. Use `--timeout-ms`
to give each command its own deadline; there is none by default. This CLI mode
cannot be combined with `--workspace`, `--execution`, `--target`, `--service`,
`--cwd` or `--request-id`.

Human output labels the workspace and summarizes the results. With `--json`,
`data.results` contains one row per selected workspace with `workspace_id`,
`workspace`, `checkout`, and `outcome`. Outcomes are `ready` in preview,
`succeeded`, `unavailable`, `removed`, `failed`, `timed_out`, `cancelled`, or
`cleanup_unverified`. Each row gives the `execution_id`, `exit_code` and
`signal` when available. An `error` gives the code and message when Hub reports
a diagnostic. Use `hub operation show EXECUTION_ID` to find the
saved output handles for that command.

Hub continues after individual failures. The aggregate status is 0 when every
workspace succeeds or previews as ready, and 1 if any fails or the selection
is empty. Ctrl+C or a closed human output stream stops queued launches and
exits 130 after requesting and checking cleanup for this invocation's commands.
Unrelated executions stay running. After Ctrl+C, a stalled output consumer
may receive only part of the result.

## Output, exit status and Ctrl+C

In human mode, a single-workspace exec streams stdout and stderr and exits
with the program's status. Piped exec streams preserve bytes exactly. A signal exit becomes 128 plus the signal number,
a timeout 124, cancellation 130, and an unverified cleanup 1. Ctrl+C cancels only
this execution: its guards stop its unshared commands and descendants. Closing
the client cancels its execution. Retained results remain available with
`hub operation show ID`.
Input EOF or a program closing its input leaves its output relay running.
Hub waits for pending delivery to slow output readers after the program exits.
For attached sessions, SIGTERM, SIGHUP and off-terminal Ctrl+C interrupt stalled output delivery and
operation or workspace-close waits, with statuses 143, 129 and 130.
For attached execs and shells, if a stdout or stderr consumer closes early,
as with `hub process exec -- yes | head -n 1`,
Hub cancels that execution and verifies owned cleanup before returning. This
uses the cancellation exit status, 130; unverified cleanup remains an error.
After a completed session, waiting for an associated workspace close is advisory:
a wait failure is reported on stderr and preserves the program result and status.

Timeout status comes from the recorded failure code; a target name containing
`timeout` does not affect its exit status. Cancellation exits 130 whatever the
number of roots. The other codes apply to a single root; when several roots
fail, for a timeout or anything else, `process run` exits with 1.

If Hub cannot verify a command's cleanup, the command's services stay held until
it settles; see [when cleanup is blocked](processes.md#when-cleanup-is-blocked).
Once you end the processes `hub doctor` lists under `leftover_processes`, the
next Hub command that changes something settles the generation and releases
services held only by that execution. Services shared with another execution
keep running; the original command failure remains in the final result.

With `--json`, output is not copied into the envelope. The final envelope carries
the execution and node outcomes with exit codes, signals, failures and cleanup
errors. Ad hoc commands also expose a `command` result. The CLI still exits with
the command's status. Read the
output afterwards using the node operation ID shown by status with
`hub process logs -w feature --operation NODE_OPERATION_ID`. `--request-id` preserves execution
identity; reusing it with different arguments refuses with `request_conflict`.

A finite command that exits while leaving descendants running fails its target
and has those descendants stopped. Its result retains the exit status and cleanup
outcome separately.

## Shells

```sh
hub -w feature
hub -w feature -- codex
hub -- claude
hub shell -w feature --shell /bin/zsh
hub shell -w feature --execution EXECUTION_ID -- python3
```

Without `-w`, `shell` uses the workspace whose checkout contains the current
folder. `hub -- <command>` is short for `hub shell -- <command>`, and
`hub --` alone opens your shell.
`hub -w WORKSPACE` (or `--workspace WORKSPACE`) opens the default shell in another
workspace, and `hub -w WORKSPACE -- COMMAND` runs a command there; they are short for
`hub shell -w WORKSPACE` and `hub shell -w WORKSPACE -- COMMAND`. Use the full
`hub shell` form for its other options.
`shell` needs a terminal session and has no MCP tool.

The first `hub workspace create` or `hub workspace attach` registers the project
root too, so this shortcut works from the main folder. `hub init` alone does not
register a workspace. See [root registration](workspaces.md) for naming and removal.

An explicit workspace can be selected from another folder. Hub sets the command's
working directory to that workspace's checkout; it does not change the parent
terminal's directory or move an already running agent conversation:

```sh
hub -w 'acme#review' -- codex
hub -w 'acme#review' -- codex resume -C /path/to/acme-review SESSION_ID
```

For resume, replace `SESSION_ID` with the exact Codex conversation ID and `-C`
with the selected checkout path. See [agent handoffs](mcp.md#continue-the-conversation-in-a-workspace)
for session identification and custom profiles.

`shell` runs `$SHELL` (or `--shell`, or `/bin/sh`), or the command after `--`,
in the workspace's checkout with the workspace's environment and write guard.

Use `hub shell --secrets PROFILE` to open a shell with an explicit
[development secret profile](process-secrets.md#open-a-shell-with-named-inputs).

### Owned shells

Every shell has a recorded execution under the project manager. With a terminal,
it runs on a private PTY: window size, job control and Ctrl+C reach the shell;
your terminal enters raw mode and is restored when the relay exits. With piped
input, Hub preserves separate stdin, stdout and stderr. Closing input does not
stop the program. There is no deadline unless you pass `--timeout-ms`.

The shell and its observed descendants remain protected after program or launcher
exit until Hub verifies cleanup. Workspace stop includes these sessions and
refuses an unacknowledged self-stop. Removal from inside accepts a deferred close;
see [close from inside](workspaces.md#close-a-workspace-from-inside-it).

`--execution ID` explicitly borrows that execution's ready services and ports.
Opening a portless shell starts no configured services.

Before launching the child, Hub queries the terminal's focus-reporting setting
with a bounded 150 ms wait. Hub preserves input received during the query and
uses the reported setting to restore focus reporting after normal exit, hangup
or explicit stop. Restoration requires a terminal that can accept output and a
relay that has time to finish. See [deliberate self-stop](processes.md#stop-services-and-commands)
before stopping a workspace from an agent running inside its shell.

Shells inherit the requesting client's full environment, including terminal,
theme and color settings, and your home and XDG folders, so command-line tools
stay logged in. Configured environment overrides caller values. Hub
replaces workspace identities, workspace folders and temporary paths, discards inherited
HUB_* keys and declared service port values, and supplies only explicitly
borrowed ports. In a terminal shell, ANSI foreground/background styling and
terminal queries and replies pass through the PTY relay.

A terminal shell is a session leader on its PTY. Its jobs, including background jobs
left running when it exits, are owned and stopped when it ends. Closing the
client hangs up the shell, as closing a terminal window does. Stopping the
workspace hangs up its terminal shells before ports are released. Shell output is
relayed to the client only and is not logged.

Only the client that started the shell can attach, within ten seconds, using a
one-time token over an owner-private socket beside the project's manager endpoints. A shell keeps the
environment it started with; after a restart, open a new shell for the new ports.

Session supervision is cooperative. Hub retains birth receipts for observed
descendants, including those that leave the original process group. A daemon
that creates a separate OS session with `setsid`, reparents and closes its
descriptors before observation can evade tracking. This does not create a Hub
workspace. See [native limits](processes.md#native-limits).
