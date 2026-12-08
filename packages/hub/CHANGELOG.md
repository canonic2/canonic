# Changelog

## Unreleased

- Hub keeps Claude Code relay helpers supervised when they move to another process group during startup.
- `agent_message` to a Claude Code terminal that is running a turn now refuses with state `working` instead of `unknown`, and the refusal says to wait for it to be idle with `agent_wait` or leave a task note with `task_note_add`. `hub agent watch` and `agent_wait` report such a turn as working instead of an unrecognized screen.
- The Hub MCP tool `agent_run_relay` is now `agent_run`. Update callers and per-tool permissions, then reconnect the Hub MCP client. Finish pending relayed turns and Codex follow-ups before reconnecting.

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
