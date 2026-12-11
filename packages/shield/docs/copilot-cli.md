# Connect Copilot CLI

Copilot is opt-in; onboarding does not preselect it from executable discovery.
From an initialized Shield project, run:

```sh
shield mcp setup --agent copilot-cli
```

Review and confirm setup, then restart Copilot in the project root and accept
its folder-trust prompt. Shield writes `.github/hooks/shield.json` and adds its
server to `.mcp.json`. It preserves unrelated callbacks and servers. Check the
installation with `shield doctor`; remove it with
`shield mcp setup --remove --agent copilot-cli`.

For a Hub-managed project, remove any direct Copilot installation with
`shield mcp setup --remove --agent copilot-cli` before switching publishers. Run
`shield mcp setup --agent hub` to prepare Shield's definition, then run
`hub setup` and select `copilot-cli`. Hub writes the project hooks and MCP
entry. Use Hub to update, repair or remove those entries. Restart Copilot and
check coverage with `shield doctor`.

Copilot CLI and VS Code Copilot use separate Shield integrations. These
instructions apply to the CLI. For a plain folder without Git metadata,
starting Copilot in a child directory does not load the parent hook file.
Start in the configured project root.
Copilot also loads hooks from repository Claude settings. Direct Shield setup
refuses incompatible Shield callbacks in those settings or in known Copilot
user settings. Hub refuses project publication when Copilot and Claude hooks
would remain active in the same project. Use a separate trusted checkout
or profile, or withdraw the competing hooks before switching. Removing Copilot
hooks remains available. Complete plugin and managed-source coexistence is
unverified.

The integration checks shell commands, absolute file reads/writes and
directory searches against the shared policy. Reusing a `shellId` retains
host permissions because the hook does not establish that shell's starting
directory. Unknown arguments, unsupported patch/fetch tools and ambiguous
MCP tool names are refused. Other unmapped tools are also refused; only
`report_intent` and `task_complete` bookkeeping bypass inspection.
Project policy bindings for external MCP servers
are unsupported; the Shield MCP tools remain available for inspection and
proposal preparation. Policy changes use a fresh terminal review.

Native Ask asks Copilot to confirm the request. In prompt mode, Copilot refuses
Ask because it cannot show a prompt, even with `--allow-all-tools`. On macOS
with Copilot CLI 1.0.124 and a local provider, interactive Ask displayed
`Yes` / `No (Esc to stop)` (including under `--allow-all-tools`), withheld the
file until Enter confirmed Yes, linked the resulting `postToolUse` completion
via `toolCallId`, and aborted without returning file content on Esc. Copilot
blocks a crashed command hook, but a timed-out hook continues under native
permissions. Shield uses a ten-second limit, so a timeout leaves that call
without Shield enforcement.

macOS checks with Copilot CLI 1.0.124 and a local provider verified that
`preToolUse`, `postToolUse` and `postToolUseFailure` carry the same
`toolCallId` for a tool invocation. Shield uses that ID and the matching
request context to link a success or failure to its original decision in
history. A linked completion after a native Ask records the observed execution
and leaves operator approval unset. Copilot CLI 1.0.105 omits the ID, so its
completions remain unlinked.

macOS checks with Copilot CLI 1.0.124 and a local provider verified headless
hook loading and Allow/Deny interception for both direct Shield installations
and Hub-published `.github/hooks/shield.json`, as well as live session loading
of the Hub-published `.mcp.json` entry (`shield-status` executed alongside
native `view` Allow/Deny interception in the same session, with sufficient
model context budget for all loaded MCP tools). Ordinary working-file access
covers temporary folders and selected skill libraries, excluding session
outputs and other runtime assets.
