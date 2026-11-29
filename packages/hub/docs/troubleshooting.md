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
| `hub` is missing or reports an unexpected version | Check the executable on your PATH in [Install and update Hub](installation.md#install-from-source). |
| A project or agent still appears to use an older release | [Check which build is in use](installation.md#check-which-build-is-in-use). |
| Wrong project, workspace, or configuration | Check [working directory and workspace selection](cli.md#select-the-project-and-workspace) and [configuration precedence](configuration.md#choose-where-the-configuration-lives). |
| A workspace creation refused or got stuck | Read its operation and [continue blocked creation](checkouts.md#continue-a-blocked-creation). |
| A project or checkout folder has moved | Follow [missing folders and ownership warnings](workspaces.md#missing-folders-and-ownership-warnings). |
| Workspace removal is refused or completed only in part | Check the [removal assessment](workspaces.md#assess-before-removing) or [read the applied outcome](workspaces.md#results-and-interrupted-removals). |
| A target failed before becoming ready | Follow [A target fails to start](#a-target-fails-to-start). |
| A browser URL disappeared | Check whether the target is still ready and look up the [route state](routing.md#route-states-and-errors). |
| A run refuses with `process_cleanup_pending` or `recovery_required` | Follow [A previous execution is blocking startup](#a-previous-execution-is-blocking-startup). |
| An agent cannot see Hub’s tools or updated integrations | Check [MCP troubleshooting](mcp.md#troubleshooting) and [publication recovery](agent-configuration.md#inspect-and-recover). |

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
