# Hub documentation

Hub gives each coding task its own checkout and goal. Start the services
you need for one workspace, switch to another task, then return to the
first checkout and pick up where you left off.

[Learn Hub](getting-started.md) · [CLI reference](cli.md) · [Troubleshooting](troubleshooting.md)

## Get started

- [Your first Hub workspace](getting-started.md) creates a Git worktree
  for one task and verifies its checkout and saved goal.
- [Run your first service](run-a-service.md) serves an HTML page on a
  workspace port, then walks through finding the address, reading logs,
  and stopping the service.
- [Install and update Hub](installation.md) covers source installation,
  executable locations, and updating an existing copy.

Your **project** holds the shared configuration and can have many
**workspaces**. Each workspace has one **task** and a **checkout**, the
folder where you edit its code. A **target** is a named service or command
in the project configuration. Running targets creates an **execution**
that owns the work until it finishes or you stop it.

## Work with workspaces

- [Coding workspaces](workspaces.md) covers [attaching a directory](workspaces.md#attach-a-directory),
  inspecting workspace state, and choosing what to keep when you finish.
- [Checkouts](checkouts.md) shows how to create a Git or Gate worktree, pick
  a starting revision, and bring selected ignored files into it.
- [The workspace task](task.md) shows how to record a goal, order steps, and
  capture evidence for checks.
- [Workspace hooks](hooks.md) covers optional checkout setup and how to retry
  a blocked hook.

## Run services and commands

- [Run explicit targets](processes.md) explains dependencies, readiness,
  shared services, logs, and stop behavior.
- [Commands, exec and shells](commands.md) covers one-off commands and
  interactive terminals, including output and exit status.
- [Docker Compose](compose.md) explains how to run Compose groups, retain
  named volumes, and recover blocked cleanup.
- [Browser routes](routing.md) covers stable local names through Hub's
  optional gateway and Traefik.
- [Hosted development proxy](proxy.md) covers signing in, attaching a
  workspace, and exposing public routes.
- [Process secrets](process-secrets.md) explains how to supply protected
  launch-time inputs.
- [Write guard](sandbox.md) explains the opt-in macOS restrictions on where
  workspace programs can write.
- [Representative stack](stacks.md) walks through running a Rust, PHP, and
  Compose stack in two workspaces.

## Connect agents and integrations

- [Agent configuration](agent-configuration.md) shows how to share MCP
  definitions and publish them to your agents with `hub setup`.
- [Agents in a workspace](agents.md) covers starting agents, sending messages,
  reading terminal output, and stopping work.
- [Hub MCP tools](mcp.md) explains how agents use Hub, including execution
  ownership and confirmation.
- [Managed MCP logins](mcp-sessions.md) shows how agents share a remote
  integration's OAuth login.
- [MCP app creation](create-app.md) walks through reviewing and creating a
  Slack app.
- [Skills](skills.md) explains how to share project skills and keep personal
  overrides private.
- [Workflow plugins](plugins/README.md) explains how to select and configure
  an optional integration.
- [Spec Kit](plugins/speckit.md) shows how to bind features and run native
  Spec Kit workflows.

## Reference

- [CLI reference](cli.md) lists common commands and explains project and
  workspace selection and JSON results.
- [Project configuration](configuration.md) lists the `hub.yml` keys,
  local overrides, and validation commands.
- [Paged results](pagination.md) explains limits, cursors, and how to read
  complete results.
- [Development](development.md) covers building Hub and running focused checks.

## Troubleshooting

- [Troubleshoot Hub](troubleshooting.md) starts with common symptoms and
  shows how to diagnose a previous execution that blocks startup.
- [After a crash or interruption](workspaces.md#after-a-crash-or-interruption)
  explains what Hub automatically reconciles and when it needs action.
- [Blocked process cleanup](processes.md#when-cleanup-is-blocked) explains
  operation diagnostics, retries, and reviewed release.
- [Moved and copied projects](workspaces.md#moved-and-copied-projects)
  explains how Hub finds moved workspaces and what project copies share.
- [Missing folders and ownership warnings](workspaces.md#missing-folders-and-ownership-warnings)
  explains how to restore the paths Hub recorded.

## Read the docs offline

`hub docs list` lists the pages bundled with your installed version.
Try `hub docs search "cleanup"` to find a topic or
`hub docs read getting-started.md` to read a page. Agents can use the
[bundled documentation tools](mcp.md#bundled-documentation).
