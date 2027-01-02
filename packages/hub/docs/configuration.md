# Project configuration

<a id="configure-a-project"></a>

Use `hub.yml` to share which services and commands your project runs and
how Hub creates its checkouts. Put developer-specific overrides in an
ignored `hub.local.yml` beside it. Use
[Run your first service](run-a-service.md) for a complete minimal example.

- [File location and precedence](#choose-where-the-configuration-lives)
- [Services, commands, and field reference](#describe-services-and-commands)
- [Local overrides](#override-local-values) and [resource tokens](#use-resource-tokens)
- [Choose where environment values come from](#choose-where-environment-values-come-from)
- [Configuration provenance and editor schemas](#inspect-provenance-and-use-editor-schemas)

## Create and check the files

From your project directory, create a starter configuration if you need
one, then validate it.

```sh
hub init
hub config check
```

`init` creates an empty version 2 `hub.yml`, with `--provider` recording the checkout
provider (`git` by default, `gate` for Gate worktrees, or `directory` for attachment), and appends `/hub.local.yml` to
`.gitignore` when needed. `init --local` creates a local override after validating
the existing `hub.yml`. Both refuse to overwrite an existing file. Existing
ignore bytes are preserved; a missing final newline is added before the new rule.
An ignore rule does not untrack a file already committed to Git.

`hub config check` validates the selected files and target graph without
starting services, contacting Docker, or allocating ports. The explicit
`--lenient` option also resolves Compose models and reports overridable
effects as warnings.

On success the command prints `Valid project configuration (N services, M commands)`
and counts the command hooks you haven't [approved](hooks.md#approve-command-hooks).
If the selected configuration or its local override has unresolved Git
conflict markers, Hub names the file and opening line. Resolve the conflict
and retry. `hub doctor` also reports the error.
Without a configuration it fails with `hub.yml is missing; run hub init, add
.config/hub.yml or select --config`.

Use `hub --project /path/to/project config check` to select another directory. The default
is the current directory; Hub does not search parent folders. Configuration
and ignore inputs must be regular UTF-8 files, not symlinks, and each is bounded
to 1 MiB. Write failures report retained/partial files for inspection.

Commit `hub.yml`. Keep developer-specific values in the ignored local file.
Hub does not copy `.env` files, inherit secrets, install dependencies or run
commands during initialization or inspection. `hub workspace create` copies only the
ignored paths you list under `checkout.copy`; see
[Copy dependencies and local files into new workspaces](checkouts.md#copy-dependencies-and-local-files-into-new-workspaces).

## Choose where the configuration lives

Hub uses exactly one base file for a checkout, the first that exists:

1. the file you pass with `--config PATH`;
2. `hub.yml` at the checkout root;
3. `.config/hub.yml`.

`hub.local.yml` is always read from beside the selected base, so a grouped
configuration uses `.config/hub.local.yml`. The two locations are never merged.
A root `hub.yml` wins even when it is invalid: fix it, or remove it, rather than
expecting Hub to fall back to `.config/hub.yml`. A `--config` file that is
missing or invalid also refuses.

To keep the configuration under `.config/`:

```sh
hub --config .config/hub.yml init
hub init --local
hub config check
```

The first command creates `.config/hub.yml` and adds `/hub.local.yml` to
`.config/.gitignore`; the second creates `.config/hub.local.yml` beside it. A
plain `hub init` refuses while either location already has a configuration.
Paths inside the files, such as a command's `cwd` or a Compose file, stay
relative to the checkout wherever the files are. A relative `--config` is read
from the directory you run Hub in. `hub config check`, `hub config plan` and
`hub doctor` report the selected file and any default file it shadows.

`--config` also applies to `hub process run`, `exec` and `shell` and to
`hub workspace create`, which reads its provider, layout and `checkout.copy`
from that file. Through MCP, pass the same file as an absolute `config` path.
[Lifecycle hooks](hooks.md) use the owning project's default configuration
and its sibling local override.

## Configure run reporting

Add the optional `reporting` section to the owning project's `hub.yml` or its
sibling `hub.local.yml`. The local file can override either field. The
default is `measure_by_default: false` and reports have no maximum age.

```yaml
version: 2
reporting:
  measure_by_default: true
  retention:
    max_age_days: 30
```

An explicit `measure` on `agent_run` takes precedence. A child call from a
verified foreground relay inherits that relay's choice when the child
omits `measure`. Hub saves reports in private project state and keeps them
when a workspace or task is removed. A positive integer
`retention.max_age_days` up to 4,294,967,295 sets the cutoff for
`hub report prune`. The prune
command previews eligible inactive reports based on their last recorded
activity. Apply deletion with `hub report prune --yes`.
[Report usage and fields](agents.md#save-and-compare-run-measurements)

## Configure agent terminal input

Hub permits `agent_message` to send input at recognized permission,
confirmation and choice prompts by default. `agent_interrupt` can dismiss them
and `agent_answer` can answer a question. To refuse all three at a prompt, set
this project setting in `hub.yml` (or its sibling `hub.local.yml`):

```yaml
version: 2
agent_input:
  block_on_prompt: true
```

Unset or `false` allows prompt input. Hub reads the launched workspace's current setting
when a message encounters a prompt; local overrides can enable or disable it.
An explicit configuration file selected at launch also applies to messages.
Invalid configuration refuses prompt input. Running turns, unavailable capture,
changing output, unrecognized screens and a local operator's exclusive
attachment still prevent messages. See the [terminal state table](agents.md#message-an-agent-terminal).

## Configure agent tracing

Hub records local metadata for agent terminals and foreground relays it
starts. Set tracing defaults in the owning project's `hub.yml` or use its
`hub.local.yml` override.

```yaml
version: 2
tracing:
  tags:
    workflow: review
  max_age_days: 30
```

Tag keys and values use 1 to 64 ASCII letters, digits, periods, underscores
or hyphens and begin with a letter or digit. A span can carry up to 16 tags.
Launch tags override inherited tags and defaults. If their combined keys
exceed 16, Hub keeps explicit tags first and reports the number of omitted
keys. Set `tracing.disabled: true` to opt out of
new capture. Trace data is stored in the project's private Hub state.
`hub trace prune` previews inactive spans older than `max_age_days`.
`hub trace prune --yes` applies the configured age limit.

## Describe services and commands

```yaml
version: 2
checkout:
  provider: git
env:
  NODE_ENV: development
services:
  api:
    command: [node, server.mjs]
    cwd: backend
    ports:
      API_PORT: {}
  web:
    kind: process
    command: [pnpm, exec, vite, --host, "127.0.0.1", --port, "${hub.ports.WEB_PORT}", --strictPort]
    cwd: frontend
    ports:
      WEB_PORT: {protocol: tcp}
    depends_on: [api, build]
    ready:
      http: {url: "http://127.0.0.1:${hub.ports.WEB_PORT}/"}
    route: {port: WEB_PORT}
commands:
  build:
    command: [pnpm, build]
    cwd: frontend
  test:
    command: [pnpm, test]
    cwd: backend
    depends_on: [api]
    env:
      API_ORIGIN: "http://127.0.0.1:${hub.ports.API_PORT}"
```

`command` implies a process service. A declared port defaults to TCP. If a
service declares exactly one port using the shorthand without `protocol` and
omits `ready`, Hub adds a TCP probe for that port. An explicit port declaration
with `protocol: tcp` uses the service's existing readiness rules. Set
`ready: false` to opt out of the inferred probe or specify a different probe. In a
`depends_on` list, Hub waits for services to become ready and commands to
complete successfully. Use a map to choose an explicit condition.

This example assumes `backend/server.mjs` reads `API_PORT` and listens on
`127.0.0.1`, the backend tests read `API_ORIGIN`, and the frontend has
Vite and a `build` script. Hub sets `API_PORT` for the service and expands
`API_ORIGIN` for the tests because `test` depends on `api` being ready.
Run `hub config check` to validate the declarations before trying a target.
The application and its tools are needed when you run it.
Process service execution and allocated loopback ports are supported on macOS;
see [process services](processes.md). [Docker Compose](compose.md) describes the
supported group subset and required explicit context. [Browser routes](routing.md)
describes the gateway behind `route`, and [Commands, exec and shells](commands.md)
describes how `hub process run` runs `commands`.

The core top-level fields are `version`, `checkout`, `env`, `inherit_env`,
`compose`, `services`, and `commands`. Version is 2. Hub also reads
[version 1 files](#read-version-1-files).
Use [lifecycle hooks](hooks.md) and [process secrets](process-secrets.md) for
those optional sections. `sandbox` enables the
[write guard](sandbox.md) for every process, command, exec and shell.
`compose.project_prefix` sets the readable part of each managed
[Compose project name](compose.md#name-your-compose-projects).
`checkout.provider` defaults to `git`; `gate` creates combined Gate checkouts and
`directory` requires `hub workspace attach` instead of `create`. Without a `hub.yml`,
an initialized Gate worktree selects `gate` automatically.
`checkout.base.remote` and `checkout.base.branch` are optional integration defaults
for new workspaces. Without a remote, Hub chooses `origin` or the sole remote;
without a branch, it queries the remote's default. A Git repository with no
remotes and no configured base starts at committed HEAD. Ambiguous remotes and
failed fetches are reported as errors. `checkout.bases` maps Gate repository
IDs to remote/branch overrides layered over `checkout.base`.
`checkout.copy_source` is an optional registered workspace selector; its default
is the project root. It controls configured ignored-file copies independently of
the code base. See [starting points](checkouts.md#choose-the-starting-point) for
explicit local revisions, cached mode and copy-source overrides.
`checkout.location` defaults to `sibling`: new checkouts go beside the source.
With provider `gate`, location `gate` uses `.gate/worktrees/<name>` inside the main worktree.
`--path` selects an explicit destination. See [Gate worktrees](checkouts.md#gate-worktrees).
Service and command IDs start with a lowercase
ASCII letter and contain up to 64 lowercase letters, digits or hyphens.

| Field | Accepted configuration |
| --- | --- |
| `kind` | `process`, `compose` or `borrowed`. May be omitted when a service declares `command`. |
| `command` | Nonempty executable/argument array; no implicit shell |
| `cwd` | Static checkout-relative path; default `.` for processes/commands |
| `env` | String-valued map |
| `inherit_env` | Unique environment names or `all` from the runtime client. Can be set for a project or target. |
| `env_file` | Process or borrowed service. An ignored, untracked checkout-relative dotenv file with literal values. |
| `depends_on` | A target list or a map to `ready` or `completed`. Finite commands also accept `started` for a service that completed startup once, including readiness recovery. |
| `ports` | Globally unique port names. Each value can be `{}` or specify `protocol: tcp` and optional `fixed: 1..65535`. Compose groups support `ports: auto`, explicit `container_port: {service: NAME, port: NUMBER}` mappings and `bind: any`. Process services support [Docker-published ports](processes.md#use-ports-published-by-a-docker-tool). |
| `ready` | `false` to disable probing, or one of `http: {url: ...}`, `tcp: {port: ...}`, `exec: {command: [...]}`, `compose: healthy`, or `compose: {healthy: [SERVICE, ...]}` |
| `routes` | Compose member routes, each `{port: NAME, service: COMPOSE_SERVICE}`; see [Compose](compose.md#independent-browser-routes) |
| `compose` under a command | `{target, service, steps}` instead of `command`, with 1–32 ordered `exec`, `exec_direct` or `restart` steps. See [build and restart](compose.md#build-and-restart-one-application). |
| `process_groups` | Process services and native commands. Defaults to `follow` for observed descendants across process groups and sessions. Use `strict` to require containment. |
| `ownership` | Process services. Use `strict` to require listener ownership before accepting a network probe. Gateway routes always require verified loopback on IPv4 or IPv6. |
| `route` | `{port: NAME}`, naming the service's own port. Requires a readiness check and a service ID that is a valid DNS label of at most 63 characters. |
| `files` | Compose only: nonempty ordered relative file list |
| `profiles` | Compose only: profile names |
| `compose_env_file` | Compose only. An explicit checkout-relative interpolation file. |
| `compose_allow`, `compose_external`, `allow_external_binds`, `volume_drivers`, `isolation` | Compose only. Target-scoped settings for [shared resources and host access](compose.md#files-environment-and-supported-resources). |
| `docker_context` | Explicit Docker context for a Compose group or a process service with Docker-published ports |
| `startup_timeout_ms` | Compose only. `docker compose up` deadline in milliseconds, at least 1. Omit it for no deadline. |
| `timeout_ms` | Finite commands: deadline in milliseconds, at least 1; omit it for no deadline. Inside `ready`: the readiness window, 1–86400000 ms, 60000 by default. |
| `sandbox` | Process services and commands: `{mode: write_guard, writable: [...]}`, adding up to 64 paths to the top-level sandbox; see [write guard](sandbox.md) |

Processes require `command`; Compose groups require `files` and cannot declare
process command/cwd fields. Finite commands cannot export ports, routes or readiness.
Both maps share one namespace. `ready` requires a service with a readiness
check and `completed` requires a finite command. Cycles and missing targets are
rejected. [Borrowed services](processes.md#use-a-borrowed-service) use `ready.exec`
and can export environment values to their dependents.

Paths cannot be absolute, contain parent traversal, backslashes, colons, NULs or
Hub interpolation markers. HTTP readiness URLs use literal `localhost` or
`127.0.0.1`, plain HTTP, and a numeric or declared-port token; credentials and whitespace
are refused. TCP readiness names one of that service's ports.

A project configuration supports up to 128 services, 128 commands and 256 named ports. Commands have
at most 1024 arguments, 32 KiB per argument and 128 KiB total. Configured env maps
and each combined top-level/service or command map are bounded to 128 KiB. The
effective serialized configuration is bounded to 1 MiB. Runtime expansion and inherited
values retain these bounds during execution; expanded private plans cap at 64 MiB.

Port names start with an uppercase letter and contain up to 64 uppercase letters,
digits or underscores. They cannot be managed keys, platform baseline keys or the
terminal keys `TERM`, `COLORTERM`, `TERM_PROGRAM`, `TERM_PROGRAM_VERSION`,
`NO_COLOR`, `FORCE_COLOR`, `CLICOLOR` and `CLICOLOR_FORCE`. Fixed numbers
must be unique across the configuration. Environment names use ASCII letters/digits/underscores,
start with a letter or underscore, and have at most 128 characters. Hub reserves
`HUB_*`, `TMPDIR`, `TMP`, `TEMP`, `COMPOSE_PROJECT_NAME`, `COMPOSE_FILE`,
`DOCKER_HOST` and `DOCKER_CONTEXT`. A leased port's value takes precedence over
a matching environment entry. A declaration such as
`DB_PORT: "${hub.ports.DB_PORT}"` is valid when the target owns or can access
`DB_PORT`. You can use a distinct name such as
`DATABASE_PORT: "${hub.ports.STACK_DB_PORT}"` or pass the token as an argument.

`secret_grants` in `hub.yml` can suggest a provider field and exact development
destinations for host review. See [reviewing a suggested grant](process-secrets.md#review-a-project-suggested-grant).

## Choose where environment values come from

For ordinary native targets, Hub carries a baseline from the client that
requests the run, including `PATH`, `HOME`, and XDG settings. The request can
come from your terminal or an agent host. To pass additional variables from
that client, name them in `inherit_env`. A missing named variable refuses the
run. Use `env` for values you want to set through the configuration.

For a process or borrowed service, Hub builds the environment in this order.
Later sources take precedence when they set the same key.

1. The client's baseline and selected inherited variables.
2. Environment exported by borrowed dependencies.
3. The service's `env_file`, read from the selected workspace checkout.
4. Top-level `env`, with local and invocation overrides, then the target's `env`.
5. Hub-managed values, such as workspace paths and assigned ports.

An `env_file` must be a regular, ignored, untracked dotenv file. Hub loads
the file's assignments as literal values when preparing a run.
`hub config check` validates the declaration. For scoped credentials, declare
the exact keys or files you need under [`secrets`](process-secrets.md).
[Protected runs](process-secrets.md#protect-a-target-environment) use their
approved environment and refuse `env_file`.

## Override local values

```yaml
# hub.local.yml
version: 2
env:
  NODE_ENV: development
  UNUSED_VALUE: null
services:
  web:
    command: [pnpm, exec, vite, --host, "127.0.0.1", --port, "${hub.ports.WEB_PORT}", --strictPort, --debug]
```

Maps merge by key. Arrays and scalars replace. The command example repeats
the base arguments to preserve loopback binding and strict port selection
when adding `--debug`. In `ready`, choosing a probe type
replaces an inherited probe of another type while retaining options such as
`timeout_ms`; an override containing only `timeout_ms` retains the probe.
Local null values remove entries
only in environment maps; `checkout.copy` entries are turned off with `false`.
Local overrides cannot delete services or change an existing service's kind. New services must provide a complete valid declaration.
`hub.yml` must be valid independently; local overrides are not a way to
hide invalid base fields.

For a final top-level env override:

```sh
hub config check --set-env NODE_ENV=test
hub --json config plan web --set-env NODE_ENV=test
hub process run web --set-env NODE_ENV=test
```

Repeat `--set-env NAME=VALUE` for different names. Duplicate names, reserved keys
and unsupported CLI options are refused. Precedence is base, local, invocation;
service/command env still takes precedence over top-level env when constructing its
configuration.

## Read version 1 files

Hub reads a version 1 `hub.yml` or `hub.local.yml` by converting it to version 2
in memory each time; it never rewrites the file. Long-running process and
Compose services stay services, services with `lifecycle: job` become finite
commands, and a command's `requires` list becomes `depends_on` with `ready`
edges, such as `depends_on: {api: ready}`. A converted job whose name matches
an existing command refuses. Errors and provenance name the original file.
Conversion chooses no default target, so name targets explicitly, as in
`hub config plan web`. Use `hub config plan` to review the converted
configuration before saving a version 2 file yourself.

## Use resource tokens

Allowed tokens are `${hub.checkout}`, `${hub.workspace_id}`,
`${hub.generation_id}`, `${hub.ports.NAME}`, `${hub.paths.data}`,
`${hub.paths.config}`, `${hub.paths.cache}` and `${hub.paths.tmp}`. Use them in command arguments,
env values and readiness URLs/commands. Ports must be owned by that node or
reachable through its explicit transitive `ready` edges.

Tokens are checked statically and remain unresolved in inspection. Runtime values
are supplied by workspace execution. Expansion is one pass with no shell
evaluation or argument splitting. `$${hub.checkout}` is a literal escaped token;
ordinary shell variables such as `$HOME` and `${OTHER}` remain unchanged by Hub.

## Read the variables Hub sets

Services, commands and shells in a workspace receive these variables, along
with their own port variables:

| Variable | Value |
| --- | --- |
| `HUB_PROJECT_ID` | The Hub project's ID |
| `HUB_WORKSPACE_ID` | The workspace's ID, useful for naming per-workspace resources |
| `HUB_CHECKOUT` | The absolute path of the workspace's checkout |
| `HUB_GENERATION_ID` | This run of the service or command |
| `HUB_EXECUTION_ID` | The execution, for [commands that have one](commands.md#environment-and-binding) |
| `HUB_CONFIG_DIR`, `HUB_DATA_DIR`, `HUB_CACHE_DIR` | The workspace's own folders, described below |
| `HUB_ARTIFACTS_DIR` | For agents Hub starts: [the folder for files they hand over](agents.md#keep-files-an-agent-hands-over) |

## Keep tool state per workspace

Every workspace has its own `config`, `data` and `cache` folders. Processes receive
them as `HUB_CONFIG_DIR`, `HUB_DATA_DIR` and `HUB_CACHE_DIR`, and a temporary
folder for their generation as `TMPDIR`, `TMP` and `TEMP`. On macOS these
variables and `${hub.paths.tmp}` usually use a short path for tools that create
Unix sockets. Managed local Codex terminals receive the generation directory's
`.tmp` path directly so Codex can use it as a sandbox writable root. Tools
started from those terminals still need to respect the macOS Unix socket path
length limit. The files live with the generation and remain eligible for
workspace data reset after it stops.

By default, Hub carries `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
`XDG_STATE_HOME`, and `XDG_CACHE_HOME` from the requesting client when they
are set. Tools that use those directories can share settings, logins, and
caches across your workspaces.

To give one service its own state, point the tool's folder at a workspace folder in
that service's env:

```yaml
services:
  api:
    kind: process
    command: [./target/debug/acme-api]
    env:
      XDG_DATA_HOME: "${hub.paths.data}"
```

The service then writes its data under the workspace, `hub workspace data-reset` clears it,
and other workspaces and your own shell are unaffected. Setting an XDG folder also
hides whatever that tool keeps in your own folder, including logins, so set it
only for services that need separate state.

## Inspect provenance and use editor schemas

`config check` reports counts, input files and validity. `config plan TARGET...` selects an
explicit root closure and reports the effective
configuration (the `configuration` key with `--json`), input SHA-256 digests and JSON-pointer provenance (`hub.yml`,
`hub.local.yml`, `invocation` or `default`). Environment values, every command
entry and health URLs are redacted. Other fields, including paths, remain visible.
Do not put secrets in identifiers or paths.

`--json` produces a version 2 result envelope for configuration commands. An
invalid `hub.yml`, local override or `--set-env` value fails with error code
`configuration_error`, whose `context` names the `source_file`, the `field` and
the `message`. The `field` is a JSON pointer, or `line N, column M` for a YAML
syntax error. Invalid configuration and initialization failure exit 1.
Invalid arguments exit 2; help and version handling use Clap's ordinary
output and exit behavior.

Export the offline editor schemas:

```sh
hub config schema > hub.schema.json
hub config schema --local > hub.local.schema.json
```

The schema command emits raw JSON Schema, including with `--json`. Point a YAML
editor's schema association at those files, or add the matching comment:

```yaml
# yaml-language-server: $schema=./hub.schema.json
version: 2
```

The package ships the same schemas in `config/`. Local schemas accept partial
objects and env removal. Hub additionally checks graph relationships, tokens,
reserved keys, byte limits and other semantic rules; editor validation is not a
replacement for `hub config check`. Duplicate YAML keys, aliases/anchors, merge keys,
custom tags, multiple documents and unknown properties are rejected.
