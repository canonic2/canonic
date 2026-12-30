# Agent Kit documentation

`canonic-agent-kit` registers your application's MCP server in coding agents'
native configuration. Your application supplies its tools and policy; the
library reviews, writes, repairs and removes only the entries it owns.

## Get started

- <a id="review-a-registration"></a>[Quick start](getting-started.md) prints a
  proposed registration for your application without changing any configuration.

## Guides

- [Integrate an OpenCode project](opencode.md) covers settings, policy,
  permissions, command routing, skills and server operations.

- [Integrate coding agents](coding-agents.md) covers CLI turns, tool approvals,
  workspace settings and subagent tracking.

- [Manage agent conversations](conversations.md) covers multiplexed ACP,
  native observations, portable context, parallel tasks, direct model requests
  and OpenCode server operations.

- [Host agents, plugins and workflows](hosting.md) covers native ACP
  commands, OS guards, plugin execution and recovery after a restart.

- [Model sessions](sessions.md) covers direct Messages destinations and
  native Claude Code turns with client-owned tools.

- [Connect models, client tools and MCP servers](gateway.md) covers provider
  translation, MCP discovery and tool routing, custom hosts and catalog checks.

- <a id="integrate-your-server"></a>[Set up your server](server-setup.md) shows
  how to add guided setup to your application, choose tool approvals, publish a
  prompt hook, and review or apply a plan yourself.
- <a id="encode-entries-and-hooks-yourself"></a>[Read and write agent files](agent-files.md)
  covers the encoders, Claude Code's state file, document edits and storage for
  an application that owns its own setup workflow.

## Reference

- [Supported agents](server-setup.md#supported-agents) lists the agents and
  scopes setup covers.
- [Changelog](../CHANGELOG.md) lists what changed in each version.

Run `cargo doc --open -p canonic-agent-kit` in your application for exact
signatures.
