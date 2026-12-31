# Changelog

## 0.98.0

- Create, show and remove managed workspaces of Git repositories that use the SHA-256 object format, from a local revision or a fetched remote base. Hub refuses a full commit ID whose length doesn't match the repository's object format, and a refusal for a shallow repository names only its shallow history.
- On macOS and Linux, attaching a Git worktree of a project that uses Shield with `hub workspace attach` or `workspace_attach` also sets up Shield there, so agents can start in it. Hub adds only the Shield integration you approved for new workspaces, never edits an existing agent file, and leaves a worktree with its own Hub setup alone. If Shield isn't working there yet, the result names the command to run next.
- Agents working in a project get directory access to the Git worktrees you attached to it, as they do to the workspaces Hub created. Shield 0.97.0 and earlier still treat those worktrees as outside the project.
- Project state moves to format 25 on the first command that changes it. Reconnect MCP sessions still running an older Hub.

## 0.97.0

- Update Hub in place with `hub update`, which checks for the latest stable release, verifies its checksum and signature against the pinned release key, and preserves installation receipts. Use `hub update --check` (with optional `--json`) to check without installing.
- When removing several workspaces with `hub workspace remove` or `workspace_remove`, Hub checks them in parallel, skips blocked or missing workspaces while removing the eligible ones, and reports results in input order (under `workspaces` and `skipped` in `--json`). Separate ready Gate worktrees are also checked and removed in parallel instead of queueing behind busy ones.
- Speed up Gate workspace removal by reusing the latest live preview before confirmed removal, planning repository branches in parallel with fewer Git calls, and backing off deletion polling.
- Relayed `agent_run` turns now support Claude Code `AskUserQuestion` prompts and Antigravity questions (including withdrawn questions), report Codex `async_questions` and `mcp_startup_failures` (with `needs_sign_in`), and explain early Claude Code exits from usage limits (with `usage_reset_ms`) or root permission-bypass refusals. Traces also record Codex child-agent outcomes when native history reports how a child ended.
- Ordinary Git checkouts now catch branch-namespace conflicts (such as `feature` and `feature/login`) before fetching, retry an interrupted remote read once within its deadline, and refuse removal with `checkout_in_progress` (even with `--discard-changes`) while a Git operation or write lock remains in progress.
- Process recovery leaves generations owned by another active controller untouched (`controller_active`), and `hub doctor --json` reports `cli_status` (`detected`, `missing`, `not_executable`, `unverified`, or `no_command`) for each known coding agent.

## 0.96.0

- Breaking change: hosted Hub Proxy connectors now require a customer controlled HTTPS hostname, a local certificate and key, and one explicitly selected service. The foreground Unix CLI terminates sender TLS in the local Hub process. Hosted MCP connector setup asks the user to use this CLI. Existing hosted proxy connections need migration and a matching edge deployment before use.
- Breaking change: move each personal `mcp.<id>` override from `.hub/local/config.yml` into `.hub/local/mcp/<id>.yml` with `schema_version: 1`. Hub setup now presents source and target details, groups MCP servers that need the same access review, and reports invalid project tool approvals consistently.
- Improve setup previews by showing inherited values and each agent's overrides, and let users edit one personal MCP server at a time.
- In a terminal on macOS or Linux, `hub setup` runs `shield setup` for projects that use Shield, even when Hub has nothing to update, so you can answer Shield's own questions there. `hub setup --server shield` reaches the same review. MCP `setup`, `--json`, `--yes` and redirected runs never answer Shield's questions for you.
- Guided setup shows its review with an emphasized heading, one bullet per change and wrapped details. Prompts use distinct colors for the question, selected choices and keyboard shortcuts.

## 0.95.0

