# AI agents (MCP)

`hub mcp serve` lets an AI agent use Hub through the Model Context Protocol: it
can inspect workspaces, run configured targets and commands, and read logs and URLs. Command tools run the same command as the CLI and
return the same JSON as `--json`. Documentation tools read guides bundled with
the installed binary, for the installed version.

To give an agent local tools that follow its checkout, see
[Connect servers to the current workspace](agent-configuration.md#connect-servers-to-the-current-workspace).
That guide covers workspace HTTP MCP routes and stdio servers that use managed ports.

- [Register Hub with your agent](#set-up-hub) and verify its tools are visible.
- [Find a tool](#tools) or [read the bundled guides](#bundled-documentation).
- [Run services through MCP](#services-the-agent-starts) and understand
  [when your approval is needed](#actions-that-ask-you).
- [Troubleshoot a connection](#troubleshooting).

## Set up Hub

Use one command to initialize the project, register this directory and configure
the agent integrations:

```sh
hub setup
hub setup --agent codex --yes --json
```

Hub's own MCP integration is automatic. Fresh setup leaves tool approvals to
the host or Shield. Existing explicit approvals are preserved. Where Shield is
the permission authority, the tool decisions in your MCP definitions
[apply through Shield](agent-configuration.md#tool-decisions-under-shield). The normal
review and result describe outcomes in a few lines. For the complete
configuration and file inventory, use `hub setup --dry-run --details` or call
`setup_preview` with `details: true`.

The MCP `setup` tool performs the same onboarding. It asks through the host
for first setup and meaningful integration changes. Routine updates to owned
entries apply directly. If the host cannot show a required confirmation, run the
terminal command in the result to review the same selection, or use a session
with MCP confirmation support.

Reload affected agents when setup reports `reload_required`. Check for
Hub’s `workspace_list` tool in the reloaded agent. Calling it lists existing
workspaces without starting an application service.

### Register only the MCP server

Use `hub mcp setup` to register Hub's MCP server with selected agents:

```sh
hub mcp setup --agent codex --yes
hub mcp setup --scope user --agent codex
hub mcp setup --agent codex --remove --yes
hub mcp setup --agent codex --dry-run --details --json
```

The guided flow selects agents and confirms registration; it has no tool
permission page. Unselected registrations and unrelated host settings are
preserved. Edited owned entries and conflicting unowned entries refuse even
with `--yes`. Project entries launch `hub mcp serve` through PATH without a
fixed working directory; user-scope registrations use the installed path.

The optional `--agent hub` target writes a definition for Hub publication
rather than a native host file. Normal `hub setup` needs no such definition.
An explicit shared or local Hub definition overrides the built-in integration.

For deliberate permission maintenance, repeat `--approve-tool NAME` to choose
the complete approval set, or use bare `--approve-tool` for none.
Use a terminal to review setup that publishes tool allowances.
`--reset-tool-permissions` explicitly restores catalog defaults and conflicts
with removal. Omission preserves saved choices and otherwise leaves host
approval settings alone. Unknown names refuse. These options are unnecessary
for normal setup.

## How agents find workspace context

`workspace_create` prepares a checkout using the configured provider.
Its result identifies the checkout path, branch, starting revision and
preparation state. Creation starts no application services or agent session.
Omitted `project` and `workspace` arguments on later calls still select the
server's own checkout; explicit selectors address the new workspace.
The [terminal commands](#continue-the-conversation-in-a-workspace) open a
shell or separate agent session in that checkout.

`task_show` with `section: "summary"` returns the saved goal, description,
progress, next steps, pending checks, and three latest notes. It can supply
context such as a saved PR URL when the user asks to fix a PR. If both
`workspace` and `project` are omitted, Hub uses the server’s current checkout.

On connection, Hub identifies the saved workspace and task revision, with
the goal when it fits. Notes and reports stay out of the connection text.
`task_show` returns the latest task context. In its response,
`runtime_observation` is `live` for observations from a serving manager and
`saved` for committed state, including removed workspaces. The native host
decides how it presents the available context.

Use `setup` directly for onboarding or repair. A healthy repeat of either
`setup` or `setup_preview` returns `{"state":"unchanged"}` in `data`.
Set `compact: false` for the summary. For a service, call `process_run` with
`detach: true` and a `wait_ms` budget. Check `ready` before using the service.
If it is still starting, follow the same execution.

`agent_start`, `agent_run` and `agent_message` act on explicit user requests.
On macOS, Hub can start supported local CLI agents in a terminal. Use
`agent_terminal_read` with `rendered: true` to see an agent's screen. For login,
trust, approval or a returned `pending_prompt`, give the user the returned
attach command. Terminal capture stays paused after the user detaches until
they resume it locally. If Hub returns
`outcome: "requires_terminal"`, use its launch command and prompt. Optional
integrations can remain pending. If required enforcement fails, use the
checkout-specific action in the error. Use `workspace_show` to inspect missing integrations
and `permission_mode_reason` to see why Claude Code
uses host permissions. For `agent_claude_profile_unavailable`, use
`next.command` to open an attended Claude Code terminal with the workspace
environment. See [managed agent launches](agents.md).
`agent_message` can send a follow-up prompt to a Claude Code or Codex terminal
that this session or `hub agent start` started, while it waits for input.
`agent_interrupt` [ends its running turn](agents.md#interrupt-a-turn) and keeps
the session, and `agent_answer` [chooses an option](agents.md#answer-a-question)
of a question Claude Code asks.

`agent_start` and `agent_run` give the same [live milestones](agents.md#follow-an-agent)
while the originating MCP connection stays open. After `agent_start` returns
`terminal_started`, promptly
[start a streaming watch or use `agent_wait`](agents.md#watch-from-claude-code).
An `agent_run` call sends its milestones as progress notifications when it
carries a progress token.
For fire-and-forget, skip continuous watching and ask for a result or blocker
in the task messages only if needed. Children report their own progress and
outcome. Request [`agent_report` milestones](agents.md#hear-from-an-agent) in the
first prompt if you need them and the workflow leaves them optional.
Subscribe to `hub://agents/reports` for notifications from the agents this
connection started.

[`agent_run`](agents.md#run-a-turn-with-input-relayed-to-this-client) runs a
foreground turn and returns its result. A client that declares
`io.modelcontextprotocol/tasks` on the call gets a Task instead. Declare it
on every Task call, and poll `tasks/get` for progress, pending input and the
final result. Answer with `tasks/update` or request cancellation with
`tasks/cancel` on the originating connection.

Set `measure: true` on `agent_run` to save a foreground run report. Inspect
the returned `report_id` with `report_show` or query the project with
`report_list`. To filter execution facets such as agent, model, category,
role, skill, outcome or coverage, put them in one call. A single execution
must satisfy them all. Use `task` for the originating workspace's task ID,
and `since` and `before` for inclusive and exclusive UTC timestamps in
Unix seconds. [Measuring foreground runs](agents.md#save-and-compare-run-measurements)

## Installed implementation updates

The Hub installer publishes a verified update receipt beside the installed
command and keeps private executable images in `.hub-mcp/` in that command's
directory. A running server observes only that installation. Installing a newer
compatible release lets future command calls use a new worker while the same
server process and MCP connection remain open. Initialization and the version
shown to the host remain those of the original frontend.

Updates wait for active calls and pending legacy questions. Hub releases the
worker and workspace scheduling key while the question is open. The original
generation stays available to resume the request. Existing foreground
execution owners, services and manager attachments remain with the frontend.
On macOS, a running project manager observes the verified installation
independently and attempts a handover when it finds a newer release.
`process_run` can also request a handover using the active worker's release.
Inspect the manager's version and any handover blocker with `hub manager status`.
Modern
selections and confirmations stay answerable across a compatible switch.
During cutover a new call can receive a busy refusal. Retry
that refused call after active work settles.

The replacement worker reads migrated project state and serves its bundled
guides on the existing connection. Changes to tool schemas, resident policy,
or bundled skills require a host reconnect. If an open connection cannot read
the project's newer state format,
the tool result includes `recovery_action: reconnect_mcp`. It also names the
installed build when the connection has verified its update receipt. Reconnect
Hub in the MCP host to load that build. An installation without the verified
receipt, such as a manually extracted archive, serves its original
implementation until reconnected. `serve --check`, setup
and ordinary CLI invocations do not watch installations or start MCP workers.
A stale installation receipt or failed optional worker startup also keeps the
original implementation serving and prints a warning on stderr.
When Hub verifies that an idle worker has exited, it starts a fresh worker from
the same verified image and keeps the MCP connection open. The frontend keeps
that image available across installations until it replaces the worker. Calls refused before
dispatch during this restart can be retried after the new worker is ready.
If an exchange fails after effects may have occurred, inspect the operation or
workspace through the CLI before deciding whether to retry, then reconnect the
MCP host. Hub does not replay uncertain work.

Worker updates work on macOS, Linux and Windows. Foreground services and their
manager stay running across an update on macOS; Windows doesn't support
foreground execution.

## Tools

Tools take the CLI's options as snake_case arguments, such as `workspace`,
`request_id`, `no_wait` and `provider`. Command tools also accept `project`, the CLI's
`--project`; omit it when the server's working directory already selects the
intended project. Documentation tools take only the arguments below.

<a id="choose-the-workspace"></a>A tool that acts on a workspace chooses it in
this order:

1. The workspace you name in `workspace`.
2. The workspace whose checkout folder, or a folder inside it, you pass as `project`.
3. The workspace that contains the server's working directory.

For example, an agent whose server runs in the main checkout can read the task
of the `feature` workspace with either of these `task_show` calls:

```json
{ "workspace": "feature" }
```

```json
{ "project": "/path/to/acme-feature" }
```

The result's `workspace_id` shows which workspace answered. Passing the
project's main folder as `project` selects only the project, so the third rule
still applies. This differs from the CLI commands that accept `-w`, where
`--project` doesn't choose the workspace. `process_stop` doesn't use these defaults: pass `workspace` or
`execution`. See [Troubleshooting](#troubleshooting) for the codes a tool
returns when it can't select one workspace.

`workspace_create` without `from` uses the configured or remote default integration
branch and fetches it before pinning its commit. Use `from: "HEAD"` for committed
local work, with `source: "feature"` to resolve it in a registered workspace.
`copy_source` independently selects the workspace supplying configured ignored
files; it defaults to the project root. `no_fetch: true` explicitly selects cached
remote refs. Missing defaults or failed fetches refuse. Results expose
`base_selection` (ref, commit, freshness and reason) and `copy_source`.

Each command tool's name is its CLI words after `hub`, joined with `_`:
`hub config check` is `config_check`. The `docs_*` tools
exist only over MCP.

`config_check_compose` runs the host Docker CLI to resolve Compose groups and
collect overridable findings. It requires its own tool permission and maps to
`hub config check --lenient`. `process_run` supports `show_private: true` to include
captured output on failure.

For Gate worktrees, `workspace_create` accepts `provider: "gate"` and a `repo_from` map,
for example `{"a":"origin/review"}`. Combine it with `branch`; `from` and
`existing_branch` cannot be used with it. `workspace_attach` also accepts `provider: "gate"`
for a ready Gate worktree. Hub owns their workspace and runtime lifecycle; repository commands
remain in Gate. See [Gate worktrees](checkouts.md#gate-worktrees).

The table lists common tools. Run `hub mcp serve --check` for the full catalog.

| Use | Tools |
| --- | --- |
| Inspect workspaces | `workspace_list`, `workspace_show`, `status`, `operation_list`, `operation_show`, `manager_blocker_list` |
| Manage workspaces | `workspace_create`, `workspace_prepare`, `workspace_attach`, `workspace_remove`, `workspace_data_reset`, `operation_cancel` |
| Read the task | `task_show`, `task_history`, `task_export`, `task_step_list`, `task_step_next` |
| Change the task | `task_update`, `task_import`, `task_step_add`, `task_step_update`, `task_step_remove`, `task_check_add`, `task_check_update`, `task_check_remove`, `task_note_add`, `task_note_update`, `task_note_remove` |
| Run things | `process_list`, `process_run`, `process_exec`, `process_stop`, `process_forget`, `process_restart`, `process_recreate`, `process_pause`, `process_resume`, `process_logs`, `process_url`, `process_gateway_enable`, `process_gateway_disable`, `process_gateway_status` |
| Inspect proxy projects and manage self-hosted HTTP connections | `proxy_projects`, `proxy_status`, `proxy_deliveries`, `proxy_connect`, `proxy_disconnect` |
| Use workflow plugins | `plugin_list`, `plugin_binding_list`, `plugin_context_show`, `plugin_workflow_list`, `plugin_workflow_show` |
| Agents in a workspace | `agent_list`, `agent_show`, `agent_terminal_read`, `agent_wait`, `agent_report`; on an explicit user request `agent_start`, `agent_run`, `agent_message`, `agent_interrupt`, `agent_answer`, `agent_stop` |
| Saved foreground run measurements | `report_list`, `report_show` |
| Agent traces | `trace_list`, `trace_show` |
| Project configuration | `init`, `config_check`, `config_check_compose`, `config_plan`, `config_schema` |
| Agent configuration | `setup`, `lint`, `mcp_catalog_show`, `mcp_catalog_probe`, `mcp_app_create_preview` |
| Project | `doctor`, `manager_status`, `manager_stop`, `manager_drain` |
| Bundled guides | `docs_list`, `docs_search`, `docs_read` |

On macOS, a newer Hub can offer a handover after a compatible manager accepts a
change or foreground execution. For the supported format 17 to 18 transition,
the requesting client waits for handover before sending the change. Running
guards and foreground clients that need format 17 defer the transition until
their work settles. A deferral leaves that manager serving.
MCP implementation updates follow the connection rules above. Supported
connection-owned executions remain attached during a project manager handover.
Inspection tools, including `manager_status`, never initiate upgrades. Status
includes the handover phase and reason for any deferral. A lost mutation reply
can include `observed_outcome` from its stable operation ID with `replayed: false`.

### Continue blocked checkout preparation

When a project's [checkout hooks](hooks.md#checkout-commands) run commands the
user hasn't decided on, `workspace_create` and `workspace_prepare` ask the user
in the host's form before they create or continue a checkout.
`hook_approval_required` means the user hasn't answered: give them the command
in `next` and repeat the call once they have. No argument answers for them.

Creation and `workspace_prepare` return a `preparation` summary. `outcome` is
`pending`, `ready`, `blocked` or `unknown`; it describes the checkout, not task
completion or application health. A successful `workspace_show` or
`operation_show` call can report a blocked preparation. Preparation replies lead with a short
outcome/blocker message and retain the complete JSON envelope as structured
content and the following text block.

`next_actions` supplies exact project-bound calls, prerequisites and any required
user choice or confirmation. A branch-source choice is one alternative, not a
batch to execute. Call `workspace_prepare` with `workspace` to retry its current
attempt after resolving the blocker. For a workspace that is already prepared it
changes nothing and returns `ready`. Use `operation` and `generation` together
to pin an attempt. Hub derives a stable request ID for ordinary calls. If a new
source choice is needed, supply `from` (Git) or the complete replacement
`repo_from` map (Gate). Preparation preserves workspace content and history and refuses when
native effects prevent safe reselection. MCP `workspace_create`,
`workspace_attach` and `workspace_prepare` wait up to 100 seconds for the
checkout and its copied paths; CLI `--json` create and prepare wait up to five
seconds. When the wait ends first, the operation keeps running and the pending
reply includes the operation polling action: follow it with `operation_show` and
`wait_ms`, and don't create the workspace again. When one call creates many
workspaces, `wait_expired` marks those the limit left unrecorded: call again for
them. Cancelling the
request also leaves the operation running, without a reply; find it again with
`workspace_show` or `operation_show`. Base resolution and fresh fetching precede
creation acceptance. `no_wait: true` returns after durable base admission without
waiting for checkout preparation.

A `pending` preparation is one that the running manager is working on, so it is
slow rather than lost. Its `preparation.step` says what the manager is doing:

| Step | Meaning |
| --- | --- |
| `Waiting to start` | Other workspaces are being prepared first |
| `Creating the checkout` | Git or Gate is creating it. Gate can also be waiting for other Gate work in the project |
| `Copying files into the checkout` | The `checkout.copy` paths of `hub.yml` are being copied |
| `Running the checkout hook ID` | That [`after_checkout` hook](hooks.md) is running |
| `Setting up the workspace` | Hub is publishing agent configuration and the workspace's storage. This can show both before and after the hooks |

While copying, `operation_show` and `workspace_show` include `copying` with the current
`path`, the number of copies `done` and their `total`. With MCP
`_meta.progressToken`, the waiting creation tools send a progress notification
for each step and as each copy starts (`Copying 3 of 13: apps/web/node_modules`),
at most 32 per call. A `deferred` Task shows the same text as its `statusMessage`
when polled.

### Close completed workspaces

When the user selects a workspace for removal, call `workspace_remove` for that
target. It previews the exact change and asks for confirmation in the same call.
The user's statement that the workspace is done establishes completion. Hub checks
checkout ownership, local branch preservation and removal blockers. Use
`workspace_remove_preview` when the user requests read-only inspection.

After confirmation, `workspace_remove` and `workspace_data_reset` follow the
deletion until 100 seconds after the call started. If the review and your answer
took longer than that, they follow it for a few more seconds. Deleting a large
checkout can take longer: the reply then shows the operation still running, with
the `operation_show` call that follows it. Don't repeat the removal. Hub keeps
the outcomes of its 64 most recent forgotten removals in project state, so
`operation_show` still reports the final outcome after the record is forgotten
and after the project manager exits.
`wait_expired` means the limit passed before the deletion started: nothing was
deleted for that workspace, so review it again. A slow answer never causes it.
`gate_source_busy` means another operation has the checkout or project
locked. Retry that workspace when the lock is free. With multiple workspaces,
the prompt lists the candidates and the ones Hub will skip. The result
reports failures alongside successes. The review before confirmation and
`workspace_remove_preview` have their own 100 seconds.
After `manager_timeout`, check its `request_id` with `operation_show`
before you repeat the removal. With `_meta.progressToken`, the call
reports each step it observes, such as `Removing the checkout`. Cancelling the
request stops the wait, not a removal that was already accepted.

Until a removal settles, `workspace_show`, `workspace_list` and `status` include
`removing` with the removal's `operation_id`, its `phase`, its current `step` and
the `operation_show` call that follows it. While it deletes the checkout,
checkout, setup and preparation results are left out, because the files they
describe are being deleted. A removal that stopped partway shows the phase
`recovery_required` and no `step`, beside the problems it left.

When the user asks you to find workspaces ready for cleanup, read the bundled
`skill://hub/workspace-cleanup/SKILL.md` workflow through MCP `resources/read`.
Use Hub for resources it manages, including Gate checkouts. Standalone branches
use repository tools. `state` describes runtime and lifecycle state, and
`work` counts step progress, pending checks and notes. Runtime `stopped` never
establishes completion or abandonment.

Use MCP consistently when connected. Use the CLI for a capability the tools
do not expose or for an explicit terminal handoff; switching interfaces does
not resolve an unchanged refusal.

1. Use `status` to identify the caller, then `workspace_list` with `removed: true`
   for the requested project. Inspect plausible candidates with `task_show`
   (`section: "summary"`), then `workspace_remove_preview` with each
   candidate's exact workspace ID. Supply no other choices or `request_id` in this mode.
   The read-only assessment combines state, repository changes/remotes,
   kept resources, unsettled records and removal blockers without deletion.
2. Preserve active work and verify completion separately. A clean checkout, stopped
   runtime, age, gone upstream or commits preserved elsewhere do not prove completion.
   Check that the actual remote's PR/merge request was merged into the intended
   target and accounts for the current branch tip, or verify Git integration into
   that target. Later commits need separate evidence; squash/rebase merges may
   need hosting or content evidence. Check every repository in a Gate checkout.
   Removal itself deletes a created branch that the source checkout's current
   HEAD contains or whose changes the source HEAD or a fetched remote default
   already holds through a squash or rebase merge. The branch checked out at
   removal is deleted on the same terms when Git's reflog shows it was created
   or renamed in the workspace, and is otherwise kept as `branch_switched`.
   Preserve candidates whose completion is unknown.
   Ordinary Git checkout
   assessments include their configured remotes. Do not infer hosting identity
   from a local folder or workspace name.
3. Leave unsettled records to Hub. The assessment's `unsettled.steps` lists them in the order
   Hub's automatic reconciliation settles them; it is read-only and needs no
   call. A blocked record shows `recovery_required` with `cleanup_errors`; relay
   the condition and the action that clears it, such as starting the recorded
   Docker engine or quitting a named process, to the user. The next mutating Hub
   command retries it. A pending process termination and an
   ownership/observation failure need different next actions.
4. Call `workspace_remove`, naming in `keep` anything the user
   wants preserved or excluded from the requested scope. Requested workspace
   removal uses Hub's defaults, including deletion of its data and volumes,
   after exact host-user confirmation. If the assessment or task notes identify
   data that must be preserved or may hold unique work, resolve that choice
   first and keep the affected resource while it is unresolved. A merged branch
   alone does not settle that choice. Removal also forgets the task and agent
   records; keep `"record"` when the user wants them kept. Hub previews and
   asks the host to confirm the exact review; ordinary removal needs no separate
   blanket permission question or CLI preview.
5. Report observed outcomes separately: registration removed, checkout deleted,
   data cleared, record forgotten, and resources kept with reasons. A removal
   with `cleanup_partial` still keeps resources.

See [Remove workspaces](workspaces.md#remove-workspaces-and-reset-data) for what
blocks deletion and partial results. `workspace_remove_preview`
matches `hub workspace remove -w WORKSPACE --dry-run`; its assessment is advisory and does not
reserve an inventory for later deletion. The preview opens no confirmation and
has its own read-only tool permissions.

There is no tool for `hub shell` or its `hub -w WORKSPACE` and `hub -- COMMAND` shortcuts, which need a
terminal, or for `hub mcp setup`.

`workspace_remove` deletes or removes a Hub workspace, including its Gate
checkout under `.gate/worktrees/` or any folder holding
`.hub/local/workspace.json`; never delete one through Gate, Git or the
filesystem. By default it deletes the managed checkout, merged branches the
workspace created, and its data, volumes and finished command history, after
stopping its running work, and then forgets the removed-workspace record. Its
arguments are `workspace`, `keep` (any of `"checkout"`, `"branches"`, `"data"`,
`"record"`), `discard_changes`, `forget`, `allow_self_stop`, `request_id` and
`no_wait`. For example, `{"workspace":"WORKSPACE_ID","keep":["data"]}` asks the
host's user to confirm the exact review before deleting the checkout and merged
branches; keeping the data keeps the record too. Keeping the checkout, branches
and data removes only the registration and asks nothing. It shares the
CLI's [removal rules](workspaces.md#choose-what-to-keep), including kept unmerged
branches and partial results. Tools never accept a confirmation digest from
the agent; if the host cannot ask, Hub gives a terminal handoff.

For explicitly abandoned uncommitted work, add `discard_changes: true`. It
permits permanent file loss only after the host confirms the previewed changes,
and conflicts with keeping the checkout. `keep: ["record"]` keeps the
removed-workspace record (its task and agent records). `forget: true` refuses
instead of keeping the record, so it conflicts with keeping the checkout, data
or record. The manager forgets the record when the removal finishes, so
`no_wait` forgets it too. Use
`workspace_remove_preview` to assess a workspace and its default cleanup. Use
`workspace_remove` to review and confirm a specific disposal selection. The
unavailable-confirmation handoff carries the same options as CLI flags.

`workspace_list` returns current workspaces by default. Use `{"removed":true}` to include
kept records of removed workspaces and find what they kept; `workspace_remove`
with a removed workspace's exact ID deletes what is left and forgets the record.
A removal's result lists the branches it kept under `kept_branches`, and for an
unmerged branch of a Gate checkout, `next_actions` holds Gate's
`branch_remove_preview` call.

`process_logs` takes exactly one of `service` and `operation`, plus `cursor`
and `limit` in raw bytes (default 65,536, maximum 131,072). Read `data.text`
for the full page and `data.bytes` for the original bytes in base64. Invalid
UTF-8 sequences display as replacement characters in the text. MCP content
also includes a short preview of the end of the page.
Add `tail` to start with the last N lines of the current saved log within the
byte limit. Continue until the cursor is null. A live end retains a cursor.
Lists and composite previews follow the
[pagination reference](pagination.md), including their matching CLI flags.

When a caller supplies MCP `_meta.progressToken`, `process_run` and `process_exec` send best-effort
progress notifications for startup and observed readiness waits, execution and
cleanup phases. Repeated observations are suppressed, with at most 32 fixed,
short messages per call. Progress numbers count phase notifications; no total or
percentage is supplied. Fast transitions between observations may be missed.
Detached runs report observed startup phases when `wait_ms` is supplied.
Notifications end with the tool reply.

`task_show`, `workspace_show`, `status` and `operation_show` advertise output schemas for their
version 2 envelopes and core result fields. MCP Kit validates structured results
before sending them. These tools retain their text fallback and ordinary error
envelopes, including offline observations and paginated sections. Additional
diagnostic fields remain allowed.

## Workspace dashboard

In a host supporting MCP Apps, `workspace_show` opens an optional embedded
workspace dashboard with the goal, step and check states, service phases and
operation outcomes. Refresh repeats the same read-only `workspace_show` call for
the exact workspace and project. The view labels saved observations and retains previous data with an
error notice when refresh fails. Hosts without tool-call support can still
display the initial snapshot.

The bundled `ui://hub/workspace-dashboard` document uses no external assets or
network access. It exposes no runtime or cleanup actions; the ordinary tools
retain their existing permissions and confirmations. Hosts without Apps keep
the ordinary text and structured `workspace_show` result. Task and runtime observations
are read separately, so the view is a snapshot rather than a transaction across
both. Task details exceeding 64 KiB direct callers to `task_show`; at most
100 steps and 100 checks are displayed, each with an explicit omitted count.

Host sandboxing, layout and presentation depend on the selected Apps host.

## Deferred workspace operations

Modern hosts declaring `io.modelcontextprotocol/tasks` can pass `deferred: true`
to `workspace_create`, `workspace_attach` or `workspace_prepare`. The call returns
a Task handle after durable tracking intent and ordinary no-wait operation
admission. Omit `deferred` for the ordinary call, including on older hosts.
`agent_run` returns a Task to every caller that declares Tasks, without `deferred`. Foreground
`process_run` and `process_exec` keep their existing ownership.

Use `tasks/get` with `taskId` to retrieve current state and the final version 2
tool envelope. `tasks/cancel` records cancellation intent and requests Hub's
cooperative operation cancellation; acknowledgement does not prove cleanup has
finished or undo completed work. Poll again to see the outcome. These tasks
accept no input, so `tasks/update` refuses. Cancelling a poll RPC does not cancel
the underlying operation.

Handles are scoped to the server's project and local OS user's private Hub state.
Reconnect a server to that same project to retrieve a handle. Deferred creation
cannot select a different project through a tool override. A handle does not
expire while its operation runs, and stays readable for one hour after the
Task settles; polling does not extend that hour. Hub keeps at most 32 handles.
When all are in use, a new Task replaces the oldest settled one; if every Task is
still running, the call returns error `-32000` until one settles. The manager
retains responsibility for operation execution and settling interrupted work,
with or without a handle. Record access does not grant new workspace
or cleanup authority. Tracking uses its own lock, so configuration publication
does not block it. A concurrent tracker can return retryable error `-32000`
with `retryAfterMs`; retry the same Task request after that delay.

Hub never replays an interrupted admission. It looks up the recorded operation
or request ID; missing outcomes return an uncertainty failure directing inspection.
Terminal Task results stay fixed even if later reconciliation revises the
operation. Large outcomes return a bounded Task failure with an `operation_show`
route. Save your supplied `request_id` to inspect a lost creation reply; blindly
retrying without it can create another operation.

## Selection forms

For ambiguous `process_run`, `process_exec`, `workspace_show`, `task_show`, `task_step_list` and
`task_step_next` calls, Hub offers a single-choice workspace form. Choices use
stable workspace IDs and include their project addresses. A valid current
workspace or explicit ID keeps its ordinary behavior.

Pass `select: true` to `setup` to choose a nonempty set of agents through a
multiple-choice form, with installed agents marked. Omit it to keep the usual
defaults or pass explicit `agents`. Hub rechecks the selected project or
workspace when the answer comes back. If it is gone, Hub returns
`selection_changed` and tells you how to choose again. Guided setup asks
for a separate confirmation before applying any new publication changes.
For inspection without a selection form or publication, pass explicit `agents`
to `setup_preview`.

Modern hosts retry with the original tool and arguments plus the returned
`requestState` and validated `inputResponses`. Selection state is connection-bound,
single-use and stays answerable while the connection and question are live.
Up to 32 selections can be pending, subject to the retained-byte limit. If
Hub returns `selection_capacity`, answer or cancel a pending form, or pass
the explicit selection. Answer the subsequent publication confirmation with
its new state and the same original arguments. Legacy hosts use ordinary form
elicitation. Hosts without suitable
forms receive instructions to supply explicit choices. Decline, cancellation or
unavailable forms perform no dependent work. Form acceptance selects inputs;
it does not replace final publication approval.

## Current workspace resources

When the server starts inside a registered workspace, `resources/list` includes
two JSON resources scoped to that workspace's stable ID:

- `hub://workspace/WORKSPACE_ID/task`: the `task_show` summary, including the
  latest notes.
- `hub://workspace/WORKSPACE_ID/steps`: every step with its readiness.

Reads load the freshly committed task without starting runtime services. Each
result includes the workspace ID and task revision. The scope stays fixed for the
connection; tool calls selecting another project do not change it. If startup
cannot select a workspace, use the ordinary task tools or reconnect from the
intended workspace. Large resources can exceed the response limit; use paginated
`task_show` or `task_step_list` reads in that case.

Hosts using protocol `2026-07-28` can call `subscriptions/listen` with exact
resource URIs in `notifications.resourceSubscriptions`. Hub checks committed
storage stamps with an idle interval that grows from one to thirty seconds,
including updates made by CLI commands and other agents. Changed storage triggers
a task revision read; a revision change invalidates both resources. Notifications may
coalesce; read the resource again for current content. Subscription streams expire
after five minutes by default and must be renewed; disconnect releases streams
and stops the observer. Resource reads have private, immediately stale cache hints.
Older hosts can read resources or keep using `task_show` with section `summary`
and `task_step_list`.

## Missing folders

Moving, renaming or copying a project needs no tool call; the server finds the
project from its working directory. When a recorded folder is not where Hub
expects it, `doctor`, `status`, `workspace_show` and `workspace_list` still return saved
information and add a `path_missing` diagnostic with the folder's
`relative_path`, for example `../acme-feature`. Ask the user to move the folder
back, or to move the project so the folder is there again; no tool searches for
or moves a folder. For a directory the user attached and moved, call
`workspace_attach` with the same `name` and the new `path` to update the saved
path. A server started in a checkout whose project moved away
refuses with `project_missing`, names the link in `context.link` and says what
it found there. Remove a checkout with Git or Gate only when its project is gone
for good.
Filesystem warnings do not mean a remote MCP login needs reconnecting. See
[missing folders and ownership warnings](workspaces.md#missing-folders-and-ownership-warnings)
for details.

## Continue the conversation in a workspace

Use `status` to see the project and this MCP server process's place in it: its
hosting executions under `caller`, separately from the workspace its working
directory selects, and that workspace's task summary, processes and agents. It
reports `verified`, `hinted` or `unknown` hosting evidence and starts no manager
or application. It does not identify a remote client's process or conversation.
Tool `project` arguments do not change hosting ownership.

An agent started with `hub -w WORKSPACE -- AGENT` has a
manager-owned execution and native guard. `status` reports that hosting
execution when its containment is verified. Workspace stop includes the session
and its owned children, with confirmation required to stop the caller's own session.

`workspace_remove` from that owned session accepts closure and lets the agent
finish its response. It returns `closing: true`, `state: "awaiting_session_exit"`,
`graceful_exit_supported: false` and `retry_required: false`: after the session
exits, Hub performs the accepted removal without another tool call. There is no
verified automatic exit-after-response integration. With user-confirmed
`allow_self_stop: true`, Hub signals the session immediately; the final reply
may be lost. Inspect `workspace_show` by workspace ID for the retained `closure` outcome.

For a workspace transition, prepare and verify the destination first, then present
the concrete launch/resume command. A stop that includes this server's hosting
execution refuses by default; `allow_self_stop: true` deliberately permits it to
end this session. Never automatically retry a refusal with that option. If delivery
of the handoff to the user cannot be verified, leave the final stop to the user.
Failure to prepare the destination must leave the source session available.

Creating a checkout does not move the current agent conversation into it.
`hub -w PROJECT#WORKSPACE` opens a shell in that checkout.
Adding `-- AGENT` launches the named agent there.

Initialization supplies launch syntax for the MCP client's declared name.
Codex receives launch and identified-session resume syntax. Claude Code
(`claude-code`) receives fresh-session syntax because Hub receives no Claude
Code session ID:

```sh
hub -w 'acme#review' -- claude
```

The CLI's successful creation result also prints Claude and Codex launch commands.
Unrecognized MCP clients receive shell syntax without an assumed agent command.
Installed executables do not identify the client on this connection, and
client detection grants no permissions.
For example, from the project or one of its checkouts, open Codex in `acme#review`:

```sh
hub -w 'acme#review' -- codex
```

From any other terminal directory, select the project explicitly:

```sh
hub --project /path/to/acme -w 'acme#review' -- codex
```

Hub starts Codex in the selected workspace's checkout, with its workspace environment.
Codex's resume command selects an identified session with the checkout as its
working root:

```sh
hub -w 'acme#review' -- codex resume -C /path/to/acme-review SESSION_ID
```

Workspace addresses, checkout paths and session IDs in these examples are
placeholders. Arguments containing spaces or shell metacharacters require
shell quoting.
A terminal inside the project or one of its checkouts selects the project;
`--project ROOT` selects it explicitly from another directory.

Hub MCP does not receive the caller's session ID. Codex resume uses an
identified session ID from host-provided session metadata or a session
explicitly identified by the user; `--last` can select another conversation.
Interactive agent commands require a terminal with a PTY.
`process_exec` does not transfer the current conversation.
The unqualified shortcut `hub -- codex` selects the workspace containing the
caller's current directory; `-w WORKSPACE` selects another workspace.

## The workspace task and its agents

Use `task_show` (optionally with `section: summary`) to read the current revision before changing
[the task](task.md). The `task_*` tools share the CLI's revision and retry
semantics. In a `task_import` change list, `op: "update"` changes the task's own
fields and each other op takes the fields of its `task_*` tool. Agent reports
and terminal deliveries appear in the task's messages section with their
revisions. `agent_list` and `agent_show` report host-thread agent capabilities.
`agent_list` also returns the workspace's live agent terminals, whichever
connection or CLI started them, as entries with `source: "terminal"`, `kind`,
`execution`, execution `state`, `turn_observable` and `attach_command`.
Pass the execution ID as `agent` to `agent_show` to inspect the terminal; the
ID finds its workspace in the project. An ended terminal has `ended: true`, its
final `state`, the `reason` it ended and a lookup for its task messages.
`terminal_closed: true` marks a terminal that closed while its execution is
unfinished, with the `stop_tool` to use if it stays that way. For Claude Code or Antigravity started by `agent_start` or `agent_run`,
both tools report the launch selection while the session's owner can report it.
`permission_mode` is `auto`, `default` or `host_default`; `permission_mode_reason` is
present for `host_default`. For `shield_hooks_suppressed`,
`permission_mode_detail` names the Claude Code settings layer, file and
setting that skip Shield's hook. Other agent kinds omit these fields. A terminal started through a
project manager from an earlier Hub release isn't listed; see
[See the agents in a workspace](agents.md#see-the-agents-in-a-workspace). Read a terminal's output with
`agent_terminal_read` from the connection that started it: `rendered: true`
returns the current screen as plain text, `tail` the last lines, and neither
returns raw output in pages. If a different connection
asks for a known live terminal, the refusal includes its `attach_command`;
[`hub agent read`](agents.md#read-an-agents-terminal) reads it from any process.
Interactive Claude Code and Codex terminals report live turn state (`OSC 7501`
for Codex); older Codex releases and other interactive CLI kinds fall back to
`not_observable` with an attach command while `agent_wait` still carries
reports, task changes and exit. Stop a terminal with `process_stop`
using the execution ID, from any connection. `agent_stop` stops a terminal
only on the connection that started it. On others, it returns the
`process_stop` action in `error.context.stop_tool`.
The [agent tools](agents.md)
retain exact host identities, and `operation_show` and `operation_cancel`
(with `reason`) inspect and acknowledge unknown outcomes. Native tool
visibility does not provide Hub a host connection.

## Bundled documentation

The documentation tools expose Hub's usage guides, configuration examples and troubleshooting;
`hub docs list`, `hub docs search QUERY` and `hub docs read PAGE` read the same
pages from a terminal, with `--cursor` and `--limit`. Search also accepts
`--path`, and read accepts `--offset`.
They work offline from any folder without `hub.yml`, a workspace, checkout, daemon or runtime resources. They never ask for
Hub confirmation. The pages describe the installed binary's version; local
documentation files cannot replace them.
The compressed bundle is decoded inside Hub; no external decompressor is needed.

| Tool | Arguments | Data returned |
| --- | --- | --- |
| `docs_list` | Optional opaque `cursor`, `limit` 1–100 (default 50) | `documents` with `path`, `title`, `total_lines`; `total`, `next_cursor` |
| `docs_search` | Required `query`, optional exact `path`, same `cursor` and `limit` as listing | `matches` with `path`, one-based `line`, `text`; `next_cursor` |
| `docs_read` | Required exact `path`, optional zero-based `offset` or opaque `cursor`, `limit` 1–400 (default 100) | `path`, `title`, `start_line`, `end_line`, `content`, `total_lines`, `next_cursor` |

Every result includes the binary's version in `data.version`, inside Hub's
normal version 2 envelope. The complete envelope appears in `structuredContent`
and the first text block. Markdown, indentation, examples and blank lines are
preserved. Reads return the exact stored text, including each line's `\n` or
`\r\n` terminator and any final newline. Concatenating successive reads
reproduces the page byte for byte. Each result stops early at 256 KiB of serialized rows or line strings; follow `next_cursor` until null,
even when fewer rows or lines than `limit` are returned. The existing MCP
response-size limit also applies to docs.

Paths are sorted and relative to Hub's `docs/`, for example `mcp.md`,
and `workspaces.md`. Use paths exactly as listed;
unknown paths return `not_found` with a route to `docs_list`.
Search matches every whitespace-separated term on the same line, in any order
and ignoring case. A query with leading or trailing whitespace matches the
entire string literally. Queries must be 1–1024 bytes, contain text, and have
no line breaks.
Invalid queries and unknown arguments return `invalid_arguments`. Matches are ordered
by catalog path then line. Pass the returned `next_cursor` as `cursor` with the same filters until it is
null. Cursors bind the tool, filters and bundle digest; `invalid_cursor` means
restart without a cursor. Search omits `total` and stops at the page boundary;
a conservative search cursor can lead to an empty final page.

```json
{"name":"docs_list","arguments":{"limit":10}}
{"name":"docs_search","arguments":{"query":"restart process service","path":"processes.md","limit":5}}
{"name":"docs_read","arguments":{"path":"processes.md","offset":170,"limit":40}}
```

A first item larger than the byte budget is returned alone within transport
bounds. Reads default to line 1. To start at a search result, use its `path`
and set `offset` to its `line` minus one. Use `cursor` alone to continue an
offset read. The response reports the one-based inclusive `start_line` and
`end_line`. `end_line` is null for an empty read.

## Optional workspace workflows

Hub bundles three optional workflows:

- `project-setup`, at `skill://hub/project-setup/SKILL.md`, for analyzing a
  project's workspace prerequisites and configuring dependency copies, setup
  commands, isolated services, Docker Compose and browser gateways. Its detailed
  inventory stays private; the user receives concise findings and verification.
- `workspace-cleanup`, at `skill://hub/workspace-cleanup/SKILL.md`, for assessing
  completed workspaces and merged/stale branches before selecting cleanup resources.
- `workspace-progress`, at `skill://hub/workspace-progress/SKILL.md`, for resuming,
  checkpointing and finishing ongoing work from saved intent and evidence.

Ordinary workspace use requires no skill. Modern MCP hosts discover them through
`skills/list` and `skills/get`, then read their files through `resources/read`.
Discovery and these reads work before initialization, offline, without a project or runtime.
The bytes and manifest are bundled with the installed binary; project files
cannot replace them. Unknown files are refused.

Hosts using either supported legacy revision can list and read the same files
as an ordinary resource. They receive no Skills capability and cannot call
`skills/*`. Skill discovery does not activate the workflow, approve an action
or establish completion or cleanup. Hub does not install skills into local agent folders.

### Modern host integration

Hub accepts modern requests with per-request MCP version and client capability
metadata, including `server/discover` before a legacy handshake. Client identity
selects agent-specific tool guidance; it grants no authority. Discovery gives
generic terminal handoff instructions and the same startup task snapshot as
legacy initialization. Modern results retain Hub's structured
envelope inside a complete MCP result. Catalogs and static files use the shared
library's conservative private cache defaults; runtime tool results receive no
catalog cache policy.

A modern confirmation returns `resultType: "input_required"` with one
`inputRequests.confirmation` form and opaque `requestState`. The host must show
the form to the user, then retry the same tool and arguments with a new RPC ID,
the same client identity, the returned state and, for example,
`inputResponses: {"confirmation":{"action":"accept"}}`. Only the user's
answer approves the operation. A retry must declare form support again.

The question stays answerable while the connection is live. A valid answer
consumes it once. A retry with a missing answer, mismatched call or missing form
support leaves the question pending. A removal or reset whose inventory changed
needs a fresh review. When removing several workspaces, Hub skips any that
changed or were blocked at review and continues with the others. It checks
each workspace's list of running executions before stopping anything. Up to
32 confirmations can be pending, subject to the retained-byte limit.
If Hub returns `confirmation_capacity`, answer or cancel a pending form
before requesting a new preview. If the setup plan itself exceeds the limit,
Hub returns the terminal command for a fresh review.

Closing the connection revokes all its forms. After an interim reply, its RPC
ID has finished. To cancel the question, retry the original call with its
state and `inputResponses: {"confirmation":{"action":"cancel"}}` (use
`selection` for a selection form). Cancelling an outstanding retry interrupts
that request. After a lost reply, inspect the operation's state before retrying.
Legacy hosts use server-originated forms while the original request stays open.

## Services the agent starts

- `process_run` starts targets the way `hub process run` does in a terminal: the agent's
  connection owns them. It returns when the targets finish, or when every
  target is a ready service and `process_exec` can use them, waiting at most `wait_ms` (two minutes by
  default). If they are not ready by then, the result has `"ready": false`
  and the services keep starting; check them with `workspace_show`. `set_env` takes
  `NAME=VALUE` overrides of the project configuration's top-level `env`, like `hub process run --set-env`.
- Services the agent started stop when the agent stops them with `process_stop`, or
  when the agent's session ends and the connection closes. A service that you
  also run with `hub process run` in a terminal keeps running until both have
  stopped it.
- `process_run` with `detach` hands the services to Hub's manager, like
  `hub process run --detach`. Omit `wait_ms` to return at admission, or set it
  to wait for readiness or completion while the manager keeps ownership. An
  admitted run keeps starting if the wait expires or the agent disconnects.
  If the wait loses observation, `wait_error` accompanies the admitted handle.
- `process_exec` runs one program in the workspace's environment and returns its exit
  status with the end of its stdout and stderr (`output_bytes`, 16 KiB by
  default). It waits until the program exits or the call is cancelled; pass
  `timeout_ms` to set a deadline and `cwd` to run in a folder of the checkout.
  When the program exits, Hub stops the descendants it tracks; see
  [commands that start background processes](commands.md#commands-that-start-background-processes).
- `process_stop` needs exactly one of `workspace` and `execution`; without either it
  returns `invocation`. With `workspace` it stops every execution of that workspace,
  including ones started in a terminal. Only workspace-wide stop accepts
  `request_id`. If a stop returns a pending `operation_id`, pass it to
  `operation_show` with `wait_ms` to wait for cleanup or a terminal blocker.
- An exact `process_stop` reply can have `ok: true` with
  `data.stop_outcome: "recovery_required"`. The execution still has blocked
  cleanup. If `process_run` points to a blocking generation, follow the
  error's `context.next` call to `operation_show`. Look in the reply's
  `data.recovery` for the last verification result and in
  `data.cleanup_in_progress` for current activity. See [cleanup diagnostics](processes.md#when-cleanup-is-blocked).
- Use `process_forget` with `{"execution":"EXECUTION_ID"}` after the host user
  handles the leftovers. Hub asks the user to confirm the preview. If the
  refusal identifies an active cleanup worker, inspect it with `operation_show`
  using `error.context.operation_id` as the `id`. See
  [Release a blocked execution](processes.md#release-a-blocked-execution).
- For a Compose replacement, use `process_stop` with `execution` and
  `check_replacement: true`. Hub resolves the incoming model and checks volume
  ownership before it stops the execution. `doctor` with `execution` shows
  the same assessment without stopping anything. If the incoming selection is
  missing an original root or a previous Compose target, `compose_selection`
  reports the missing name and includes the ordinary-stop action in `next`.
  To proceed without preflight, call that action and wait for the execution to
  stop. Then call `process_run` with the intended targets.
- `process_url` returns the workspace's verified direct endpoints and live
  gateway URLs; `process_gateway_enable`, `process_gateway_disable` and
  `process_gateway_status` control the project's [gateway](routing.md).

Service runs, commands and ordinary shells share eight execution slots across
the project. Agent terminals use the project's runtime instance capacity.

## Actions that ask you

Every command with a dry-run mode publishes a read-only `TOOL_preview`
variant, such as `workspace_remove_preview`, `setup_preview`,
`task_import_preview` and `plugin_workflow_run_preview`. Use these for inspection:
they accept the same selectors, force dry-run execution and reject `dry_run`,
`select` and `deferred`. They write nothing, execute no workflow and ask for no
approval. The applying tools retain their confirmations. Fresh setup approves
previews; existing saved host permissions remain authoritative. MCP tools reject
`dry_run`; use the preview identity. CLI `--dry-run` remains available.

Some commands ask a person before they act. Over MCP, Hub presents the
confirmation review in your agent's form and waits for your answer.

| Tool | You are asked |
| --- | --- |
| `setup` with changes | To approve the proposed agent configuration changes |
| `workspace_remove` that deletes anything, `workspace_data_reset` | To approve the summarized deletions and any running work stopped first. The form links to the exact JSON inventory |
| `workspace_remove` keeping everything, or `process_stop`, with `allow_self_stop` | To acknowledge that the action may end the agent session hosting this tool |

If you decline, nothing changes and the result says `cancelled_by_user`. If
the files listed for deletion change before you answer, Hub refuses, as the
CLI does.

If your agent cannot show confirmation forms, or is a host build whose advertised
form elicitation cannot complete a confirmation (such as Antigravity CLI), Hub
returns `confirmation_unavailable` immediately instead of waiting for a form
that cannot settle. The terminal-command fallback covers `setup`, `workspace_remove`,
`workspace_data_reset`, `process_stop` with `allow_self_stop`,
`plugin_workflow_run`, and `plugin_workflow_resume` when those calls require
confirmation, including multi-workspace `workspace_remove` options.

A legacy MCP host can show up to 16 KiB of confirmation text. Hub summarizes
setup by integration so the form stays short as the catalog grows. If a form
exceeds the active limit, Hub returns the same terminal review command.

### Choose which tools ask

`approvals` in `.hub/config.yml` changes which tools ask. Set a tool to `ask`
to approve each call first, or to `allow` to turn off a review it asks for
itself:

```yaml
schema_version: 1
approvals:
  workspace_remove: allow
  process_run: ask
```

- `allow` on `workspace_remove`, `workspace_data_reset`, `process_forget`,
  `plugin_workflow_run`, `plugin_workflow_resume` or `mcp_catalog_probe` runs
  exactly what Hub reviewed, without asking. A call that may end the agent's
  own session, with `allow_self_stop`, still asks.
- `ask` on any other tool shows the tool and its arguments before the call
  runs. If you decline, or the agent can't show forms, the call returns an
  error and nothing runs.
- `setup` always asks; `allow` on it is refused.

Use `hub setup --dry-run` or `hub mcp serve --check` to catch an unknown tool
or an attempt to skip a required approval before connecting. Setup and server
startup reject the same settings and identify the file and tool. Reconnect
the Hub MCP server after changing `approvals` to load the new settings. If `.hub/config.yml` can't be read, Hub keeps
its built-in approvals.

## Troubleshooting

| Result | Meaning |
| --- | --- |
| `invalid_arguments` | A required argument is missing, or an argument has the wrong type, an out-of-range value or an unknown name; nothing ran. |
| `invocation` | The arguments combine options the CLI refuses together, or one needs another, as the message names; nothing ran. |
| `workspace_selection` | No registered checkout contains the server's folder, so pass `workspace`; or the name matches several workspaces, so pass one of the IDs in the message. |
| `workspace_not_found` | No workspace in the project has that ID, name or address. Call `workspace_list` to find it. In a project with no workspaces yet, call `workspace_create` or `workspace_attach` first. |
| `workspace_removed` | The name or ID belongs to a removed workspace. The message gives its ID, which `workspace_show` and `workspace_remove` still accept. |
| `workspace_link` | The folder given as `project` links to a workspace registered at another path. Pass `workspace`. |
| `working_directory_unavailable` | The server's folder was deleted or replaced. Pass `project` and `workspace`, or restart the agent session from an existing folder. |
| `selection_changed` | Ask for a fresh setup selection, or call `workspace_list` and pass a current workspace ID. |
| `selection_capacity` | Answer or cancel a pending selection, or pass the choice explicitly. |
| `request_in_progress` | The original call still owns this execution request. Wait for admission to settle before retrying with the same request ID. |
| `cancelled` | The agent cancelled `process_run` or `process_exec`, or it ran past its time; its execution was stopped. |
| `confirmation_unavailable` | The host could not confirm the action. Use the returned terminal command to review it, or use a session with confirmation prompts. |
| `human_input_busy` (RPC error data) | Answer or cancel the open prompt on the legacy connection, then retry. |
| `confirmation_review_too_large` | The setup summary exceeds the session's form limit. Use the returned terminal command to review the same selection. For the full plan, call `setup_preview` with `details: true`. |
| `confirmation_capacity` | Answer or cancel a pending confirmation, then request a new review. If Hub returns a terminal command, use it for that review. |
| `candidate_stale` or `inventory_changed` | Start a fresh call with the same scope and options so Hub can show the current review. |
| `identity_unverifiable` | Hub could not read a file birth time for workspace state, so it cannot tell an entry from one recreated after review. When the review reports it, nothing was deleted: keep workspace state on a file system that reports birth times, or remove the workspace with `keep: ["data"]`. When a confirmed reset or removal reports it for an entry, that entry was kept while the operation's other confirmed targets were still processed; review the operation again. |

Diagnostics from Hub and the commands it runs go to the server's standard
error, which most agents keep in their MCP logs.
