# Docker Compose

<a id="docker-compose-services"></a>

Use a Compose target to run a project's containers alongside its native
services. Hub assigns each workspace its own managed containers, bridge
networks, named volumes and IPv4 loopback ports.

- [Configure a group](#configure-a-group) and connect a native API to it.
- [Read a container's logs](#read-live-application-logs) or
  [restart one application](#build-and-restart-one-application).
- [Clear blocked cleanup](#clear-a-compose-cleanup-blocker) or
  [reset named volumes](#reset-named-volumes).

Hub needs a running Docker backend with Compose, a local Unix-socket Docker
context, and Linux containers. Hub checks the resolved model and its required
Docker capabilities during admission. The selected context must use a
local socket. Hub uses the existing backend, including Docker Desktop's VM
when applicable.

## Configure a group

This example runs a container that serves `ready` and a native Node API
that forwards the response. Select your Docker context explicitly. The
example uses Docker Desktop's `desktop-linux` context.

```yaml
version: 2
services:
  infrastructure:
    kind: compose
    docker_context: desktop-linux
    files: [compose.yaml]
    startup_timeout_ms: 1200000
    ports:
      STORE_PORT: {protocol: tcp}
    ready: {compose: healthy}
  api:
    kind: process
    command: [node, api.mjs]
    depends_on: {infrastructure: ready}
    ports:
      API_PORT: {protocol: tcp}
    env:
      STORE_ORIGIN: "http://127.0.0.1:${hub.ports.STORE_PORT}"
    ready:
      http: {url: "http://127.0.0.1:${hub.ports.API_PORT}/"}
```

`compose.yaml` uses ordinary Compose interpolation for the host port. The
container's internal port stays 8080 in every workspace:

```yaml
services:
  store:
    image: busybox:1.37.0
    command:
      - sh
      - -c
      - "test -f /state/index.html || printf 'ready\n' > /state/index.html; exec httpd -f -p 8080 -h /state"
    ports: ["127.0.0.1:${STORE_PORT}:8080"]
    volumes: [state:/state]
    healthcheck:
      test: [CMD, wget, -q, -O, /dev/null, http://127.0.0.1:8080/]
      interval: 1s
      timeout: 1s
      retries: 10
volumes:
  state: {}
```

A minimal `api.mjs` for this example, using a host Node installation with fetch:

```js
import http from 'node:http';
http.createServer(async (_request, response) => {
  try {
    const result = await fetch(process.env.STORE_ORIGIN);
    response.writeHead(result.status).end(await result.text());
  } catch {
    response.writeHead(503).end('store unavailable');
  }
}).listen(Number(process.env.API_PORT), '127.0.0.1');
```

Commit all three files before creating [a Git worktree](checkouts.md), or
put the files directly in an [attached checkout](workspaces.md#attach-a-directory).
Run `hub process run api -w WORKSPACE` with your workspace name. When the
API is ready, use `hub process url -w WORKSPACE` to find `API_PORT`.
Opening that address over HTTP should return `ready`.

`--detach` returns execution and startup
operation IDs after local admission. Selected Docker models resolve before
admission. A missing input names its path so you can prepare it in the checkout.
A command the group depends on can [create a bind source](#create-a-bind-source-before-the-group-starts).
Image provisioning and readiness continue under the manager. MCP callers can set
`wait_ms` on a detached `process_run` to wait for readiness or completion.
Inspect `hub operation show ID` and `hub workspace show -w WORKSPACE` for the outcome and port
values. A process depending on `infrastructure: ready` starts after every active
container in the group is healthy and its published bindings match the plan.
Hub checks a starting group every half second. Once the group is healthy and
nothing changes, it checks less often, down to every five seconds, so `hub
status` can take up to about five seconds to show a container that exited or
became unhealthy. A stop request is checked every half second during polling.
Stop handling first attempts a final diagnostic snapshot with a ten-second
group budget, including engine verification, before removing containers.
Readiness loss suspends routes for the group. If it lasts the whole
`ready.timeout_ms` window, the group is reported `unhealthy` and the workspace
`degraded`, but its containers and executions keep running until the group is
healthy again or you stop it.

Image builds, image pulls and Compose `up` run until they finish or you stop
them. To limit `up`, including the time it waits for `service_healthy`
dependencies, set `startup_timeout_ms` on the Compose group, as in the
twenty-minute example above. Hub starts the
separate `ready.timeout_ms` timer after `up` and its first resource inventory.
Hub retries a timed-out or unsuccessful `docker info` once after 500 ms during
startup, including after `up` through the first healthy Docker observation.
Each attempt has a ten-second deadline. Startup continues when the recorded
daemon responds and its resources pass inspection.
After the first inventory, `ready.timeout_ms` can end startup while an engine
check is still in progress. The target failure then names `docker info` and the
readiness deadline. If both attempts fail first, the target failure shows the
probe and the outcome of each attempt. The target's `recovery_required` phase
and `cleanup_errors` indicate whether cleanup still needs to finish.

During steady monitoring, Docker engine, inventory and object-inspection calls
have ten-second deadlines. If a call times out or `docker info` gets no answer
from the recorded daemon, Hub treats it as readiness loss and keeps the group
running: the group's routes, including routes to individual Compose services,
are suspended until Docker answers. The check interval starts at half a second
and doubles while the report is unchanged, up to five seconds. Readiness and
routes return when a check confirms the group is healthy. The first check that
still fails one minute after the first failure ends the group with scoped
cleanup and reports the last error and outage duration; a check already in
progress at the one-minute mark can add up to its own call deadlines. A
different daemon at the recorded endpoint (`compose_engine_changed`), a
replaced Docker CLI (`compose_executable_changed`), invalid Docker output, a
changed or foreign resource and other inspection failures end the group at
once.

## Build and restart one application

Start the group once with `hub process run docker-dev --detach` and keep its
execution ID. From the workspace checkout, after editing the application:

```sh
hub process exec --execution EXECUTION_ID --target docker-dev --service api \
  -- yarn workspace @acme/api build
hub process restart --execution EXECUTION_ID --target docker-dev --service api --wait-ready
```

Replace `docker-dev`, `api` and the build argv with your project's names.
The build uses the container's working directory, environment and mounts.
Arguments after `--` are literal argv. Each invocation records an execution,
operation, output and exit status; inspect them with `hub operation show ID`
and `hub process logs --operation NODE_OPERATION_ID`. Both operations work while
the group is recovering or degraded. They verify the frozen engine and exact
container receipts and serialize with other operations on the group and its stop.
Restart preserves container identity and does not rebuild its image or recreate it.
To apply changed settings, [recreate the member](#recreate-one-member-after-a-configuration-change).
`--wait-ready` requires an enabled container health check and waits for a new
container start followed by a passing check. Without it, restart waits for the
new start to be running. It does not use the group's startup readiness budget.
A successful restart's result shows the new start, and with `--wait-ready` its
passing check. If the group's monitor does not answer within thirty seconds, the
result keeps the earlier container state.

Restart, stop and cleanup give each container its own Compose
`stop_grace_period` to shut down, or Docker's ten-second default. Hub stops a
group's containers one at a time, so long grace periods add up. Give a restart's
`--timeout-ms` room for the grace period.

MCP `process_exec` accepts `execution`, `target`, `service` and `command`;
`process_restart` accepts `execution`, `target`, `service` and `wait_ready`.
These operations have no deadline unless you set one with `--timeout-ms` or
the MCP `timeout_ms`. MCP `process_restart` accepts at most one hour.

## Recreate one member after a configuration change

After changing one member's settings, such as an environment variable of a
PostgreSQL exporter, replace only its container:

```sh
hub process recreate --execution EXECUTION_ID --target docker-dev --service exporter --wait-ready
```

Hub reads the project's current configuration, including the environment your
shell supplies, and creates the container from it. The other members keep
running, named volumes keep their data, and one-shot jobs don't run again. If
the settings didn't change, Hub still replaces the container, which picks up a
rebuilt image. Later status, logs, `exec`, restart and cleanup use the new
container.

Before it stops the old container, Hub checks the new settings, the group's
ownership receipts, networks and volumes, and the files the member mounts, and
builds or pulls its image. The members it depends on must already be running,
healthy or completed, as its `depends_on` requires. Hub reports
`compose_dependency` when one isn't, and never starts it for you. A failure in
any of these checks leaves the old container running.

Recreation applies the settings of one long-running member with one replica:

| Change | What happens |
| --- | --- |
| Environment, image, build, command, health check, hostname and other settings of the member itself | Applied. |
| Its ports, networks, dependencies, mounts, Compose secrets or configs, or replica count | Refused before anything stops. [Replace the group](#stop-restart-and-interrupted-work). |
| Another member's settings, or the target's settings and dependencies in `hub.yml` | Not applied. The operation's log names them. |
| Secrets Hub delivers to the member, or delivered when the group started | Refused with `compose_recreate_secrets`. Replace the group. |

A file or folder that was replaced at the same path is mounted again. Values you
passed to `process run` with `--set-env` aren't remembered, so put a value the
member needs in the configuration or your shell.

Without `--wait-ready`, the command returns once the new container is running.
With it, the command also waits for the container's health check, which must be
enabled. There is no deadline unless you set `--timeout-ms`. If the new container
stops or becomes unhealthy, the command fails and saves its recent output with
the operation. Correct the cause and recreate the member again. When Docker
can't create the new container, the member stays absent and the group is reported
as not ready until you do.

Recreate members of one group one at a time. A recreation that was still waiting
when another one changed the group reports `compose_recreate_stale` and changes
nothing. Run it again.

When recreation leaves nothing else unapplied, the next `hub process run` with
the same configuration reuses the group. A changed value that also reaches a
command the group depends on, such as one every target inherits, isn't applied
to that command. The next run then reports `service_conflict`.

Groups started by a Hub version without this command must be stopped and started
once before their members can be recreated.

MCP `process_recreate` accepts `execution`, `target`, `service`, `wait_ready` and
`timeout_ms`, up to one hour.

## Pause and resume

```sh
hub process pause --execution EXECUTION_ID --target docker-dev
hub process resume --execution EXECUTION_ID --target docker-dev --wait-ready
hub process pause --execution EXECUTION_ID --target docker-dev --service api
```

Pause freezes the selected long-running containers, retaining their identities,
memory and volumes. It frees CPU execution, not RAM. Omit `--service` for the
whole group; one-shot jobs are excluded. You may omit `--target` only when the
execution owns exactly one Compose group. Each call records a finite operation,
supports `--request-id` and `--timeout-ms`, and serializes with member commands
and cleanup. Already paused/resumed members are left in their requested state.
Shared generations change for **every execution that owns them**.

While any member is paused, Hub reports the group paused, suspends its group
readiness probes and resets readiness-loss timing. Group routes are suspended;
independently healthy, unpaused member routes remain available. Engine and exact
ownership inspections continue. If Docker reports no active bindings for a
paused container, Hub checks its configured bindings against the plan.
`compose_port_mismatch` identifies the member and shows the expected and observed
bindings. Resume restarts readiness observation with a fresh budget. For a whole
group, `--wait-ready` waits for Docker readiness and
the configured HTTP/TCP check, when present; exec readiness is not supported by
this wait. For one member it requires an enabled, passing container health check.
Stop and recovery cleanup automatically unpause verified owned containers before
stopping and removing them.
An unknown pause/resume result retains the exact intent and source reference
until observation proves completion, exact absence or that the container stopped;
Hub does not replay an uncertain effect.

MCP exposes `process_pause` and `process_resume` with `execution`, optional
`target` and `service`, `request_id` and `timeout_ms`. Resume also accepts
`wait_ready`. Without `timeout_ms`, neither has a deadline.

## Inspect containers and resource use

`hub process list` and `hub workspace show` include each group's `containers`,
keyed by service: state, paused flag, health, restart count, start/finish time and
`uptime_seconds` for a running or paused container. These are the last verified
guard observations, normally refreshed within five seconds. Ordinary inspection
starts no Docker subprocess. Offline observations do not prove current liveness.

```sh
hub process stats --execution EXECUTION_ID --target docker-dev
```

Stats makes one explicit `docker stats --no-stream` sample of the exact owned
containers, with engine/creation/label verification before and after the read.
Use `--service api` for one member. MCP `process_stats` has the same selectors.
CPU percentages use Docker's multi-core convention and may exceed 100%.
Memory usage/limit, memory percentage and PIDs retain Docker's display units.
Containers for which Docker returns no sample appear in `missing`.

## Read live application logs

```sh
hub process logs --execution EXECUTION_ID --target docker-dev --service api --since 5m --tail 100
hub process logs --execution EXECUTION_ID --target docker-dev --service api --follow
```

These selectors read a healthy, starting, paused or degraded group's application
logs directly, rather than its lifecycle log. Select stdout (default) or stderr
with `--stream`; a TTY container merges application streams in stdout, as Docker
does. Initial `--tail` defaults to 200 lines (maximum 10,000). `--since` accepts
a UTC RFC3339 timestamp or a lookback in seconds, minutes or hours, up to seven
days. Each Docker read has a bounded budget and a 4 MiB cap per stream; reduce
the initial tail/lookback when it exceeds that bound.

Pages contain base64 `bytes`, `running` and `next_cursor`, with the normal
65,536-byte default and 131,072-byte maximum. Reuse all selectors, `since` and
`tail` with a cursor. Continuations bind the generation, engine, exact container,
stream and query. When an initial cursor stays inside the tail's first timestamp
group, Hub verifies that complete group and accounts for omitted lines in the
cursor without returning them. Repeated timestamps are handled without duplicating
bytes; rotation that removes the cursor's timestamp boundary refuses with
`invalid_cursor` instead of silently skipping output. At a live end, a cursor
remains available for the next read. Container restart preserves it because the
container ID is unchanged; replacement requires a new read.

`--follow` polls those finite pages until stop, Ctrl+C or output closure. JSON
follow uses the existing versioned NDJSON page/end records. MCP `process_logs`
accepts `execution`, `target`, `service`, `since`, `tail`, `stream`, `cursor` and
`limit`; agents request another page instead of holding an unbounded tool call.

Supervised container exec requires Linux `/proc`, `/bin/sh`, `setsid`, GNU `timeout` and
ordinary core utilities (`cat`, `head`, `mkfifo`, `mkdir`, `mv`, `date`, `touch`,
`rm` and `sleep`), and a writable `/tmp`. A service with `read_only: true` needs
`tmpfs: [/tmp]`. Hub checks prerequisites before submitting the application command.
If a prerequisite is missing, `hub process exec` uses direct Docker exec
and names the missing prerequisite in stderr. JSON and MCP results include
`command.direct_exec_fallback: true` when Hub takes this path. A named `exec` step requires
the supervised form and reports `exec_prerequisite_missing`.
Commands must keep their descendants in the supervised process group; daemonizing
or deliberately escaping that group is unsupported. A command finishes when the
last process in its group exits, so a background process it leaves behind keeps
the operation running until it exits or the timeout stops it. Container execution cannot
use Hub's host write guard. Output is captured separately, up to 4 MiB per stream,
and becomes readable when the command finishes.

For a minimal image, use `exec_direct` in a named Compose command. It runs
exact argv with Docker, captures output, and reports the exit code when Docker
confirms that the process exited. Cancelling Hub or losing the connection can
leave the command running inside the container. Hub keeps the exec ID until
Docker confirms completion.

~~~yaml
commands:
  rest-version:
    timeout_ms: 15000
    compose:
      target: docker-dev
      service: rest
      steps:
        - exec_direct: [postgrest, --version]
~~~

Run it with `hub process run rest-version`. A timeout or cancellation closes
the Docker output connection. Use this mode for self-terminating checks. An
unverified exec keeps the operation in recovery and blocks group cleanup.

With the regular `exec` step, cancellation signals the in-container process
group and verifies completion. Small cancellation tombstones remain under the
container's `/tmp` until the container is removed, preventing a late detached
launch from executing the command.

To make build and restart one configured target, add this fragment to `hub.yml`:

```yaml
commands:
  rebuild-api:
    timeout_ms: 300000
    compose:
      target: docker-dev
      service: api
      steps:
        - exec: [yarn, workspace, "@acme/api", build]
        - restart: {wait_ready: true}
```

Run `hub process run rebuild-api`. Hub runs the steps in order, stops on the
first failure and preserves the build's exit code. The deadline covers the whole
sequence. Configured `exec` and `exec_direct` arguments expand Hub tokens
to host paths and ports. Use an explicit `ready` dependency to reference a
service's allocated ports. Ad hoc arguments after `--` are literal.
The command implicitly depends on `docker-dev: started`, allowing it
to reuse that group while unready. It starts the group if absent; keep a detached
group execution if it should remain running after the command finishes. A new
group must complete its initial startup readiness before the command runs.

## Independent browser routes

For a Compose target, `routes` can associate each browser endpoint with its
own container health check:

```yaml
services:
  docker-dev:
    # Keep the target's existing kind, files, context, ports and readiness.
    routes:
      app: {port: FRONTEND_PORT, service: frontend}
      api: {port: API_PORT, service: api}
```

These are fragments; declare the referenced ports on the target and publish each
from its selected Compose service. Each member needs an enabled service or image
health check. `hub process url` names these routes `docker-dev-app` and
`docker-dev-api`. A failing API suspends its route while a healthy frontend keeps
its route. Group readiness still gates ordinary `ready` dependencies and the
target's singular `route`; member routes use their own health checks. The combined
target and route name must be unique and at most 63 characters.

## Files, environment and supported resources

Set `shm_size: 256mb` on a Compose service to give its containers 256 MiB of
shared memory. Hub checks Docker's reported byte count and IPC mode for every
container before reporting readiness. Host IPC and mounts covering `/dev/shm`
conflict with a requested size. Omitting the setting or using zero leaves
Docker's default in effect.

Use `read_only: true` and `tmpfs: [/tmp]` on a Compose service to make its
root filesystem read-only while leaving a writable scratch directory. Keep
persistent data on a named volume or a supported bind mount. Hub accepts
service `tmpfs` paths with optional `path:options` entries. Use `ro`, `rw`,
`noexec`, `nosuid`, `nodev`, or values for `size`, `mode`, `uid` and `gid`.
Hub also accepts long-form `volumes` entries with `type: tmpfs`, `target`,
optional `read_only`, `tmpfs.size` and `tmpfs.mode`. Use distinct absolute
container paths. Tmpfs
mounts belong to each container and store no data across stops.

Hub checks Docker's reported mounts and options during startup and monitoring.
Missing or different tmpfs settings report `compose_tmpfs_mismatch` and
prevent readiness. A service with `read_only: true` also requires Docker to
report a read-only root filesystem.

Hub preserves `cap_drop` and `security_opt: [no-new-privileges=true]` from
the Compose model. `doctor --execution` accepts these settings when it checks
a replacement. During startup and monitoring, Hub checks Docker's reported
settings for each container. A mismatch reports `compose_hardening_mismatch`
and prevents readiness. Capability drops require a non-privileged container.
For `security_opt`, use `no-new-privileges`, `no-new-privileges=true` or
`no-new-privileges:true`. When supplying a value, use lowercase `true`.
Hub refuses other security options and spellings such as `True` and `1`.

Set `hostname: db.internal` on a Compose service to give its container a fixed
hostname. Use letters, digits and inner hyphens in dot-separated labels, up to
64 characters in all. Compose variables work when they resolve to such a name.
Hub refuses other values with `compose_unsupported`. During startup and
monitoring it checks the hostname Docker reports, and a difference reports
`compose_hostname_mismatch`. The name is set inside the container. Other members
still reach it by its service name.

`files` is ordered; `profiles` selects optional Compose profiles. Relative build
and mount paths use the first source file's directory. Hub freezes declared
Compose files at admission and saves the resolved private model before launching
any service. Editing source YAML during a run cannot redirect shutdown.

Declare each TCP publication in the group's Hub `ports` map. A source
publication such as `127.0.0.1:${DB_PORT}:5432` uses the matching lease.
To use an upstream publication such as `5432:5432`, a host port range or
an implicit host port, map the Compose service and its internal port in
`hub.yml`.

```yaml
services:
  database:
    kind: compose
    docker_context: desktop-linux
    files: [vendor/compose.yaml]
    ports:
      DB_PORT:
        protocol: tcp
        container_port: {service: db, port: 5432}
```

Use `ports: auto` on a Compose group to allocate loopback ports for its
resolved TCP publications. Hub names them by service and container port.
A service named `db` publishing container port 5432 gets `DB_5432_PORT`.
Use `ports: {auto: true, ...}` to combine automatic allocation with explicit
mappings. An explicit mapping wins for its service and container port. Declare
a port explicitly when a Hub route, readiness probe or configuration token needs
to refer to its name before Compose resolution.

Hub publishes the mapped port on IPv4 loopback by default. Set `bind: any`
on that port to expose it on all IPv4 interfaces. The execution reports the
exposure. A single-container publication must match one lease. Targets with a
`ready` dependency on the group receive its allocated port values.

Hub uses Compose project-scoped container names and sets supplied restart
policies to `"no"` in the resolved model. The source container name remains
an alias on the workspace's own networks. Run output and status report the changes.
Ordinary named volumes and bridge networks use workspace/group namespaces.
Anonymous mounts declared in Compose become workspace-scoped named volumes.
Local builds
support checkout-contained contexts, Dockerfiles, build args and targets. Omit
`image` for local builds so Hub assigns a workspace-bound tag; explicit shared
tags refuse. Build inputs must exist before start planning, and setup commands
cannot change the frozen model. Bind sources must be inside
the checkout or Hub's owned config/data/cache
roots and exist before planning. A command the group depends on can
[create a missing one](#create-a-bind-source-before-the-group-starts).
Short bind syntax works for existing paths because Hub disables host
path creation in the resolved model. Allowlist specific shared host paths
under `allow_external_binds` and mount them read-only. Hub checks the
canonical path and refuses symlink redirection.

Use `ready: {compose: healthy}` to require health checks on every long-running
member, or select checks with `ready: {compose: {healthy: [db, auth, storage, api-gw]}}`.
Other long-running members must be running. This lets the group become ready
while a member such as PostgREST is waiting for a migration to make it healthy.
Checks may come from the Compose service or its image. Without that readiness
request, long-running containers need only be running; a Hub HTTP, TCP or exec
probe can supply application readiness. Compose `service_completed_successfully`
dependencies support migrations and other one-shot jobs: exit zero satisfies
their readiness, and a failed job remains unready and keeps its cleanup receipts.
Reports include `compose.pending`, keyed by service, with missing-container,
running-job, failed-job and health-check reasons. Readiness deadline failures
include those reasons instead of only reporting verification pending.
Hub HTTP/TCP probes use the adapter's verified container receipts and published
bindings for ownership, then test the allocated loopback endpoint. Docker's
publishing process does not need to belong to Hub's native process group.
Use `compose_allow` on a group for specific effects that loosen isolation.
Hub reports the enabled effects and allocated ports in execution status.

| Opt-in | Effect |
| --- | --- |
| `privileged`, `devices`, `cap_add`, `host_pid`, `host_ipc` | Pass the declared container privileges, devices, capabilities or host namespaces through. |
| `host_network` | Use host networking where Docker supports it. The member needs to run as a single container without published ports or Compose networks. |
| `docker_socket` or `docker_socket_readonly` | Mount the selected Docker socket. The read-only variant requires a read-only bind. The Docker API can still change daemon state through that socket. |
| `replicas` | Accept `scale` and `deploy.replicas` up to 16 per member and 128 containers per group. Each TCP publication uses a contiguous range. A lease like `DB_5432_PORT` gains `DB_5432_PORT_2` and so on. Docker chooses each replica's port within the range. |

Use `volume_drivers: [NAME]` on the same target to allow a custom volume
driver. Hub checks the name, ownership and driver before reusing or removing
its volume. Driver options require a different workflow. Add an explicit
mount for each image-declared volume. Scaled members with persistent data
need intentional named volumes. Member operations that need one container
require a single-container member.

For onboarding, run `hub config check --lenient` to resolve the Compose groups
and report missing opt-ins together. Hub selects Docker and its runtime
environment from the host. It supplies project environment values as Compose
interpolation inputs. For execution, `isolation: relaxed` enables
the overridable adaptations on that target. Hub shows the setting in doctor
and reports the applied effects in execution status. Resource ownership,
namespace restrictions and native process identity checks still apply.

Use `compose_external.volumes` and `compose_external.networks` to list
the engine names of shared resources already declared `external: true`
in Compose. Hub checks they exist and leaves their lifetime with their owner.

Set `compose_env_file` to an explicit checkout-relative file for Compose
interpolation, or supply values with Hub `env` or `inherit_env`.
Compose resolves service `env_file`, includes,
extends and label files during admission, using the original project directory
and each include's own directory rules. Their resolved values enter the saved
model, so startup and cleanup do not resolve them again.

Use [process secrets](process-secrets.md#compose-services) to deliver a managed
value directly to a named container. Hub keeps these values out of Compose
interpolation and builds.

Local Compose secrets and configs support file, environment and inline content
sources as supported by the installed Compose. File sources are read-only inputs,
including explicit sources outside the checkout; Hub copies their bytes into
private workspace state files outside the mountable config/data/cache folders
and uses those snapshots for startup. Mounts encompassing that private storage
refuse. Failed or unused preparations remove their copies; admitted groups retain
them until verified Compose cleanup finishes. Blocked cleanup keeps the snapshots
until a later reconciliation pass verifies it. It never
deletes or claims ownership of the source files. Each file is limited to 1 MiB,
with 4 MiB and 256 files per group. External secrets/configs and Compose
lifecycle hooks are unsupported.
Retained cache copies from plans without snapshot receipts require explicit data
cleanup; they are not inferred to belong to a newer run.
Host XDG values do not become container paths automatically; mount owned state
and configure container paths explicitly. Use `docker_context` to select the
engine. Hub filters `COMPOSE_*` and `DOCKER_*` from the Docker subprocess
environment. To supply interpolation-only values with those prefixes, use
`compose_env_file`.
Admission checks that the installed Compose preserves literal dollar values
through config resolution and JSON replay; an incompatible result refuses.

### Create a bind source before the group starts

A command can create a file or folder that the group mounts. Make the group
depend on the command with `completed`:

```yaml
version: 2
commands:
  deps:
    command: [yarn, install]
  prepare:
    command: [yarn, prepare-database]
    depends_on: {deps: completed}
services:
  stack:
    kind: compose
    docker_context: desktop-linux
    files: [compose.yaml]
    depends_on: {prepare: completed}
```

In a fresh checkout, `hub process run stack` runs `deps`, then `prepare`, then
starts `stack`. Hub checks the missing bind source again before it creates any
container. If the commands didn't create it, the target fails with
`compose_input_missing`, naming the path and the commands that ran. Without such
a command, a missing bind source refuses the run before anything starts.

On later runs the path already exists, and Hub expects the same file or folder
when the group starts. Have the command update its contents. Deleting and
creating the path again fails the target with `compose_input_changed`.

If you replace the path while the group is running, its containers keep the old
one. Recreate each member that mounts it, or start a new group.

The path must be inside the checkout or Hub's owned roots. This applies to bind
sources only: Compose files, build contexts, env files, and secret and config
files must exist when you start the run.

## Name your Compose projects

Set a project-wide prefix in `hub.yml` to recognize your groups in Docker Desktop
and `docker compose ls`.

```yaml
version: 2
compose:
  project_prefix: acme
```

Hub appends a hash scoped to the project, workspace and target, yielding
`acme_<hash>`. The default prefix is `hub`. Hub accepts up to 64 characters
in a prefix. Use lowercase ASCII letters, digits, hyphens and underscores,
starting with a letter or digit.
`hub config check` validates the prefix without contacting Docker. Projects can
reuse the same prefix because Hub includes the project identity in the hash.
Hub checks the selected Docker engine for conflicting resources at startup.
In `docker image ls`, images Hub builds locally use owner-based
`hub_<hash>-<service>` tags.

If the previous name has retained volumes, Hub refuses startup and checked
replacement and lists their Docker names. Restore the previous prefix to keep
using that data. If you intend to discard it, stop the workspace and review
the [workspace data reset](#reset-named-volumes) inventory
before confirming the reset. Reset and workspace removal use the recorded
volume names, including volumes created with a custom prefix.

## Stop, restart and interrupted work

To apply a change to one member's settings, [recreate that member](#recreate-one-member-after-a-configuration-change).
To apply any other image or Compose model change to a running stack, run
`hub process stop --execution EXECUTION_ID --check-replacement` before the new
`hub process run`. For MCP, pass `execution` and `check_replacement: true` to
`process_stop`. Hub resolves the incoming model while the old generation is
serving. A planning or volume ownership failure leaves the old execution and
routes up. Use the same configuration for the new start. Hub checks the engine
and volumes again at startup because Docker state and source files can change
after the checked stop.

`hub doctor --execution EXECUTION_ID` (MCP `doctor` with `execution`) performs
the same assessment without stopping anything. It reports each volume's
logical and Docker names, whether the model requires it, its classification
(`reused`, `new`, `retired`, or `unexpected`), and its expected and observed
state. A blocked `process run` or checked stop includes the mismatches in its
error. The checked stop uses the checkout's current configuration, or an
explicit `--config`, with the caller's inherited configuration inputs.

The check uses the original execution's root targets. If the new configuration
omits an original root or leaves a previous Compose target out of the selected
dependency graph, Hub reports `compose_selection`, names the missing target, and
leaves the execution running. The error includes an exact ordinary-stop command
you can use to proceed without preflight. Once the execution stops, run
`hub process run TARGET...` with the intended targets.

An internal `depends_on: {db: {condition: service_healthy}}` requires an enabled
health check on `db`, including when Hub's group readiness does not request health.
Hub rejects disabled checks during admission and verifies inherited image checks
before creating containers. Doctor's `compose_available` reports plugin discovery;
the admitted model and its capability checks establish whether it can run.

Stop with `hub process stop -w WORKSPACE`, or `hub process stop --execution ID` to release one
execution's references; a group stops when its last reference ends. Hub
verifies the recorded engine and exact objects before removing containers and
networks. It does not use project-wide `down` or global prune.
Named volumes survive stop, startup failure and restart, including partial
initialization. A volume the current Compose model uses must match its retained
receipt. If a historical volume is absent and the current model leaves it
unused, Hub keeps its receipt and allows startup. Present volumes still require
exact matching receipts, and a later model that uses a missing retained volume
refuses startup. A mismatch identifies missing, changed or unexpected volumes.
Migration and seed commands must be explicit, for example native
finite commands under the [process workflow](processes.md).

A recursive copy of a project is the same project, so it uses the same Compose
project and volume names as the original, and the two copies share retained
named volumes. Starting a group whose containers are already running from
another copy's folder refuses with `compose_in_use_elsewhere`, naming that
folder. Stop the group there first, or run it in one copy at a time; see
[moved and copied projects](workspaces.md#moved-and-copied-projects).

Startup failures require an explicit new invocation after cleanup. Image/build caches
are borrowed and retained. Arbitrary Docker commands in process services do not
acquire the Compose adapter's resource ownership or cleanup guarantees.

When the manager or the command that owned a group exits unexpectedly, there is
nothing to run afterwards. The next owner to start (the manager, started on
demand, or the owner a mutating command such as `hub process run` or `hub process stop` opens)
settles the lost owner's work: it stops surviving processes, removes the
generation's receipted containers and networks on the recorded engine, releases
its port leases and withdraws its routes. An interrupted execution without a
saved failure ends `cancelled` with reason `interrupted`. Start a fresh
execution after cleanup when you need the group again. Like stop,
reconciliation never removes named volumes; only a confirmed
[data reset](#reset-named-volumes) does.

An interrupted `docker compose` creation may have left objects Hub never saw
acknowledged. Once that Compose process is gone and process cleanup is verified,
reconciliation removes every container and network labeled for that generation,
inspects the project again and settles creation only when none remain; the
report records `compose_creation_settled`. While labeled objects remain, the
generation keeps `compose_creation_unknown` and its leases, and a new start of
the group refuses.

### Clear a Compose cleanup blocker

When a run refuses with `recovery_required`, Hub keeps the old generation's
claims. From the project directory, use the blocking generation's operation
ID from the startup error.

~~~sh
hub operation show GENERATION_ID --json
~~~

The equivalent MCP call is `operation_show` with `{"id":"GENERATION_ID"}`.
In the result's `data.recovery.targets`, look for the Compose entry with
`status: "compose_cleanup_blocked"`. Its `cleanup_error` and `next_action`
describe the last verification failure. The original startup failure is
available separately in live inspection at `data.generation.failure`.
Check `data.recovery.error` for an attempt-level failure, such as a launch
plan that cannot be verified.

- **`compose_engine_unavailable`.** Start the recorded daemon and verify its endpoint
  from the host running Hub. Check the error detail for a timeout or a
  failure to launch the recorded Docker CLI. Hub uses the endpoint saved
  in the generation, which can differ from the current CLI context. A successful
  `docker info` against your default context verifies only that context.
  Once the saved endpoint responds, check the next recovery result for any
  remaining process or resource ownership error. A running group reports this
  failure only after Docker was unavailable for a whole minute; shorter stalls
  suspend its routes until Docker answers.
- **`compose_engine_changed`.** The daemon at the recorded endpoint returned
  a different engine ID. Restore the recorded engine at that endpoint.
- **`compose_executable_changed`.** Review the installed Docker CLI in the
  recorded launch environment. During recovery Hub can revalidate a replacement
  outside the checkout against the saved context, engine, and resource receipts.
- **Foreign resources.** Containers from another project, or a foreign container
  attached to the group's network, keep cleanup blocked and are never removed.
  Once the foreign member leaves, the next retry settles it.

Inspect `data.cleanup_in_progress` to see whether a worker is active and
`data.next_retry_at` for the next scheduled retry. See
[cleanup diagnostics](processes.md#when-cleanup-is-blocked) for the field
reference and the offline lookup. Once the generation is `stopped` and its
`ports_released` field is true, retry the rejected run to start a fresh
generation.

## Reset named volumes

`hub workspace data-reset -w WORKSPACE` includes each named volume from the workspace's own
receipts. For each one it checks the recorded engine, that the volume has the same
name, creation time and Hub labels, and that no container uses it. A running
workspace's volumes are never reset; stop the workspace first. With `--confirm` the
volume is removed with `docker volume rm`, without force, and its absence is
verified. The next start creates a new volume; the old receipt no longer
authorizes reuse. An unavailable or different engine, a replaced volume or a
volume in use refuses the reset. Volumes of other workspaces, images and build
caches are never included. See [Workspaces](workspaces.md#remove-workspaces-and-reset-data).

After a Docker CLI upgrade, data inventory and confirmed reset can re-pin Docker
for the operation using the original executable lookup settings.
Hub re-resolves the recorded context, verifies the same local endpoint and
daemon, and compares the exact volume receipt before authorizing removal.
An executable replaced inside the checkout requires review. A context or
daemon change also requires review.

Status contains resource receipts and cleanup errors, not the secret-bearing
resolved model or complete environment. `hub process list --json -w WORKSPACE`
includes retained generation reports. Their `issues` distinguish startup from
monitoring failures and retain the Docker operation, elapsed time, deadline,
exit code and signal. `compose_timeout` and `compose_cancelled` remain distinct
from nonzero build/pull failures. A disconnected foreground client's execution
records `client_disconnected` separately. Failed Docker invocations report
the operation, exit details and a diagnosis for recognized errors. Use
`hub process run GROUP --show-private` or MCP `process_run` with
`show_private: true` to include the captured output. Private output can contain
credentials. A failed admission can return up to 48 KiB per stream, and a
failed started run can return up to 4 MiB per saved stream. Detached runs return
at admission unless MCP is asked to wait. Use the lifecycle logs to inspect
a failure that happens after the call returns.

`hub process logs -w WORKSPACE --service GROUP`
reads private Docker lifecycle output and, after a managed stop or failure,
retained container log snapshots. Before removing containers, Hub verifies their
recorded identities and attempts to append the last 200 timestamped lines from
each container, with its name, state, exit code and health. The stderr log
also holds recent health-check output. Capture has a
ten-second group budget including engine verification; each retained stdout/stderr
stream is capped at 4 MiB. A capture failure is reported separately and does
not prevent cleanup or hide its original cause. Live application logs use the
execution/target/member selectors described above. Ordinary `docker logs` and `docker inspect` can
also inspect the containers while they exist, subject to the calling agent's
own permissions. Historical plans, including inline
values, temporary files and volumes remain until explicit cleanup or data reset.
File-backed resource snapshots retire with verified group cleanup. These cooperative checks do not make
worktrees, native commands or Docker access a security sandbox.