- Breaking change: creating or preparing a workspace now asks once in the terminal or in an MCP host's form before running undecided `after_checkout` commands, and saves the answer under `~/.hub/` for each command, working directory and sandbox. Without a terminal or host form, creation stops with `hook_approval_required` instead of skipping the commands. Run `hub hook approve` to review or change answers, or set `hooks.allow_commands: true` in `hub.local.yml`.
- `after_checkout` and `before_remove` commands can run for up to 15 minutes (`after_checkout` defaults to 5 minutes), and preparation progress names the running hook.
- Copied dependency folders (`node_modules`, `.venv`, `venv`, `vendor` and `Pods`) report that an install is needed and name the lockfile when the new checkout's lockfile differs from the copy source's.
- Recreate one member of a running Compose group with `hub process recreate` or MCP `process_recreate` to apply changed settings or pick up a rebuilt image while leaving other members, named volumes and one-shot jobs untouched.
- Compose groups run their command dependencies before checking bind mount sources those commands can create, and accept literal container `hostname` values while refusing templates and invalid names.
- Project state moves to format 24 on first use, and MCP sessions follow MCP `2026-07-28` over worker protocol version 4. Reconnect MCP sessions still running an older Hub.
- Interactive CLI views and prompts use shared terminal styling for headings, labels, status text and choice rows while keeping JSON and machine output plain.
- Workspace removal polls return `kept_branches` consistently from the saved removal result, and sessions refusing a background manager handoff read the request before closing so the manager receives the refusal instead of a broken pipe.

## 0.94.0

- Breaking change: `workspace_list` and `hub workspace list --json` return compact summaries with each workspace's identity, checkout path, branch, creation time, runtime state, task summary and preparation outcome. Pass `details: true` or `--details` for full records, or use `workspace show` for one workspace.
- Follow what a Claude Code agent writes between tool calls by naming the new `agent.message` milestone, as in `hub agent watch EXECUTION --json --events agent.message,agent.report`. `hub agent wait` and `agent_wait` accept it too. Output without it stays the same.
- Recognize the end of a Claude Code turn when Claude Code doesn't redraw its mode line, as 2.1.358 does in auto mode. Waits used to run to their timeout with `unrecognized_screen`.
- Report Claude Code permission prompts while the tool call above them blinks, and don't take a pause in a streamed answer for the end of a turn. Messages refuse while the input box holds a draft or a shell command.
- With `permissions.authority: shield`, the tool decisions in your MCP definitions apply through Shield in Claude Code, Codex, Antigravity CLI and Copilot CLI. `hub setup` asks you to confirm new or looser decisions and names agents they can't reach. This needs Shield 0.94.0 or later.
- Add notes, checks and steps to a task without the revision you read: `if_revision` is optional on `task_note_add`, `task_check_add` and `task_step_add`, and `--if-revision` on their commands. Pass it to keep the conflict check.
- Hub generates a request ID for task changes sent without one and uses it to find the outcome when a reply is lost, so a retry doesn't repeat the change.
- MCP calls with invalid arguments return the expected pattern, length or range and the property's description.
- Filter workspaces by branch with `hub workspace list --branch NAME`, or `branch` on `workspace_list`. The list now reports a ready workspace as `ready`, as `operation_show` does.
- Removing several workspaces records each removal without waiting for another one's deletion, so later ones no longer run out of time. MCP removals follow the deletion until 100 seconds after the call started, and a slow answer to the review never refuses one.
- Workspace removal no longer reports its own lock as a running shell when it deletes the workspace's record. In Gate projects it also recognizes a squash merge whose lines changed again later, and deletes the merged branch.
- On Windows, `hub setup` writes and updates agent configuration without registering a workspace, which Windows doesn't support. Existing setup records keep their approvals.
- On Windows, Hub can save its state, histories and login records, finds `git`, `gate`, `shield` and agent programs by their Windows names, and notices when a login connection closes. Connecting while an earlier Hub process is exiting no longer fails with an access error.
- On Windows, prompts accept symbols typed as Alt codes, and a pasted line break doesn't confirm them.
- Relative `PATH` entries are skipped on every platform when Hub looks for programs.

## 0.93.0

- Configure OpenCode 1 and 2 with the same project setup. Hub preserves existing OpenCode 2 server definitions and reports naming conflicts before writing changes.
- Publish the Shield integration for OpenCode 2 and verify the bundled plugin digest during setup.

## 0.92.0

