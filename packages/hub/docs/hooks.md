# Lifecycle hooks

Use optional hooks to set up a new checkout, run a script around a selected
process, or export an artifact before confirmed workspace removal. Declare
the actions under `hooks` in `hub.yml`.

Use [a checkout hook](#sync-an-ignored-file-during-creation) for a file the
workspace needs before any process starts.
Use [a target hook](#run-a-command-at-a-lifecycle-event) when it belongs to
startup, readiness, completion, or stop. If the hook blocks progress,
[inspect and retry it](#retry-a-blocked-hook).

## Sync an ignored file during creation

1. In your project's default `hub.yml`, declare a development secret file for
   a native target and give it a Git-ignored path such as `.env.local`. Use an
   ignored project `.env` as the source or set up a provider grant such as
   1Password Connect. The [secret file setup](process-secrets.md#sync-a-file-when-a-workspace-is-created)
   shows the file declaration and grant reference.
2. Add the following to the same file, replacing `app` and `APP_ENV` with your
   target and file names.

   ```yaml
   hooks:
     after_checkout:
       - id: app-env
         action: secrets_sync
         target: app
         file: APP_ENV
   ```

3. Run `hub workspace create feature` from the project. Once the workspace is
   ready, your IDE or development tool can read the file from the new checkout.

Hub reads the `after_checkout` and `before_remove` lists from `hub.yml` or `.config/hub.yml` in the project
that owns the workspace, regardless of the starting branch or the
`--config` used for checkout settings. Hub runs the actions in order and
requires a different destination for each `secrets_sync` action. Target
hooks come from the configuration selected for that execution.

The file stays in the checkout. Hub preserves existing files you own or have
edited. To refresh the generated file later, use
[`hub config secrets-sync`](process-secrets.md#sync-a-file-for-tools-outside-hub).

## Disable hooks locally

Add the following to the project's `hub.local.yml` beside its `hub.yml`.
The local list replaces the shared list for new workspaces.

```yaml
version: 2
hooks:
  after_checkout: []
```

## Run a command at a lifecycle event

Put a command action in your project's `hub.yml`. Given a service named
`web`, this example prepares local inputs before Hub launches a new
generation. Put the script in `scripts/prepare-web.sh` in the checkout.

```yaml
hooks:
  before_launch:
    - id: prepare-web
      action: command
      target: web
      command: [/bin/sh, scripts/prepare-web.sh]
      timeout_ms: 10000
```

Use the command name in `command` to share a definition with `hub process run` and
dependencies. For example, a checkout hook can run an existing `install` target.

```yaml
commands:
  install:
    command: [pnpm, install]
hooks:
  after_checkout:
    - id: install-dependencies
      action: command
      command: install
```

The named target must be a standalone native command. Hooks reuse its argv
and checkout-relative working directory and keep their own approval, environment, timeout and
retry rules. Use an inline command or a script for a hook that needs its own
setup. Commands with dependencies, target-specific inputs or Hub tokens are
ineligible as hook references.

Command hooks run only after you [approve them](#approve-command-hooks) on your
computer. The shared `hub.yml` can't approve its own commands.

| Event | When it runs |
| --- | --- |
| `after_checkout` | After file copies and agent setup (Hub's, then Shield's where the checkout uses Shield) in a new managed Git or Gate checkout, before the workspace is ready. Accepts `command` and `secrets_sync`. |
| `before_launch` | Before a new generation of the named service or command launches. A failure blocks the launch. |
| `after_ready` | Once per generation, when the named service first passes readiness. |
| `after_completion` | After the named finite command exits and Hub verifies its cleanup. Its exit status stays visible if the hook fails. |
| `after_stop` | After Hub verifies cleanup of the stopped service generation. Releasing one of several owners leaves the service running. |
| `before_remove` | Before a confirmed removal deletes a managed checkout or its data. A failure blocks deletion. The preview lists the approved commands. |

Set `target` for process events. Omit it for workspace events. Each event
accepts up to eight actions, in order, and each action has a unique ID.
A failed action ends the event's remaining actions. Readiness, completion
and stop hook failures are available in the execution's JSON inspection.

When preparing a run, Hub reads inputs such as `env_file` and resolves
declared secrets before `before_launch`. Use `after_checkout` to
prepare those files for a new managed checkout. For an existing checkout,
prepare them before invoking the run.

Command hooks run on the Hub host with exact argv. Inline commands run from
the checkout root. Named commands run from the referenced command's
checkout-relative `cwd`, which defaults to the root.
Use an explicit shell command when a script needs shell syntax. Hub closes
standard input and discards command output. Use an artifact file for output
you want to keep. Use finite foreground scripts.

Each action has its own timeout. Set `timeout_ms` when the default doesn't fit:

| Event | Default | Longest `timeout_ms` |
| --- | --- | --- |
| `after_checkout` | 5 minutes | `900000` (15 minutes) |
| `before_launch`, `after_stop`, `before_remove` | 10 seconds | `900000` (15 minutes) |
| `after_ready`, `after_completion` | 10 seconds | `60000` (60 seconds) |

While `before_launch` runs, Hub continues to supervise other running targets.
`after_stop` runs after cleanup and delays completion of the stop until its
actions finish or time out. Reissuing stop leaves the cleanup hook running.

Scripts receive `PATH`, `HOME` and `TMPDIR` from the Hub process that runs them.
For `after_checkout` that is the project's manager, which keeps the environment
of the command that started it. If a hook can't find a tool that your terminal
can, use the tool's absolute path, or run `hub manager stop` while nothing is
running and create the workspace from that terminal.

Scripts receive `HUB_CHECKOUT` and `HUB_HOOK_EVENT`. Target hooks also
receive `HUB_HOOK_TARGET`. Target hooks and `before_remove` receive
`HUB_DATA_DIR`. The target's port variables are available to `before_launch`,
`after_ready` and `after_completion` while their leases are held. An `after_completion`
script receives `HUB_HOOK_EXIT_CODE` or `HUB_HOOK_SIGNAL` when available.
Target secrets and target environment values are scoped to the target itself.

## Approve command hooks

### Checkout commands

When an `after_checkout` command needs your answer, `hub workspace create` and
`hub workspace prepare` show it and ask once for all the workspaces you named:

- **Run them** runs the commands in these checkouts and later ones.
- **Continue without them** sets up the workspaces and skips the commands.
- **Cancel** creates nothing and remembers nothing.

The question also says whether the project's [sandbox](sandbox.md) limits where
the commands can write, and which paths it adds.

When an agent creates a workspace through [MCP](mcp.md), its host shows you the
same question as a form.

Hub remembers your answer for each exact command, in every project that uses
it. It asks again when a command's program, arguments or working directory
changes, or the project's `sandbox` does. Editing a script that a command runs
asks nothing, so review those changes as you review other code.

When nobody can be asked, such as in CI or a host without forms, the request
stops with `hook_approval_required` before it creates or continues a checkout.
Answer in a terminal, then repeat the request:

```sh
hub --project /path/to/acme hook approve
```

Run the same command to change an earlier answer for workspaces you create
later. Without a terminal, it reports the saved answer: `declined` when you
declined any of the commands.

A workspace that is already blocked keeps the commands it was created with. To
answer for those, run its `hub workspace prepare` command in a terminal, which
asks and then continues the setup.

After you update Hub, a manager that an earlier version started may still be
running the project's services. It can't read your answers, so Hub replaces it
first. If its work can't move, the request stops with `manager_outdated`,
`handover_deferred` or `manager_upgrade_required`. Let the work finish or run
`hub manager drain`, then retry.

Answers are kept under `~/.hub/`. They protect you from a changed project file,
not from a program that already runs under your account.

### Commands for every event

Target and `before_remove` commands run only after you add the following to the
ignored, untracked `hub.local.yml` beside the relevant project configuration.
It approves every command hook, including checkout commands and later changes,
so use it for configurations whose scripts you trust.

```yaml
version: 2
hooks:
  allow_commands: true
```

- For `after_checkout` and `before_remove`, Hub reads this setting from the
  owning project's default configuration and its local override.
- For target hooks, Hub checks the selected execution configuration. A
  linked checkout can also use the setting from the owning project's default
  configuration. To disable a target event in one checkout, override that
  event's action list with `[]` in the checkout's local file.

## Retry a blocked hook

Run `hub workspace show -w feature --json`. The `hooks.after_checkout` list
shows each action's progress. A command you declined is `skipped`, with the
step that changes your answer. The preparation blocker names the failed action
and its cause, such as a missing input or an occupied destination.

Resolve the blocker and run the reported `retry_command`. Hub resumes the
recorded setup in the same checkout and skips completed actions. If you need
another attempt, use a fresh request ID. See
[Retry a blocked creation](checkouts.md#retry-a-blocked-creation).

Hub checks your approval again before resuming a command step. If Hub lost
the command's outcome during an interruption, inspect its effects and remove
the incomplete workspace before creating a replacement.

For process hooks, run `hub operation show EXECUTION_ID --json` and look for
`hooks` on the affected target instance. For a removal hook failure, address
the command's reported failure before previewing a new removal.
