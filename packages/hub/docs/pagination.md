# Paged results

<a id="listing-and-continuing-results"></a>

Hub list commands and MCP tools accept `cursor` and `limit` (`--cursor` and
`--limit` in the CLI). To page through workspaces, start with
`hub workspace list --limit 10 --json`. If `data.next_cursor` is present,
pass it to the same command with `--cursor`. Stop when the cursor is null.
Human output prints the next command you can run.

The usual default is 50 items and the maximum is 100. Zero and
larger limits refuse with `invalid_arguments`. A page can end earlier at
256 KiB of encoded JSON items. One larger item is returned alone when it fits
the transport limit.

`process list` and `process_list` default to 10 items and use a 24 KiB
page budget with current managers. A compatible older manager can apply its
legacy 256 KiB budget to the unfiltered list. Use `--running` or `running: true`
to list running executions and ready, running or degraded services and
generations supervised by the current manager. The filtered list is empty when
the project has no manager.
If the manager is starting or draining, Hub returns `manager_unavailable`.
Retry the filter after the transition.
If the serving manager predates the filter, use the full list while its work
finishes. The updated manager can serve the filter after the next target start.

Follow `next_cursor` with the same project, workspace, selectors and filters
until it is null. The limit may change between calls. Cursors are opaque;
malformed, foreign or query-mismatched cursors refuse with `invalid_cursor`.
Restart without a cursor after that refusal. Insertion or deletion before a
keyset boundary does not restart the listing. `--json` carries the same
continuation fields as MCP.

| Collection | CLI command / MCP tool | Stable order |
| --- | --- | --- |
| Workspaces, including optional tombstones | `workspace list` / `workspace_list` | Workspace ID |
| Agents | `agent list` / `agent_list` | Agent ID |
| Foreground run reports | `report list` / `report_list` | Start time descending, then report ID |
| Processes and executions | `process list` / `process_list` | Record kind, then ID |
| Operations | `operation list` / `operation_list` | Operation ID |
| Manager blockers | `manager blocker list` / `manager_blocker_list` | Record kind, then ID |
| Endpoints | `process url` / `process_url` | Ports then routes, each by name |
| Plugins | `plugin list` / `plugin_list` | Plugin ID |
| Workflow operations and bindings | `plugin workflow list`, `plugin binding list` / corresponding underscore names | Operation or binding ID |
| Task steps and checks | `task step list`, `task show --section checks` | Record ID |
| Actionable steps | `task step next` / `task_step_next` | In-progress before to-do, then step ID |
| Project actionable steps | `task step next --all` | Priority, workspace creation time, workspace ID, in-progress before to-do, step ID |
| Notes | `task show --section notes` | Updated revision descending, creation time descending, note ID |
| Task history | `task history` / `task_history` | Revision ascending |
| Hub-held MCP logins | `mcp auth list` (CLI only) | Session ID |

Task listing order is independent of the authored plan order retained by exports.
Report searches that inspect a full batch of candidates can return an empty
page with a continuation. Follow that cursor to keep searching.
Workspace filters run before page views are built. Project actionable steps
load task bodies only as needed to reach the next page, rather than loading
every workspace first.

Status and show results contain previews of at most 16 items per collection,
with `<field>_total` and `<field>_tool`. Use that tool for the rest. Task summary
checks and notes name `task_show` with sections `checks` and `notes`; workflow
bindings use `plugin_binding_list`.
Configured service maps also preview at most 16 entries with totals;
`process_list` carries their generation records. Port/route previews use
`process_url`. Task labels use `task_export` for the complete label set.

## Logs and exports

`process logs` / `process_logs` limits **raw bytes**, default 65,536 and maximum
131,072. Live Compose member logs use generation/container/timestamp-bound cursors;
see [application logs](compose.md#read-live-application-logs) for retention and
repeated-timestamp behavior. Saved lifecycle logs use native file identities.

`bytes` contains base64 so arbitrary output remains intact. MCP also returns
the page as `data.text`, with replacement characters for invalid UTF-8.
A saved-log cursor
identifies the generation, service, stream, file identity and last returned
byte. A replaced or truncated log refuses a stale cursor. A live stream has
`running: true` and a cursor even at its current end; a finished stream ends
with null. CLI `--follow` repeatedly follows the same cursor protocol.

`task export` returns `objects` containing UTF-8-safe text chunks of at most
60,000 bytes. Its limit counts chunks. Follow the cursor and concatenate those
strings. Export cursors bind the next unread byte to the exact export contents;
changing those contents requires restarting. `--output` writes the complete
selected export to a file instead of returning pages.

Bundled `docs list/search/read` use the shared documentation cursors. See
[MCP documentation access](mcp.md) for their fields and units.