- Breaking change: `hub proxy` requires TLS 1.3 with X25519MLKEM768 hybrid key exchange for the controller and edge. The hosted service supports it. If you run your own proxy, enable that group at each TLS terminator before upgrading Hub.
- End the running turn of a Claude Code or Codex terminal and keep its session with `hub agent interrupt` or `agent_interrupt`.
- See the question a Claude Code terminal asks, with its options, in `agent_wait` and `hub agent watch`, and choose one with `hub agent answer` or `agent_answer`. Permission prompts can't be answered this way, and `agent_input.block_on_prompt: true` refuses interrupts and answers at a prompt too.
- On macOS, continue the conversation of an ended Claude Code terminal with `hub agent start claude --resume EXECUTION`, or `resume` on `agent_start`.
- Close an agent terminal once its agent reports `done` and its turn settles, with `--end-on-done` or `end_on_done`.
- Read an agent terminal's screen or last lines as plain text with `hub agent read --rendered` or `--tail N`, or the same options on `agent_terminal_read`, without attaching to it.
- Follow `agent_run` turns live with `agent_wait` and `hub agent watch`, or as progress notifications on calls that carry a progress token.
- Watches print a cursor as soon as they start, and a watch or wait that stops before the agent exits returns the command that resumes it.
- Report `agent.stalled` when a working agent's terminal sends nothing for two minutes. A wait for `attention` ends on it.
- On macOS, agents that Hub starts get `HUB_ARTIFACTS_DIR`, a folder in the workspace's checkout for reports and other files that outlive their turn.
- `agent_run` declines a request it can't relay and lets the turn continue, listing it in `declined_requests`. Failed and stopped turns say why, and reaching the limit on running turns names the ones Hub can identify.
- Antigravity CLI starts in its prompting mode in projects where Shield is the permission authority, so it asks about calls Shield doesn't approve.
- New workspaces get the Codex command rules the main checkout already publishes, even when the two Shield policies differ elsewhere. Setup and workspace results pass on Shield's advice under `advisories`.
- Run a command in a folder of the checkout with `hub process exec --cwd PATH`, or `cwd` on `process_exec`.
- Confirm workspace removals and data resets by choosing Cancel or Delete instead of typing the workspace's address. Removal shows its progress and warns about processes still working in the checkout.
- Workspace removal recognizes work merged into the upstream of the source's branch after a fetch, without a pull, and names the places it searched when it keeps a branch.
- Commands no longer load the finished work of removed workspaces, which slowed them down in projects with many removals. Hub also archives what earlier removals left behind.
- Attach a moved directory again under its workspace's name to update the saved path and keep its ID, task and data.
- `--project` accepts a folder inside a project or checkout, except in commands that can create a project or that read configuration from the folder itself.
- A new branch created from the remote branch of the same name tracks it, so `git pull` and `git push` work without further setup.
- Create Git workspaces for repositories whose `.gitattributes` select no filter. Refusals for submodules and filters explain how to add a worktree and attach it instead.
- Workspace creation continues when another process moves a remote-tracking branch, preparing a workspace that is already ready succeeds, and copied files from a different revision come with a warning.
- Commands wait for a manager that is slow to take over instead of failing with `handover_timeout`, and `hub manager stop` waits up to 10 seconds for work that has already ended.
- Errors explain a `~/.hub/` path that is too long for local sockets, a project without workspaces, project state from a newer Hub, and which revision options a Gate workspace accepts.

## 0.91.0

