# Changelog

## 0.67.1

- Fix `hub mcp serve` from an installed Hub exiting before it starts with "invalid or incompatible MCP worker contract". The MCP frontend now sizes itself from the server's request lanes.

## 0.67.0

The first published Hub release, with CLI archives for macOS on Apple silicon and Intel.

- Create a separate checkout for each coding task as an ordinary Git worktree or a combined Gate worktree, or attach an existing directory, and remove it again with a reviewed inventory.
- Keep a goal, steps, checks and notes for each workspace through `hub task`, with revisions, history and import/export.
- Declare services and finite commands in `hub.yml` and run them on demand on macOS with `hub process run`, with named loopback ports, logs, status, Docker Compose groups and an optional browser gateway.
- Start and follow coding agents in a workspace with `hub agent`.
- Set up project MCP servers, skills and agent settings with `hub setup`, including the agent configuration for each new managed checkout, and share supported remote MCP logins through Hub's local credential manager.
- Use every workspace, task, process and agent operation from the `hub` CLI or its MCP server (`hub mcp serve`), with bundled guides through `hub docs`.
- See drain progress in `hub manager drain`, and recover saved Docker Compose operations after the Docker CLI is replaced.
