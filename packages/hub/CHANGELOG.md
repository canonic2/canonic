# Changelog

## 0.68.0

Hub now ships CLI archives for Linux and Windows on x64 and ARM64 beside the macOS archives. The Linux archives carry Cosign signatures. Running services and commands with `hub process run` remains macOS only.

- Let workspace agents report progress, questions, blockers and completion back to the session that started them with `agent_report` and `hub agent report`. Reports appear in `hub task show --section messages` and notify the starting MCP connection.
- Send a new prompt to a Claude Code terminal your MCP session started with `agent_message`. Hub delivers it only while the agent is waiting for input, and otherwise refuses with `agent_busy`.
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