- Breaking change: naming an unknown workspace returns `workspace_not_found`, and naming a removed one returns `workspace_removed` with its ID. Both used to return `workspace_selection`, which still covers ambiguous names and now lists every matching ID.
- Breaking change: when `workspace` is omitted, MCP tools act on the workspace whose checkout is passed as `project`, instead of the one containing the server's folder. `process_exec` follows the same rule and no longer returns `workspace_required`.
- Breaking change: MCP `workspace_create`, `workspace_attach` and `workspace_prepare` wait up to 100 seconds instead of ten minutes. A pending reply names the current step; follow it with `operation_show`.
- Project state moves to a newer format on first use. MCP sessions still running an older Hub need to reconnect.
- Create, prepare, show, remove or reset several workspaces in one command, such as `hub workspace create a b c`. `process stop`, `operation show` and `operation cancel` also take several items, and the MCP tools accept lists such as `names`, `workspaces` and `ids`. Independent items run in parallel, each reports its own result, and a removal or reset asks for one combined confirmation.
- Message Codex terminals with `agent_message` or `hub agent message` while Codex reports that it is idle. Terminals started with `hub agent start` take messages from any process of the same user; those started over MCP take them only from the session that started them.
- `hub agent show` finds a terminal by its execution ID from anywhere in the project, and shows how and why an ended one stopped. If the session that owns a running agent ends, Hub adds a `blocked` report to the task that says why the agent stopped.
- `agent_run` relays any number of questions in one turn, reports stopped runs as `cancelled`, skips progress messages over 1 MiB, and says when an agent is slow to open its session.
- On macOS, Hub trusts the checkouts it creates when it launches Antigravity CLI or Gemini CLI, so they don't stop at a folder trust question. A saved Gemini refusal still applies. Read the hooks and MCP servers on a branch you don't trust before starting these agents on it.
- Refuse `attach`, `watch` and `wait` on `agent_run` turns, which have no terminal, and improve how Hub recognizes Claude Code's working, idle and question screens.
- Workspace removal also deletes the checked-out branch when Git's reflog shows it was created or renamed in the workspace and its commits are kept elsewhere. Reviews name each branch that will be deleted or kept.
- Removing several Gate workspaces at once queues them instead of failing with `gate_source_busy`, and a queued removal can be cancelled before deletion starts. Confirmed MCP removals and data resets return within 100 seconds with the operation to follow, and unfinished removals show as `removing`.
- Compose restart, stop and cleanup honor each container's stop grace period. `--wait-ready` restarts return the new healthy state, and errors name refused mounts, missing variables and an unwritable `/tmp`.
- A busy service that answers its readiness check late keeps its gateway route until its readiness timeout. `process list --running` includes work that is still starting.
- Fix process runs that failed because a service was stopping or had just created volumes, and cancelled Compose commands that kept running.
- Agent setup reviews stay valid when an agent rewrites unrelated user settings. User-scope login entries name the installed `hub` path, so agents started from the desktop can run it.
- `hub lint` skips ordinary directories ignored by `.gitignore`, and counts catch-all glob rules and parent instructions toward Antigravity's rules budget.
- Errors name the missing file, folder, program or terminal. A deleted working directory returns `working_directory_unavailable`, and `agent_start` reports why an agent failed to launch.

## 0.90.0

- Breaking change: `hub workspace remove` and `workspace_remove` also delete the removed-workspace record (goal, plan, notes, results and agents) once the checkout and data are gone, including with `--no-wait`. Add `--keep record`, or `keep: ["record"]` over MCP, to keep it. Keeping the checkout or data, a partial removal and a removal from inside the workspace still keep the record.
- Breaking change: `agent_message` can answer recognized question and approval prompts in a Claude Code terminal by default. Set `agent_input.block_on_prompt: true` in `hub.yml` or `hub.local.yml` to refuse messages at those prompts.
- See where agent tokens and time go with `hub report summary`, `hub report compare` and `hub report benchmark`, also available as `report_summary`, `report_compare` and `report_benchmark`. Group and filter by agent, model, skill, role, category or time, and use `benchmark --check` to exit 1 when a group regresses.
- `hub report export` writes runs as CSV, JSONL or Markdown, without prompts, responses or native session IDs.
- Run reports add token counts that are comparable across agents, beside the raw counters. A Claude turn that ends without a result keeps the usage streamed so far, with `partial` coverage.
- Choose which Hub MCP tools ask before running with `approvals` in the project's shared agent configuration (`config.yml`): `ask` reviews each call, and `allow` turns off a tool's own review. `setup` and calls that may end the agent's own session always ask. Reconnect the Hub MCP server after changing it.
- Workspace removal deletes squash- and rebase-merged branches even after the target branch changed the same lines again. Custom Git merge drivers can no longer make unmerged work look merged.
- Workspace removal continues when a retained volume's Docker engine cannot be reached, reports the error and a retry if the volume could not be deleted, and lists branches it kept under `kept_branches`. It no longer asks for a second review when stopping services only deleted files the review already listed.
- On macOS, trace hooks add less delay to agent sessions in projects with a long history, and stop waiting for a busy trace store after 2 seconds.
- A task that fails its integrity check now names the check, the file and both values.

