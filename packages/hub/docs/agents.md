# Agents in workspaces

An agent is a coding agent working in one of your Hub workspaces: Claude Code,
Codex or another CLI agent. `hub agent` starts agents in a workspace's checkout,
lists them, sends them explicit prompts and stops them. A workspace can have
several agents, of the same or different kinds.

Hub owns the workspace, its checkout and its [task](task.md). The agent's
host owns its threads, model turns, permissions and user interface. Creating a
workspace never starts an agent, and starting an agent never changes the
workspace's task.

- [Start an agent](#start-an-agent) or use the terminal handoff.
- [Inspect](#see-the-agents-in-a-workspace), [message](#message-an-agent),
  or [stop](#stop-an-agent) an agent already working there.
- Let an agent [report back](#hear-from-an-agent) to the session that started it.
- [Connect an agent to Hub's tools](agent-configuration.md) if you need MCP setup.

## What Hub can do today

Each kind of agent is served by an adapter, which advertises what it can do as
capabilities, each `available`, `unavailable`, `unsupported` or `unverified`
with a reason. Hub acts only through `available` capabilities; it never
presents an `unverified` one as available.

| Kind | Available | Unverified | Everything else |
| --- | --- | --- | --- |
| `codex` | `terminal_launch`, `terminal_resume`; `inspect` and `reconcile` with a connected control socket | `start`, `turn_start`, `turn_message`, `archive` | `inspect` and `reconcile` are `unavailable` without a socket |
| `claude` | `terminal_launch`, `terminal_message` | | `unsupported`: Hub receives no Claude Code thread identity |
| Another agent ID, such as `gemini` | `terminal_launch`: a Hub shell in the checkout | | `unsupported` |

`terminal_message` means an MCP session can send a new prompt to a Claude Code
terminal it started; see [Message a Claude Code terminal](#message-a-claude-code-terminal).

On macOS, `hub agent start` can open a Hub-owned terminal for local Claude Code
or Codex. The MCP tool also supports other identified local agents. Local
starts on other platforms return a manual launch command.

## Start an agent

### From an MCP client

Send `agent_start` with the kind, workspace, and an optional first prompt.
Supply `host` to use the managed adapter. It creates an agent record when that
adapter can start the agent.
On macOS, omit `host` to start an identified local CLI. Hub returns
`outcome: "terminal_started"`, an `execution` ID and an `attach_command`.
Poll `agent_terminal_read` with that ID and reuse its opaque `next_cursor`.
`limit` counts source bytes and accepts 4 through 8192, with a default of
8192. A live terminal retains a cursor at the current end. A closed terminal
returns null after its final page. This is raw PTY output, which may contain
ANSI control sequences or only redraws such as spinner frames. Use the
returned `attach_command` to inspect the full screen or to answer a prompt.
Look for an `agent_report` or a task update to find the agent's result.
End the execution with `process_stop` or close the originating MCP
connection.

Agent terminals inherit Hub's reviewed workspace inputs. When a CLI needs
additional environment variables, declare them under the top-level `env` of
the project configuration (`hub.yml`, or `hub.local.yml` in that checkout).
Agent terminals, shells and commands in every workspace receive them; the
environment of the client that starts the agent does not.

| First prompt | Local CLI kinds |
| --- | --- |
| Passed at launch | `agy`, `claude`, `cline-cli`, `codex`, `droid`, `gemini`, `kiro`, `qwen` |
| Returned as `pending_prompt` if supplied | `amp`, `augment-cli`, `kimi`, `opencode` |

Hub also returns `pending_prompt` when the prompt and its launcher flag exceed
the 32 KiB limit for one argument. Attach and enter the prompt in the agent.
A requested model must have a supported interactive flag. If Hub rejects the
model option, omit it and select the model in the terminal.

Hub trusts a workspace checkout it created for each Codex launch it makes
there, through Codex's `-c projects=...` option, so Codex does not ask about
the folder. It does so when you already trust the project in Codex, or when
the checkout's `.codex/config.toml` holds only the MCP servers Hub set up there
from the project's current setup. Hub reads `config.toml` in `CODEX_HOME` (or
`~/.codex`) and never changes it. If you marked the project untrusted, or
already decided about the workspace folder in Codex, Codex asks as usual.

Claude Code starts in a workspace Hub created as an interactive session with
your profile and the workspace's own project configuration: its `CLAUDE.md`,
skills, settings and hooks. The agent starts work at once, with no folder
trust dialog: before the first launch, Hub records the trust Claude Code's
own dialog would save in your profile's `.claude.json`. For a Gate workspace
that is the workspace folder. For a Git worktree it is the main repository,
which covers its other worktrees too. Hub adds nothing when the folder already
has its own record. A trusted parent folder isn't enough: Claude Code skips
the dialog there, but ignores the workspace's project settings, such as
`permissions.allow`. Hub approves the MCP servers you reviewed with
`hub setup` and still approve for that session, so Claude doesn't ask about
them again.

Hub lists the workspaces it created for each project in your per-user folder,
`~/.hub/projects/`, where no repository can add one. Hub brings the list up to
date on its next ordinary run, such as starting the project's manager, setup
or creating a workspace. Shield reads the same list to recognize the servers
Hub set up in a workspace.

For managed Git and Gate checkouts where Hub publishes Codex hooks, the macOS
launcher checks the hook inventory before starting a terminal. A hook
reviewed and enabled in the main checkout can run in the new checkout when
Hub's project setup approved the same configuration and Codex reports the
same hook hash. Differences in who approved Claude Code server connections
have no effect on Codex hook approval. The approval lasts for the launch.

Hub checks the hooks with the terminal's workspace environment and write guard.
If the recipe selects a different Codex profile, Hub uses that profile's own
review decisions. An `agent_hook_review_required` refusal includes a command
under `next` that opens Codex through Hub with the workspace environment. After
reviewing the hooks, retry `agent_start`. If the installed Codex cannot
provide an inventory, use the attended terminal or check the installation.

An `agent_claude_profile_unavailable` refusal means your Claude Code profile
or settings stop the launch. It provides an attended Claude Code launch in
`next.command` with the workspace environment. An
`agent_claude_setup_review_required` refusal means the workspace no longer
matches the setup you reviewed. Run the `setup` in `next`, then retry.

If the agent needs login, workspace trust or approval, run the returned
`hub agent attach EXECUTION` command in an interactive terminal. While you
are attached, new output goes to your terminal. Press Ctrl+] to detach and leave
the agent running with MCP capture paused. Once the private interaction finishes,
run `hub agent attach EXECUTION --resume-capture` in an interactive terminal to
share new output. Output received while capture was paused stays private. The
agent's own permissions and prompts apply throughout.

### Run a turn with input relayed to this client

On macOS, use the `agent_run_relay` MCP tool when you want to answer a child
agent's prompts in the MCP client that starts it. Ask your agent to call the
tool with `kind` (`codex` or `claude`), `prompt`, and the target `workspace`.
For example, send the tool these arguments:

```json
{
  "kind": "claude",
  "workspace": "acme#report-preview",
  "prompt": "Use the configured report server to prepare a preview."
}
```

Hub starts one foreground turn using the workspace's normal configuration.
The finished call returns the execution ID, workspace ID, outcome and up to
64 KiB of assistant text. For a Codex follow-up, call `agent_run_relay` again on the
same MCP connection with the same `kind` and `workspace`, a new `prompt`, and
the `resume` token from the completed turn. Each turn ends its foreground
execution. Hub reopens the same native conversation for the follow-up and
returns an updated token on success. Tokens are single-use and expire when
the connection closes or newer tokens fill its bounded history. Starting a
follow-up spends the token. The call fails if Codex cannot reopen that thread.

Use `agent_start` when you want an interactive terminal that stays open across
turns, including for a Claude Code conversation that needs follow-ups.
`agent_message` targets those terminals or managed agents. Codex relayed turns
and their follow-ups run through `agent_run_relay`.

The client must support MCP elicitation and display each request to you. The
relay handles empty confirmations, structured forms (including text, single
and multiple selections) and HTTPS URL prompts from configured MCP servers.
For URL prompts, review the destination and complete the external step in
your browser. Acceptance records your consent and carries no form data. The
requesting server checks completion separately.

The relay also handles Codex command and network approvals and ordinary Claude
Code tool permission prompts. Each acceptance applies to the displayed request
once. Codex file-change approvals and permission grants, and Claude Code's
`AskUserQuestion`, require an attended terminal. An unsupported native request
ends the relayed turn. The same limit applies if a question or set of pending
questions exceeds 64 KiB, including the input shown in a tool approval. A
parent client might support only some MCP revisions, modes or form schemas.
Hub reports those capability failures without supplying a decision.

Keep the initiating MCP connection open while a prompt is pending. In legacy
MCP, Hub presents one question at a time in the original call. In modern MCP,
the client handles the interim response and repeats the same call with its
`requestState` and your `inputResponses`. Closing the connection stops its
relay runs. Hub offers no tool arguments for entering approvals or form answers.

### From the command line

Name the kind. `-w` selects the workspace; without it, Hub uses the workspace
whose checkout contains the current directory.

```sh
hub agent start claude --prompt 'Fix the failing API tests' --json
hub agent start codex --prompt-file ./review-prompt.md --json
```

With no `--host` on macOS, these commands return `outcome: "terminal_started"`,
an `execution` ID, and an `attach_command` you can run from another terminal.
They work with redirected input and output, and the terminal stays running
after the start command exits. Hub uses your Claude Code profile and applies
the same workspace startup checks as MCP `agent_start`. A Claude prompt is the
interactive session's first turn; attach to follow it or to keep working with
the agent.

`terminal_started` confirms Hub opened the terminal. First prompt processing
is still unconfirmed. Run the attach command to handle native login, trust or
approval prompts, or to enter `pending_prompt` when it exceeds the 32 KiB
argument limit. Hub passes prompts within that limit as literal arguments and
keeps them out of the attach command.

Press Ctrl+] to leave an attachment while the agent keeps running. You can
reattach to see recent output that arrived while you were away. To end
the execution, exit the agent or run `hub process stop --execution EXECUTION`
for its project. The attachment goes away when the execution ends. MCP tools
for reading and messaging live terminals apply to terminals started by that
MCP connection.

When Hub needs a manual launch, it returns `outcome: "requires_terminal"`.
Run its `terminal_command` and then paste the prompt into the agent. The JSON
result carries the prompt separately and includes a compact summary of the
workspace task under `context`. Supplying `--host` uses the managed adapter,
which can also return a manual launch command.

- `--prompt TEXT` or `--prompt-file FILE` (UTF-8) supplies the first prompt.
  Without one, an agent that Hub can start begins with no turn.
- `--model MODEL` is passed to the host, which otherwise uses its default. A
  kind that cannot apply a model, such as the generic shell, refuses with
  `agent_capability`.
- `--host HOST` names a running host for adapters that connect to one, such as
  Codex's `unix:///absolute/path/control.sock`. Hub never guesses a socket.
- `--request-id ID` (32 lowercase hexadecimal digits) identifies a retry.
  Local starts with the same ID and inputs return the same live terminal when
  available. If a retry returns `terminal_busy`, retry after startup or
  attachment finishes. Use a new ID once the terminal has ended.

Starting refuses while the workspace is preparing, closing or removed.
The managed host adapter also refuses to start work when the task is complete
or cancelled.

### When the checkout isn't set up yet

Codex and Claude Code get Hub's tools and the project's hooks from the agent
configuration that [`hub setup`](agent-configuration.md) publishes into the
checkout. In a project with agent configuration, Hub starts them only in a
checkout where that configuration is published for the kind you asked for.
Otherwise nothing starts, and the CLI and `agent_start` refuse with
`workspace_not_ready`. The CLI prints the setup command to run; the `error`
in a `--json` or MCP result carries it as `next`:

```json
{"code": "workspace_not_ready", "context": {
  "kind": "claude",
  "reason": "project_review_required",
  "next": {"tool": "setup", "arguments": {"project": "/work/acme-api"},
           "command": "hub --project /work/acme-api setup"},
  "project_review": {"tool": "setup", "arguments": {"project": "/work/acme"},
                     "command": "hub --project /work/acme setup"}}}
```

Run `next` to set up this checkout, then retry the same start. `reason`
says what is missing:

| `reason` | Meaning |
| --- | --- |
| `project_review_required` | The project's setup hasn't approved configuration for new workspaces, the configuration changed since that review, or the project paused an approved tool grant. `project_review` runs that review at the project root, so later workspaces are set up when they're created |
| `checkout_review_required` | Hub hasn't set up this checkout: its configuration differs from what the project approved, it has its own setup choices, publishing would change native agent files Hub doesn't own, or it was created before the project's approval. A workspace created after the approval whose native files already hold exactly the approved values is set up at creation without review. In an older checkout, setup lists such entries as `exact_match_unowned` and `hub setup --adopt` takes ownership of them. `hub setup --dry-run` in the checkout shows what setup would do |
| `publication_failed` | Setup in this checkout didn't finish, or a file it wrote is missing |

Other agent kinds, such as `gemini`, start as before without this check. So
does a kind the setup selection leaves out, and any agent in a project or
checkout without agent configuration.

### Start an agent in a Shield mode

When Hub starts a supported agent in a checkout with Shield enforcement
enabled, it defaults to `deny-asks`. Use `--shield-mode` (MCP `shield_mode`)
to choose how the session handles Shield's policy Asks. For a mode that needs
a launch token, Hub requests it from Shield in the selected checkout and
passes it in the agent's environment.

```sh
hub agent start claude -w feature-a
```

- `deny-asks` refuses the agent's Asks with Shield's guidance so it can
  continue unattended. It needs no confirmation.
- `allow-asks` and `allow-all` let Asks, or Asks and Denies, run without a
  prompt. Shield asks you to confirm them in your terminal before it issues the
  token, as it does for `shield enable` and `shield disable`, so they work from
  `hub agent start`. Run it from your own terminal with stdin and stderr
  connected to it. Declining leaves the agent unstarted.
  `agent_start` over MCP never starts these: it returns
  `shield_confirmation_required` with the `hub agent start` command to run
  yourself.
- `default` uses the host's normal Shield behavior.

Omission uses the usual launch behavior when Shield is absent or disabled,
the agent kind is unsupported by Shield's launch-token interface, or you
select a running host with `--host`. If Shield reports active enforcement but
cannot issue the launch token, Hub reports the failure and starts no agent.
When Hub finds a Shield project and cannot run Shield or determine its status,
it reports `shield_unavailable` or `shield_status_failed`. Check Shield in the
checkout, or explicitly select `default` to use the host's normal behavior.
When enforcement is disabled, an explicit preset that needs a token is
refused with `shield_enforcement_disabled` and Shield's reason. Run
`shield enable` in the checkout or select `default`.

On macOS, Hub starts supported agents directly and passes the token through
its private launch channel. A `deny-asks` default or an explicit preset can
also supply a token through a terminal command that Hub returns. Run a command
with a one-time launch reference within 15 minutes. Keep the same `HOME` for
issuing and using the token, including in the workspace command environment.
If a running manager reports `shield_manager_upgrade_required`, wait for its
work to finish, run `hub manager stop`, and retry with the current Hub.
A preset that needs a token requires an agent Hub starts and cannot be combined
with `--host`. Shield's session modes guide covers what each mode allows and
how to change it in a running session.

## See the agents in a workspace

```sh
hub agent list -w 'acme#api'
hub agent show AGENT -w 'acme#api'
```

Each agent shows its ID, kind, Hub state (`starting`, `active` or `stopped`),
host status, operation sequence, capabilities and the terminal command that
continues it: for a verified Codex agent, `codex resume` with its exact thread.
Host statuses are `idle`, `working`, `waiting_user`, `waiting_approval`,
`interrupted`, `failed`, `archived`, `missing` and `unknown`.

`--refresh` asks the agents' hosts for their current status and saves what they
report, with its time, for later reads; `list` asks at most two hosts. Without
it, the status is the last observation, which is not proof the agent is still
running. Reads never return transcripts.

Stopped agents, and the agents of removed workspaces, stay listed.

`hub agent list` also shows the workspace's live agent terminals, after the
agents above, whoever started them: an MCP client's `agent_start` or a
`hub agent start` in another shell. Each terminal shows its kind, execution
ID, state and the `hub agent attach` command that opens it. In `--json`
output, terminal entries have `"source": "terminal"` and the agents above
`"source": "host_thread"`. Pass the execution ID to `hub agent show` or
`agent_show` in the same workspace to see that terminal on its own.
`state` is the execution phase, such as `running` or `stopping`.
`turn_observable` says whether Hub can attempt to classify the agent's
screen. It is false for interactive Codex, and `observation_hint` gives the
available ways to check progress. Use `agent_wait` or `hub agent watch`
for milestones. A terminal leaves the list when it ends. The list
shows the state Hub last saved: if the project manager stopped unexpectedly,
for example in a crash or restart, a terminal keeps its last state until a
Hub command starts the manager again and it recovers the terminal. Terminals
started before this Hub release, or through a project manager started by one,
aren't listed; they appear for terminals started after that manager is
replaced.

## Message an agent

```sh
hub agent message AGENT -w 'acme#api' --prompt 'Also update the changelog' --if-operation-sequence 2
```

Hub first checks the agent's thread and checkout with its host. An idle agent
starts a turn with the prompt (`outcome: "started"`); an agent in an active
turn receives it in that turn (`"steered"`) or queued for later (`"queued"`),
as the host decides. Hub never restarts a failed or interrupted agent to deliver
a message.

- `--if-operation-sequence N` refuses with `agent_conflict` unless the agent's
  sequence, from `agent show` or `agent list`, is still `N`. Each request
  raises the sequence, so a stale request cannot become new work.
- Prompts are at most 128 KiB, never truncated or split.
- A stopped agent refuses with `agent_stopped`; an agent with a request in
  progress refuses with `agent_busy` and that request's operation ID.

### Message a Claude Code terminal

On macOS, the MCP session that started an interactive Claude Code terminal can send it a
follow-up prompt with `agent_message`, passing the terminal's `execution` ID as
`agent`:

```json
{"name": "agent_message", "arguments": {"agent": "EXECUTION", "prompt": "Also update the changelog"}}
```

Hub types the prompt into the terminal as one pasted message and presses
Enter, and returns `outcome: "delivered"`. Delivered means the text reached the
terminal; read `agent_terminal_read` to see the agent pick it up.

Hub sends only when Claude Code is waiting for a new prompt. Otherwise it sends
nothing and refuses with `agent_busy`, whose `state` says why:

| `state` | What to do |
| --- | --- |
| `waiting_prompt` | Claude Code is asking a permission or confirmation question. The user answers it through `hub agent attach`; a message can never answer it. |
| `working` | A turn is running. Retry after it finishes. |
| `output_active` | Another message is being delivered or the screen changed in the last second. Retry shortly. |
| `operator_attached` | Someone is attached with `hub agent attach`. Retry after they detach. |
| `capture_paused` | Run `hub agent attach EXECUTION --resume-capture` first. |
| `unknown` | Hub does not recognize the screen as waiting for input. |

Hub recognizes Claude Code's screens from the terminal output, by its
"? for shortcuts" hint and its prompt text. If a Claude Code update changes
that text, messages refuse with `unknown` instead of guessing; type into the
terminal with `hub agent attach` meanwhile. Prompts are at most 32 KiB and
can't contain control characters other than newlines and tabs. Only the session
that started the terminal can message it, and other agent kinds refuse with
`agent_capability`. Use the returned `attach_command` to type a prompt into
an interactive Codex terminal.

## Hear from an agent

An agent working in a workspace reports back with `agent_report` (or
`hub agent report` from its checkout): a kind, `progress`, `question`,
`blocked` or `done`, and up to 4096 UTF-8 bytes of text.

```sh
hub agent report question 'Should the migration keep the old column?'
```

Hub records the report in the task's messages section. When the reporting
process runs inside the terminal Hub started, the report carries that
terminal's `execution_id` with `identity: "verified"`. Other reports carry
`identity: "unknown"`. Read reports newest first with
`hub task show --section messages` or `task_show` with `section: messages`.
The task summary shows the latest three. For a Claude Code terminal delivery,
Hub checks the terminal's live owner before recording the prompt's byte count
and the terminal's execution ID. The task keeps the newest 32 reports and
deliveries, each with its task revision.

The MCP session that started the agent's terminal is notified within about a
second when the agent reports or its task changes: Hub sends
`notifications/resources/updated` for `hub://agents/reports` to sessions that
subscribed to it. Reading that resource returns the latest reports of each
agent the session started. Whether your MCP client shows the notification to
its model depends on the client; clients without subscriptions can read the
resource or `task_show` instead.

Reports and messages are information. A report never approves anything, and a
message never answers a prompt: permission and confirmation prompts stay with
the user in the agent's own terminal.

## Follow an agent

On macOS, Hub keeps a feed of milestones for each agent terminal it starts:
the few events you act on while the agent works. `hub agent watch` prints them
as they happen, `hub agent wait` stops at the first one you care about, and the
MCP tool `agent_wait` does the same for clients that can't run a background
command. Following only observes: it never answers a prompt, writes to the
terminal or changes the task, and it works from any process of the same user.

| Milestone | When |
| --- | --- |
| `agent.needs_input` | The agent is waiting for a person: `kind` is `approval`, `question` or `unknown`, with an `excerpt` of the prompt |
| `agent.input_resolved` | That prompt went away |
| `agent.turn_settled` | A turn ended: `outcome` is `completed`, `failed`, `interrupted` or `unknown` |
| `agent.report` | The agent sent `agent_report` (`kind`, `text`) |
| `task.step_changed`, `task.check_changed`, `task.note_added` | The workspace task changed |
| `agent.unknown` | Hub can't tell what the agent is doing (`reason`), for example while someone is attached |
| `agent.exited` | The terminal ended (`exit_status`) |

Each milestone is one JSON object with `type`, a stable `id`, `occurred_at`
(Unix seconds), `workspace_id`, `execution`, `agent_kind`, `source` and a
`cursor`. `source` says where Hub learned it, most trusted first: `report`,
`task` and `terminal` (Hub reading a Claude Code screen). Hub cannot infer
turn state from an interactive Codex screen. Its feed still carries reports,
task changes and exit, plus an initial `agent.unknown` with reason
`not_observable`. Use `done` to wait for the agent's completion report,
`attention` for a question or blocker report, or `exited` for process exit.
An idle-only wait cannot detect a Codex turn settling.

### Watch from Claude Code

Run the watch as a background command, for example with Claude Code's Monitor
tool, so each line reaches the model as it happens:

```sh
hub agent watch EXECUTION --json
```

```json
{"type":"agent.report","id":"agent.report:3f…","kind":"progress","text":"Phase: review — started","source":"report","cursor":"9c….12",…}
{"type":"agent.needs_input","kind":"approval","excerpt":"Do you want to proceed?\n ❯ 1. Yes","source":"terminal","cursor":"9c….13",…}
{"type":"watch.ended","reason":"done","exit_code":0,"cursor":"9c….20"}
```

The watch ends when the agent reports `done`, when its terminal exits, or at
`--timeout-ms` (one hour by default, at most 24 hours), with one
`watch.ended` line; an error such as a stale cursor prints the error instead. `--events TYPE,…` shows only those milestones. When one
agent is noisy, the watch prints at most a burst of 20 lines, then 5 a second,
and folds the rest into one `watch.dropped` line with counts per type; prompts,
`done` reports, settled turns and the exit are never folded. To continue after
a watch ends, pass the last `cursor` or milestone `id` to `--since`: nothing is
repeated. Without `--since`, the feed starts now, but a prompt that is still
open is shown first.

### Wait for one moment

```sh
hub agent wait EXECUTION --json --state attention --timeout-ms 600000
```

`--state` takes `attention` (needs input, or a `question` or `blocked`
report), `idle` (a settled turn), `done` (a `done` report) or `exited`; all
four by default. `--events` adds milestone types, and the terminal exiting
always ends the wait. The JSON result has the `outcome` (`reached` or
`timeout`), the `state`, the `milestone` that ended it and a `cursor` for the
next `--since`. When the agent needs input at its screen, `attach_command`
says how to answer it yourself. The timeout is 5 minutes by default, at most
one hour, and a timeout is not an error: the result reports the agent's
current state. When the interactive terminal's turn state is unknown with
reason `not_observable`, the result includes `observation_hint` and
`attach_command`. Attach for a live inspection and use reports or task
changes for progress.

`agent_wait` takes the same `execution`, `states`, `events`, `since` and
`timeout_ms`. On timeout it returns `next`: the same arguments with the
returned cursor, to call again, or end the turn and resume later. When the call carries a progress
token, each milestone also arrives as a progress notification. Cancelling the
call only ends the wait.

| Exit status | `watch` and `wait` |
| --- | --- |
| 0 | Ended normally |
| 1 | An error, a failed turn, or an exit after a failed turn or with a non-zero status |
| 2 | The agent needs input (`wait` only; a watch keeps going) |
| 124 | Timed out |

Every error exits 1, including an invalid or stale `--since`, so 2 always
means the agent needs input. Task text in a milestone is cut to 1000
characters; read the task for the rest. A terminal started by an older Hub
refuses with `agent_capability`; restart the agent with this version to
follow it.

## Stop an agent

```sh
hub agent stop AGENT -w 'acme#api'
```

Stopping marks the agent `stopped`. Where its adapter can archive host threads,
Hub archives the agent's thread first, after checking that the archive affects
no other thread. No adapter archives today, so the result says the host thread
remains; close it in the host. Stopping an agent never stops the workspace's
processes or other agents, and removing a workspace never archives threads.

For a live terminal listed by `agent list`, stop its exact execution:

```sh
hub process stop --execution EXECUTION
```

If you pass that execution ID to `hub agent stop` or `agent_stop`, Hub
returns `agent_terminal_stop` with the project-scoped `stop_command` and
`stop_tool` for `process_stop`. Follow the process stop confirmation if
Hub requests one. If stop returns a pending operation, use `hub operation
show` or `operation_show` to wait for cleanup.

## Requests and their outcomes

Starting, messaging and archiving are durable requests with operation IDs.
Hub saves the request before contacting the host and records the exact thread
and turn IDs the host returns. Prompt text is kept only in a private outbox
until the request settles; it is never stored in the task or its history.

A request ends `succeeded`, `failed`, `cancelled` or `outcome_unknown`. Unknown
means the host may have acted but Hub cannot prove it, for example when its
reply was lost. Hub never resends an unknown request, and a later request on that
agent refuses with `agent_outcome_unknown` until you resolve it:

```sh
hub operation show OPERATION
hub operation cancel OPERATION --reason 'Checked in Codex: the thread exists'
```

`operation show` reports the phase, the receipts Hub has, the missing evidence
and the next step. With a running manager and an adapter that can reconcile, it
also checks the saved thread and turn with the host and records what it can
prove; it sends nothing. `operation cancel` stops phases that have not been
sent. On an unknown outcome it needs `--reason`, records your acknowledgement
and frees the agent for new work; it does not undo anything the host did.

Hub keeps the newest 32 settled requests per workspace and every unresolved
one. A retry with a request ID older than that refuses with
`agent_request_expired`. At most eight agent requests run at once in a project
(`agent_capacity`), and one per agent.

## Errors

| Code | Meaning |
| --- | --- |
| `agent_capability` | The adapter or host cannot do this; use the terminal command |
| `agent_unavailable` | The host cannot be reached or replied in a way Hub cannot use |
| `agent_not_found` | The workspace has no agent with that ID |
| `agent_terminal_stop` | The ID is a live agent terminal. Use the returned `process_stop` action |
| `agent_workspace` | The host thread is not in this workspace's checkout |
| `agent_unverified` | The agent's thread or host could not be verified |
| `agent_bound` | The host thread already belongs to an agent of another workspace |
| `agent_refused` | The host refused the request |
| `agent_busy` | Another request on this agent is in progress, or a Claude Code terminal is not waiting for input (see its `state`) |
| `agent_conflict` | `--if-operation-sequence` is stale |
| `agent_capacity` | The project's active-request limit is reached |
| `agent_cancelled` | The request was cancelled before its next send |
| `agent_stopped` | The agent is stopped, or its terminal has ended |
| `agent_outcome_unknown` | A request's outcome is unknown; inspect and acknowledge it |
| `agent_request_expired` | The request ID's receipt is no longer retained |
| `agent_active` | Checkout deletion found an agent using the checkout |

Errors about a request include its `operation_id`, and where one exists, the
`terminal_command` that still works.

## Agents and workspace cleanup

Deleting a checkout first asks at most two of the workspace's agents' hosts
whether they use it. An agent verified as working refuses the deletion with
`agent_active`; stop it, then preview the removal again. Unreachable hosts are
reported as uncertain in the removal preview, which you confirm as usual. A
request in progress also blocks cleanup until it settles or is cancelled.

MCP clients can start, list, inspect, message and stop host-thread agents with
`agent_start`, `agent_list`, `agent_show`, `agent_message` and `agent_stop`.
They can inspect a terminal with `agent_show`, read its output with
`agent_terminal_read`, follow reports with `agent_wait` and stop its
execution with `process_stop`. See [AI agents (MCP)](mcp.md).
