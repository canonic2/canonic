# Agents in workspaces

An agent is a coding agent working in one of your Hub workspaces: Claude Code,
Codex, Gemini CLI (`gemini`), Antigravity CLI (`agy`), GitHub Copilot CLI (`copilot-cli`), OpenCode
(`opencode`) or another CLI agent. `hub agent` starts agents in a workspace's checkout,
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
| `codex` | `terminal_launch`, `terminal_message`, `terminal_resume`; `inspect` and `reconcile` with a connected control socket | `start`, `turn_start`, `turn_message`, `archive` | `inspect` and `reconcile` are `unavailable` without a socket |
| `claude` | `terminal_launch`, `terminal_message`, `terminal_resume` | | `unsupported` |
| `gemini`, `agy`, `copilot-cli`, `opencode` | `terminal_launch` | | `unsupported` for host threads; foreground `agent_run` uses ACP over stdio |
| Another agent ID, such as `qwen` | `terminal_launch`: a Hub shell in the checkout | | `unsupported` |

`terminal_message` means Hub can send a new prompt to that agent's terminal
while it waits for input; see [Message an agent terminal](#message-an-agent-terminal).
`terminal_resume` means an earlier conversation can continue in a new terminal;
see [Resume a Claude Code agent](#resume-a-claude-code-agent).

On macOS, `hub agent start` can open a Hub-owned terminal for local Claude Code,
Codex, Gemini CLI (`gemini`), Antigravity CLI (`agy`), GitHub Copilot CLI (`copilot-cli`) or OpenCode
(`opencode`). The MCP tool also supports other identified local agents. Local
starts on other platforms return a manual launch command.

## Start an agent

### From an MCP client

Send `agent_start` with the kind, workspace, and an optional first prompt.
Supply `host` to use the managed adapter. It creates an agent record when that
adapter can start the agent.
On macOS, omit `host` to start an identified local CLI. Hub returns
`outcome: "terminal_started"`, an `execution` ID and an `attach_command`.
For a supervised launch, promptly [follow the execution](#follow-an-agent).
For fire-and-forget work, skip continuous watching. If you need a final result
or blocker, ask the child to record it in the [task messages](#hear-from-an-agent).
Keep the originating MCP connection open while you need the terminal. Closing
it stops the execution. The starting connection can call `agent_stop` with the execution ID.
For one piece of work, let Hub [end the terminal when the agent is done](#end-a-terminal-when-its-agent-is-done).

To check whether the agent got past startup or what it is doing,
[read its terminal](#read-an-agents-terminal). Use the returned
`attach_command` to answer a prompt.

Agent terminals inherit Hub's reviewed workspace inputs. When a CLI needs
additional environment variables, declare them under the top-level `env` of
the project configuration (`hub.yml`, or `hub.local.yml` in that checkout).
Agent terminals, shells and commands in every workspace receive them; the
environment of the client that starts the agent does not.

| First prompt | Local CLI kinds |
| --- | --- |
| Passed at launch | `agy`, `claude`, `cline-cli`, `codex`, `copilot-cli`, `droid`, `gemini`, `kiro`, `opencode`, `qwen` |
| Returned as `pending_prompt` if supplied | `amp`, `augment-cli`, `kimi` |

Hub also returns `pending_prompt` when the prompt and its launcher flag exceed
the 32 KiB limit for one argument. Attach and enter the prompt in the agent.
A requested model must have a supported interactive flag. `amp`, `augment-cli`,
`droid` and `opencode` have none, so Hub refuses a model for them with
`agent_capability`. Omit it and select the model in the terminal.

Hub trusts a workspace checkout it created for each Codex launch it makes
there, through Codex's `-c projects=...` option, so Codex does not ask about
the folder. It does so when you already trust the project in Codex, or when
the checkout's `.codex/config.toml` holds only the MCP servers Hub set up there
from the project's current setup. Hub reads `config.toml` in `CODEX_HOME` (or
`~/.codex`) and never changes it. If you marked the project untrusted, or
already decided about the workspace folder in Codex, your decision stands.

In a workspace with reviewed settings, Claude Code starts with
your profile and the workspace's own project configuration: its `CLAUDE.md`,
skills, settings and hooks. The agent starts work at once, with no folder
trust dialog: before the first launch, whether a terminal or a relayed
`agent_run` turn, Hub records the trust Claude Code's own dialog would save in
your profile's `.claude.json`. For a Gate workspace that is the workspace
folder. For a Git worktree it is the main repository, which covers its other
worktrees too. Hub adds nothing when the folder already has its own record.
When `hub workspace remove` deletes the checkout, Hub also removes the record
your profile keeps for that checkout folder; the main repository's record
stays. A trusted parent folder isn't enough: Claude Code skips
the dialog there, but ignores the workspace's project settings, such as
`permissions.allow`. Hub approves the MCP servers you reviewed with
`hub setup` and still approve for that session, so Claude doesn't ask about
them again.

Other agents handle folder trust in their own ways. In a workspace checkout it
created, Hub does the following for a terminal or a relayed `agent_run` turn on
macOS, without changing the agent's saved settings:

| Agent | Folder trust in a workspace Hub created |
| --- | --- |
| `agy` | Hub trusts the checkout for each launch through Antigravity's `--settings` option, so it doesn't ask about the folder |
| `gemini` | Hub trusts the checkout for each launch with `GEMINI_CLI_TRUST_WORKSPACE=true`, so the project's hooks and MCP servers load. If you told Gemini not to trust the project, the checkout or a folder above them, your decision stands |
| `copilot-cli` | Copilot decides from its own `trustedFolders`. Open it once in the workspace and answer its question before you use `agent_run` |
| `opencode` | OpenCode has no folder trust step |

This trusts the branch's own files too, including hooks and MCP servers that it
commits for `agy` or `gemini`. Before you start one of these agents on a branch
from someone you don't trust, read those files.

In a folder Hub didn't create, such as the main checkout, these agents follow
their own trust settings. For any other agent, attach to its terminal and answer
its question.

Hub lists the workspaces it created for each project in your per-user folder,
`~/.hub/projects/`, where no repository can add one. Hub brings the list up to
date on its next ordinary run, such as starting the project's manager, setup
or creating a workspace. Shield reads the same list to recognize the servers
Hub set up in a workspace.

Where Hub publishes Codex hooks, Hub starts Codex on macOS with every enabled
hook approved, so Codex doesn't stop to ask you to review them. This applies to
`hub agent start`, `agent_start` and `agent_run`, in workspaces and in the main
checkout. It includes hooks Hub didn't publish, such as your own in
`~/.codex/hooks.json`, and hooks that changed since you last reviewed them. The
approval lasts for that launch. To keep a hook from running, disable it in
Codex.

Codex reads an ordinary Git worktree's hooks from the main checkout. Gate
workspaces use their own hooks. If Hub can't verify the published hooks,
including when one is missing or disabled, it starts Codex without adding
hook approvals or folder trust. Codex may ask you to review hooks or trust
the folder. Attach to answer. For a relayed turn, use a terminal session
first if Codex needs your decision.

After a Hub update, a manager still running from the earlier version can refuse
a Codex launch with `manager_upgrade_required`. Let its work finish or run
`hub manager drain`, then retry.

If you start Codex yourself, including with `hub -w WORKSPACE -- codex`, or the
project publishes no Codex hooks through Hub, Codex asks about new hooks as usual.

An `agent_claude_profile_unavailable` refusal means your Claude Code profile
or settings stop the launch. It provides an attended Claude Code launch in
`next.command` with the workspace environment.

If the agent needs login, workspace trust or approval, run the returned
`hub agent attach EXECUTION` command in an interactive terminal. While you
are attached, new output goes to your terminal. Press Ctrl+] to detach and leave
the agent running with MCP capture paused. Once the private interaction finishes,
run `hub agent attach EXECUTION --resume-capture` in an interactive terminal to
share new output. A paused `agent_terminal_read` includes `resume_capture_command`
after detach. To detach and share future output in one step, press Ctrl+^
(Ctrl+Shift+6 on a US keyboard). Resume only when the screen is safe to share.
Hub asks the agent to redraw, which can include text still on screen.
Hub never replays bytes received during the private interaction to MCP. The
agent's own permissions and prompts apply throughout.

### Run a turn with input relayed to this client

On macOS, use the `agent_run` MCP tool when you want to answer a child
agent's prompts in the MCP client that starts it. Ask your agent to call the
tool with `kind` (`codex`, `claude`, `gemini`, `agy`, `copilot-cli` or `opencode`),
`prompt`, and the target `workspace`.
For example, send the tool these arguments:

```json
{
  "kind": "claude",
  "workspace": "acme#report-preview",
  "prompt": "Use the configured report server to prepare a preview."
}
```

Hub starts one foreground turn using the workspace's normal configuration.
Ordinary MCP clients receive the execution ID, outcome and assistant text
when the turn settles. Legacy clients answer supported approval requests
through native elicitation. Modern clients without Tasks support receive
`input_required` when an answer is needed: retry the same tool and arguments
with the returned `requestState` and the user's `inputResponses`. Only the
starting connection can answer, and each round is consumed once. Closing
that connection cancels its unfinished turn.

If the client can't show questions at all, a turn that asks one ends with
`agent_relay_unavailable`. Use `agent_start` for that work instead: follow it
with `agent_wait`, and answer its prompts in a terminal with the returned
`attach_command`.

When the call carries a progress token, the agent's
[milestones](#follow-an-agent) arrive as progress notifications while it
works: its reports, task changes, requests for input and how the turn ended.
Each notification's message is one milestone as JSON; short status texts such
as `Agent turn is running` arrive the same way. While a question waits for
your answer, the call sends nothing; the milestones recorded meanwhile follow
the answer. To follow the turn from elsewhere, pass the `execution` that a
milestone or `agent_list` gives to `agent_wait` or `hub agent watch`.

When a call declares `io.modelcontextprotocol/tasks` in its modern MCP client
capabilities, Hub returns a Task handle, even for a short turn. Keep
the originating connection open and use the returned `taskId` with
`tasks/get` to follow progress. A completed snapshot's `result` contains the
execution ID, workspace ID, outcome and up to 64 KiB of assistant text. When
the encoded text exceeds the Task budget, the result keeps a shorter excerpt
and sets `text_truncated`.

When the Task reports `input_required`, present the entries in
`inputRequests` to the user. Send their decisions to `tasks/update` with
the `taskId` and an `inputResponses` map keyed by the displayed requests.
Hub checks the originating connection and client identity before accepting
input. Use `tasks/cancel` on that connection to request cancellation. Poll
`tasks/get` to see how the turn settled. A cancellation request does not
undo any effects the agent has already produced.

Treat the Task ID as a private credential. A connection to the same Hub
server project can use the ID to recover a snapshot, including a result
after the original connection closes. To recover a lost creation reply,
pass an optional `request_id` of 32 freshly generated lowercase hex digits
and poll `agent-` followed by that value. An exact retry while the record
is retained returns that Task. A turn has no time limit and its Task does not
expire while it runs. After the turn settles, the Task is retained for one hour.
If a server starts outside a project, its first explicit `project` gives it
the Task's tracking scope. Reconnect from that project to poll a retained
handle. If the starting connection closes or its Hub server ends during the
turn, Hub releases its child and an unfinished Task settles as failed. The
error's `reason` says which happened: `client_disconnected`, `task_unsaved` when
Hub couldn't save the Task, or `owner_lost` when the server ended or couldn't
save how the turn settled. Inspect the workspace before
starting another turn because effects may have occurred.

A project runs up to four `agent_run` turns at a time and keeps up to 32 of
their Tasks. A call over either limit starts nothing and says which one it
reached:

- `agent_turns_full`: four turns are running. `holders` lists the ones Hub can
  identify, with their workspace and execution. Retry when one finishes, or end
  one you no longer need with `process_stop`.
- `agent_tasks_full`: the project keeps 32 Tasks. `retryAfterMs` says when the
  next finished result expires.

`agent_tasks_busy` means other calls kept the project's Task records locked for
two seconds. The refused call started nothing; retry it.

For a resumable follow-up (`codex`, `gemini`, `agy`, `copilot-cli` or `opencode`), call
`agent_run` on the same MCP connection with the
same `kind` and `workspace`, a new `prompt`, and the `resume` token from the
completed result. Hub reopens the same native conversation and returns an
updated token on success. Tokens are single-use and expire when the
connection closes or newer tokens fill its bounded history. Starting a
follow-up spends the token. The turn fails if the agent cannot reopen that
session or thread.

If the agent fails during startup and Hub records the execution
failure, `agent_run` and `agent_start` return `agent_execution_failed` with
the execution ID, the recorded failure message, and a `detail` explanation and
exit code when available. Hub waits up to a minute for the agent's terminal to
open, because a start can be slow on a busy machine. If it doesn't open and no
failure is recorded, they return `terminal_unopened` with the execution ID. Use
`hub process list` in the workspace to inspect that execution.

When Claude Code exits before sending any output to `agent_run`, `detail` can
explain a launcher usage limit or a refusal to bypass permissions as root.
If the launcher reports a future reset, `usage_reset_ms` gives the earliest
one in Unix milliseconds. Hub keeps the launcher's private output out of the
error and leaves any retry to you.

A relayed agent has no terminal to show its own sign-in or folder trust
question. When `gemini`, `agy`, `copilot-cli` or `opencode` takes more than a
minute to open its session, the turn's progress says so. Hub keeps waiting,
because an agent can be slow to start. To check, cancel the turn and open the
agent in the workspace from a terminal.

While an agent waits for your approval, the turn needs input and does nothing
else until you answer. `agy` and `gemini` follow their own permission settings
and can ask before many tool calls, so stay available to answer them. In a
project that uses Shield, `agy` runs most calls the policy allows without asking.

If you stop a turn with `process_stop` or remove its workspace, its `outcome`
is `cancelled`, even when the agent reports that it finished while stopping. The
result's `reason` and `reason_detail` say how it was stopped. If Hub was still
connecting to the agent, or was sending it something, the call can return the
error `agent_stopped` with the same `reason` instead. The agent may already have
made changes. A turn that returned its answer is `succeeded` in
`operation_show`. When Hub itself has to end a turn, the execution's reason is
`relay_failed`, or `terminal_unopened` if it never connected to the agent.

Use `agent_start` when you need an interactive terminal
that stays open across turns, including for a Claude Code conversation that
needs follow-ups.
`agent_message` targets those terminals or managed agents.

The client must support MCP elicitation and display each request to you. The
relay handles empty confirmations, structured forms (including text, single
and multiple selections) and HTTPS URL prompts from configured MCP servers.
For URL prompts, review the destination and complete the external step in
your browser. Acceptance records your consent and carries no form data. The
requesting server checks completion separately.

The relay also handles Codex command and network approvals, ordinary Claude
Code tool permission prompts, Claude Code multiple-choice questions,
ACP `session/request_permission` (once-only) for
`gemini`, `agy`, `copilot-cli` and `opencode`, and ACP `elicitation/create`
form prompts for `copilot-cli`.
A turn can ask any number of questions.
Each acceptance applies to the displayed request
once. For Claude Code's `AskUserQuestion`, choose one label or select
several when offered. For an Antigravity question, select a single
option or decline to cancel the question. The agent can withdraw a
pending question. Use an attended terminal for custom answers, leaving
plan mode, Codex file-change approvals and Codex permission grants.
Hub declines a request it
can't relay, and the agent continues without it. Hub also declines a question
when it or the set of pending questions exceeds 64 KiB, including the input
shown in a tool approval. The result lists up to 16 of them in
`declined_requests`, each with its `request` and `reason`, and counts them all
in `declined_requests_total`. Check that list when an agent reports that it
could not do something. Hub
skips progress messages over 1 MiB, such as a large diff. A longer answer,
question or result ends the turn with an error that names the limit. A
parent client might support only some MCP revisions, modes or form schemas.
Hub reports those capability failures without supplying a decision.

Codex can also ask a question while it continues working. The completed
`agent_run` result groups these messages in `async_questions`. Each group
contains `questions` with a title and optional choices. The final answer
stays in `text`. Use a follow-up on the same thread to answer, or ignore
the message. These questions never require an approval.

If a Codex MCP server fails to start, check `mcp_startup_failures` on
the completed run. Each entry names the `server` and its `environment`
(null for a thread-wide registration). When `needs_sign_in` is true,
check that server's connection in Codex. Hub leaves sign-in to you.
Servers that recover during the turn drop off the list.

#### Save and compare run measurements

Set `"measure": true` on `agent_run` to save the foreground turn as a
project report. The result includes its `report_id`. While the turn is
waiting for input, you can find it with `report_list` and inspect its
incomplete record with `report_show`. An explicit `false` disables capture.
With the field omitted, Hub inherits the decision from a verified calling
relay or uses the project's default. [Reporting configuration](configuration.md#configure-run-reporting)

If Hub cannot resolve inherited or default capture, the turn can still run
with `report_status: "unavailable"` and a structured `report_error`. An
explicit request to measure can fail before launch if Hub cannot save its
report. If a report reaches 128 execution records, further measured children
can still run. The report counts the omitted executions.

You can include an `evidence` object with `category`, `role`, `skill` and
`step`. Use short public identifiers for categories, roles and skills, such
as `"category": "implementation"` and `"skill": "write-tests"`. Specify a
step by its ID in the selected workspace task. Hub leaves unknown evidence
empty. It associates nested executions only when it can verify process
ownership of the calling relay. A call from another coordinator in the same
workspace starts its own report.

```sh
hub report list --category implementation --agent codex --limit 10 --json
hub report show REPORT_ID --json
hub task show --section summary --json
```

You can also filter reports with `--task`, `--role`, `--skill`, `--model`,
`--outcome` and `--coverage`, and by start time with `--since` and `--before`.

Reports contain timestamps, the root's elapsed wall time, each execution's
elapsed time and time awaiting relayed input, and the counters that Hub could
verify. Child durations can overlap, so read wall time from
`wall_elapsed_ms`. Token coverage is `complete`, `partial` or `unknown`.
Missing counters are null. Codex resumed turns need a cumulative baseline
from the preceding turn. Hub verifies the preceding turn before launch and
checks adjacency when the new turn ends. Claude's result supplies turn
counters. When a Claude turn is cancelled, interrupted or fails before its
result, Hub keeps the usage of the messages Claude streamed so far, with
`partial` coverage.
Model names appear when the native evidence supports the attribution.
Each execution carries its own counters so overlapping provider aggregates
stay separate.

Raw counters follow each provider's definitions: Claude's `input` excludes
cache reads and writes, while Codex's `input` includes cache reads and its
`output` includes reasoning. To compare agents, read the `tokens` summary that
`report list` items carry, or the `tokens` and `normalized_tokens` fields of
`report_show`. They use one shape for every agent: `total_input` (uncached
plus cache reads plus cache writes), `output` (including reasoning), `total`,
`non_cache_read` (everything except cache reads) and `cache_hit_rate`.
Unmeasured executions have no such summary.

#### Summarize, compare and benchmark runs

`hub report summary` answers where the tokens and time went. It prints the
selection's health (runs, outcomes, token coverage, unmeasured unfinished
runs), totals and one row per group, then the runs that used the most tokens:

```sh
hub report summary --last 7d
hub report summary --last 30d --group-by agent,skill --sort non_cache_read
hub report summary --since 2026-12-01 --group-by week --agent codex
```

Group by up to four of `agent`, `model`, `skill`, `role`, `category`,
`outcome`, `coverage`, `task`, `day` and `week`. Sort by `total_tokens`,
`non_cache_read`, `output`, `avg_tokens`, `p95_tokens`, `elapsed_ms`,
`p95_elapsed_ms`, `runs`, `completion_rate` or `cache_hit_rate`. Times accept
Unix seconds, a UTC date or an RFC 3339 time; `--last` takes `s`, `m`, `h`,
`d` or `w`. Token averages and percentiles cover measured runs only, while run
counts include every run, so check coverage before reading a small sample.

`hub report compare` puts two sets of runs side by side, with the change in
each metric and which side it favors:

```sh
hub report compare --by agent claude codex --breakdown skill
hub report compare --by model gpt-5 gpt-5-mini --skill code-review
hub report compare --window 7d
hub report compare --baseline-before 2026-12-01 --candidate-since 2026-12-01
```

`--by` compares two values of `agent`, `model`, `skill`, `role` or
`category` under the same filters. `--window 7d` compares the last seven days
with the seven before. `--breakdown` pairs the two sides within each value of
another dimension. Warnings flag small samples and uneven coverage.

`hub report benchmark` scores each group for token efficiency, latency and
reliability, with a pass, warn or fail verdict. Save a baseline, then check
later runs against it:

```sh
hub report benchmark --last 30d --save-baseline bench/baseline.json
hub report benchmark --last 7d --baseline bench/baseline.json \
  --max-token-regression-pct 15 --max-latency-regression-pct 25 \
  --min-completion-rate 0.8 --check
```

A baseline can also be a time window: `--since 2026-12-01
--baseline-before 2026-12-01` scores the runs since December 1 against the
runs that started earlier. The two windows can't overlap. A group whose
baseline used zero tokens or time fails a regression limit on any increase. With `--check`, a failed
group makes the command exit with status 1, also with `--json`, so a script or
CI job can stop on a regression. The baseline must use the same `--group-by`.

The MCP tools `report_summary`, `report_compare` and `report_benchmark` take
the same options in snake case, with times in Unix seconds. They read no
baseline files and write none.

#### Export runs

`hub report export` writes every matching execution, or one row per group with
`--group-by`, as `csv` (the default), `jsonl` or `markdown`:

```sh
hub report export --last 30d > runs.csv
hub report export --last 30d --group-by agent,model --format markdown
hub report export --agent claude --format jsonl --output claude-runs.jsonl
```

Rows hold report, task and execution IDs, labels, outcome, coverage, timings
and both raw and comparable counters. `--output` replaces the file. When
rows are left out (an unreadable report, or more than 10,000 matching
reports), Hub prints a warning to standard error so redirected output stays
clean. Exports leave out prompts, responses and native session IDs, and CSV
cells that a spreadsheet would run as a formula start with `'`.

The originating task links to its latest reports. You can still list reports
by task ID after workspace removal or task forgetting. Reports contain
structured outcomes, identifiers, timings and counters. Prompt text,
responses, approval payloads and native session IDs are excluded. Capture
applies to foreground `agent_run` on macOS.

A search can return an `unavailable` list with the IDs and error codes for
unreadable records encountered on that page. Other reports remain searchable.
If `report_show` reports an unsupported version, use a Hub build that
supports that report format.

Use `hub report delete REPORT_ID` to preview deletion and add `--yes` to
delete. Set a retention age and use `hub report prune` to preview expiry.
Add `--yes` to delete the eligible records. Both operations preserve active
reports. [Retention settings](configuration.md#configure-run-reporting)

#### Inspect agent traces

Use `hub trace list` to inspect retained agent spans across the selected
project's workspaces. Use `hub trace show TRACE_ID` to follow the direct
parent links or `hub trace show SPAN_ID --span` to inspect one span. Follow
`next_cursor` with `--cursor` for the next page. The local CLI accepts
`--all-projects` to query registered projects and identifies unavailable
project stores. The `trace_list` and `trace_show` MCP tools query the selected
project.

Pass `tags` to `agent_run` or a managed terminal's `agent_start` call. On a CLI
terminal launch, repeat `--tag KEY=VALUE`. For example,
`hub trace list --tag workflow=review` finds the
assigned work. `--skill`, `--server` and `--tool` filter native observations.
Use `--task`, `--workspace-id`, `--outcome`, `--since` and `--before` to narrow
the list further.
Tokens carry coverage and measurement-source fields. Missing evidence remains
unknown; it is not a measured zero.

On macOS, project `hub setup` includes Hub's Claude Code and Codex trace
callbacks in its reviewed hook changes. New workspaces inherit the approved
publication through the normal setup path. No hand-authored trace hook
definition is needed. Hub preserves other hook handlers and removes only its
owned callbacks when its integration is withdrawn. The callbacks make no
hook decision and respect the project's trace opt-out.

Hub correlates these events with a running agent it started. It retains
identifiers, outcomes and observed tool names. For Codex it also uses the
native default-profile proxy to read matching thread metadata and estimated
thread usage, without resuming a thread or changing a turn. Available counters
stay on the session with partial coverage and an `estimated` marker. Per-model
measurement spans are slices of that same snapshot; do not add them to the
session total. Missing billing routes and counters remain unknown. Explicit
native spawn-call receiver IDs link subagents to their launch request.
When recent history also reports how that child ended, Hub records its
outcome separately from the launch. A matching Codex thread in a registered checkout can
therefore receive a trace even when an editor started it.

For Claude, hooks supply the exact native transcript file. Hub reads bounded
increments and retains assistant-message model and usage metadata, deduplicated
by API response ID. This is request usage with partial coverage, not a session
total. Asynchronous transcript writes can appear at a later callback. Optional
native subagent metadata links a subagent to its launching tool-use ID. Prompts,
tool arguments, results and raw transcript records are not retained.

An editor-started Claude session can be registered at its native session-start
hook when its executable and process birth match the installed host and its
directory selects a registered checkout. Native Hub MCP results containing an
existing execution identity can connect cross-workspace work to the exact
`hub` tool call. Other server aliases and results without that identity remain
unlinked. Native skill-tool events prove invocation; Codex skill selection
alone does not. Exact skill-to-tool nesting is unknown when the host supplies
no matching parent identity. Other terminal hosts retain unknown coverage.

### From the command line

Name the kind. `-w` selects the workspace; without it, Hub uses the workspace
whose checkout contains the current directory.

```sh
hub agent start claude
hub agent start codex --prompt-file ./review-prompt.md
hub agent start claude --background --prompt 'Fix the failing API tests' --json
```

With no `--host` on macOS, Hub starts the local agent and attaches your
terminal by default. Input and output must be interactive terminals; JSON
output requires `--background`. When the agent exits, the command returns its
exit status. Press Ctrl+] to detach while leaving the agent running.

Add `--background` to return immediately with `outcome: "terminal_started"`,
an `execution` ID, and an `attach_command`. Background starts work with
redirected input and output, and the agent stays running after the start
command exits. MCP `agent_start` starts in the background and keeps its
connection ownership. Hub uses your Claude Code profile and applies
the same workspace startup checks as MCP `agent_start`. A Claude prompt is the
interactive session's first turn, handled as if you typed it: a prompt that
starts with `/acme-flow` runs the workspace's `acme-flow` skill. Attach to
follow a background start or to keep working with the agent.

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
  kind that cannot apply a model at launch, such as `opencode`, refuses with
  `agent_capability`.
- `--host HOST` names a running host for adapters that connect to one, such as
  Codex's `unix:///absolute/path/control.sock`. Hub never guesses a socket.
- `--end-on-done`, with `--background`, ends the terminal
  [when its agent is done](#end-a-terminal-when-its-agent-is-done).
- `--resume ID` [continues an earlier Claude Code conversation](#resume-a-claude-code-agent).
- `--request-id ID` (32 lowercase hexadecimal digits) identifies a retry.
  Local starts with the same ID and inputs return the same live terminal when
  available. If a retry returns `terminal_busy`, retry after startup or
  attachment finishes. Use a new ID once the terminal has ended.

Starting refuses while the workspace is preparing, closing or removed.
The managed host adapter also refuses to start work when the task is complete
or cancelled.

### End a terminal when its agent is done

An agent terminal stays open after its agent reports `done`, so you can give it
more work. For a single piece of work, ask Hub to end it instead:

```sh
hub agent start claude --background --end-on-done --prompt 'Fix the failing API tests, then report done with hub agent report'
```

MCP clients pass `end_on_done: true` to `agent_start`. Hub ends the terminal
once the agent's own `done` report is saved in the task and the turn that made
it has settled. The execution then shows `succeeded` with the reason
`completed`, and the report stays in the [task messages](#hear-from-an-agent).

Ask the agent to put its result in the report: output from a terminal that
`hub agent start` opened can't be read a few seconds after it ends. Have it
finish background work first too, because that work ends with the terminal.

The start result's `lifetime` is `reusable` or `until_done`. For an
`until_done` terminal, `hub agent show` and `agent_wait` also give
`lifetime_state`: `waiting` for a done report, `settling` while the reporting
turn finishes, or `ending`. When a done report didn't end the terminal,
`lifetime_reason` says why:

| `lifetime_reason` | What happened |
| --- | --- |
| `newer_turn` | A message or an answer gave the agent more work. |
| `newer_report` | The agent then reported a question or a blocker. |
| `interrupted` | Someone interrupted the agent. |
| `operator_attached` | Someone attached to the terminal. |
| `capture_paused` | Hub couldn't see the terminal after a private attachment. |
| `stop_failed` | Hub couldn't stop the execution. Stop it yourself. |
| `turn_not_observable` | Hub can't tell when this kind of agent finishes a turn, so it never ends the terminal. Stop it yourself. |

Except for `turn_not_observable`, the agent's next `done` report can still end
the terminal. Hub can observe the turns of Claude Code and Codex.

### Resume a Claude Code agent

On macOS, continue the conversation of a Claude Code terminal that ended. Run
this in the agent's workspace, or select it with `-w`:

```sh
hub agent start claude --resume EXECUTION
hub agent start claude --background --resume EXECUTION --prompt 'Now add the tests'
```

MCP clients pass the execution ID as `resume` to `agent_start`.
`hub agent show EXECUTION` prints the command. `agent_show` returns it as
`resume_command`, with the matching MCP call in `resume_tool`. The conversation opens in a new terminal, with its own execution
ID, that you can read and message like any other. It uses the workspace's
current settings and permission mode.

You can also pass a Claude Code session ID, for a conversation that Hub didn't
start in the same checkout.

| Error | What to do |
| --- | --- |
| `agent_session_running` | A terminal in the workspace still has the conversation open. Continue there, or stop that `execution` first. |
| `agent_session_missing` | Hub has no record of the session, or Claude Code saved no conversation for it. Check the ID, or start a new agent. |
| `agent_session_elsewhere` | The conversation belongs to another workspace or folder. Resume it there. |
| `agent_capability` | Only Claude Code terminals resume this way. For Codex, use `codex resume`. |

### When the checkout isn't set up yet

You can start an agent while setup is pending. In a managed checkout, Hub
tries to publish the configuration the project approved and restore missing
native files it owns. It preserves edited entries and your agent choices.
Run `hub workspace show` to see what still needs review. Use
[`hub setup`](agent-configuration.md) in the indicated folder to restore
the remaining integrations.

Claude Code can keep using other reviewed servers when one connection
changes. For example, if the workspace uses a different Slack connection
than the project approved, Hub disables Slack for that session. If Hub can't
verify the workspace settings or hooks at all, it starts Claude Code with
user settings and an empty MCP configuration for that session. It saves no
new folder trust in that case. The host may ask for permissions.

### Start an agent in a Shield project

Each agent uses the Shield project policy and the host's permission settings
for its checkout. Run `shield status` in the checkout to inspect its policy.
In a legacy Shield project, a Hub-started Claude Code session follows the
host's usual approval flow. To refuse Ask decisions in one
legacy session, run `shield session mode set deny-asks --session-ref <ref>`
using its Shield session reference. Run `shield policy migrate` in the
checkout to review a switch to explicit project policy.

```sh
hub agent start claude -w feature-a
```

On macOS, when Shield enforces tool calls in the checkout, Hub starts Claude
Code in auto mode (`--permission-mode auto`), so calls Shield allows run
without asking you. This applies to `agent_start`, `hub agent start` and
`agent_run`. Hub uses auto mode when all of these hold for the checkout:

- Its agent configuration in `.hub/` sets `permissions.authority: shield`.
- `hub setup` published Shield's hooks for Claude Code there, including the
  `PreToolUse` hook that decides each tool call, and they are still in place.
- `shield --json status`, run there, reports enforcement enabled, no repair
  needed and policy files without errors, within 30 seconds.
- Your Claude Code settings let the checkout's hooks run (see below).

New managed workspaces run Shield's setup before checkout hooks, and
[attaching a Git worktree](workspaces.md#shield-in-an-attached-worktree) of the
project runs it too. At launch,
Hub tries routine repair when Shield isn't ready. Only Shield can accept a
review. An explicitly disabled policy stays disabled.

When the checkout requires Shield, Hub verifies the published pre-tool
command and the policy for this checkout. If either check fails or Claude
cannot load the project settings, a new terminal or relayed turn stops
before launch. Follow the action in the error. Existing agents keep their
original mode. Without required Shield, a session limited to user settings
reports `permission_mode_reason: publication_unavailable`.

When the checkout doesn't select Shield as its permission authority, Claude
Code starts in the default mode from your settings. The start result shows:

```json
{"outcome": "terminal_started", "permission_mode": "host_default",
 "permission_mode_reason": "shield_not_authority"}
```

With auto mode on, the result has `"permission_mode": "auto"` and no reason.
Repeating a start with the same request ID reports the mode the running
terminal started with. Codex starts with its own approval settings.

Antigravity starts in its prompting `default` mode when the checkout's agent
configuration sets `permissions.authority: shield`, and the result has
`"permission_mode": "default"`. Just as with Claude Code, Hub verifies Shield
readiness and the checkout's published `.agents/hooks.json` pre-tool hook
before launching `agy` (and automatically adds `agy` to an existing managed
checkout when the project already approved it for workspaces and no file would
be overwritten); missing or changed hooks stop launch with
`agent_shield_not_ready` and the checkout setup step. Shield approves the calls
your policy allows so they run without asking, and Antigravity asks about the
rest. Without Shield as the authority, Antigravity starts in the mode from your
settings.

When `agy` has configured MCP servers in `.agents/mcp_config.json` or
`~/.gemini/config/mcp_config.json`, `agent_start` with an initial prompt opens
`/mcp` in the terminal to let servers initialize before pasting the prompt, and
`agent_run` passes them as eager ACP MCP servers so configured tools are
available on the first turn.

Shield's hook is a project hook, and Claude Code skips project hooks when
managed settings set `allowManagedHooksOnly` or any settings layer turns on
`disableAllHooks`. Before choosing auto mode, Hub reads those two keys from
Claude Code's managed settings (the `com.anthropic.claudecode` profile,
`/Library/Application Support/ClaudeCode/managed-settings.json` and its
`managed-settings.d/` files) and `disableAllHooks` from the checkout's
`.claude/settings.local.json` and `.claude/settings.json` and your user
`settings.json`. If either key would skip the hook, Claude Code starts in the
default mode from your settings, even in a checkout that requires Shield. The
result names the layer, file and setting:

```json
{"outcome": "terminal_started", "permission_mode": "host_default",
 "permission_mode_reason": "shield_hooks_suppressed",
 "permission_mode_detail": {"layer": "project",
   "path": "/Users/me/acme/.claude/settings.json", "setting": "disableAllHooks"}}
```

A settings file Hub can't read or parse, or a key that isn't `true` or
`false`, counts as suppressing hooks. Then `permission_mode_detail` has
`problem: "unreadable"` or `"invalid_value"` in place of, or beside,
`setting`. Remove the setting or fix the file, then start a new agent.

Hub doesn't read server-managed settings, which Claude Code fetches from
Anthropic at startup. If your organization turns off project hooks there,
Hub can still choose auto mode.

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
agents above, including an MCP client's `agent_start` or `agent_run` and a
`hub agent start` in another shell. Each interactive terminal (`agent_start`
or `hub agent start`) shows its kind, execution ID, state and a
`hub agent attach` command. A foreground `agent_run` turn has no interactive
terminal to attach to or read: `agent list` and `agent show` omit
`attach_command` and set `turn_observable: false` with an `observation_hint`,
and `hub agent attach` refuses it with `terminal_attach`. [Follow it](#follow-an-agent)
with `hub agent watch`, `hub agent wait` or `agent_wait`. In `--json`
output, terminal entries have `"source": "terminal"` and the agents above
`"source": "host_thread"`. Pass the execution ID to `hub agent show` or
`agent_show` to see that terminal on its own. The ID finds its workspace, so
you can leave out `-w` anywhere in the project.
For a live Claude Code or Antigravity session, both commands show the
permission mode Hub selected when it launched the session. JSON output names it `permission_mode`
and includes `permission_mode_reason` for a `host_default` launch, plus
`permission_mode_detail` when Claude Code's settings skip Shield's hook. The
fields are available while the session's owner can report them. Other agent
kinds omit them.
`state` is the execution phase, such as `running` or `stopping`.
When the owner can observe the screen, `turn_state` reports `idle`, `working`,
`attention` or `unknown`. `turn_state_reason` explains gaps such as paused capture.
`turn_observable` says whether Hub can observe the agent's terminal state
(true for interactive Claude Code and Codex terminals). For other terminal
kinds, `observation_hint` gives the available ways to check progress. Use
`agent_wait` or `hub agent watch` for milestones.

A terminal leaves the list when it ends. `hub agent show EXECUTION` still finds
it, with `ended: true`, its final `state`, the `reason` it ended and its
`exit_code` when Hub has one. For example, `client_disconnected` means that the
session or process that started it ended.

A terminal can close before Hub records that its process ended. It then shows
`terminal_closed: true` with a `stop_command` and `stop_tool`, and takes no more
input. Check again in a moment. If it stays that way, run the stop command before you
start a replacement. `agent_terminal_read` gives the same information on a
closed terminal: `execution_state` with the stop action, or the exit status and
reason once the process has ended.

The list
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

### Message an agent terminal

On macOS, you can send a follow-up prompt to an interactive Claude Code or
Codex terminal by its execution ID. Who can send it depends on how the
terminal was started:

- **`hub agent start`:** any process of the same user in the project, with
  `hub agent message` or `agent_message`.
- **MCP `agent_start`:** only the MCP session that started it, with
  `agent_message`. Other callers are refused with `agent_terminal_owner`.

```sh
hub agent message EXECUTION --prompt 'Also update the changelog'
```

```json
{"name": "agent_message", "arguments": {"agent": "EXECUTION", "prompt": "Also update the changelog"}}
```

Hub types the prompt into the terminal as one pasted message and presses
Enter, and returns `outcome: "delivered"`. Delivered means the text reached the
terminal; use `hub agent watch`, `agent_wait` or `agent_terminal_read` to see
the agent pick it up. If the result is `agent_outcome_unknown`, look at the
terminal before you send the prompt again.

Hub sends when the agent is waiting for input. For Claude Code, this includes
recognized question and approval prompts by default. Set
`agent_input.block_on_prompt: true` in the project's `hub.yml` or
`hub.local.yml` to refuse prompt input. A message doesn't approve a tool call:
Claude Code keeps it until you answer the approval prompt, which Hub then
reports again. Attach to answer. Hub never sends to Codex at a prompt,
because Enter would accept the highlighted choice. Other unavailable terminal
states refuse with `agent_busy`, whose `state` says why:

| `state` | What to do |
| --- | --- |
| `waiting_prompt` | The agent is at a question or approval prompt that takes no messages. Attach to answer it. For Claude Code, you can also change `agent_input.block_on_prompt`. |
| `working` | A turn is running. Wait with `agent_wait` and `states: ["idle"]` (or follow `hub agent watch`) and retry once the terminal is idle, or add a task note with `task_note_add`: an agent that follows its task with `hub agent watch` sees the note during its turn. To redirect the agent now, [interrupt its turn](#interrupt-a-turn) first. With `reason: "output_stalled"`, the terminal has [stopped sending output](#when-a-terminal-goes-silent). |
| `output_active` | Another message is being delivered or the screen changed in the last second. Retry shortly. |
| `operator_attached` | Someone is attached with `hub agent attach`. Retry after they detach. |
| `capture_paused` | Run `hub agent attach EXECUTION --resume-capture` first. |
| `unknown` | Hub can't tell that the agent is waiting for input. Read the terminal with `agent_terminal_read`. If a turn is running, wait or leave a task note as for `working`; if the screen stays unrecognized, type into the terminal with `hub agent attach`. |

Hub recognizes Claude Code's screens from the terminal output, by its input
box, the "? for shortcuts" hint or permission mode below it, its prompt text,
its spinner and "esc to interrupt" footer while a turn runs, the summary that
ends a turn, and the terminal progress report Claude Code sets while a turn
runs. Text you typed but didn't send also makes messages refuse, because a
message would continue it. If a Claude Code update or setting changes what
these screens show, the state can stay `unknown`; type into the terminal with
`hub agent attach` meanwhile.

For Codex, Hub uses the status that Codex reports to its terminal (`OSC 7501`).
Older Codex releases don't report it, so their state stays `unknown`. The
state is also `unknown` after someone attaches, until Codex reports again.
Use the returned `attach_command` to type the prompt yourself.

Prompts are at most 32 KiB and can't contain control characters other than
newlines and tabs. Other agent kinds refuse with `agent_capability`.

### Interrupt a turn

When an agent is heading the wrong way, end its turn and keep its session:

```sh
hub agent interrupt EXECUTION
hub agent message EXECUTION --prompt 'Fix the parser first, then the docs'
```

MCP clients use `agent_interrupt` with the `execution`, then `agent_message`.
Hub presses the agent's own interrupt key once and waits a few seconds for the
terminal to settle. The result has `outcome: "interrupt_sent"` and the `state`
the terminal shows. `idle` means that the agent is ready for a message. For
any other state, read the terminal before you act again. An agent that is
already idle gets no key, and the outcome is `already_idle`.

Interrupting works for Claude Code and Codex terminals, and the same callers
can use it as for a message. At a question or approval prompt, the key
dismisses the prompt. Set `agent_input.block_on_prompt: true` to refuse that.
Hub also refuses while someone is attached or capture is paused.

Use [stop](#stop-an-agent) instead when you no longer need the agent: it ends
the process and the conversation with it.

### Answer a question

Claude Code can ask a question with a list of options. `hub agent wait` and
`hub agent watch` then return `agent.needs_input` with a `question`:

```json
{
  "id": "3f9c2b7a10d4e685",
  "text": "Which report format should I use?",
  "multi_select": false,
  "options": [
    {"label": "CSV", "description": "One file per report"},
    {"label": "JSON Lines", "description": "One line per record"}
  ]
}
```

Answer with the question's `id` and the option's exact label:

```sh
hub agent answer EXECUTION --question 3f9c2b7a10d4e685 --option 'JSON Lines'
```

MCP clients use `agent_answer` with `execution`, `question` and `option`. If
the terminal shows another question by then, Hub sends nothing and returns
that one with `agent_question_changed`. Otherwise it moves the
highlight to that option and submits only after the screen shows it
highlighted. `outcome: "answered"` means that the question left the screen.
If the agent asks another question next, the result includes it. With
`unconfirmed`, read the terminal before you try again.

- To answer in your own words, interrupt the turn and send a message.
- A question that takes several options refuses with
  `agent_question_unsupported`. Attach to answer it.
- Permission prompts aren't questions. Hub doesn't answer them with this
  command.
- `agent_input.block_on_prompt: true` refuses answers too.

Hub reads the question from the terminal's screen, so a Claude Code update
that changes the layout can make it refuse with `agent_question_missing`.
Attach to answer meanwhile.

## Hear from an agent

The child reports its own progress and outcome. Terminal events, task changes
and process exit record separate activity and cannot establish whether the
child completed the assignment. Include the reports you need in the first
child prompt if the workflow leaves them optional. Hub uses the supplied
prompt as written. You can use this prompt to ask a child to review an Acme
report preview.

```text
Review the Acme report preview and summarize any discrepancies. Use
agent_report with kind progress at meaningful checkpoints, question when
you need my decision, and blocked if you cannot continue without help.
Post a done report with your outcome and any remaining work.
```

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
The task summary shows the latest three. For a message delivered to a terminal,
Hub checks the terminal's live owner before recording the prompt's byte count
and the terminal's execution ID. The task keeps the newest 32 reports and
deliveries, each with its task revision.

An agent terminal stops when the MCP session or `hub agent start` process that
owns it ends. If the agent was still running and its latest report isn't
`done`, Hub adds a `blocked` report for it that starts with `Recorded by Hub:` and says why it stopped. A later session
can read that report in the task and decide whether to start the agent again.

The MCP session that started the agent, with `agent_start` or `agent_run`, is
notified within about a second when the agent reports or its task changes: Hub sends
`notifications/resources/updated` for `hub://agents/reports` to sessions that
subscribed to it. Reading that resource returns the latest reports of each
running agent the session started. Whether your MCP client shows the notification to
its model depends on the client; clients without subscriptions can read the
resource or `task_show` instead.

### Keep files an agent hands over

An agent's temporary folder (`TMPDIR`) goes away when its turn or terminal
ends. For files someone reads later, such as a review report or a pull request
body, there is a folder that stays: `.hub/local/artifacts/` in the workspace's
checkout. On macOS, agents started with `agent_start`, `agent_run` or
`hub agent start` receive its path as `HUB_ARTIFACTS_DIR`. A terminal command
such as `hub -w 'acme#api' -- codex` doesn't set the variable. Ask the agent to write there and name the file's absolute
path in its report:

```text
Write your full review to $HUB_ARTIFACTS_DIR/review.md and name its absolute
path in your done report.
```

All agents in the workspace share the folder, so use distinct file names. Git
ignores it, and Hub deletes nothing in it while the checkout exists. Removing
the workspace deletes it with a checkout Hub created. A folder you attached
yourself keeps it, so delete those files when you no longer need them. Copy
anything you want to keep before you remove the workspace.

### What reports can do

Reports are information and never grant approval. Terminal messages can reach
native prompts by default; the agent host interprets the submitted text under
its own permissions. The project's `agent_input.block_on_prompt` setting can
require prompt answers through terminal attachment.

## Read an agent's terminal

On macOS, see what an agent terminal shows without attaching to it. Reading
sends the agent nothing and works while someone else is attached.

```sh
hub agent read EXECUTION --rendered
hub agent read EXECUTION --tail 100
```

`--rendered` prints the current screen as plain text. `--tail N` prints the
last N lines, from 1 to 500, including lines that scrolled off the screen. A
line is one row of the terminal, so long text wraps at its width. Agents that
draw a full-screen interface keep no scrolled lines, so `--tail` gives at most
their screen. One read returns at most 24 KiB of text and keeps the latest
lines. `truncated: true` in `--json` output means that earlier output may be
missing.

Without either option, the command returns raw terminal output in pages, with
the control sequences and redraws the agent wrote. Use it to diagnose the
output itself:

```sh
hub agent read EXECUTION --json --limit 4096
hub agent read EXECUTION --json --cursor CURSOR
```

`--limit` counts source bytes, from 4 to 8192, and defaults to 8192. Pass
`next_cursor` as `CURSOR` to continue. A live terminal keeps returning a cursor
at its current end; a closed one returns null after its final page.

The MCP tool `agent_terminal_read` takes the same `rendered`, `tail`, `cursor`
and `limit`, and reads the terminals its own connection started. `hub agent
read` works from any process of the same user, including for terminals an MCP
client started. It can read a terminal for about five seconds after it closes.
Then Hub drops the output, and the command fails with `terminal_missing` and
says how the execution ended. A terminal started by an older Hub refuses with
`agent_capability`; attach to it instead.

Reads leave out what the terminal shows while someone is attached. For a
terminal an MCP client started, reading stays paused after they detach until
they [resume capture](#from-an-mcp-client); a plain-text read then shows the
screen from before the attachment. A terminal from `hub agent start` is
readable again as soon as they detach. In both cases Hub asks the agent to
redraw when reading resumes, so text still on its screen can be read. Clear
anything private before you detach or resume.

## Follow an agent

On macOS, Hub keeps a feed of milestones for each agent terminal and
`agent_run` turn it starts: the few events you act on while the agent works. `hub agent watch` prints them
as they happen, `hub agent wait` stops at the first one you care about, and the
MCP tool `agent_wait` does the same for clients without live line streaming.
Following never answers a prompt, writes to the terminal or changes the task.
It works from any process of the same user.

| Milestone | When |
| --- | --- |
| `agent.needs_input` | The agent needs an approval or answer. A `question` you can [answer](#answer-a-question) comes with its options. Attach if the prompt is unknown. A replay with `resolved: true` no longer needs attention. |
| `agent.input_resolved` | That prompt went away |
| `agent.interrupted` | Hub sent the interrupt key for [`agent interrupt`](#interrupt-a-turn) |
| `agent.stalled` | A running agent's terminal has sent no output for `silent_seconds` |
| `agent.turn_settled` | A turn ended: `outcome` is `completed`, `failed`, `interrupted` or `unknown` |
| `agent.report` | The watched agent sent a verified `agent_report` (`kind`, `text`) |
| `agent.message` | The agent wrote `text` in its conversation. Only for Claude Code terminals, and only when you [ask for it](#read-what-the-agent-writes) |
| `task.step_changed`, `task.check_changed`, `task.note_added` | The workspace task changed (notes added by another Hub agent execution in the same workspace are omitted) |
| `agent.unknown` | Hub can't tell what the agent is doing (`reason`), for example while someone is attached |
| `agent.exited` | The terminal or `agent_run` turn ended (`exit_status`) |

Each milestone is one JSON object with `type`, a stable `id`, `occurred_at`
(Unix seconds), `workspace_id`, `execution`, `agent_kind`, `source` and a
`cursor`. `source` says where Hub learned it, most trusted first: `report`,
`task`, `relay` (an `agent_run` turn's own protocol), `transcript` (the
conversation Claude Code saves) and `terminal` (Claude
Code screens and Codex `OSC 7501` status reports). An `agent_run` turn's
request for input is answered in the client that started it, so following it
gives no attach command. Older Codex releases that do not emit `OSC 7501`, and other
interactive CLI kinds, still carry reports, task changes and exit, plus
`agent.unknown` with reason `not_observable`. Use `done` to wait for the
agent's completion report, `attention` for an input prompt or blocker report,
`idle` for a settled turn, or `exited` for process exit.

If a prompt is still open when `agent_wait` times out, check the returned
`excerpt` and `terminal_cursor` when available. The excerpt can change as the
terminal redraws. Use the attach command to see the full request before
answering. An `agent_run` turn has no attach command: the client that started
it answers. A replay marked `resolved` needs no answer.

### When a terminal goes silent

A working agent redraws its screen all the time. When its terminal sends
nothing for two minutes, Hub can no longer tell whether the agent is working.
Its state becomes `unknown` with the reason `output_stalled`, and followers
get `agent.stalled`, which ends a wait for `attention`. Hub repeats the
milestone each time the silence doubles.

The agent may still be running and using tools, so check before you stop it:

1. Look for recent changes in its checkout and reports in its task.
2. Attach with `hub agent attach EXECUTION` to see whether it responds.
3. If the agent stays silent, [interrupt the turn](#interrupt-a-turn).
4. If that changes nothing, [stop the execution](#stop-an-agent) and start a
   replacement.

### Watch from Claude Code

After a supervised `agent_start` returns `terminal_started`, use the returned
execution ID for `EXECUTION` and promptly start the watch. In Claude Code,
use [Monitor](https://code.claude.com/docs/en/tools-reference#monitor-tool)
when available so each line reaches the model as it happens. In other hosts,
use equivalent live line streaming when available. Without it, use
[`agent_wait`](#wait-for-one-moment) with the execution ID and repeat the
returned `next` call on timeout.

```sh
hub agent watch EXECUTION --json
```

```text
{"type":"watch.started","cursor":"9c….11"}
{"type":"agent.report","id":"agent.report:3f…","kind":"progress","text":"Phase: review — started","source":"report","cursor":"9c….12",…}
{"type":"agent.needs_input","kind":"approval","excerpt":"Do you want to proceed?\n ❯ 1. Yes","source":"terminal","cursor":"9c….13",…}
{"type":"watch.ended","reason":"done","exit_code":0,"cursor":"9c….20","resume":["hub","--project","/work/acme","agent","watch","EXECUTION","--since","9c….20","--json"]}
```

The watch ends when the agent reports `done`, when its terminal or turn ends, or at
`--timeout-ms` (one hour by default, at most 24 hours), with one
`watch.ended` line; an error such as a stale cursor prints the error instead. `--events TYPE,…` shows only those milestones. When one
agent is noisy, the watch prints at most a burst of 20 lines, then 5 a second,
and folds the rest into one `watch.dropped` line with counts per type; prompts,
`done` reports, settled turns and the exit are never folded.

After `done` or a timeout, `watch.ended` has a `resume` command as a list of
arguments. Run it to continue with the same filters and timeout, without
repeating or missing a milestone. If the watch is killed before `watch.ended`,
for example when Monitor expires, run it again with your other options and the
last `cursor` it printed in place of `CURSOR`. `watch.started` prints one right
away, so this works even if nothing else happened. Milestones can be read
until about five seconds after the terminal or turn ends, while the process that started it runs. A later watch reports only
that the agent exited; its reports stay in the
[task messages](#hear-from-an-agent).

```sh
hub agent watch EXECUTION --json --since CURSOR
```

`--since` also accepts a milestone `id`. Without `--since`, the feed starts
now, with any prompt that is still open shown first.

### Read what the agent writes

Between tool calls, an agent often writes a sentence about what it found or
will do next. To follow that text from a Claude Code terminal, name
`agent.message` with the other milestones you want:

```sh
hub agent watch EXECUTION --json --events agent.message,agent.needs_input,agent.report
```

```text
{"type":"agent.message","id":"agent.message:5b…","text":"The parser drops the last line. I'll add a test first.","source":"transcript","cursor":"9c….14",…}
```

Each block of text is one milestone, sent once the agent has finished writing
it. Its thinking, tool calls, tool results and subagents are left out. A resumed
conversation starts with its next message.

A watch limits messages separately from other milestones. When it catches up
on many at once, it folds the rest into a `watch.dropped` line, and reports and
prompts still come through.

Hub reads this text from the conversation Claude Code saves on your computer.
It leaves out what Claude Code saves while someone is attached. A block the
agent finishes after they detach is sent, even if it answers something they
typed. For a terminal an MCP client started, messages stay off after they
detach until they [resume capture](#from-an-mcp-client).

After `/clear` or a switch to another conversation inside the terminal, Hub
sends no more messages. A terminal started by an older Hub sends none; start
the agent again to follow its text. Other agents and `agent_run` turns send
none either; follow their reports instead.

### Wait for one moment

```sh
hub agent wait EXECUTION --json --state attention --timeout-ms 600000
```

`--state` takes `attention` (needs input, a silent terminal, or a `question` or
`blocked` report), `idle` (a settled turn), `done` (a `done` report) or `exited`; all
four by default. `--events` adds milestone types, and the terminal exiting
always ends the wait. The JSON result has the `outcome` (`reached` or
`timeout`), the `state`, the `milestone` that ended it and a `cursor` for the
next `--since`. When the agent needs input at its screen, `attach_command`
says how to answer it yourself. The timeout is 5 minutes by default, at most
one hour, and a timeout is not an error: the result reports the agent's
current state, with a `resume` command that keeps waiting. When the interactive terminal's turn state is unknown with
reason `not_observable`, the result includes `observation_hint` and
`attach_command`. Attach for a live inspection and use reports or task
changes for progress.

`agent_wait` takes the same `execution`, `states`, `events`, `since` and
`timeout_ms`. To receive progress reports as well as requests for input and the
outcome, use `events: ["agent.report"]` with `states: ["attention", "done", "exited"]`.
To continue after a milestone, pass the returned `cursor` as `since`. On timeout,
call the tool with the arguments in `next`, which already include the cursor.
When the call carries a progress token, each milestone also arrives as a
progress notification. Cancelling the call only ends the wait.

| Exit status | `watch` and `wait` |
| --- | --- |
| 0 | Ended normally |
| 1 | An error, a failed turn, or an exit after a failed turn or with a non-zero status |
| 2 | The agent needs input or its terminal went silent (`wait` only; a watch keeps going) |
| 124 | Timed out |

Every error exits 1, including an invalid or stale `--since`, so 2 always
means the agent needs attention. Task text and messages in a milestone are cut
to 1000 characters; read the task or the terminal for the rest. A terminal
started by an older Hub refuses with `agent_capability`; restart the agent with
this version to follow it.

## Stop an agent

```sh
hub agent stop AGENT -w 'acme#api'
```

Stopping marks the agent `stopped`. Where its adapter can archive host threads,
Hub archives the agent's thread first, after checking that the archive affects
no other thread. No adapter archives today, so the result says the host thread
remains; close it in the host. Stopping an agent never stops the workspace's
processes or other agents, and removing a workspace never archives threads.

To end only the current turn and keep the conversation,
[interrupt it](#interrupt-a-turn) instead.

For a live terminal listed by `agent list`, stop its exact execution:

```sh
hub process stop --execution EXECUTION
```

This works from any session or terminal of the same user in the project, so
you can stop an agent whose starting session you no longer have.

`agent_stop` with an execution ID stops the terminal directly only on the MCP
connection that started it, whether you pass one ID in `agent` or several in
`agents`. Other connections, calls with host request
controls and `hub agent stop` stop nothing: they return `agent_terminal_stop`
with the project-scoped `stop_command` and `stop_tool` for `process_stop`. Follow the process stop confirmation if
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
| `workspace_artifacts` | Hub couldn't prepare the [folder for handoff files](#keep-files-an-agent-hands-over). Correct the folder the message names, then start the agent again |
| `agent_unavailable` | The host cannot be reached or replied in a way Hub cannot use |
| `agent_not_found` | The workspace has no agent with that ID |
| `agent_terminal_stop` | The ID is a live agent terminal. Use the returned `process_stop` action |
| `agent_workspace` | The host thread is not in this workspace's checkout |
| `agent_unverified` | The agent's thread or host could not be verified |
| `agent_bound` | The host thread already belongs to an agent of another workspace |
| `agent_refused` | The host refused the request |
| `agent_busy` | Another request on this agent is in progress, or an agent terminal is not waiting for input (see its `state`) |
| `agent_terminal_owner` | Only the MCP session that started this terminal can message, interrupt or answer it. Attach to it instead |
| `agent_question_missing` | The terminal shows no question that Hub can read; nothing was sent |
| `agent_question_changed` | The terminal shows another question; nothing was sent. The error includes it |
| `agent_question_unsupported` | The question takes several options, or two of its options read alike; attach to answer it |
| `agent_answer_unconfirmed` | The option was never highlighted, so nothing was submitted. Read the terminal, then try again or attach |
| `agent_input_config` | The launched workspace's configuration is invalid; fix it before sending input at a question or approval prompt |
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
`agent_terminal_read`, follow reports with `agent_wait`, end its turn with
`agent_interrupt`, answer its question with `agent_answer` and stop its
execution with `process_stop`. See [AI agents (MCP)](mcp.md).