## 0.89.0

- `hub workspace create` and `workspace_create` accept a branch, pull request or task instead of a name: a local or remote branch, a GitHub pull request or issue URL, `owner/repo#number`, or a full Trello card URL. Hub derives the workspace name and branch from the reference, checks out a pull request's head (including fork pull requests), and uses an issue's title and URL as the task goal and description. Explicit `--branch`, revision, goal and description options still take precedence. GitHub references need an authenticated `gh` and one matching project remote.
- Gate-backed workspace creation and removal no longer fail with `gate_timeout` while other workspaces are being created or removed in the same project. Each Gate call now waits its turn, with a 60-minute deadline that only ends a call that hangs.
- Recovering an interrupted process now releases its ports reliably.

## 0.88.0

- Breaking change: plain `hub setup` reuses the checkout's saved agent selection. Use `hub setup --select` to reopen the picker. Removing integrations saves an empty selection so repeat setup leaves them disconnected.
- Breaking change: finite commands, recorded execs, shells, agent turns and Compose build, pull and lifecycle operations no longer stop at implicit time limits. Set `timeout_ms`, `--timeout-ms` or Compose `startup_timeout_ms` where you need a deadline. Readiness windows retain their own limits.
- Setup groups restoration of missing project MCP, hook and settings files into one review, offers to restore missing owned keys, and preserves edited settings. Healthy MCP setup repeats return `state: unchanged`; request `compact: false` for a summary or `setup_preview` with `details: true` for the inventory.
- Agents can start while optional integrations need repair. Hub tries to restore the project's reviewed configuration in managed workspaces, preserves agent choices, and reports outstanding work in workspace details. Claude Code keeps other reviewed servers when one connection changes; when settings cannot be verified, it starts with user settings and no project MCP servers for that session.
- Required Shield enforcement is checked for the checkout being launched, including before checkout hooks run. Hub reports a repair action for that checkout and respects explicitly disabled enforcement.
- Claude Code uses host-default permissions when local or managed settings suppress Shield's project hooks. Agent results report the settings layer, file and setting or read error under `permission_mode_detail`.
- MCP Tasks do not expire while work is running and remain readable for one hour after settling. When all 32 retained handles are occupied, a new Task replaces the oldest settled one; if all are running, the call waits for capacity through a retryable error.
- Agent wait timeouts include the current prompt excerpt and terminal cursor when available, so callers can inspect an unresolved request before answering.

## 0.87.0

- Breaking change: the macOS downloads require macOS 15 or later.
- Agents working in one checkout can now reach the project's other checkouts that Hub created. Hub lists the project root and its live sibling workspaces in each agent's directory-access setting (Claude Code, Codex, Gemini CLI and OpenCode), or hands them to Shield when Shield manages the checkout. It keeps the list current through setup, workspace creation and removal, and before an agent starts or resumes. Hub writes these folders only into settings files Git ignores, and reports an agent as skipped, with the step to take, when the file would be committed.
- `hub setup` now publishes MCP servers with Hub-owned logins to every agent, not only Claude Code and Codex. Agents without a headers helper, such as Antigravity CLI, Gemini CLI and Copilot CLI, get a stdio entry, `hub mcp auth relay`, that starts Hub's credential manager and reuses a login made once from Claude Code or Codex. Claude Code and Copilot CLI can't both use a Hub-owned server in one project, because they share `.mcp.json`; select one.
- `agent_run` relays up to 64 approvals and questions per call to clients without Tasks support, instead of stopping after eight.
- The MCP connection that started an agent terminal can stop it with `agent_stop` and the execution ID.
- `agent_show` reports `turn_state` (`idle`, `working`, `attention` or `unknown`) when Hub can observe the screen, with `turn_state_reason` for gaps such as paused capture.
- In an attached agent terminal, press Ctrl+^ (Ctrl+Shift+6 on a US keyboard) to detach and share future output in one step. After a plain detach, `agent_terminal_read` includes the `resume_capture_command`.
- Replayed `agent.needs_input` milestones carry `resolved: true` once the prompt no longer needs attention. For a finished execution, `agent_not_found` includes its state and how to read its terminal from the original connection.
- `hub workspace remove` also deletes a created branch whose changes a fetched remote default, such as `origin/HEAD`, already holds through a squash or rebase merge.

