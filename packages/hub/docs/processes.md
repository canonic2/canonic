# Run explicit targets

Hub runs the services and finite commands you name in `hub.yml` along
with their declared dependencies. Creating or inspecting a workspace and
opening a shell leave its application services idle.

- [Run your first service](run-a-service.md) for a complete example.
- [Define dependencies](#define-dependencies) and set up [readiness and ports](#readiness-and-ports).
- [Check logs](#inspect-without-keeping-a-manager-alive) or
  [stop an execution](#stop-services-and-commands).
- [Diagnose blocked cleanup](#when-cleanup-is-blocked) before retrying a run.

For a project that defines `web`, `api`, and `test`, these are three
separate ways to select targets.

~~~sh
hub process run web -w acme#feature
hub process run api web -w acme#feature
hub process run test -w acme#feature
~~~

The foreground client owns that execution. Ctrl+C or a disconnected client ends
only its execution and waits for owned cleanup. An unrelated execution retains
its services. Use an explicit detached owner to keep service roots running after
the CLI returns:

~~~sh
hub process run web -w acme#feature --detach
hub operation show STARTUP_OPERATION_ID
hub workspace show -w acme#feature
hub process stop --execution EXECUTION_ID
~~~

Detach returns distinct execution and startup-operation IDs. Startup succeeds
when the selected closure becomes ready; the service execution stays active.
Detached finite commands are refused. When a process command takes
`-w` (`--workspace`), give a workspace ID, an unambiguous name or a
`project#name` address. Without it, the command uses the workspace whose
checkout contains the current directory.

Use `hub process list --running -w acme#feature` to inspect work the current
manager is starting or running. The equivalent MCP call is
`process_list` with `{"workspace":"acme#feature","running":true}`. Omit the
filter to page through retained history too.

The **execution ID** selects the owner you can stop. Follow the **startup
operation ID** to see whether the requested targets became ready. If a run
reports a blocker, inspect the operation for the **generation** named in
that error.

## Define dependencies

~~~yaml
version: 2
commands:
  setup:
    command: [pnpm, install, --frozen-lockfile]
    timeout_ms: 600000
services:
  worker:
    kind: process
    depends_on: {setup: completed}
    command: [/bin/sleep, "300"]
    ready:
      exec: {command: [/usr/bin/true]}
~~~

Both maps share one target namespace. A ready edge requires a service with an
explicit check. A completed edge requires a finite command to exit zero with
verified descendant cleanup. Hub validates the entire graph before effects,
then resolves tools, ports and Compose inputs for the selected closure.
Selected nodes can launch only after their port reservations are claimed and
Hub's temporary bind probes have closed. A reservation failure cancels the
execution and cleans any reservations already claimed.

Independent eligible nodes can launch concurrently. A setup command is fresh
for a new service instance. Compatible consumers share that instance and its
initialization. Explicitly invoking the command again runs it afresh. There is
no inferred dependency, default target or command completion cache.

A service retains its declared service dependencies until it stops, including
services reached through a completed command. Endpoints are available only from
owned ports and the explicit transitive ready-edge closure; a token never creates
an edge.

## Shared services and failures

A failed `hub process run` names the failing target when known, reports the
observation and gives a command for inspecting that specific failure. JSON and
MCP results include `failure_diagnostic.next` and, when the launch receipt has
more detail, `failure_diagnostic.message`. Configuration and planning
errors give a command in their error context.

Compatible executions in one workspace share exact service generations. Different
workspaces have separate processes and resources. `service_conflict` names the
generation, its owners and the reason it cannot be reused. Hub rejects the whole
request before admitting it, so none of the requested targets start. You can
retry after addressing the cause without duplicating work from the rejected run.

For changed launch inputs, Hub shows the fields that differ with their values
redacted. Restore inputs that match the running service, or stop its owning
executions and start a replacement. Use a [checked replacement](compose.md#stop-restart-and-interrupted-work)
when applying Compose configuration changes, or [recreate one member](compose.md#recreate-one-member-after-a-configuration-change)
when only its settings changed. To reload code in a running Compose
member using its existing configuration, use an [execution-specific restart](compose.md#build-and-restart-one-application).
If readiness or cleanup blocks reuse, the error points to the blocking generation's
operation so you can follow it before retrying.

If the manager's reply is lost, Hub looks for the request in committed state and
returns the registered operation ID when found. Follow it with `hub operation show ID`
or MCP `operation_show`. If Hub cannot verify the outcome, check current execution
state before trying again and reuse the same request ID and arguments.

A failed root fails its execution as a unit. A failed shared dependency fails its
consumers. Cleanup releases only those owners' references. Last-owner cleanup
stops dependents before dependencies. Unverified cleanup retains receipts and
remaining references until Hub can verify it (see
[blocked cleanup](#when-cleanup-is-blocked)); it cannot report success.

If a guard handshake or native spawn fails, use `hub operation show INSTANCE_ID`
or `operation_show` with the failed instance ID. The operation includes the
manager or guard error even when the command produced no logs. Hub retries a
transient guard startup failure once, before authorizing the command to run.

[Lifecycle hooks](hooks.md#run-a-command-at-a-lifecycle-event) can prepare a
target before launch or run a command at readiness, completion or stop.

## Readiness and ports

Declare each listener on its owning service:

~~~yaml
version: 2
services:
  api:
    kind: process
    command: [node, server.mjs, "${hub.ports.API_PORT}"]
    ports:
      API_PORT: {protocol: tcp}
    ready:
      tcp: {port: API_PORT}
~~~

Bind to loopback and use the allocated value. Hub checks native listener
ownership and can accept an answering network probe with an ownership warning.
Exec readiness and gateway routes require a verified listener. After a service
becomes ready, Hub rechecks stable listeners at intervals of up to five seconds.
Set `fixed: 41000` to request a particular port. If it is occupied, Hub
reports the conflict and any observed listener PIDs.

Readiness accepts a local HTTP check, TCP check, exec check or Compose health.
HTTP accepts HTTP/1.0 or HTTP/1.1 status 2xx without waiting for the response
body or connection close. Gzip and chunked bodies do not affect that decision;
redirects are rejected. Each network attempt is bounded to two seconds overall,
or the remaining readiness time when shorter, allowing dev servers time to
respond during compilation. Network I/O runs outside the observation loop,
with at most one in-flight attempt per service. A failed
readiness deadline includes the final probe's transport,
status-line or ownership rejection in the execution failure.
Exec attempts have a two-second deadline. Readiness defaults to sixty seconds;
ready.timeout_ms accepts up to 24 hours. A portless unchecked service can run,
but cannot satisfy a ready edge or publish a route. After readiness, a failed
probe suspends routes and retries for `ready.timeout_ms`. Recovery within that
window keeps the same processes and executions. Continuous failure for the
whole window reports the service `unhealthy` and the workspace `degraded`, with
routes still suspended; every process and execution keeps running, and the
service returns to `ready` when its check passes again. Process exits and
violations of the configured listener checks fail immediately. Hub never
automatically restarts applications.
An inconclusive ownership observation resets the recovery clock; waiting for
an in-flight answer does not create a new observation.
Planned manager handover waits while a service is recovering or degraded.
It also waits while more than eight foreground executions are attached. The
current manager keeps serving them until a later handover can proceed.
If no root remains ready or running during recovery, the execution reports
`waiting`. New `process exec` commands bound to that execution refuse with
`execution_not_ready` while any required service is unready. Existing processes
keep running; readiness recovery restores normal admission.
An exec attempt timeout sets readiness false and records a transient
`probe_timeout` marker. Hub retries within the readiness window; a completed
attempt clears that marker. A readiness deadline still reports the last timeout
if no attempt has completed since it.
Once a native service is running with unchanged verified readiness, listener
ownership and HTTP/TCP checks back off together from 500 ms to at most 5 seconds.
Endpoint loss while the process stays alive is detected on a scheduled check;
guard/process observations and stop requests stay on the fast loop. A changed,
failed or unobserved check resets the backoff.
A ready Compose service's HTTP/TCP check backs off the same way while Docker
reports its containers healthy; losing Docker health resets it.

### Follow child process groups

Hub follows observed descendants when a task runner creates separate process
groups or sessions. It accepts their verified listeners and checks that tracked
descendants exit on stop. Use `process_groups: strict` to require containment.
Keep the service's foreground command running for the life of the service.

For a native HTTP or TCP probe on an allocated port, the default accepts
a successful response with a warning if Hub cannot verify listener ownership.
An observed foreign listener fails startup with a port conflict.
Set `ownership: strict` on the service to require proof. Gateway routes and
direct TCP URLs can use verified IPv4 or IPv6 loopback on the allocated port.
An IPv6 direct URL uses `[::1]`. A fixed port conflict reports listener
PIDs when the host can observe them.

### Restart one process service

```sh
hub process restart --execution EXECUTION_ID --target supabase
```

Use `process_restart` with `execution` and `target` over MCP. Select a started
process service referenced by the live execution, with its dependencies ready.
Hub finishes cleanup of its
old process, runs its configured `after_stop` hook, and relaunches it using its
existing launch plan. The service retains its port leases, and other processes in
the execution keep running during the restart. If several executions share the
service, they all use the replacement. Routes wait for fresh readiness before
resuming traffic.

The call waits for readiness. If `--timeout-ms` expires first, the CLI exits
nonzero and MCP reports `restart_wait_timeout`. Both return the pending operation
ID while the manager continues the restart. Use `hub operation show ID` to follow it or repeat the
request with the same `--request-id`. Start a new execution to apply launch
configuration changes or obtain fresh launch-time secret inputs. To restart a
Compose member, [include its service name](compose.md#build-and-restart-one-application).
To apply a member's changed settings, [recreate it](compose.md#recreate-one-member-after-a-configuration-change).

### Use ports published by a Docker tool

A foreground process service can start a tool that publishes its ports through
Docker. Declare the Docker context and container label selectors for each
delegated port. Use `label` for one exact match, `labels` for a list of exact
matches, or `label_prefix: key=prefix` for a value prefix. When supplied
together, all selectors must match the same container.

~~~yaml
version: 2
services:
  supabase:
    kind: process
    command: [./scripts/start-supabase]
    docker_context: desktop-linux
    ports:
      SUPABASE_API_PORT:
        protocol: tcp
        listener:
          docker:
            label: "com.supabase.cli.project=hub-${hub.workspace_id}"
    ready:
      tcp: {port: SUPABASE_API_PORT}
      timeout_ms: 600000
    route: {port: SUPABASE_API_PORT}
  api:
    kind: process
    command: [node, api.mjs]
    depends_on: {supabase: ready}
    env:
      SUPABASE_URL: "http://127.0.0.1:${hub.ports.SUPABASE_API_PORT}"
hooks:
  after_stop:
    - action: command
      id: stop-stack
      target: supabase
      command: [./scripts/stop-supabase]
      timeout_ms: 900000
~~~

The project scripts configure Supabase with the project ID `hub-$HUB_WORKSPACE_ID`,
the allocated `SUPABASE_API_PORT`, and the same Docker engine selected in Hub.
Declare additional published ports the stack needs and configure the tool to
use each allocated value. The start script runs `supabase start` and stays
in the foreground after it returns. If ports open before migrations and seeds
finish, have the start script record successful completion and use an exec
readiness check that verifies it. Use a distinct loopback Docker network
per workspace if your Supabase CLI requires one. See the loopback instructions
in [Supabase local development](https://supabase.com/docs/guides/local-development).

Hub verifies the selected Docker engine and requires a single matching,
running and unpaused container publishing the allocated TCP port. A wildcard
publication is accepted with an exposure warning in run output, status and
`hub doctor`. The HTTP or TCP readiness check must also pass.
Use the direct loopback address or enable the [HTTP gateway](routing.md#route-a-service)
to use `route`. A failed Docker inspection suspends the route while Hub retries.
Hub resumes forwarding after it verifies the listener and readiness passes.
Use [command-hook approval](hooks.md#run-a-command-at-a-lifecycle-event)
to enable the stop script. Have it use the project ID recorded by the start
script and run the tool's own cleanup on the same engine. Hub observes the
delegated containers, and the tool owns their lifecycle and data.

### Reseed a workspace's Supabase database

The Supabase CLI owns the database volumes it creates. To replay migrations and
seeds for one local stack, run `supabase db reset` using the same
workspace-specific Supabase configuration and Docker engine as its start
script. The command targets the local stack by default and discards that
database's existing data.

For repeat use, add a finite command to your `hub.yml`:

~~~yaml
commands:
  reseed:
    command: [./scripts/reset-supabase]
    depends_on: {supabase: ready}
    timeout_ms: 600000
~~~

Have `reset-supabase` select and verify the same local project ID
(`hub-$HUB_WORKSPACE_ID` in the example above), working directory and Docker
engine as `start-supabase`, then invoke `supabase db reset`. Run it
explicitly with `hub process run reseed -w acme#feature`. Its ready dependency
gives the command a running stack for the duration of the reset.

[Supabase CLI reference](https://supabase.com/docs/reference/cli/supabase-db-reset)

## Use a borrowed service

Use `kind: borrowed` for an endpoint another tool or person starts. The
readiness command runs in your checkout and should exit zero once the service
can accept work. Hub watches the check while the target is in use. Starting or
stopping the Hub execution only starts or stops the checker. The external owner
handles the service, its network bindings and data.

```yaml
version: 2
services:
  db:
    kind: borrowed
    env:
      DATABASE_URL: postgresql://localhost:5432/app
    ready:
      exec: {command: [/bin/sh, -c, 'pg_isready -d "$DATABASE_URL"']}
  supabase:
    kind: borrowed
    env_file: .env.supabase.local
    env:
      SUPABASE_URL: http://localhost:54321
    ready:
      exec:
        command: [/bin/sh, -c, 'curl -fsS -o /dev/null -H "apikey: $PUBLISHABLE_KEY" "$SUPABASE_URL/auth/v1/health"']
commands:
  test:
    depends_on: [db, supabase]
    command: [pnpm, test]
```

Set the URLs to the endpoints you already use. For Supabase, put the
publishable key from `supabase status` in an ignored `.env.supabase.local`
file as `PUBLISHABLE_KEY=...`. See the [Supabase Auth health check](https://supabase.com/kb/troubleshooting/how-do-i-check-gotrueapi-version-of-a-supabase-project-lQAnOR).

Literal values in a borrowed
target's `env` reach its probe and consumers connected through `ready` edges,
including transitive ones. Conflicting borrowed values block planning. The
consumer's `env_file`, project and consumer `env`, and allocated port values
take precedence. If the checker needs private credentials, put them in its
ignored `env_file`.
Borrowed services appear as `borrowed: true` in execution status and have no
allocated ports or gateway routes.

## Frozen environment and resource ownership

Executable lookup uses the requesting CLI's explicit environment. The baseline
includes PATH, HOME, LANG, LC_ALL, USER, SHELL, SDKROOT and DEVELOPER_DIR when
present. `hub process exec` also inherits terminal capabilities
(TERM, COLORTERM, TERM_PROGRAM and TERM_PROGRAM_VERSION) and color preferences
(NO_COLOR, FORCE_COLOR, CLICOLOR and CLICOLOR_FORCE) when present, and
`hub shell` inherits the caller's whole environment. Services and named
commands started by `hub process run` do not, so a terminal and an agent can share the
same running service; list a key in a target's inherit_env to pass it anyway.
inherit_env requests additional keys. Top-level env overrides the baseline,
and entry env overrides top-level env. Arguments stay separate; shell interpretation
requires an explicitly invoked shell.

Each node gets its own HUB_GENERATION_ID and temporary directory. Finite and
ad hoc executions also receive HUB_EXECUTION_ID. A shared service has no single
execution ID. Config, data and cache paths retain workspace identity. HOME remains
borrowed caller state; use the optional [write guard](sandbox.md) to constrain
writes.

Before launch, Hub freezes executable/cwd identities, arguments, environment,
probes and resource bindings in private plans. Status redacts those payloads.
Application logs can contain secrets and are not sanitized.

## Stop services and commands

~~~sh
hub process stop -w acme#feature
hub process stop -w acme#feature --request-id 00000000000000000000000000000001
hub process stop --execution EXECUTION_ID
~~~

Workspace-wide stop captures that workspace's active executions and fences new admission
through cleanup. Retrying its request ID refers to the captured set, including
after later executions start. Execution stop selects one owner and applies to
that execution's workspace, so it takes no `-w`.

A stop that would end its own caller's hosting execution refuses with
`self_stop`; unresolved matching environment hints refuse with
`caller_context_unverified`. No execution is cancelled by that refusal.
Every Hub shell and exec, including portless agent sessions, is an owned execution.
Workspace stop includes it; stopping from inside requires acknowledgement.
`hub status` distinguishes the workspace hosting the current process from the
workspace containing the current directory. To deliberately end the current session, use:

```sh
hub process stop -w acme#feature --allow-self-stop
hub process stop --execution EXECUTION_ID --allow-self-stop
```

The option permits the full selected stop, including the current session; the
manager completes cleanup even if the terminal cannot receive its final reply.
Prepare any destination workspace and present its launch/resume command before ending
the source session. A workspace-stop request ID retains its original acknowledgement;
changing that option on a retry refuses.
Native verification currently requires macOS. Unavailable ownership evidence
does not prevent ordinary external administration unless a matching hint remains.

Stop sends graceful termination to verified owned groups, waits up to five
seconds, then escalates verified identities for up to five more seconds.
Checkout, branch, data, caches, plans and logs are retained. When Hub cannot
verify that every process ended, the generation stays held as described in
[when cleanup is blocked](#when-cleanup-is-blocked).
[Data reset](workspaces.md#remove-workspaces-and-reset-data) has its own
inventory and confirmation.

## After a crash

Native guards receive permission to run only after the manager records their
birth identities. If the manager or the `hub` command that owned a run stops
unexpectedly, for example after a crash, a killed process or a closed terminal,
its guard channels close and guard cleanup starts. You do not need to run a
recovery step.

When the private guard records identify another live controller, Hub
leaves that generation and its resources alone. It reports
`controller_active` and retries if the controller is still running or its
identity is unreadable. A changed machine name or a new manager lock
alone cannot establish that the old controller exited.

The next owner to start settles what the lost owner left: the manager when it
starts on demand, or the in-process owner that a command which changes
something opens when no manager runs. It stops the lost owner's processes that
are still running, through their exact receipts and never by a bare PID: a
terminal session leader gets a hangup, as closing its terminal does, and other
processes get a termination request; a later pass forces verified births that
are still running to stop. It then verifies their absence, releases port
leases and routes, and removes receipted Compose objects. An interrupted
execution without a saved failure ends `cancelled` with reason `interrupted`.
Hub preserves a previously recorded failure or a finite command's observed
exit result. After a host restart every recorded process is already gone.

An in-process owner waits up to 20 seconds for this pass before running its
command. A starting manager waits up to 3 seconds and then continues in the
background. Commands such as `hub process run` and `hub process stop` can
trigger another pass. After cleanup, start the targets you still need.

Live views report `stopping` while a lost owner's generation settles and
`recovery_required` when cleanup has recorded a blocker. Offline inspection
reads saved receipts and observes recorded native processes. It can report
`stopping` for an uncleaned Compose receipt, and a recorded blocker remains
visible even after the processes have exited.

An exact `hub process stop --execution EXECUTION_ID --json` reports the
execution's cleanup outcome. With the manager gone, Hub reconciles in the
command's process. Check `data.stop_outcome` when the reply includes it.
`stopped` means cleanup settled, `pending` means the wait ended while cleanup
was still underway, and `recovery_required` means cleanup is blocked.
`ok: true` indicates Hub returned an outcome for the stop request.

A new run that needs a previous manager's unsettled service reports
`process_cleanup_pending` while it settles or
`recovery_required` if a blocker remains, and points to the exact generation.
Retry the run once that generation has settled.

## When cleanup is blocked

Automatic cleanup verifies the generation's processes and owned resources
before releasing its port leases and references. If Hub cannot verify cleanup,
it keeps the receipts, leases and dependency holds and reports
`recovery_required`. Unrelated targets and workspaces stay usable.

From the project directory, inspect the blocking generation with
`hub operation show GENERATION_ID`. Use the generation operation ID from the
error. The text output shows the cleanup error, any active worker or attempt,
and how soon the manager is scheduled to retry. With `--json`, the fields below
appear under `data` in a successful reply.

| Field | What it tells you |
| --- | --- |
| `generation.failure`, `generation.cleanup_errors` | The target's saved failure and its cleanup error codes. |
| `cleanup_in_progress` | A runtime worker or a separate cleanup attempt currently owns cleanup. |
| `recovery_pending` | A separate reconciliation or manual release attempt is active. A runtime worker can still own cleanup when this is false. |
| `cleanup_worker` | `runtime_worker` when the generation's runtime worker owns cleanup. |
| `cleanup_attempt` | The active attempt's `id`, `kind`, `stage`, `started_at` and `last_progress_at`. The timestamps are Unix seconds. |
| `recovery` | The last changed reconciliation result. Look in `targets` for per-target diagnostics and in `error` for an attempt-level failure. `attempt` records the ID and timing of the attempt that recorded the result. |
| `generation.ports_released` | Whether the generation released its port leases. Check this and `generation.state` before retrying a blocked start. |
| `next_retry_at` | The scheduled retry time in Unix seconds, when the manager has scheduled one. |

If `data.observation` is `offline`, `operation show` can report saved
diagnostics. The `generation` object and active cleanup fields in the table
come from the serving manager. To read the retained generation and its
port-release state while the manager is offline, run the following.

```sh
hub process list -w WORKSPACE --json
```

In `data.items`, match the entry with `kind: "generation"` and the ID from
the startup error. Follow `data.next_cursor` if the entry is on a later
[page](pagination.md). The entry reports `state` and `ports_released`.
Use the full list so settled generations remain visible.

`process_cleanup_pending` means cleanup is waiting to verify process exit.
Native diagnostics in `recovery.targets` show the target, saved process identity,
`termination_requested`, `termination_forced`, `ownership_unknown` or
`escape_unresolved` status and a next action. Each signaled or unowned process
also carries `process`: its PID, parent PID, program name and terminal as
observed before the signal, and the terminal output prints one line per
process, such as `pid 4321 zsh on ttys004 termination_requested`, followed by
each distinct next action once. Unknown ownership never authorizes signaling a
process. Observation or signal failures retain their native error separately
from the original execution failure. Do not infer a sandbox cause from the
pending code.

Follow the reported next action. For a process that stays alive, use
`hub doctor` to find it under `leftover_processes`. A process that `ps`
lists as `<defunct>` has already exited. Cleanup also checks each retained
escaped process. For an engine or Compose ownership error, see
[Clear a Compose cleanup blocker](compose.md#clear-a-compose-cleanup-blocker).
The manager retries blocked cleanup, starting after 15 seconds and doubling
the delay up to 5 minutes. A run or stop request can trigger an earlier pass.

### Release a blocked execution

After handling the listed leftovers yourself, you can release Hub's claims
on that execution. Use the exact execution ID to preview and the digest
from that preview to confirm.

~~~sh
hub process forget EXECUTION_ID
hub process forget EXECUTION_ID --confirm DIGEST
~~~

The preview lists the affected generations, recorded processes, container
IDs and port names. Confirmation releases Hub's routes, leases and
execution references and retains the receipts. Handle the application
resources before confirming. Hub refuses a live recorded process, a
generation still in use by another owner, or active cleanup.

If confirmation returns `runtime_active` for an active worker, use the
`operation_id` in the error context to inspect the blocking generation.
Check `cleanup_in_progress` and wait for the worker to finish. If the preview
evidence has changed, preview again before confirming.
`cleanup_settled` means reconciliation already released the execution's claims.
The MCP tool `process_forget` requests the same confirmation through the host.

## Inspect without keeping a manager alive

~~~sh
hub workspace show -w acme#feature
hub process logs -w acme#feature --service api
hub process logs -w acme#feature --operation NODE_OPERATION_ID --follow
hub process url -w acme#feature
~~~

`process logs` takes exactly one of `--service` and `--operation`.
For live Compose application logs, additionally give `--execution` and `--target`
with the internal member's `--service`; see [Compose inspection](compose.md#read-live-application-logs).
Service-name logs select the unique active instance, or a single retained
instance. Ambiguous history requires its node operation ID. Each stdout/stderr
file is bounded to 10 MiB with two predecessors. Without `--follow`,
`process logs` prints the next byte page and exits. `--cursor` continues it;
`--limit` counts raw bytes (default 65,536, maximum 131,072). Use `--tail N`
to start with the last N lines of the current retained file within that byte
limit. JSON contains
base64 `bytes`, `running` and `next_cursor`. When a log rotates while you read
it, the cursor finishes the retained predecessor and continues at the start of
the new file; those pages report `rotated: true`. A cursor whose file was
replaced, or rotated out of the two retained predecessors, is refused as
stale. `--follow` follows those cursors
until the log ends or Ctrl+C, with page envelopes in versioned NDJSON records.
See [paged results](pagination.md) for end and stale-cursor behavior.

Saved logs, registrations and operations can be inspected while the manager is
absent. Those observations are labeled offline and do not prove a saved process
live. Following saved logs drains the retained bytes and ends. URLs require a live manager and never
return a stale numeric port.

Each project has one lazy manager. Stopped registrations
do not pin it. After thirty seconds without owned work it rechecks emptiness,
drains requests, closes listeners and releases its lease. Observers do not renew
that grace. Detached services and active commands keep their supervisor alive.

## Native limits

Running services and commands is verified on Intel Macs; other hosts are less
tested. Process-group supervision is cooperative containment:
double-fork escapes that close all descriptors before observation can evade it.
Unknown births and foreign listeners never authorize signals. Hub recovers from
its own crash; a power loss can lose its most recent state.

A project bounds active service runs, commands and ordinary shells at eight,
active/unresolved node instances at 256, launching adapters at eight and finite
nodes per workspace at eight. Agent terminals use the project-wide instance
capacity. Retained runs and outcomes do not count toward admission. Each workspace
keeps its newest 32 finished commands and 8 finished service runs; older finished
work is deleted with its logs (see [Workspaces](workspaces.md)). Capacity refusal
preserves existing resources and history. An `execution_capacity` refusal lists
the eight executions holding the slots and how to end them; see
[Eight executions are already active](troubleshooting.md#eight-executions-are-already-active).
