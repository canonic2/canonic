# Run a representative stack

Run the same application in two workspaces and see each use its own port
and visit counter. The [example project](../crates/hub/tests/fixtures/stacks/) has a
Rust API, a PHP frontend, and an optional Compose cache with a named volume.

Use macOS with Git, `rustc`, and `php` on your PATH. If this is your first
time running a target, start with [Run your first service](run-a-service.md).

## Try it

### 1. Prepare the project

From the Canonic checkout, copy the example to a new directory you own.
Replace `/path/to/acme-stack` with that destination. Commit the example so
both workspaces start with the same files.

```sh
cp -R packages/hub/crates/hub/tests/fixtures/stacks /path/to/acme-stack
cd /path/to/acme-stack
cp recipes/native.yaml hub.yml
git init -b main
git add .
git commit -m "Acme stack"
```

### 2. Start the same target in two workspaces

Run these from the example project. Accept the default checkout paths
when prompted.

```sh
hub workspace create one --from HEAD
hub workspace create two --from HEAD
hub process run web -w one --detach
hub process run web -w two --detach
```

Each detached run returns a startup operation ID. Use
`hub operation show STARTUP_OPERATION_ID` with each ID to check readiness.

### 3. Compare the two instances

```sh
hub process url -w one
hub process url -w two
```

Open each `WEB_PORT` address over HTTP. The pages show different workspace
IDs. Refresh one page, then check the other. Each page visit increments
the counter in its own workspace. You can also read one counter with
`hub process run visits -w one` after visiting the page.

With the [gateway](routing.md) enabled, each frontend also gets a stable
`web.sTOKEN.localhost` hostname. `TOKEN` is the first 12 hex digits of that
workspace’s ID.

### 4. Stop both instances

```sh
hub process stop -w one
hub process stop -w two
```

Both frontends should disappear from `hub process url`. The visit counters
remain in workspace data. When you’re finished with the example, use
[workspace removal or data reset](workspaces.md#remove-workspaces-and-reset-data)
to review what you want to keep.

### Try another configuration

| Configuration | Shape | Needs |
| --- | --- | --- |
| [native.yaml](../crates/hub/tests/fixtures/stacks/recipes/native.yaml) | Build command, Rust API and PHP frontend declared separately | `rustc`, `php` |
| [supervisor.yaml](../crates/hub/tests/fixtures/stacks/recipes/supervisor.yaml) | One [umbrella script](../crates/hub/tests/fixtures/stacks/supervisor.sh) that builds and runs both | `rustc`, `php` |
| [hybrid.yaml](../crates/hub/tests/fixtures/stacks/recipes/hybrid.yaml) | The native configuration plus a [Compose cache](../crates/hub/tests/fixtures/stacks/compose.yaml) | also Docker with `desktop-linux` |

Use `stack` in place of `web` with the supervisor configuration. The hybrid
frontend also shows which generation initialized the cache volume.

## What the application does

Hub assigns resources; the stack uses them. These are the only
application-side settings it needs:

- **Ports.** Each service declares named ports and reads the assigned numbers
  from environment variables of the same name (`API_PORT`, `WEB_PORT`,
  `CACHE_PORT`). The Rust API binds `127.0.0.1:$API_PORT`; PHP gets
  `127.0.0.1:${hub.ports.WEB_PORT}` as an argument; Compose publishes
  `127.0.0.1:${CACHE_PORT}`. A service sees its own ports and those reachable
  through its `ready` dependencies, so the frontend, which depends on `api` with
  `ready`, finds it through `API_PORT`.
- **Data.** The API keeps its counter in `$XDG_DATA_HOME`, which its env sets
  to `${hub.paths.data}`, the workspace's private data folder. It survives stop and
  restart and is cleared by `hub workspace data-reset`. The umbrella supervisor builds
  into `$HUB_CACHE_DIR`.
- **Built binaries.** Executables are resolved when a generation is planned,
  before commands run, so a service cannot name a binary its build command has not created
  yet. The configuration starts it through `/usr/bin/env`, which replaces itself with the
  built program. Build output goes to `${hub.paths.cache}`.
- **Readiness.** Both processes answer `/health`; HTTP readiness checks the
  assigned ports before dependents start and routes are published.
- **Umbrella supervisor.** One service, `stack`, declares both ports and its
  readiness checks the frontend; run it with `hub process run stack`. Hub stops the
  supervisor and every child it started.
- **Compose.** The cache takes `MARK` from its service `env`, writes it into the
  named volume only once, and publishes its port on loopback. Nothing in
  `compose.yaml` names a workspace; Hub scopes the project, containers and
  volume.

Command names are passed to programs exactly as written, even when they are
symlinks, so tools such as rustup proxies behave as they do in a shell.

Hub's acceptance runs both native configurations in two workspaces created from different
commits and the hybrid configuration on the Docker engine. Other languages work the same way:
any command that reads its port and paths from the environment or arguments.