## 0.86.0

- Breaking change: on macOS, Claude Code launches now stop with a setup or repair action when the checkout requires Shield but its hooks or enforcement are not ready. Hub tries routine Shield setup once when hooks are in place; disabled enforcement stays disabled. Finish the reported action before retrying.
- Breaking change: `hub workspace create` and `hub workspace prepare` now always use the project's background manager. Ctrl+C stops waiting and leaves creation running. Checkout hooks use the manager's environment; use absolute tool paths or restart an idle manager from the desired terminal if a hook cannot find a tool.
- `agent_run` works with ordinary MCP clients again. Clients declaring Tasks support keep Task handles; other clients receive the result directly and answer supported approvals through native elicitation or typed input rounds. Both paths use the same supervised agent adapters.
- `hub setup` reports `review_required` instead of `setup_required` when Shield already works in the folder and its setup stopped, usually for changes you need to review. The setup summary also shows Shield's error code and message.
- Creating several workspaces at once from terminals no longer fails with `project_busy`. Hub prepares up to eight checkouts side by side and serializes Git worktree additions within each repository to avoid configuration lock conflicts between its own creations.
- New managed checkouts inherit Hub's built-in trace callbacks when the project's approved Hub registration is unchanged, and receive Shield setup after agent configuration is published.
- Shield readiness reports preserve the policy failure and project-bound repair action. A setup preview with no Hub changes also shows any unfinished Shield step.
- Setup errors now identify an inaccessible OS home directory. Dry runs treat missing optional agent and configuration folders as empty without creating them.

## 0.85.0

- On macOS, where Hub publishes Codex hooks, `hub agent start`, `agent_start`, and `agent_run` now approve every enabled Codex hook for that launch, including hooks you changed or added yourself. Disable any hook you don’t want to run in Codex before launching. Folder trust still applies.
- If an older manager blocks a Codex launch, Hub now tells you to let its work finish or run `hub manager drain` before retrying.
- When Claude Code and Copilot CLI need incompatible entries in the same `.mcp.json`, `hub setup` identifies the conflict and explains which agents to select separately.
- On macOS and Linux, starting a background manager no longer leaves callers waiting for piped output until the manager exits.
- Hub now sends completed MCP replies as soon as blocked output resumes, without waiting for another request.
- Both Windows downloads now include signed Hub executables.
- `cargo xtask install` now uses company signing by default when configured on macOS or Linux. Use `--unsigned` to opt out of company signing.
- Set `CANONIC_DEV_VERSION` to give a local build its own version without editing the Cargo manifest.

## 0.84.0

- Breaking change: `hub agent start` now attaches your terminal by default and returns the agent's exit status. Add `--background` to scripts using JSON output or redirected input/output. Press Ctrl+] to detach; MCP `agent_start` continues to start agents in the background.
- Inspect retained agent traces across workspaces with `hub trace list`, `hub trace show`, `trace_list`, and `trace_show`. Tag launches, filter observed skills and tools, and configure retention or opt out with `tracing.disabled`.
- On macOS, `hub setup` publishes Claude Code and Codex trace callbacks. Traces retain observed metadata and available usage counters with coverage markers; prompts, tool arguments, results, and raw transcripts are not retained.
- Run Gemini CLI as a first-class agent, including foreground ACP turns, resumable follow-ups, and run reports. Report filtering accepts agent IDs independently of the supported launch adapters.
- Publish native skills for Gemini CLI, Antigravity, GitHub Copilot CLI, OpenCode, and Cursor through `hub setup`.
- Publish Shield's OpenCode V1 enforcement plugin alongside its MCP connection when Shield's Hub definition declares the plugin hook, and support Gemini and GitHub Copilot CLI prompt hooks.
- Use the shared MCP setup workflow for consistent flag validation, mutually exclusive connection routes, and clearer setup labels.
- Prepare Claude Code profile trust for relayed turns as well as terminal launches, and clean up the deleted checkout's profile record during workspace removal.
- Preserve the `checkout_changed` refusal when retrying workspace removal after a checkout changes.

