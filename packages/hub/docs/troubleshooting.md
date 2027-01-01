# Troubleshoot Hub

Start in the project or workspace checkout that showed the problem. Run
`hub status` to confirm what Hub selected and `hub doctor` to check host
prerequisites and report problems. Both commands inspect existing state.

If a failed or delayed request gives you an operation ID, inspect that
operation before repeating the request.

```sh
hub operation show OPERATION_ID --json
```

Use the ID named by the error. A workspace, an execution, and one service
generation can have different IDs. Through MCP, call `operation_show`
with that ID.

## Find your symptom

| What you see | Where to start |
| --- | --- |
| `hub` is missing or reports an unexpected version | Check the executable on your PATH in [Install and update Hub](installation.md#install-hub). |
| A project or agent still appears to use an older release | [Check which build is in use](installation.md#check-which-build-is-in-use). |
| Missing generated agent file | Run `hub setup` in the affected checkout and review the grouped restoration. Use `--select` only to change the agents. |
| Required Shield enforcement cannot be verified | Follow the command in the launch error. It targets the checkout that needs attention. An open Shield connection for another directory cannot confirm this project's policy. |
| The host asks for permission | Read the current `agent_wait` prompt. Use the returned attach command to inspect and answer it. An `agent_run` turn returns none: answer in the client that started it. A terminal start alone gives no evidence of work completed. |
| Wrong project, workspace, or configuration | Check [working directory and workspace selection](cli.md#select-the-project-and-workspace) and [configuration precedence](configuration.md#choose-where-the-configuration-lives). |
| A command or MCP tool refuses with `working_directory_unavailable` | The folder Hub runs in was deleted, often by removing its checkout. Pass the project and workspace explicitly, or restart the terminal or agent session from an existing folder. |
| A command refuses with `socket_path` | The path of `~/.hub/` is too long for the local sockets Hub's manager uses. The message names the folder, its length and the longest home folder path that works. Use an account with a shorter home folder path. |
| A run refuses with `workspace_not_found` in a project with no workspaces | Create or attach one with the commands in the message, then retry. |
| A command refuses a workspace name with `workspace_not_found`, `workspace_removed` or `workspace_selection` | Follow [when a name doesn't select a workspace](workspaces.md#when-a-name-doesnt-select-a-workspace). |
| An MCP tool acts on a different workspace than you expected | Pass `workspace`, and check [how a tool chooses the workspace](mcp.md#choose-the-workspace). |
| A workspace creation refused or got stuck | Read its operation and [continue blocked creation](checkouts.md#continue-a-blocked-creation). |
| An ignored file is missing from a new checkout | Check the [copy results](checkouts.md#copy-dependencies-and-local-files-into-new-workspaces) or the [checkout hook](hooks.md#retry-a-blocked-hook) that should have produced it. |
| A project or checkout folder has moved | Follow [missing folders and ownership warnings](workspaces.md#missing-folders-and-ownership-warnings). |
| Workspace removal is refused or completed only in part | Check the [removal assessment](workspaces.md#assess-before-removing) or [read the applied outcome](workspaces.md#results-and-interrupted-removals). |
| A target failed before becoming ready | Follow [A target fails to start](#a-target-fails-to-start). |
| A setting is missing or different under Hub | Check [environment precedence](configuration.md#choose-where-environment-values-come-from) and which client requested the run. |
| A dotenv input or generated file blocks a run | Follow [A dotenv input or output is blocked](#a-dotenv-input-or-output-is-blocked). |
| A browser URL disappeared | Check whether the target is still ready and look up the [route state](routing.md#route-states-and-errors). |
| A run refuses with `process_cleanup_pending` or `recovery_required` | Follow [A previous execution is blocking startup](#a-previous-execution-is-blocking-startup). |
| A run, command or shell refuses with `execution_capacity` | Follow [Eight executions are already active](#eight-executions-are-already-active). |
| An agent cannot see Hub’s tools or updated integrations | Check [MCP troubleshooting](mcp.md#troubleshooting) and [publication recovery](agent-configuration.md#inspect-and-recover). |
| The OS denies access to the Hub manager before the CLI sends a request | Use the [configured Hub MCP tools](mcp.md#tools) for workspace tasks, or retry the CLI command from the same checkout in a terminal with manager access. |
| `hub setup` in an agent's terminal says Hub isn't allowed to access an agent file | The agent's sandbox can block the read while the file is fine. Use the [Hub MCP tools](mcp.md#tools) or run `hub setup` in your own terminal. |
| A command is slow | [Find where a command spends its time](#find-where-a-command-spends-its-time). |

## Find where a command spends its time

Set `HUB_TRACE=1` on any `hub` command to print how long each phase took when
it exits:

```sh
HUB_TRACE=1 hub workspace show -w feature
```

Nested phases are indented under the phase that ran them, and `spawn <program>`
names a program Hub started. The command's own output and exit status don't
change. Set `HUB_TRACE` to an absolute file path to append one JSON line per
Hub process instead, including a manager the command starts. Attach the report
when you file an issue about a slow command.

## A target fails to start

Start with the target named in the error. A requested target can fail
because one of its dependencies never became ready.

| Where it failed | What to check |
| --- | --- |
| Configuration or target selection | Run `hub config check` from the selected checkout and check the reported configuration file. Confirm that the target is under `services` or `commands`. |
| Launch, before the application produced output | Follow the inspection command in the result. A launch operation can show a missing executable, working directory, or guard error without application logs. |
| Readiness, after the application launched | Inspect the final probe error. For a native service, try `hub process logs -w WORKSPACE --operation NODE_OPERATION_ID --stream stderr` with the failed target's operation ID. Check that the application binds the assigned port and answers the configured readiness check. |
| Live Compose application | Use the execution, Compose target and member name to [read that container’s logs](compose.md#read-live-application-logs). |

For an HTTP probe, check the URL the application serves. Hub expects a 2xx
response. A redirect to a login page or a different hostname fails the check.
See [Readiness and ports](processes.md#readiness-and-ports) for the probe rules.

## A dotenv input or output is blocked

Check the declaration before editing a file. `dotenv` reads from the
owning project, while `workspace-dotenv` reads from the selected checkout.
A service's `env_file` also reads from that checkout. In the directory
that owns the input, check that the path exists as a regular file, is
ignored and untracked, and contains the expected key. Use
[the input guide](process-secrets.md#read-an-ignored-env) for dotenv syntax.

For `secret_file_conflict`, inspect the destination path. An existing file
can be a developer edit, a previously synced file, or a file from another
run. Keep the existing file and choose a distinct destination if both files
are needed. For refresh rules, see
[Sync a file for tools outside Hub](process-secrets.md#sync-a-file-for-tools-outside-hub).

## Eight executions are already active

A project has eight execution slots for service runs, commands,
`hub process exec` and `hub shell` across all workspaces. Agent terminals
use the project's runtime instance capacity. When all eight execution
slots are held, the next run, command or shell refuses with
`execution_capacity` and starts nothing.

The error lists the holders in `error.context.executions`:

| Field | Meaning |
| --- | --- |
| `execution_id` | The execution to end. |
| `workspace`, `workspace_id` | The workspace it runs in. `workspace` is null when the workspace record is gone. |
| `kind` | `run` for `hub process run`; `exec`, `shell` or `compose` for an ad hoc command. Agent terminals and `hub shell` are both `shell`. |
| `phase` | Its current phase, such as `accepted`, `waiting`, `running` or `stopping`. |
| `detached` | Whether it was started with `--detach`. |
| `stop_command` | The command that stops it. |
| `stop_tool` | The MCP `process_stop` call that stops it, with `project` and `execution` arguments. |
| `attach_command` | For a `shell`, the command that opens it if it is an agent terminal whose MCP connection is still open. |

The message lists each holder as `ID (workspace, kind)` and includes the stop
command, so it is usable without `--json`.

```json
{
  "version": 2,
  "ok": false,
  "error": {
    "code": "execution_capacity",
    "context": {
      "code": "execution_capacity",
      "message": "eight executions are already active in this project: 6f1c… (feature, shell), …",
      "executions": [
        {
          "execution_id": "6f1c…",
          "workspace": "feature",
          "workspace_id": "…",
          "kind": "shell",
          "phase": "running",
          "detached": false,
          "stop_command": "hub --project /work/acme process stop --execution 6f1c…",
          "stop_tool": {
            "tool": "process_stop",
            "arguments": {"project": "/work/acme", "execution": "6f1c…"}
          },
          "attach_command": "hub --project /work/acme agent attach 6f1c…"
        }
      ]
    }
  }
}
```

End one you no longer need, then retry:

- Stop it with its `stop_command`, or call MCP `process_stop` with the
  arguments in its `stop_tool`.
- For an agent terminal, you can instead run its `attach_command` in an
  interactive terminal and exit the agent, so its session ends cleanly.
  This works only while the MCP connection that started the terminal is
  open. Otherwise, or when the holder is a `hub shell` rather than an agent
  terminal, it reports `terminal_missing`, and `stop_command` still works. A `hub shell` you opened yourself ends when you exit it.
- A holder in `stopping` frees its slot when its cleanup finishes; retry
  after that.

Executions in other workspaces may belong to someone else's agent. Check
with their owner before stopping them.

## A previous execution is blocking startup

1. Inspect the **blocking generation** from the startup error. Look at
   `data.cleanup_in_progress` to see whether cleanup is active. If it is,
   inspect `data.cleanup_attempt` or `data.cleanup_worker` and check again
   after the worker finishes. `recovery_pending: false` can coexist with
   active cleanup owned by a runtime worker.
2. Find the last verification error in `data.recovery.targets` or
   `data.recovery.error`. The saved `data.generation.failure` can still
   show an earlier startup error. For Docker verification errors, follow
   [Clear a Compose cleanup blocker](compose.md#clear-a-compose-cleanup-blocker).
3. After correcting the reported problem, check `data.next_retry_at` for
   a scheduled pass, or trigger reconciliation with
   `hub process stop --execution EXECUTION_ID --json` using the **original
   execution ID**. A reply with `ok: true` and
   `data.stop_outcome: "recovery_required"` means Hub returned the stop
   result and cleanup is still blocked.
4. Verify that the generation is `stopped` and `ports_released` is true.
   Use `data.generation` in live inspection or the retained generation in
   [the offline process list](processes.md#when-cleanup-is-blocked).
   Then retry the rejected run.

If cleanup remains blocked after you handle the confirmed leftovers, see
[Release a blocked execution](processes.md#release-a-blocked-execution)
for the reviewed `process forget` flow and its active-resource refusals.
The [cleanup field reference](processes.md#when-cleanup-is-blocked) explains
what the live manager and offline inspection can show.
