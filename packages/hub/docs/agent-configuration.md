# Set up Hub and your agents

MCP `setup` and `setup_preview` return a short result on quiet repeats.
The default is just `state: unchanged`. Use `compact: false` for
the standard summary. Use `setup_preview` with `details: true` for the inventory. Hub
verifies Shield’s OpenCode plugin reference against its packaged SHA-256 digest
offline. Upgrade Hub before publishing a referenced adapter.

Setup keeps optional native login skips in the detailed review.
Use `hub setup --dry-run --details` to inspect them. If you need a server on
an agent that cannot use its native login, review
[sharing a login through Hub](mcp-sessions.md).

Use Hub to publish your project’s MCP servers, hooks, and skills to the
coding agents you use. From the project directory, start with the guided
setup.

```sh
hub setup
```

Hub detects supported installed agents, creates missing project and agent
configuration, and publishes Hub and the project's integrations to the
selected agents. If the directory needs a workspace registration, setup
attaches it as `main`. It preserves existing configuration and agent choices.
Setup starts no application services.

On Windows, where Hub workspaces aren't available, setup skips the workspace
registration and the review of future workspaces. Its result reports
`"workspace": "unsupported"` under `onboarding`.

| If you want to | Run |
| --- | --- |
| Connect the current project and register its directory if needed | `hub setup` |
| Create just the starter project configuration | [`hub init`](configuration.md#create-and-check-the-files) |
| Connect personal integrations at user scope | `hub setup --scope user` |

The first setup shows a short summary and asks you to apply. Later runs apply
routine updates to Hub-owned entries directly. New integrations, changed
connections, hooks, approval changes and removal need a decision. Unchanged
setup reports “Already configured.” or “Hub and Shield are already configured.”
The short review groups servers with the same default grant. Use
`hub setup --dry-run --details` to see unchanged grants too.

A full `hub setup` at the project root includes future managed workspaces in
its review. Run it once in an existing project to approve that scope. When Hub
creates a Git or Gate checkout, it uses the approved agent selection and
publishes new native files and ownership records in the checkout. If the
checkout's configuration differs or its native files conflict, Hub reports the
`hub setup` command for that checkout so you can review it there.

If you approved a Hub login before Hub supported the relay, new
workspaces keep the original set of connections. Run `hub setup` in the
main project to review adding the relay for future workspaces.

- [Choose agents](#choose-agents) or [preview what Hub will write](#inspect-details-when-needed).
- [Define an MCP server](#define-a-server), including
  [servers that follow the current workspace](#connect-servers-to-the-current-workspace).
- [Keep personal settings private](#override-settings-for-yourself) or
  [recover a publication](#inspect-and-recover).

For an agent or script:

```sh
hub setup --agent codex --yes --json
```

`--yes` accepts setup choices without terminal interaction. It does not override
ownership conflicts, invalid configuration or edits made during setup. No
preview token or digest is needed. Successful JSON is a short result with
`applied`, `changed`, `agents`, `onboarding` and `reload_required`.

Hub includes its own MCP integration automatically. You do not need to run
`hub mcp setup` or create a Hub server definition. A shared or local definition
named `hub` takes precedence over the built-in integration.
When setup reports `reload_required`, reload the affected agents. In the
reloaded agent, check for Hub's `workspace_list` tool. See
[MCP setup verification](mcp.md#set-up-hub).

## Choose agents

Hub keeps the selection in this checkout's private `.hub/local/agent-config/`.
Plain `hub setup` reuses your saved selection. Run `hub setup --select`
to change it in a terminal. Space toggles an agent and Enter reviews the
selection. To choose agents by name:

```sh
hub setup --agent claude --agent codex
```

Hub withdraws its entries from agents no longer selected. Without a saved
selection, a Hub workspace inherits its project's choice; other checkouts use
installed agents that support the configuration. Unsupported agents are reported.
Detection checks PATH without running agents or identifying their versions.
`hub doctor --json` lists catalog surfaces and their scope or version
restrictions. Use `--agent ID` for hosts that
need explicit selection, such as `opencode`. Hub adds its servers under `mcp` in
`opencode.json`, which OpenCode 1 and 2 both read, and keeps an OpenCode 2
`mcp.servers` map as it is. It refuses a server name that map already defines,
because OpenCode 2 would use that one instead. Select `augment-cli` for Auggie 1.x prerelease at project
scope. Auggie 0.x uses Hub's `--scope user` path.

Claude Code and Copilot CLI read the same project file, `.mcp.json`. Setup
refuses to select both when a server needs a different entry for each, such as
one that passes `{agent}` as an argument, or when only one of them supports the
server's login. The error names the server and the two agents. Run `hub setup`
again with only one of them selected.

## Inspect details when needed

Normal output describes outcomes rather than generated native settings.
Preview without writing:

```sh
hub setup --dry-run
hub setup --dry-run --details --json
```

Add the same `--agent`, `--scope`, or `--server` selections you intend
to apply. For example, `hub setup --agent codex --dry-run` shows the
proposed Codex configuration and any changes to the saved agent selection.

`--details` shows the full effective configuration, provenance, entry inventory,
ownership findings and hook conflicts. Private values remain redacted.
The MCP `setup_preview` tool returns the same short summary. Set
`details: true` on that call to see the full review.

## Claude Code project connections

When project setup publishes MCP servers for Claude Code, its review groups
the new connection approvals. Applying setup adds each approved server's
Claude Code name to `.claude/settings.local.json`. Keep that file out of
version control. After you trust the checkout in Claude Code, later launches
can connect to those servers without another connection approval prompt.
Claude Code still applies explicit server rejections and its tool permission
rules. User-scope setup uses Claude Code's personal server configuration.

Hub withdraws the approvals it added when the corresponding publication is
removed. Approvals you added yourself remain in place unless you use
`hub setup --adopt` to give Hub ownership.

If you already approved a server that setup publishes, for example in Claude
Code's own prompt, setup records that your approval covers it and leaves the
item yours. The full review lists it with the action `exact_match_unowned`. New
managed workspaces still receive their own Hub-owned approval for that server,
so Claude agents Hub starts there can use it, for as long as your approval stays
in `.claude/settings.local.json` and no settings file rejects the server.
Projects set up with an earlier Hub version get this on the next workspace
creation or setup, without another review.

If you remove a Hub-owned alias from `enabledMcpjsonServers`, project setup
offers to restore it. To keep the server rejected, add its exact Claude Code
alias to `disabledMcpjsonServers` in `.claude/settings.local.json` and rerun
setup. To restore the approval, accept the addition in the review.

### Claude Code workspace agents

On macOS, review agent configuration for managed workspaces with `hub setup`
at the project root. Hub starts Claude Code in a workspace it created as an
interactive session with your Claude Code profile, which you can attach to
at any time. A prompt is the session's first turn. Claude Code handles sign-in.

When Hub can verify the workspace settings and hooks, Claude Code loads
the workspace's own configuration. Hub records folder trust before the
first launch, including a turn started with the `agent_run` MCP tool. It
saves the record Claude's own dialog would for the workspace folder in a
Gate workspace or for the main repository in a Git worktree, which covers
every worktree of the repository. Hub takes the lock Claude
Code uses for `.claude.json`, adds only that folder's
`hasTrustDialogAccepted`, and keeps the rest of the file. It writes nothing
when the folder already has its own record. A record for a parent folder
doesn't count: Claude Code skips the dialog under it, but still ignores the
workspace's project settings, such as `permissions.allow`.

If Hub can't verify those settings, it starts Claude Code with your user
settings and without project MCP servers. It leaves folder trust unchanged
and Claude Code handles permission prompts. A change to one MCP connection
alone only disables that connection for the session.

For a Git worktree the record covers the whole repository, even when your
Hub project is a folder inside it, as answering Claude's dialog there would.
If Claude Code holds its lock for more than about 12 seconds while saving,
the start refuses with `agent_claude_profile_unavailable`; retry once it
has saved. Hub takes over a lock left behind by a process that was killed.
The start also refuses when `.claude.json` is a link, or when the record
would take it past 32 MiB. The error's `next` command opens an attended
session in the workspace instead.

When `hub workspace remove` deletes a workspace's checkout, Hub removes the
record your Claude Code profile keeps for that checkout folder, under the same
lock. It never removes another folder's record, such as the main repository's
trust a Git worktree uses. Hub cleans the profile of the session that runs the
removal, as a start does. If it can't, for example because Claude Code holds
its lock, the removal still completes and its result carries
`claude_profile_error`; the leftover record is harmless.

Claude Code doesn't reliably count the approvals in a workspace's
`.claude/settings.local.json`, so Hub decides for each session. It approves
the servers you reviewed, provided the workspace still holds exactly what Hub
published and the project still approves them. It disables the other servers
it published there, so an approval you remove from the project root's
`.claude/settings.local.json`, or a server you reject, is withdrawn from
every workspace. To use one of those servers again, review it with
`hub setup`. To keep agents from a server, add it to `disabledMcpjsonServers`
in the project root's or the workspace's `.claude/settings.local.json` or
`.claude/settings.json`, or to `disabledMcpServers` or
`disabledMcpjsonServers` in your Claude Code user settings or for the
project root or the workspace in your profile.

Claude Code's approvals name a server, not its definition. Hub checks the
workspace's `.mcp.json` when it starts Claude, and Claude reads the file
itself afterwards, so a change made to it later keeps the approval. If Shield protects the project, it identifies
the MCP servers Hub set up in the workspace from Hub's record, so their tools
get Shield's policy decisions without extra configuration.

If the project uses Hub's write guard, add the profile to `sandbox.writable`
so Claude can save its session state. Use `~/.claude*` for the default profile,
or the directory that `CLAUDE_CONFIG_DIR` selects in the Hub host environment.

## Permissions

Fresh setup leaves tool approvals to the host or Shield. There is no tool
permission picker. Existing explicit approval settings remain in effect.
When Shield supplies an integration, Hub publishes its definition and hooks;
Shield continues to own policy and enforcement.

### Shield setup

When the folder holds Shield's configuration (`.shield/config.yml` or
`.config/shield/config.yml`), and `shield` is on Hub's `PATH` or your
configuration selects Shield as the permission authority, `hub setup` checks
Shield after publishing the agent files.

In a terminal on macOS or Linux, `hub setup` runs `shield setup` for the
same folder. Shield handles its own review, even when Hub has nothing to
update. For example, with working Antigravity CLI hooks, Shield can offer
to save startup preferences for plain `agy` across all projects. Keeping
your current preferences leaves the project hooks in place. You can also
reach Shield's review with `hub setup --server shield`.

If you started in Shield and chose to publish through Hub, you return to
the original Shield review. Hub checks Shield's status after setup. The
result reports it under `shield`:

| `shield.status` | Meaning | What to do |
| --- | --- | --- |
| `configured` | Shield reports enabled policy and configured hooks | Nothing, unless `advisories` lists something Shield recommends, such as reviewing Codex rules that aren't published here. Then run `next_action` when it suits you |
| `review_required` | Shield is installed and its status reports enforcement working, but its setup stopped, usually because it has changes for you to review; `error` carries Shield's code and message | Run `next_action`: `shield setup` in a terminal, or Shield's MCP `setup` |
| `setup_required` | Shield has not reported ready policy and hooks; `error` names the missing evidence or policy failure | Follow `next_action`, which preserves Shield's project-bound repair; when no repair is reported, inspect Shield doctor |
| `disabled` | Shield is set up, but its enforcement is turned off in this folder | Run `next_action`: `shield enable` in a terminal, or Shield's MCP `enable` |
| `unavailable` | Hub couldn't run `shield`, or it didn't answer in time | Install Shield on Hub's `PATH`, or check `shield status` in the folder, then run `hub setup` again |

When Shield's status needs a repair that its setup refuses, `error` keeps the
reason from the status and `setup_error` carries the refusal. If the status
names no repair, `next_action` is the setup for you to run.

An agent launch that Shield isn't ready for refuses with
`agent_shield_not_ready`, and `next` holds the step. If Shield didn't answer in
time, which can happen on a busy machine right after a policy change, start the
agent again. When the agent would run in
another checkout than your session, `next` is a command for you to run in a
terminal, because your session's Shield tools only act on its own checkout.

MCP `setup`, `--json`, `--yes`, redirected runs and automatic workspace
setup never answer Shield's questions or change your personal preferences.
Unattended project setup can reuse healthy status and respects disabled
enforcement. If a project change needs your review, Hub shows the command
to run in a terminal. A dry run
reports `shield.setup: after_publication` and runs no setup. When a preview has
no Hub changes, it also reports Shield's current status and any next action, so
an unfinished Shield step remains visible. Other folders have no `shield`
field, and Hub doesn't run Shield there. On Windows, where Shield's
own setup is the route, Hub doesn't run it and reports `setup_required`.

When your configuration selects Shield as the permission authority, Hub names
it in the short setup review and leaves enforcement unverified. Use
`shield status` and `shield doctor` in the target project to check enforcement.
Hub writes no tool approvals into your agents' settings then. It hands the
[tool decisions in your MCP definitions](#tool-decisions-under-shield) to
Shield instead. In a Codex server entry Hub publishes, the
approval settings Shield adds (`default_tools_approval_mode`, `disabled_tools`
and each tool's `approval_mode`) stay as Shield wrote them: setup does not
report them as edits, and a later change Hub publishes to that server keeps
them. Approvals Hub wrote before you selected Shield are withdrawn by the next
setup.

For OpenCode, Hub publishes both Shield's MCP entry in `opencode.json` and
its portable enforcement plugin in `.opencode/plugins/shield.js` (or
`$XDG_CONFIG_HOME/opencode/plugins/shield.js`, defaulting to
`~/.config/opencode/plugins/shield.js`, for user scope) when `.hub/mcp/shield.yml`
declares an OpenCode plugin hook. Restart OpenCode and check `shield status` and
`shield doctor`. With an older `.hub/mcp/shield.yml` that omits the OpenCode
plugin hook, Hub publishes the MCP connection only and warns that MCP access
alone does not enforce tool calls; add the plugin with
`shield mcp setup --agent opencode`.

### Access to the project's other workspaces

An agent working in one workspace often needs the main checkout or another
workspace of the same project. So it doesn't ask each time, its native
directory-access setting lists the project's other folders: the main checkout,
every workspace Hub created with `hub workspace create`, and every Git worktree
of the project you attached, as long as the folder is still there. Other
attached folders are not included, and a folder inside another listed folder is
covered by it.

| Agent | Setting |
| --- | --- |
| Claude Code | `.claude/settings.local.json`, `permissions.additionalDirectories` |
| Codex | `.codex/config.toml`, `sandbox_workspace_write.writable_roots` |
| Gemini CLI | `.gemini/settings.json`, `context.includeDirectories` |
| OpenCode | `opencode.json`, `permission.external_directory`, only when the file uses that older permission map; newer OpenCode configuration already allows folders outside the project |

GitHub Copilot CLI and Antigravity CLI have no project setting for this, so
they keep asking for folders outside their workspace. Restart a running agent
after its setting changes.

OpenCode applies the last pattern that matches a path, so Hub adds its entries
after yours and leaves your patterns in place. It doesn't grant a folder whose
name contains `*`, `?`, `[`, `]`, `{` or `}`, or a folder that one of your
patterns denies or asks about below it, such as `/acme/review/secret/**`.

These entries name folders on this computer, so they go only into a settings
file Git ignores in that workspace. A file Git would commit, because it is
tracked or not ignored, gets no entries, and Hub removes the ones it added
there before. `.claude/settings.local.json` is usually ignored already. To
give Codex, Gemini CLI or OpenCode access too, have Git ignore their file in
that checkout and stop tracking it if it is tracked, then run `hub setup`:

```sh
echo .codex/config.toml >> "$(git rev-parse --git-path info/exclude)"
git rm --cached .codex/config.toml   # only if the file is tracked
hub setup
```

Where the checkout's Git metadata isn't in a `.git` folder at its top, such
as a Gate checkout, add the file to the owning repository's ignore rules
instead. Hub never edits your ignore files or the Git index itself, because
these files often hold configuration your team shares.

Where Shield is configured (see [Shield setup](#shield-setup)), Shield writes
these settings with its own policy, following the same ignore rule, and Hub
writes none of them, even while Shield is unavailable or turned off. Hub runs
Shield's setup in that workspace when the project's workspaces have changed
since Shield last applied them. Otherwise Hub writes the settings itself.
Either way they are updated when you run `hub setup`, when a workspace is
created or removed, and before an agent starts or resumes in a workspace.
Only missing entries are added and only the writer's own entries are
removed, so your own entries and other settings stay. When something
changed, was skipped or failed, the setup result reports it under
`directory_access`, and a change also sets the result's top-level `changed`:

| Field | Meaning |
| --- | --- |
| `publisher` | `hub` or `shield`: who writes these settings in this folder |
| `changed` | Agents whose setting changed |
| `restart` | Agents whose running sessions may keep the old setting until you restart them |
| `skipped` | Agents that got no entries because Git would commit their settings file, with the step that lets Hub write them |
| `errors` | Settings that couldn't be updated, by agent (`shield` for Shield's setup), with the file to repair or the command to run; fix it and run `hub setup` again |

## Commit and pull request attribution

`attribution` in `.hub/config.yml` turns off the attribution Claude Code adds
to the commits and pull requests it writes:

```yaml
schema_version: 1
attribution:
  commit: false
  pr: false
```

For each kind set to `false`, setup writes an empty string to Claude Code's
`attribution.commit` or `attribution.pr` setting. A project writes it to `.claude/settings.local.json`;
`hub setup --scope user` writes it to Claude Code's user `settings.json`. The
short setup review names each change, such as
`Turn off Claude Code attribution: commit, pr`. New managed workspaces receive
the values the configuration sets once the project's setup approves
workspaces. Setup does this only when Claude Code is one of your agents, and
not when you limit setup to named servers.

`true`, or leaving a kind out, keeps Claude Code's default. When you turn a kind
back on, setup removes only the empty string it wrote. Text you write in the
same key yourself stays: setup never replaces or removes it, and the review
notes that Claude Code keeps it. If you delete the empty string Hub wrote,
project setup offers to restore it. Set that kind to `true` to keep the default.

Codex has no attribution setting, so setup writes nothing for it.

## Configuration locations

Shared integration definitions live in `.hub/mcp/`; developer overrides live in
the ignored `.hub/local/` folder. Setup creates a missing `.hub/config.yml`
marker and the `/local/` ignore entry. Everyone can use their own agents with
the same project definitions.

The source tree may instead live under `.config/hub/`. Hub prefers
`.hub/config.yml` when present and otherwise reads `.config/hub/config.yml`.
Use `--agent-config PATH` for an explicit marker inside the project.
Private publication and workspace state stays in `.hub/local/`.
An incomplete source tree or invalid selected configuration is reported rather
than silently skipped.

`--scope user` configures personal agent integrations under the home folder
without creating a project or registering a workspace. Use `--project PATH`
to select another project; it cannot be combined with user scope.

## Ownership and removal

The short setup review shows integrations to configure and integrations to
remove as separate entries, including when one setup does both.

On macOS, project setup also publishes Hub's native trace callbacks for
Claude Code and Codex beside other handlers. They appear in the hook review
and follow the same ownership, drift, repair and removal rules. The project
trace opt-out makes the callbacks return without recording events.

Hub preserves unrelated native settings. An edited owned entry or a conflicting
unowned entry stops setup with its location. `--yes` preserves that refusal.
If an entire project settings, hooks or MCP configuration file is missing,
run `hub setup`. Review each file once, including the hooks, connection
approvals and attribution settings Hub will restore for your selected agents.
Hub cannot recover other settings from a deleted file.
For missing keys in an existing project file, review the proposed restoration
or cancel to leave them alone. Edited values are preserved. Use `--adopt` to
take ownership of entries already holding the desired value.
If the only conflict is missing Hub-published hooks, setup names the affected
files and counts the missing hooks. In MCP, follow `error.context.next` to
request the adoption review for the same target and selection.

```sh
hub setup --remove
```

Removal withdraws Hub's owned entries and saves an empty choice. Plain
setup leaves those agents disconnected. Use `hub setup --select` to reconnect.
It preserves project configuration, workspace registrations and project files.
Use `--yes` for unattended removal, or `--dry-run --details` to inspect it.

## Define a server

Each server is one file, `.hub/mcp/<id>.yml`, named by its ID (lowercase
letters, digits and hyphens). Hub skips `.gitkeep` and file-manager metadata
(`.DS_Store`, `Thumbs.db`, `desktop.ini` and AppleDouble `._*` files) in the
folder. Apart from the `<id>.catalog.json` tool catalogs Hub saves beside
definitions, any other file, such as `Acme.yml` or `acme.yaml`, stops setup
with an error naming it. A local process:

```yaml
schema_version: 1
connection:
  transport: stdio
  command: acme-mcp
  args: [serve, --mode, project]
```

Hub writes the command and arguments into each agent's file as they are, except
an argument that is exactly `{agent}` becomes the agent's ID (`claude`, `codex`). The
agent starts the server in the folder you started the agent in, so start
agents in the project root when a server depends on its working folder.
Use servers that discover their project at runtime when starting agents below
the root. A whole `{project}` argument is available when Hub launches a server
with [workspace port bindings](#connect-servers-to-the-current-workspace).

A remote server that each agent logs in to itself:

```yaml
schema_version: 1
agents: [claude]
connection:
  transport: http
  url: https://mcp.example.com/mcp
  auth:
    owner: native
    method: oauth
    client_id: acme-public-client
    callback_url: http://localhost:3118/callback
    callback_port: 3118
```

A remote server whose login Hub holds once for every agent:

```yaml
schema_version: 1
connection:
  transport: http
  url: https://mcp.example.com/mcp
  auth:
    owner: hub
    method: oauth
```

Claude Code and Codex receive an HTTP entry with a `hub mcp auth headers`
helper that starts Hub's local passthrough on demand. Log in from one of them,
with `codex mcp login <id>` or Claude Code's `/mcp`. Other agents under your OS
account then reuse Hub's remote login without a separate login.

Agents without a headers helper, such as Antigravity CLI, Gemini CLI, Cursor
and Windsurf, receive a stdio entry that runs `hub mcp auth relay` with the
same address. The relay starts Hub and passes the agent's MCP messages to it.
These agents can't log in themselves: until you log in once from Claude Code
or Codex, their requests fail with a message saying so. GitHub Copilot CLI
gets the relay entry in `.mcp.json`, the file Claude Code reads, so setup asks
you to select one of the two in a project with a Hub-owned login. Agents
without stdio entries are skipped.

A preregistered OAuth app can supply `client_id` when its provider lists
Hub's callback, `http://127.0.0.1:4850/callback`. Hub-owned definitions refuse
explicit `scopes` and public `headers`; scopes come from OAuth metadata.
Hub holds no API keys: a server that uses one keeps
`owner: native` and the agent sends the key. See
[Hub-held MCP logins](mcp-sessions.md).

Use exact protocol tool names for decisions:

```yaml
permissions:
  tools:
    search: allow
    export: ask
    delete: deny
```

With Hub as the permission authority, each agent's own settings receive them.
Codex receives per-tool approval modes and a deny list in its server entry.
Claude Code receives exact `allow`, `ask`, or `deny` rules in its local project
settings. Claude Code's encoding requires simple names made of letters, digits,
`_` and `-` without the `__` separator. Dotted protocol names such as `ios.act`
remain exact in Codex. Hub refuses combinations it cannot represent.

If a Claude Code rule would allow tools that should ask by default, setup
names the rule to narrow. The review also flags inherited Deny or Ask rules
that take precedence over Hub Allow.

To let every tool of a trusted server run without asking, including tools it
adds later:

```yaml
permissions:
  default: allow
```

Codex receives `default_tools_approval_mode = "approve"`, and Claude Code one
`mcp__<id>` rule. Like any permission change, it needs your confirmation in
`hub setup`, and the review names the server. Set it in
the server's file under `.hub/mcp/`, or under `~/.hub/mcp/` for your personal
servers. Exact Ask and Deny take precedence over this default on both hosts.
Codex also supports `default: deny` with exact Ask or Allow exceptions, and
the independent `exposure.tools` list. Hub's Claude Code adapter supports
exact Deny rules.

In `.hub/local/mcp/<id>.yml`, remove a tool override to restore its shared
decision. Use `permissions.use_default_tools: [TOOL]` to use the connection's
default for that tool instead. The local layer accepts `ask` and `deny` as
defaults.

Setup publishes the decisions in the server's file as written once you
confirm the review. It does not need a record of the server's tools.

#### Tool decisions under Shield

With `permissions.authority: shield`, the same `permissions` block applies
through Shield in Claude Code, Codex, Antigravity CLI and Copilot CLI, the
agents where Shield's hook decides MCP calls. `hub setup` reviews the decisions as it does under its own authority and
records them for Shield in `.hub/local/agent-config/tool-decisions.json`, or
in `~/.hub/agent-config/tool-decisions.json` for the servers you define for
every project. Your agents' own settings receive no approvals.

Shield then decides each call from both declarations:

- A tool your definition allows runs without a prompt, unless a Shield rule
  that names the tool asks about or denies that call. A permission pack's
  fallback for the tools it does not name is not such a rule.
- A tool your definition asks about or denies is asked about or denied even
  when a Shield rule allows it.
- `permissions.default: allow` or `deny` covers the server's other tools the
  same way. With the default `ask`, a tool without a decision of its own is
  handled as before: by Shield's rules where a permission pack matches the
  server, and otherwise by the agent's own prompt.

A new or wider Allow, and an Ask or Deny you remove or weaken, need your
confirmation in `hub setup`, and the result reports how many named tools were
handed to Shield. Under `default: deny`, a new Ask for one tool weakens that
tool's Deny, so it needs confirmation too. `permissions.agents` limits the
agents a server's decisions apply to under either authority.

A decision reaches an agent only through Shield's hook there. The review
names each agent that receives decisions without one: another agent, or one
of those four when the Shield definition Hub publishes gives it no hook that
answers the agent's permission prompt. Calls there follow the agent's own
permissions. The decisions in Shield's own definition are not handed over,
because Shield applies them to its own tools itself.

Hub owns the entries in that file. Change a decision in the server's
definition and run `hub setup`; an entry edited by hand is reported as a
conflict instead of being published over.

Recording a tool catalog is optional. For HTTP connections Hub forwards, a
recorded catalog lets Hub pause approvals when the server's tools change (see
below), under either authority, and `hub mcp catalog show` lists the recorded
names. Record one with
`hub mcp catalog probe acme-search` in a terminal, then confirm. On an MCP host
that supports confirmation, call `mcp_catalog_probe` with
`server: "acme-search"`. Then run `hub setup` again so forwarded routes use it.

- For a stdio server, the review shows the command line, the folder it starts
  in and the names of its environment variables, never their values. A
  launch from `.hub/local/` is shown only as private. Hub starts the server
  from this checkout as your agents do, with `{project}` and Hub port
  references resolved and `from_env` values read from Hub's own environment.
  Personal servers can be probed from an ordinary directory. Hub uses that
  directory as the base for plain launches and resolves the owning workspace
  for launches that use Hub ports. Discovery shares a 60-second deadline across
  reads and writes. Hub then closes input and stops the Unix process group or
  Windows job. If discovery fails and the server exits on its own, Hub reports
  its unsuccessful exit status.
- If a stdio launch passes `{agent}` as an argument, use
  `hub mcp catalog probe acme-search --agent claude` or pass `agent: "claude"`
  to `mcp_catalog_probe`. Choose a supported agent within the server's
  configured targets. The review identifies that agent and shows the expanded
  arguments for shared launches. Hub keeps a separate catalog for each agent,
  so run discovery for each agent whose tools you want to record.
  Claude Code and Copilot CLI share a project MCP file. Give them distinct
  target aliases when publishing different launches from the same template.
- For an anonymous Streamable HTTP server, Hub supports HTTPS and literal
  loopback HTTP endpoints without custom headers.
- For a project workspace route without custom headers, Hub uses the configured
  route and MCP path for the selected checkout, or its configured root-checkout
  fallback. The confirmation shows the checkout, route, MCP path and applicable
  fallback URL. Make the endpoint ready before probing. The probe records the
  catalog privately. A route with `catalog: true` also writes the shared
  catalog under `.hub/mcp/`.

Discovery follows every tool page and records the catalog after receiving the
whole list.

For other connections, import a complete `tools/list` capture:

```bash
hub mcp catalog import acme-search --from tools-list.json
hub setup --dry-run --details
```

The file is a JSON array of response pages. Each page has `tools`, an optional
`nextCursor`, and the request `cursor` on pages after the first. For example:

```json
[{"tools":[{"name":"search","inputSchema":{"type":"object"}}]}]
```

The import reports the server, scope and number of recorded tools. Hub records
names and fingerprints privately. For a stdio launch that passes `{agent}`,
import with `--agent` set to the agent used to obtain the capture. For Hub's
own standard launch, `mcp catalog show` reads the catalog built into Hub.
Setup never contacts the server. Granting or relaxing access needs terminal or
MCP confirmation. Use `--yes` for routine setup that leaves access unchanged.

Setup lists named Allow settings for confirmation and reports them as configured
after it verifies publication to the agent's settings. Reload the agent to pick
up the new settings. If the MCP host cannot show a confirmation form, setup
returns the terminal command for reviewing and applying the same changes.

`hub mcp catalog show acme-search` and `mcp_catalog_show` inspect the recorded names
without contacting the server. Use the returned cursor to read more names.
For a launch that passes `{agent}`, supply `--agent` or the MCP `agent` argument
to inspect that agent's record.

For HTTP connections Hub forwards, including Hub-owned OAuth and workspace
HTTP routes, setup guards the approved tools with the recorded catalog. A tool
list that differs from it or a server tool-list change notification pauses
that route's approvals, and Hub rejects affected tool calls before they reach
the server. A tool you allow by name that is missing from the recorded catalog
is not guarded. Under `default: allow` the guard covers every tool except your
exceptions, so a tool that appears later pauses the route. Without a usable
catalog (none recorded, one recorded for a different connection, or a catalog
file Hub cannot read safely, such as a link or an oversized file), setup
publishes the route without this guard and, for an unusable catalog, says the
approvals are not guarded against catalog drift. When a route that had the
guard loses it, including when a fresh catalog lists none of the tools you
allow, setup asks for confirmation before publishing it unguarded. Without
`default: allow`, setup also asks when a fresh catalog drops only some of the
tools you allow by name; those tools stay allowed but are no longer guarded.
Under `default: allow` the guard still covers such a tool, so setup does not
ask. While
approvals are paused, setup still publishes configuration changes and says the
approvals stay paused; a changed tool selection gets a new route that starts
paused, so agents using the earlier settings can no longer call through it. Record a
fresh complete catalog, run `hub setup --server acme-search`, then reconnect
the server in your agent. Direct connections use the agent's native approvals
and have no live catalog check in Hub.

When setup adds a drift guard to a previously unguarded Hub-forwarded route,
reconnect the server in your agent to use the new URL. Hub rejects requests
to the earlier unguarded URLs, including after it restarts. Run setup again
after upgrading Hub if the route was guarded by an earlier version. For Hub
OAuth, run setup and reconnect in any checkout still using the legacy URL
for the same login.

Publish one configured integration with `hub setup --server acme-search`, or
pass `servers: ["acme-search"]` to `setup`. Repeat `--server` for several
definitions. In a configured checkout, `--agent` with `--server` narrows the
targets within the saved agent choice. The host can also prompt for server IDs
with `select_servers: true` before asking for publication confirmation.

A server's `agents` list limits it to agents it works with; omit it for every
agent a developer chose, or set `[]` for none. When a server omits `agents:`
(and has no hooks targeting that host) and one of the chosen agents cannot
represent its connection or authentication—for example native OAuth on an agent
without OAuth config fields—Hub skips that server on that agent and notes it in
the review (`servers_skipped`) instead of failing setup. Explicit `agents:`
lists, `--server` targets, permissions, hooks and workspace routes still refuse
unsupported hosts. A developer who chose none of
its agents simply does not get it, and the review says so. `enabled: false`
keeps the file but withdraws the server. Credentials never go in these files:
Hub refuses credential headers and URLs with tokens in them.

For Hub-owned OAuth, `connection.auth.credential` accepts `scope: project`
and an optional public `id` (a lowercase UUID). Commit an explicit ID to keep
the login identity stable across clones and worktrees without distributing
generated agent files. See [managed MCP logins](mcp-sessions.md#use-a-project-definition)
for an example and reconciliation of older generated IDs. `scope: user` shares
the login across projects and takes no ID.

### Connect servers to the current workspace

Use a named Hub route for a local HTTP MCP server, such as Grafana or Tempo.
Workspace bindings are available at project scope for Claude Code and Codex on
macOS. The helper discovers the checkout from its starting directory, so start
the agent in the intended checkout or a subdirectory with `hub` on its PATH.

An enabled workspace definition included in setup for an unsupported target
makes the whole review fail before Hub writes agent files. On macOS, limit the
definition to `agents: [claude, codex]` if the project uses other agents. On an
unsupported system, disable the server locally and rerun setup to publish the
other entries. For `.hub/mcp/telemetry.yml`, put the following in
`.hub/local/mcp/telemetry.yml`.

```yaml
schema_version: 1
enabled: false
```

1. Give the service a published loopback port and a [Hub route](routing.md#route-a-service).
   For a process that publishes through Docker, set `route.port` to its
   [Docker-published HTTP port](processes.md#use-ports-published-by-a-docker-tool).
   A [Compose member route](compose.md#independent-browser-routes) also needs an
   enabled container health check. Use the combined route name shown by `hub process url`.
2. Enable the project gateway with `hub process gateway enable`. Run the target
   with `hub process run <target> --detach` from the intended workspace.
3. Save a definition like this as `.hub/mcp/telemetry.yml`. Run `hub setup` and
   review the entries for Claude Code and Codex. Reopen the agent to load them.

```yaml
schema_version: 1
agents: [claude, codex]
connection:
  transport: http
  url:
    owner: hub
    route: docker-dev-telemetry
    path: /mcp
    fallback_url: http://telemetry.localhost/mcp
```

Set `route` to the name in `hub process url`. Use the server's endpoint for
`path`, such as `/api/mcp` for a Tempo server with MCP enabled. These route
entries use Streamable HTTP and require a server that needs no MCP login.

`fallback_url` is optional and must be a loopback URL. With it set, sessions
in the project root checkout use that URL, including when Hub has registered
the root as `main`. Omit it to use the root's own Hub route. A linked workspace
uses its own route. The transparent passthrough returns HTTP 503 while the route is unavailable. Inspect
`hub process url` and `hub process gateway status` in that workspace. The URL
in the agent file stays the same across target restarts. If the agent reports
an expired MCP session, reconnect the server or start a new agent session.
`hub setup` writes the local passthrough port into the agent entry. It defaults
to 4850. If another tool already uses that port, set `mcp_auth.port` to
an available port such as 4851 in `~/.hub/settings.yml`, then rerun setup and
reconnect the agent. Keep the generated native files local when using a custom
port so teammates can generate entries for their own settings. Commit the
`.hub/mcp/` definitions to share the routes. If the helper reports that the
running passthrough predates workspace MCP support, run
`hub mcp auth manager drain` to let in-flight requests finish. Reconnect the
agent after the manager stops.

#### Discover MCP tools before a target starts

Use a shared catalog for an anonymous Streamable HTTP server that provides
tools. For a new server on the `supabase` route, run this from the checkout
with the target ready, then review the agent entries:

```sh
hub mcp add supabase-local --route supabase --path /mcp
```

Add `--start` to review startup when capture needs a stopped target.
Use `--agent AGENT --yes --json` for unattended capture and publication.
New tool approvals and future startup authority still require review.
For an existing definition, set `catalog: true` in `connection.url`, then run
`hub mcp catalog probe supabase-local` and `hub setup --server supabase-local`.
Review and commit `.hub/mcp/supabase-local.yml` and
`.hub/mcp/supabase-local.catalog.json` together. The catalog includes the
server’s descriptions and schemas. Review that content before sharing it.

Reload an already running agent once to load the published entry. New
sessions can list the tools before the target starts. A call to a stopped
target gives the agent the workspace address and the `hub process run`
command to use. Once the target is ready, retry in the same agent session.

To let a tool call start the target, set `connection.url.start: on_call` or
add `--start-on-call` when creating the server. Publish the choice through
reviewed setup. Discovery and the headers helper start no project services.
Concurrent calls wait for the same startup. Keep explicit start when the
project wants the agent or operator to choose when to run the stack.
If the user-wide auth manager starts the project manager, it supplies the
executable search path it inherited at launch. Use explicit executable paths
for targets that depend on a checkout-specific shell environment.

The agent’s MCP session survives target restarts. If the live tool definitions
change, Hub updates discovery and signals the agent to refresh its list.
Paused approvals for changed tools resume after a fresh
`hub mcp catalog probe` and setup. Reload the entry after setup. If the headers helper
reports that the running passthrough predates catalog support, run
`hub mcp auth manager drain` and reconnect the agent after the manager stops.
If Hub reports that the gateway worker lacks generation checks, run
`hub manager drain` when project work can be interrupted, then start the target
with the current build.

For a stdio server that needs a database port, use `from_hub_port` in an argument
or environment value. This example assumes `acme-db-mcp` is your project's
installed server and reads `DATABASE_URL`:

```yaml
schema_version: 1
agents: [claude, codex]
connection:
  transport: stdio
  command: acme-db-mcp
  env:
    DATABASE_URL:
      from_hub_port: DEV_DATABASE_PORT
      fallback_port: 5432
      template: 'postgresql://127.0.0.1:{port}/acme'
```

`from_hub_port` names a port declared in `hub.yml` and verified in the workspace's
current runtime. `fallback_port`, when set, serves the project root checkout.
Without a template, Hub supplies the decimal port. To form an argument, use
`args: [serve, {from_hub_port: DEV_DATABASE_PORT, template: '--port={port}'}]`.
Each template contains exactly one `{port}`. For a connection string with
credentials, use `template_from_env: ACME_DATABASE_URL_TEMPLATE` in an `env`
value and set that variable in the agent's launch environment. The variable
contains the connection string template, including `{port}`. The secret stays
in the environment of the launcher and the server it starts.

Hub resolves ports when the stdio server starts. If the database restarts on a
different port, relaunch the server. Starting a new agent session also relaunches
it. Start the target first if Hub reports that the port is unavailable. The
workspace port launcher starts the MCP child in the checkout root by default.

### Hooks

Native approval settings can be limited with `permissions.agents: [claude, codex]`.
Connections and hooks still reach the server's selected agents; agents outside
this list retain their native permission settings. Omission applies the declared
approvals to every selected agent and refuses unsupported approval formats.

A server can come with hooks: commands the agent runs on its own events, such
as before every tool call. A guard that checks each call keeps its server and
its hooks in one file:

```yaml
schema_version: 1
connection:
  transport: stdio
  command: acme-guard
  args: [serve]
hooks:
  - events: [pre_tool_use, post_tool_use]
    matcher: ".*"
    command: "{command} check --agent {agent} --event {event} || exit 2"
    timeout: 10
    status_message: Checking with Acme guard
```

This example guard discovers its project when it runs. `command` is a shell
command line. Hub replaces `{command}` with the server's command, quoted,
`{agent}` with
the agent's ID and `{event}` with the agent's name for the event, such as
`PreToolUse`. Shared files name the bare command, found on `PATH`; to run a
pinned binary on your machine, replace the connection in
`.hub/local/mcp/<id>.yml` with its absolute path, and the hooks follow it. In Claude Code, a hook that exits
with status 2 blocks the tool call; `|| exit 2` makes every failure of the
check block it.

Events are `pre_tool_use`, `post_tool_use`, `post_tool_use_failure` (Claude
Code and Copilot CLI), `permission_request`, `user_prompt_submit`, `session_start`,
`stop`, `session_end` and `interrupt` (Codex only). Add `agents: [claude]` to a hook when the agents need different
events; an event an agent does not have is refused rather than skipped.

Claude Code receives the hooks in `.claude/settings.local.json`, and Codex in
`.codex/hooks.json`. Hub adds its own entries next to yours and removes them
when you delete or disable the server. Codex runs project hooks only in a
trusted project. It asks you to review each new or changed hook when you start
it yourself; [agents Hub starts](agents.md) run with them approved. Gemini receives `BeforeTool` and `AfterTool` groups in
`.gemini/settings.json`; portable timeouts are seconds, converted to milliseconds.
Antigravity (`agy`) receives named definitions in `.agents/hooks.json` and its
MCP entries in `.agents/mcp_config.json`. Both support `pre_tool_use` and
`post_tool_use`. Set a hook's `name` for its Gemini handler or Antigravity
definition; the default is `hub-<server-id>`. Gemini also accepts `description`.
These fields are refused on other hosts; `status_message` is unavailable on the
Google hosts. Gemini requires workspace trust before loading project hooks.

Copilot CLI (`copilot-cli`) supports `pre_tool_use`, `post_tool_use` and
`post_tool_use_failure`, with an optional timeout in seconds. It refuses
`matcher`, `status_message`, `name` and `description`. Hub writes one hook file
per server at `.github/hooks/<server-id>.json` for a project or
`$COPILOT_HOME/hooks/<server-id>.json` in user scope. `COPILOT_HOME` must be an
absolute path and defaults to `~/.copilot`.

Copilot CLI imports Claude Code hooks from `.claude/settings.json` and
`.claude/settings.local.json`. Hub refuses project publication if active Claude
and Copilot hooks would coexist, including hooks Hub does not own in
`.github/hooks/*.json`. To switch hosts in the same project, withdraw the
competing hooks first. Hub withdraws hooks it owns before activating the
replacement during setup or recovery. You can also use separate checkouts.

Other agents refuse a server whose hooks reach them.

## Review and publish changes

After pulling changes to `.hub/`, publish them to the agents you set up:

```sh
hub setup
```

The detailed review lists each entry, the file it lives in and what happens to it:

| Action | Meaning |
| --- | --- |
| `add`, `update`, `remove` | Hub applies the reviewed entry change; inherited hooks require explicit repair |
| `unchanged` | The entry already holds Hub's value |
| `exact_match_unowned` | Someone else wrote the same value; Hub leaves it and does not own it |
| `adopt` | Hub records ownership of an entry that already holds its value |
| `forget` | An owned entry is already gone, or holds attribution text you wrote; Hub drops its record and leaves the file as it is |

Confirm meaningful changes when asked, then reload affected agents. The MCP
`setup` tool follows the same review and publication flow. If the host cannot
show the confirmation, the result gives a terminal command for the same
project, scope, agents and options. Run it for a fresh review. If changes to
sources or destinations make the review stale (`candidate_stale`), start a
fresh `setup` call with the same scope and options.

### Repair inherited hooks

The review reports `hook_conflicts` separately from owned-entry drift. An entry
can be in sync while an inherited callback, such as one copied with a checkout,
still points at another checkout; `hook_reconciliation_required` stays true
until a reviewed repair. Full project setup offers that repair directly.
To request it explicitly, preview and then review:

```sh
hub setup --repair-hooks --dry-run --details
hub setup --repair-hooks
```

The MCP equivalent is `setup` with `repair_hooks: true`. Hub recognizes its canonical quoted command/project
placeholders, with the same executable name, literal command, flags, event,
matcher and handler settings. It replaces matching inherited callbacks while
preserving unrelated handlers, including their order and duplicate occurrences
in the same or separate groups. Unrecognized
or edited handlers stay in place. It records ownership only of the current
configured callbacks. Restart the affected agents after publication.
The review shows recognized removals and counts preserved handlers; it does not
copy unrelated command contents from native settings into the agent's preview.

Sync scripts should keep existing agent entries until publication succeeds.
Use the MCP tool after source generation when the agent must obtain
confirmation in its host.

Hub records what it owns in `.hub/local/agent-config/`, on this machine only.
Entries that already hold Hub's value but that Hub did not write are reported
as `exact_match_unowned`, and `--adopt` takes ownership of them. A new managed
workspace is the exception: when its native agent files already hold exactly
what the project's setup approved, for example because those files are tracked
in the repository, Hub takes ownership of those entries when it creates the
workspace, with no review and no file change. Any entry with a different value
still leaves the workspace for review.

Publication stops without writing when:

- an entry under the same name holds a different value (`ownership_conflict`).
  The message names the entry, its file and which case applies, as listed
  below;
- a chosen agent cannot represent the server, for example a remote server on
  an agent without verified remote support (`capability_unavailable`). Choose
  other agents with `hub setup --agent`, or limit the server's `agents` list;
- a file changed after the review (`candidate_stale`). Review again.

To resolve an `ownership_conflict` entry:

- **Hub did not write the value**, for example because the file is tracked in
  the repository. Delete the entry and run setup again; Hub adds its own. To
  keep both MCP server entries, give Hub's server another name for that agent
  with `targets.<agent>.alias` in its definition.
- **You edited an entry Hub wrote.** Delete the entry and run setup again with
  `--adopt` to restore Hub's value. `--adopt` alone does not replace an edited
  value.
- **The entry holds another project's credential identity**, for example after
  you copied native agent files from another project while the server's
  definition declares a
  [credential ID](mcp-sessions.md#use-a-project-definition). Run setup again with `--adopt` to replace it with Hub's
  value.

## Override settings for yourself

Use the same filename and fields as the project. Keep the file under
`.hub/local/mcp/` uncommitted and readable only by you. For example, to use
your own executable for a shared stdio server and ask before one tool runs,
create this file.

```yaml
# .hub/local/mcp/acme-search.yml
schema_version: 1
connection:
  command: /opt/acme/bin/acme-search
permissions:
  tools:
    search: ask
targets:
  codex:
    alias: acme-personal
```

- Omit `connection` to keep the shared connection. A lone `command` keeps
  the shared stdio arguments, working directory and environment. Specifying
  `transport` replaces the entire connection. Include a complete connection
  for a server that only you use.
- Omit `enabled`, `agents`, `permissions.agents` or `exposure` to inherit it.
  An explicit list replaces the shared list. Tool decisions merge by name.
  Keep lifecycle hooks and `permissions.default: allow` in the shared file.
- Each `targets` entry replaces that agent's entire target. Other agents
  follow the project. Set `targets: {codex: {}}` to use the server ID and the
  connection's callback for Codex. Remove the Codex entry to inherit the
  project's target again.

Run `hub setup --dry-run --details` to check each setting's source before
publishing. The review distinguishes built-in Hub settings, defaults, and
values you wrote, even when you explicitly chose the default. It marks
affected entries private and hides private connection values. Your agents
receive the actual values after review.

### Move existing local overrides

If setup reports an unknown `mcp` field in `.hub/local/config.yml`, move
each `mcp.<id>` block into `.hub/local/mcp/<id>.yml`. Keep one
`schema_version: 1` at the top and put the block's fields alongside any
existing `connection` in that file. Remove the `mcp` map from the marker.
Keep general settings such as skills and permission authority there.
If your override relied on omitting a shared target to clear it, set that
agent's target to `{}` explicitly. Check the preview, then run `hub setup`.
Both project and local `config.yml` files reject a top-level `mcp` map.

## Servers for every project

Servers you want in every project, such as a personal notes server, go in your
personal configuration in `~/.hub/` instead of a project's:

```sh
# add definitions to ~/.hub/mcp/<id>.yml
hub setup --scope user --dry-run
hub setup --scope user
```

Hub writes them into each chosen agent's user-level file, such as
`~/.claude.json` or `~/.codex/config.toml`, and keeps the agent's other data
in those files. `CODEX_HOME`, `XDG_CONFIG_HOME` and the other home overrides
an agent honors move the file Hub writes, as they do for the agent. Personal
definitions may use absolute paths and start wherever the agent runs, and
Hub-held logins are yours across projects. Their entries name the full path of
the installed `hub`, so agents started from the desktop can run it. If that
path contains spaces, Claude Code and Codex entries use plain `hub`, which must
then be on the agent's `PATH`.
`--scope user` refuses an explicit `--project`.

Setup needs an existing, accessible OS home directory. If it cannot resolve
that folder, its error names the exact path. A dry run treats missing optional
agent and configuration folders as empty and creates none of them.

## Check agent instructions

`hub lint` checks the project's agent instructions, rules, skills and agent
definitions without changing them. It reports:

- files that exceed, or come close to, an agent's size limits;
- invalid frontmatter or TOML;
- broken links and includes;
- duplicate names and unsafe paths.

```sh
hub lint
hub lint --path .agents/skills --agent codex
hub lint --strict --json
```

Without `--path`, Hub finds the project's agent files itself, skipping
`.gitignore`d non-agent directories while still checking recognized agent
directories (`.agents/`, `.claude/`, `.codex/`, `.cursor/`, `.gemini/`) and
instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`) when those paths
themselves are ignored. Files inside an ignored ordinary directory are skipped
unless targeted explicitly with `--path DIR`. `--agent` selects whose size
limits apply: `agy`, `claude`, `codex` or `gemini`. Without it, Hub infers the
agents from the files it finds. For AGY, rule token budgets include always-on
rules, universal catch-all glob rules (`**/*`, `**`, `*`) and ancestor
instructions per directory. `--severity error` hides warnings.

The command exits with a nonzero status when it reports an error. With
`--strict`, warnings fail it too, which suits a CI check. Agents can run the
same check with the read-only `lint` MCP tool.

## Inspect and recover

`hub status` reports agent configuration under `agent_configuration`, with a
`project` and a `user` object: `configured`, `agents`, `agent_choice`,
`agents_skipped` and any `unfinished_publication`. Its human output prints a
`!` line for an unfinished publication and a `skipped` line for each agent left
out. `hub setup --dry-run --details` shows the full review.

### Finish an interrupted publication

If a publication stops part-way, the next `hub setup` (or MCP `setup`) finishes
it exactly as you accepted it, without asking again, as long as every affected
entry or definition still holds the value it had before or the value being
written. Hub checks this pending publication before validating `hub.yml` for
new onboarding.
`hub setup --dry-run --details` then reports `unfinished_publication`, with
`action: finish` and the entries it `writes`.

If Hub cannot verify a pending Claude Code connection approval, the review
offers to discard the interrupted publication. It names any settings file Hub
could not read or validate so you can correct it and run setup again.

When an entry or definition changed since, the review lists the changes under
`changed`, by destination and name without their values, with
`action: discard`, and offers to discard the unfinished publication.
Confirming keeps the changed entries' current values and the entries already
written, with their ownership, drops the changes not yet written and records
the publication as discarded. Setup then continues with its ordinary review,
where a changed entry follows the usual rules: one Hub does not own that holds
a different value is reported as an `ownership_conflict` and preserved.
Declining writes nothing. Over MCP, accepting the discard returns the discarded
result; call `setup` again for the publication.

## Reference

| Path | Committed | Contents |
| --- | --- | --- |
| `.hub/config.yml` | Yes | `schema_version`, optional `packages`, `permissions.authority`, `attribution`, `approvals` ([Hub's own MCP tools](mcp.md#choose-which-tools-ask)) |
| `.hub/mcp/<id>.yml` | Yes | One server: `connection`, optional `enabled`, `agents`, `permissions`, `exposure`, `targets`, `hooks` |
| `.hub/local/config.yml` | No | General overrides for skills and permission authority |
| `.hub/local/mcp/<id>.yml` | No | Local server or [per-server overrides](#override-settings-for-yourself) |
| `.hub/local/agent-config/` | No | The agents you set up, ownership records and publication history |
| `.hub/local/agent-setup/hub/` | No | Which project agent files `hub mcp setup` registered Hub in, keyed by path relative to the project, so they move and copy with it |

Every file refuses unknown fields, `null`, duplicate keys and YAML aliases.