## 0.83.0

- Breaking change: `agent_run` now requires MCP Tasks support and returns a protocol Task handle instead of waiting inline. Retrieve the final result with `tasks/get` and reconnect Hub MCP clients after upgrading.
- Added Antigravity CLI (`agy`), GitHub Copilot CLI (`copilot-cli`), and OpenCode (`opencode`) as Hub sub-agents with ACP foreground `agent_run` relay and run-report support, including provider-qualified model IDs.
- Record opt-in foreground agent run reports with native timing and token usage, link reports to tasks, and inspect or delete them through Hub's report commands and MCP tools.
- Added the offline `hub lint` command and read-only `lint` MCP tool to validate agent rules, skills, and definitions against host budgets, schemas, and links.
- `hub setup` and managed workspace creation now run Shield setup automatically in projects that use Shield, reporting live Shield readiness and recovery steps alongside `agent_setup`.
- Hub now starts Claude Code sessions and `agent_run` turns in `--permission-mode auto` when Shield enforces the checkout with active hooks, and reports `permission_mode` and `permission_mode_reason` in agent listings and details.
- Hub now preserves Codex MCP tool approval settings written by another authority such as Shield instead of reporting drift or dropping them during setup.
- Publish GitHub Copilot CLI hooks through `hub setup` with Claude Code coexistence checks.
- Expanded native OAuth support to Gemini, Qwen, Kiro, and Kilo, reported host-unsupported implicit servers in `servers_skipped`, and reopened the interactive `hub setup` picker.
- Observe Codex OSC 7501 terminal state and verify prompt delivery in Codex agent terminals.
- Keep workspace removal inventory digests stable across `PATH` differences and archived generation history, and negotiate inventory compatibility before cleaning up against an older manager.
- Added `cargo xtask install --company-signed` for verified company-signed source installs on macOS and Linux, and enabled Developer ID signing and Apple notarization for hosted macOS releases.

## 0.81.0

- The Hub MCP tool `agent_run_relay` is now `agent_run`. Finish pending relayed turns and Codex follow-ups, update callers and per-tool permissions, then reconnect the Hub MCP client.
- Run a command across a project's registered workspaces with `hub process exec --all-workspaces`. Use `--dry-run` to preview the selection or `--jobs` to run commands in parallel.
- See why agent setup was withheld or which configuration needs repair in `hub workspace show`. The command reflects the checkout's current setup after a repair.
- When `hub setup` encounters an ownership conflict, it identifies the entry and file and gives recovery instructions for that conflict.
- Hub keeps Claude Code relay helpers supervised when they move to another process group during startup.
- `agent_message`, `hub agent watch`, and `agent_wait` recognize a busy Claude Code terminal as `working`. Wait for the terminal to become idle with `agent_wait` or leave a task note with `task_note_add`.
- On macOS, non-PTY `hub process exec` follows descendants across process groups and sessions, so runners such as `cargo nextest` can finish and return their own exit status. Hub stops any remaining descendants when the command ends.
- Compose groups keep running through brief Docker engine stalls. Routes pause during the outage and resume once Hub confirms the group is healthy.
- Workspace removal rechecks its reviewed inventory before stopping work. Removal and data reset report blocking executions and how to proceed.
- Remove a workspace whose checkout preparation failed or was refused to free its name and destination. The removal review lists only resources Hub can verify it created.

## 0.80.0

- Hub-started agents now follow the checkout’s Shield project policy and the host’s permission settings. Remove `--shield-mode` from CLI scripts and `shield_mode` from MCP calls. Reconnect existing Hub MCP sessions after upgrading.
- Hub keeps Codex relay helpers supervised when they move to another process group. If an agent fails during startup, `agent_run_relay` reports the recorded failure and execution ID, with the exit code when available.
- Hub updates existing macOS Keychain credentials in place and clears stale credential fragments during logout, even when the old token data cannot be read. Unlock the login Keychain before retrying a logout that failed while it was locked.
- Fix a race where a Hub client checking whether a manager was running could interfere with that manager starting at the same time.

