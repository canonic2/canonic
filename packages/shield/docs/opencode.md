# Connect OpenCode

Shield checks tool calls in OpenCode 1 and OpenCode 2 through one plugin, which
works with whichever version you run. It is verified on OpenCode 1.19.6 and
2.6.7. Shield does not select OpenCode just because it is installed.

From an initialized project, run:

```sh
shield mcp setup --agent opencode
```

Confirm the proposed files, then restart OpenCode. Setup writes
`.opencode/plugins/shield.js` and adds Shield under `mcp` in `opencode.json`,
which both versions read. It keeps your other plugins, servers and settings,
including an OpenCode 2 `mcp.servers` map, and refuses to overwrite Shield files
you edited. If `mcp.servers` already has a server named `shield`, rename or
remove it first, because OpenCode 2 would use it instead. Remove it with `shield mcp setup --remove --agent opencode`.

In a project where Hub sets up your agents, select OpenCode in Hub before you
connect Shield, so that Shield includes its plugin:

1. Run `hub setup`, naming every agent you use, such as
   `hub setup --agent claude --agent opencode`.
2. Run `shield mcp setup --agent hub`.
3. Run `hub setup`, then restart OpenCode.

If Shield was already connected to Hub when you added OpenCode, Hub publishes
only Shield's MCP connection, which does not check tool calls, and says so. Run
`shield mcp setup --agent opencode` to add the plugin. `shield doctor` reports
`mcp_only_integrations` while it is missing.

If you set Shield up before it supported OpenCode 2, run the same setup command
again. The plugin installed earlier does not run in OpenCode 2. To move a direct
setup to Hub, update it this way first.

## How each decision is handled

| Shield decision | OpenCode 2 | OpenCode 1 |
| --- | --- | --- |
| Allow | Runs, unless OpenCode's own permissions ask or deny | Same |
| Ask | OpenCode asks you | Refused, since OpenCode 1 can't ask |
| Deny | Refused, and the agent sees the reason | Refused, and the agent sees the reason |

A call that no rule covers follows OpenCode's own permissions. OpenCode 2 allows
nearly everything by default, so add an Ask or Deny rule for anything you want
stopped. Web pages are the exception: Shield refuses a site your rules don't
cover and tells the agent how to propose a rule for it.

In OpenCode 2:

- `opencode run` can't show a prompt, so it rejects a call that needs one.
- `--auto` approves prompts for you, including Shield's. Calls Shield denies are
  still refused.
- A call OpenCode's own `permissions` deny stays denied, whatever Shield says.

In OpenCode 1, projects that still use a legacy policy have a standing mode,
`default_mode.opencode`, which starts as `deny-asks`. Setup shows it for review
and later setups keep your choice. A [session mode](session-modes.md) overrides
it for one conversation.

Approving a tool call does not approve a change to Shield's policy. Those use a
separate review in your terminal.

## What Shield checks

Shield checks shell commands, file reads and writes, searches, and web fetches
and searches. In OpenCode 2 it also checks the calls subagents make, and the
files and web pages that other tools report before using them, such as `patch`,
image generation and scripts run with `execute`.

These follow OpenCode's own permissions:

- Calls to other MCP servers in OpenCode 2. Shield's MCP rules, including Deny,
  don't apply to them. To block a tool, deny `<server>_<tool>` under
  `permissions` in `opencode.json`. OpenCode 1 refuses these calls while Shield
  is connected.
- What OpenCode 2 tools do inside OpenCode, such as asking you a question, loading
  a skill or starting a session.

OpenCode 1 also refuses tools Shield doesn't recognize, including `apply_patch`
and `multiedit`.

Shell commands start in a shell that reads your startup files, so Shield can't
be certain what an alias or function in them does.

Shield fixes the arguments it checked. If another plugin changes them
afterwards, the call fails.

## Check that the plugin loaded

If Shield can't start, times out or returns an invalid answer, the plugin
refuses the call. If OpenCode can't load the plugin at all, calls run without
Shield and OpenCode only writes a warning to its log. After setup, ask the agent
to do something a rule denies and confirm it is refused.

If every call is refused after setup, OpenCode 2 may be using an older Shield.
Its terminal runs tools in a background service that keeps the `PATH` it started
with. Upgrade Shield, then run `opencode service restart` from a terminal where
`shield --version` shows the new version. Restarting ends work in other open
OpenCode sessions.

History recorded after a call is optional and can't undo the call. Shield can
use temporary folders here, but it does not discover OpenCode's skill folders
or session output.