## 0.79.0

- Start prompted Claude Code agents in interactive terminals that load the workspace's project instructions, skills, hooks, and approved MCP servers.
- Use `agent_run_relay` on macOS to answer supported prompts and approvals from a Claude Code or Codex workspace agent in the MCP client that started it. Resume a Codex conversation with the returned token.
- Find live Claude Code and Codex terminals with `hub agent list`, inspect them by execution ID, and use the returned commands to attach or stop them.
- When Shield enforcement is enabled, supported agent launches default to `deny-asks` so unattended work can continue when Shield would otherwise ask for approval.
- Apply Hub's commit and pull request attribution settings to Claude Code during setup, including in new managed workspaces.
- See which native settings `hub setup` will configure, including previews that contain several kinds of changes.
- Get the operating system error and recovery guidance when a Hub CLI request cannot reach the project manager.
- Reconnect existing Hub MCP sessions after upgrading. If a running credential manager defers its handover, drain it with `hub mcp auth manager drain` so the new version can take over.

## 0.78.1

- Gate checkout timeout errors now identify the operation, elapsed time, and deadline. Workspace removal errors distinguish preview from confirmation and include recovery guidance.
- The installation guide now includes one-line commands for installing and updating Hub on macOS, Linux, and Windows.

## 0.78.0

- Download Hub for macOS, Windows, and Linux on x64 and ARM64. Linux downloads include Cosign signature bundles.
- Use macOS for running workspace services and commands with `hub process run`.
- Launch local coding agents from the CLI, run reviewed Claude Code turns, and reuse reviewed agent setup in new checkouts.
- Follow workspace agents with `hub agent watch` or wait for completion. Agents can report progress, questions, and blockers to the session that started them.
- Send another prompt to a Claude Code terminal your MCP session started when the agent is waiting for input.
- Update running macOS workspace managers after installing a newer Hub build, with status reporting when a handover is deferred.
- Keep compatible MCP sessions connected across worker and bundled guide updates, and reconnect when tool schemas change.
- Follow prompted Claude Code sessions in the agent terminal and find live terminals in the agent list.
- Validate checkout ownership during agent launches and process execution.
- Task work status has been removed. Integrations that read or write the field should remove that dependency.
- Fix `hub mcp serve` from an installed Hub exiting before it starts with "invalid or incompatible MCP worker contract".
- Fix new workspaces being refused while a few shells were open, and work being refused after long use with `operation_capacity`, `workspace_limit` or `journal_limit`. Hub now queues the work instead.
- Fix workspace creation failing when several `checkout.copy` patterns match the same path. Each path is copied once.
- Fix `hub mcp auth headers` failing with "Incompatible or foreign auth handover record" while the credential manager was stopped. Hub now moves an unreadable record aside and starts the manager, and its refusals name the file and the recovery.
- Fix `hub setup` refusing agent configuration folders that hold OS metadata files such as `.DS_Store`, `._*`, `Thumbs.db` or `desktop.ini`. Hub now skips them.
- Fix a command sent while automatic recovery was running being skipped, which left an escaped process's records waiting for the timed retry instead of settling on that command.

## 0.67.0

The first published Hub release, with CLI archives for macOS on Apple silicon and Intel.

- Create a separate checkout for each coding task as an ordinary Git worktree or a combined Gate worktree, or attach an existing directory, and remove it again with a reviewed inventory.
- Keep a goal, steps, checks and notes for each workspace through `hub task`, with revisions, history and import/export.
- Declare services and finite commands in `hub.yml` and run them on demand on macOS with `hub process run`, with named loopback ports, logs, status, Docker Compose groups and an optional browser gateway.
- Start and follow coding agents in a workspace with `hub agent`.
- Set up project MCP servers, skills and agent settings with `hub setup`, including the agent configuration for each new managed checkout, and share supported remote MCP logins through Hub's local credential manager.
- Use every workspace, task, process and agent operation from the `hub` CLI or its MCP server (`hub mcp serve`), with bundled guides through `hub docs`.
- See drain progress in `hub manager drain`, and recover saved Docker Compose operations after the Docker CLI is replaced.
