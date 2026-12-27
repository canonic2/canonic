# Configure project MCP servers

Shield automatically applies installed pack permissions to matching MCP servers
configured in Claude Code, Codex, Antigravity CLI and Copilot CLI. Choose a pack and confirm it, and its
MCP rules apply without another association or per-tool host approval setup.
Adding a permission pack never enables or launches a server.

## Use an existing server

Keep the server in your agent's existing configuration, including configuration
published by another tool. Shield reads supported project and user scopes and
matches command/arguments or the HTTP endpoint against the pack's integration
criteria. You may choose any server alias the host supports; the name does not
need to match the pack. Detection neither starts the server nor edits its settings.

Claude discovery uses the stable project root's `.mcp.json` and the exact
project entry in the user's `.claude.json`; changing the tool's working directory
does not load descendant MCP or settings files. The same holds for connections
Shield set up, and Claude MCP calls made from a nested Shield project inside the
session project, such as a worktree, follow the session project's policy.
Project-file servers need an
applicable `enabledMcpjsonServers` entry or `enableAllProjectMcpServers: true`.
User settings can supply approval directly. Repository settings contribute
approval only with recorded workspace trust in the user's project state;
repository content cannot establish its own trust. In a workspace checkout
Hub created, Hub's own record of the servers it set up there also counts as
approval on macOS and Linux. The checkout must be listed in Hub's per-user
record of the workspaces it created for that project, under `~/.hub/`, which
no repository can supply; files in the checkout alone never count. An entry
matches only when it is exactly the `.mcp.json` entry Hub published. Servers
you disabled for that project or the workspace stay unbound. Disabled
lists still win. Unapproved servers do not supply pack matches or
precondition alternatives.

Codex discovery reads project `.codex/config.toml` layers only when its user
configuration records the enrolled root as `trust_level = "trusted"`, with no
explicitly untrusted layer on the path to the current directory. Missing or
untrusted project trust leaves project files out of the observation; supported
user servers remain eligible independently. A workspace checkout Hub created
and lists in its per-user record is the exception, because Hub trusts it for
its own Codex launches: Shield then identifies the `.codex/config.toml`
entries that are exactly the ones Hub published there, when you trust the
project or, on macOS, when the file holds exactly Hub's servers and nothing
else. A trust decision you recorded for the
workspace folder, or an untrusted project, leaves them out. Discovery never
writes trust or approval settings. Host-only approvals or session overrides
that these files cannot establish remain outside automatic identification.

Antigravity CLI discovery reads the user's `~/.gemini/config/mcp_config.json`
and `.agents/mcp_config.json` in the same folders Antigravity does: the
project's parent folders up to its repository root, the project folder and each
folder down to the session's workspace folder. Antigravity loads those files without a trust
setting, so Shield reads them the same way. An empty user file holds no servers.
A server with `"disabled": true` borrows no allowance, and settings such as
headers or OAuth leave the server to Antigravity's own permission prompt. In a session with folders
added through `--add-dir`, MCP calls keep Antigravity's prompt, because another
folder could define the same server name. A policy Allow answers with `auto_approve`, so allowed calls run
without Antigravity's default prompt; an explicit `permissions.ask` or
`permissions.deny` rule in Antigravity's settings still applies.

Copilot CLI discovery reads `mcp-config.json` in the user's `~/.copilot` folder,
or in `COPILOT_HOME`, and `.mcp.json` and `.github/mcp.json` in the project's
parent folders up to its repository root, the project folder and each folder
down to the session's working directory. Copilot names an MCP tool
`<server>-<tool>` and reports nothing else about its server. In that name it
writes `-` for every character other than a letter, a digit, `_` and `-`.
Shield takes the longest configured server name that begins the tool name. It
knows the tool by Copilot's spelling, so a pack rule for a tool named
`docs.read` does not apply to Copilot's `docs-read`.

No pack rule applies, and the call keeps Copilot's own permissions, when:

- no configured server's name begins the tool name;
- the name belongs to one of Copilot's built-in servers;
- the tool name reaches Copilot's 64-character limit and may be cut short;
- the server's name has an uppercase letter or a character Copilot writes as
  `-`, such as a space or `.`, starts with `-` or `_`, ends with `_` or holds
  `__`;
- the server's entry holds settings Shield does not compare, such as a
  non-empty `headers` map or a legacy SSE endpoint.

While a pack with MCP rules is installed, Shield refuses a Copilot MCP call it
cannot place:

- When one server's name begins another's, such as `acme` and `acme-browser`, a
  tool name cannot tell the two apart. Shield refuses the longer name's calls
  until you rename one. Copilot's built-in server names count too, and a file's
  server named like one of them, such as `github-mcp-server`, is refused: no
  file shows which of the two Copilot runs.
- Shield does not apply Copilot's precedence between files. A name configured
  in two of them is a duplicate alias, and so are two names Copilot writes the
  same way, such as `acme docs` and `acme.docs`.
- A file Shield cannot read leaves every MCP call's server unknown.

Servers added with `--additional-mcp-config` or by a plugin are in none of
these files. Give them names that no configured server's name begins, and that
begin none. With policy schema version 2, a pack's Allow leaves approval to
Copilot; Ask and Deny decisions and your own rules' Allow still apply. `shield status` and `shield doctor`
do not list the servers Shield finds for Copilot; a refusal names the problem
instead.

Once a pack update is reviewed and written, its new rules take effect.
Existing host approval entries for old tool names do not limit
Shield's current rules. A newly configured matching server or an alias rename
needs no pack reinstallation or Shield configuration edit. A tool with no matching
rule follows ordinary policy fallback; a new name does not inherit an old name's
permission by similarity.

Run `shield status` or `shield doctor` to inspect discovered aliases, matched
packs and unsupported or ambiguous configuration. Shield's native hooks
must be installed and loaded for decisions to reach the agent. Codex uses its
PermissionRequest hook to allow a call that otherwise needs a generic tool prompt.
Shell prefix rules do not decide MCP calls.

With policy schema version 2, a pack's Allow for a third-party MCP call in
Claude Code's Accept Edits mode leaves approval to Claude Code, while
[your own rule's Allow](#write-your-own-rules-for-a-server) answers it. An active pack
can [declare a native permission](#declare-native-tool-permissions) for an
exact tool. Shield's PreToolUse hook still returns applicable policy Ask and
Deny decisions. Claude reports the server name and configuration scope. A session
can keep using its startup connection after the project file changes.
[Claude Code's MCP setup guide](https://code.claude.com/docs/en/mcp-quickstart#troubleshooting)

Discovery supports ordinary stdio settings and endpoint-only HTTP entries.
Unsupported headers/authentication fields or connection formats cannot establish
a pack allowance. Duplicate aliases in competing scopes refuse rather than guess
which server the host selected. SDK/session overrides whose effective connection
is not observable remain outside automatic identification; matching a file entry
does not attest the running server's identity.

Aliases beginning `plugin_` or `claude_ai_`, and `codex_apps`, belong to host
connector namespaces for this adapter boundary. They cannot establish a pack
match from configuration files. Their native calls retain host permissions;
an explicit Shield connection claiming such an alias is refused.

When an active pack declares MCP integrations, discovery must read the relevant
configuration files before it can classify an alias as external. An unreadable,
malformed or oversized shared file blocks third-party MCP authorization, including
otherwise unrelated servers: Shield cannot exclude a conflicting alias in that
file. The current per-file limit is 1 MiB. Inspect `shield doctor` and repair the
file. A malformed entry for a different, identifiable alias does not block the
requested server; an unparseable whole file cannot provide that isolation.
When no active pack declares MCP integrations, a call whose server Shield
cannot identify keeps the agent's own permissions, unless one of your own rules
asks about or denies that tool on that server. Shield then refuses the call and
names the problem in the agent's settings.

## Write your own rules for a server

A project rule can decide a tool of any server in the settings of Claude Code,
Codex, Antigravity CLI or Copilot CLI, whether or not a pack covers the server.
Name the server as `host:` and its name in the agent's settings:

```yaml
- id: acme-status
  decision: allow
  conditions:
    domain: mcp
    server: "host:acme"
    tool: status
```

This Allow runs `status` without the agent's prompt. Ask and Deny rules apply
the same way. When the rule does not decide a call, because it lists other
arguments for example, or no rule names the tool, the agent's own permissions
do, unless a pack covers the server or Hub decides the tool. In other agents
MCP calls keep the agent's own permissions.

The name says which entry of the agent's settings a rule means, not which
program that entry starts. To check the program too, add a
[`connection` condition](#write-mcp-permission-rules). Preview a call with
[`policy_evaluate`](project-mcp.md#diagnostic-input-and-snapshots).

## Apply Hub's tool decisions

A project whose Hub configuration names Shield as the permission authority
(`permissions.authority: shield` in `.hub/config.yml`) keeps its per-tool
decisions in Hub's MCP definitions:

```yaml
# .hub/mcp/acme.yml
permissions:
  tools:
    search: allow
    publish: ask
    purge: deny
```

`hub setup` reviews those decisions and hands them to Shield in
`.hub/local/agent-config/tool-decisions.json`, or in
`~/.hub/agent-config/tool-decisions.json` for servers you define for every
project. Shield applies them in its hook for Claude Code, Codex, Antigravity
CLI and Copilot CLI, to the server it finds under that name in the agent's
settings. No permission pack needs to cover the server. In other agents MCP
calls keep the agent's own permissions, and `hub setup` says so when it hands
decisions for one. In Copilot CLI the decisions reach the servers whose calls
Shield [can place](#use-an-existing-server); the others keep Copilot's own
permissions.

Both declarations count:

| Hub's definition | Shield's rules | Result |
| --- | --- | --- |
| Allow | No rule decides the call | The call runs without a prompt |
| Allow | A rule asks or denies | Shield's Ask or Deny |
| Ask or Deny | No rule decides the call | Hub's Ask or Deny |
| Ask or Deny | A rule allows | Hub's Ask or Deny |
| No decision | Any | As without Hub: Shield's rules where a pack matches the server or your own rules name the tool, otherwise the agent's own prompt |

A pack's rules and your own rules count as Shield's rules for the tools they
name. A pack's fallback rule, which asks about the tools the pack does not
name, is not a decision: Hub's decision for such a tool applies.
`permissions.default: allow` or `deny` in the definition covers the server's
other tools the same way.

Some agents report a tool under a rewritten name, with punctuation replaced
by underscores, or by hyphens in Copilot CLI. Shield matches the name as your
definition writes it, with an underscore in place of any character that is no
letter or digit, and with a hyphen in place of any such character but an
underscore. When two tools of a server share one rewritten name, the stricter
of their decisions applies to both there.

A connection you [declare in Shield](#declare-a-connection) keeps the
project's policy for it. Hub's decisions apply to the servers Shield finds
only in the agent's settings.

To restrict the calls of a tool Hub allows, add
[your own rule](#write-your-own-rules-for-a-server) for it. This one denies a
search outside two regions and leaves the others to run:

```yaml
id: search-approved-regions
decision: allow
conditions:
  domain: mcp
  server: "host:acme"
  tool: search
requirements:
  fields:
    /region: {text: {one_of: [us-east-1, eu-west-1]}}
on_unmet:
  decision: deny
```

`policy_evaluate` returns the same decision the hook applies, with the reason
`hub-tool-decision` when Hub's decision settled the call. To change such a
decision, edit the server's definition and run `hub setup`; a Shield rule
cannot allow what the definition asks about or denies.

A new project's write exclusions cover the handed file, so Shield refuses an
agent's writes to it. A project set up earlier keeps the exclusions it has:
add `.hub/local/agent-config/tool-decisions.json` to
`access_paths.deny_write` there, or an agent can write itself an Allow in
that file. Shield reads the file as part of the checkout, like the agent
settings beside it. It reads only the decisions Hub wrote for the call's
server, and an entry that is not `allow`, `ask` or `deny` decides nothing.

## Declare a connection

Optionally add `mcp` to `.shield/config.yml` when Shield should publish a connection
or project rules need a stable connection ID. Each key is a project connection ID;
`agents` maps agent names to the server aliases those hosts use:

```yaml
schema_version: 1
packs: []
rules: rules.yml
mcp:
  cloud:
    transport:
      type: http
      url: https://cloud.example.com/mcp
    agents:
      claude: acme_cloud
      codex: cloud
```

Shield reads the connection from the file on the next request. To write it into
the agents' MCP settings, run `shield mcp setup`, or in an agent session have
the agent call `mcp_setup` with the selected `agents` (for example,
`["claude","codex"]`); `shield status` reports agents whose entries differ from
the file. `mcp_setup_preview` inspects the same selection without writing. Connection changes an agent
proposes through `policy_propose` show a confirmation form that masks sensitive
values and labels them as added, changed, removed or unchanged, so a masked edit
is still visible for review; approval also writes the registered agents'
entries. Restart the affected connections afterwards.
Setup does not install connectors or configure credentials.

Supported host aliases start with a lowercase letter and contain lowercase
letters, digits, underscores and hyphens, up to 64 characters. Claude preserves
hyphens in tool names; Codex encodes them as underscores. Shield keeps the
original configuration key and resolves the encoded name to exactly one server.
For example, Codex tools for `chrome-devtools` use `chrome_devtools`, without
requiring a second definition or a rename.

The encoded namespace cannot contain repeated `__` or end in an underscore;
those spellings conflict with the host tool delimiter. Two Codex aliases such as
`acme-browser` and `acme_browser` collide and must be renamed or removed, even
when they appear in different configuration scopes. Host-owned plugin/app names
cannot be claimed by a project. Unsupported spellings refuse explicitly.
Doctor reports the original alias, its `tool_namespace`, and a `diagnostic`
when resolution fails. Stable project and pack integration IDs are independent
of these host alias restrictions.

Stdio transports use `type: stdio`, a `command`, an `args` array and an optional
string-valued `env` map. Argument boundaries are preserved. HTTP transports take
a URL without embedded credentials. OAuth headers, secrets, user-wide configuration
writes and automatic credential setup are outside this projection. Automatic
matching can read supported user-level entries without projecting them.

The connection is independent of packs. A matching manual project entry can be
bound without transferring ownership. A conflicting alias requires resolution;
Shield never replaces it silently. Setup tracks only entries it creates, detects
edits to owned entries, and removes only those entries. Set `enabled: false`,
then rerun setup to withdraw an owned entry.

## Bind a pack integration

A managed connection may explicitly name a pack integration for defaults or an
additional constraint. This association is optional for automatic matching:

```yaml
mcp:
  cloud:
    transport:
      type: defaults
      pack: acme/cloud
      integration: hosted
    agents: {claude: acme_cloud, codex: cloud}
    packs: {acme/cloud: hosted}
```

An MCP precondition alternative with no applicable enabled connection does not invalidate
the pack's other integrations or CLI rules. Alternatives naming only unbound
integrations are dropped. An active gate with no remaining alternatives still
applies its Ask/Deny decision; removing an alternative cannot remove a restriction.

Use the exact selected pack identity. Registry selections prefix the pack ID
with the registry's stable identity, such as `acme-registry/acme/cloud`;
use that same identity in both `transport.pack` and `packs`.
`type: defaults` resolves the integration's defaults from the selected pack.
Alternatively supply an explicit stdio or HTTP transport while retaining the
association. Removing a pack withdraws its association and contributed rules;
the independently configured server remains. Referenced defaults are retained as
explicit connection settings when their pack is removed.

Project rules address the stable ID (`cloud`), while pack rules address their
declared integration (`hosted`). Host aliases route requests to configured
connections. Enabled servers matching installed pack criteria receive the current
pack policy automatically. Your own rules address other servers in the agent's
settings as [`host:<name>`](#write-your-own-rules-for-a-server). Calls no
policy decides retain host permissions. Managed calls are checked against
their reviewed host entry; drift blocks them pending a new `mcp_setup` review
in the session.
Classification and enforcement share one loaded policy per call.
If the policy files cannot be loaded, Shield cannot establish that a server is
external, so all third-party MCP authorization calls fail closed, including calls
to otherwise external servers. The failure names unavailable MCP bindings and
directs the operator to `shield doctor`. Shield does not infer an external server
from a failed policy load.

Shield also checks known competing file scopes read-only. Claude local/user
entries in `.claude.json` and nested `.mcp.json` files cannot reuse a bound alias.
The check honors `CLAUDE_CONFIG_DIR`. Codex user `config.toml` and closer project
`.codex/config.toml` layers cannot reuse it either; `CODEX_HOME` is honored.
Identical entries and normalized-name collisions also require resolution.
Malformed, unreadable or linked scope files refuse verification. These checks
never change the other scopes or bind their servers to the project.

These file checks do not prove which server the running host selected. Session
flags, SDK-supplied servers, dynamically replaced connections and managed
configuration are not fully observable through the native hook. MCP allowances
and launch-setting restrictions are conditional on the host actually using the
reviewed project connection. Shield does not guarantee enforcement against a
server substituted through an unobserved scope. Effective connection identity,
host loading and running-connector identity remain unverified.

## Use local overrides privately

The `mcp` map in `.shield/config.local.yml` replaces whole connections
by ID. Supply the complete effective connection, including its transport and
bindings; empty `args`, `env`, `agents` or `packs` explicitly clear those parts.
You can disable a shared connection or add a local-only one this way.
Local connection changes in proposal views, approval arguments and publication
receipts contain the connection ID, layer and change kind, without before/after
settings. The human confirmation form compares the private candidates with
sensitive values masked and hidden differences labelled; those details are not
copied into the public change record.

Existing native entries whose complete transport matches the active local
connection work without setup or host-file changes. Shield checks the command,
arguments and environment, together with competing agent configuration scopes.
Setup also preserves these entries and their existing ownership. Removing Shield
leaves them in place. This verification does not require a Git repository.

When Shield writes local stdio settings, it uses private indirection. Host files
contain a Shield launcher, project selector and opaque random token; the connection ID, transport
digest, command, arguments and environment stay in private runtime state. Tokens
retain the same locator for the same connection, agent and alias; approved
transport changes rotate a separate random host-entry generation. Cached launch
commands resolve the current approved transport. Removal, disabling or renaming
the binding revokes its locator. The launcher replaces itself with the connector,
preserving native stdio and signal ownership. `.shield/state/` permissions must be private.
Approval publishes registered connection entries automatically, and interrupted
publication resumes in the same session or from a cached launcher. Reloading an
already running connector depends on the agent host.

Launcher setup works without Git and with tracked host files, including
`.mcp.json` and `.codex/config.toml`. It does not change repository tracking or
ignore rules. Private transport settings remain in private runtime state; generated
host entries contain only launcher information. Supported project MCP launchers
use the installed `shield` command and `--project .`, plus the project-relative
`--config` file when setup ran with one
([where the configuration lives](policy-files.md#where-the-configuration-lives)). Copying or moving a workspace
closes its old private tokens. On runtime startup, Shield replaces an exactly
owned launcher with a fresh token when the reviewed binary and connector settings
still match. This needs no new permission review. Edited or missing entries stay
untouched and unavailable until resolved; other matching entries can recover.
Connector settings you supply can still contain machine-specific paths.
Native Codex setup also publishes [workspace write roots](policy-files.md#declare-project-access)
into `.codex/config.toml`. Those entries contain effective local paths, so keep
that file machine-local when using write-root publication.
Review the host-file diff before committing or sharing it; Shield does
not inspect Git tracking or alter it. Local HTTP overrides work when
an existing native entry matches exactly; generating a new private HTTP entry is
unsupported and refuses before host writes. Shield never drops a local override
as a fallback.

Managed connection, association, binding and enablement edits use in-session
confirmation forms, including on Codex. Ordinary tool permission alone does not
approve private connection settings.
Read-only automatic matching uses the installed pack's authority without an
additional connection confirmation or configuration write.
Permission-only MCP proposals retain the existing `policy_apply` workflow.
Changing a pack setting or release that changes resolved connection settings
also requires the connection-settings form; a mixed proposal is never partly written.

## Write MCP permission rules

Pack rules use the integration-scoped `mcp` domain; exact-request MCP captures
are project-only, so a pack cannot escape association through a captured request.

Use ordinary requirements, preconditions, pack settings and custom overrides. For
example, an explicit region requirement fails when the field is absent, null or
outside the allowed set:

```yaml
id: inspect-cloud
decision: allow
conditions:
  domain: mcp
  server: cloud
  tool: inspect
requirements:
  fields:
    /region: {text: {one_of: [us-east-1, eu-west-1]}}
on_unmet:
  decision: deny
```

This custom document needs `structured-rules-v1` and `requirements-v1`.
Put mandatory presence checks in requirements or a precondition with Deny on
unmet evidence. A Deny condition using `not` does not match an omitted field.

The `connection` predicate uses the same typed field-map grammar over connection
facts: `/transport/type`, `/transport/command`, `/transport/args`,
`/transport/env`, `/transport/url` and `/source` (`project`, `local`,
`host-project` or `host-user`). Declare
`mcp-connection-facts-v1` when using it. These facts describe launch settings,
not remote credentials, OAuth identity or every region used by a script.
They are derived from the selected connection; tool input cannot supply them.
Automatically discovered settings carry observed provenance, rather than reviewed
connection provenance.
There is no generic server-default inference or script analysis.

An integration may declare `effective_fields` with `mcp-effective-fields-v1`.
Each named fact supplies an `argument` pointer and a `default` pointer into the
configured transport. A present argument wins, including null or a wrong type;
only an omitted argument may use the configured setting. Rules read the result
under `/effective/NAME`; `/evidence_sources/NAME` identifies its source and
pointer. Use this declaration only where the verified connector/tool semantics
support that precedence. Unknown defaults stay absent and cannot pass a required
gate. These mappings do not invent tool arguments or modify forwarded calls.

Ask follows the host's supported approval. In a project with legacy policy,
the session's [mode](session-modes.md) or the confirmed default mode applies,
and `allow-asks` may let an Ask proceed. Use Deny for mandatory
restrictions. Native third-party server defaults remain `prompt` in generated
Codex configuration. Shield's own tool approval selections remain separate.

## Declare pack defaults and command fields

A pack declares `mcp_integrations` keyed by integration ID. Each definition has
`transport: stdio|http`, typed `fields` over the transport object, and optional
`defaults`. Declare `mcp-integrations-v1`. Defaults may use whole-value typed
references such as `env: {ACME_PROFILE: {setting: profile}}`; existing setting
bindings supply the value and layer. Unset optional values make those defaults
unavailable without disabling command-only use of the pack. References are not
string interpolation.
Pack admission checks the resolved sample's transport shape even when settings
are unset: environment entries must resolve to strings and arguments to a string
array. Errors name the integration and referenced settings without their values.
Endpoint syntax and integration predicates are checked against actual resolved
settings, rather than placeholder sample strings.

An optional `command_fields` map associates an exact tool name with a fixed
`executable`, JSON `pointer` and `encoding` (`argv-v1` or
`posix-literal-v1`). Packs declare `mcp-command-fields-v1`; projects can also
declare this map on a connection. Use it only after verifying that tool's
interpretation of the field. An argv field includes the executable as its first
element. Literal strings support quoting and escaping, with no expansions,
shell operators, wrappers or executable substitution.

Shield evaluates the derived command through command rules and gates, then
keeps the stricter outcome of command and outer MCP policy. Unknown remote cwd,
filesystem and environment cannot satisfy local-path requirements. Invalid or
missing mapped fields cannot establish Allow through the mapping. Python or
general script tools need their own execution policy.

Pack decision fixtures can supply an `mcp` connection map alongside `input`.
This exercises explicit association and resolved settings through the same
candidate evaluator as runtime policy; the fixture starts no connector.

## Declare native tool permissions

A pack can add `permissions` to an MCP integration to decide whole tools in the
agent's own settings, so the agent does not add its own prompt to Shield's
decision; [choose the decisions](#choose-the-decisions) says which to declare.
Include `mcp-tool-permissions-v1` and `mcp-integrations-v1` in the
pack's capabilities.

```yaml
mcp_integrations:
  images:
    transport: stdio
    fields:
      /command: {exact: acme-images}
    permissions:
      image_edit: allow
      image_review: allow
      image_delete: deny
```

The declaration names no agent. Shield publishes it as Claude Code permission
rules and as Codex tool settings, as described below.

Packs that declare `agents.claude.permissions` with
`claude-mcp-permissions-v1` keep working. That form applies to Claude Code
only. An integration declares one form or the other, not both. Moving a pack
from `agents.claude.permissions` to `permissions` shows in the pack review as
a change of the agents each tool decision applies to.

An integration can declare up to 2048 tools. Each name is exact and unqualified,
with up to 128 ASCII letters, digits, underscores or hyphens. The `__` separator
is reserved. Each tool has one decision: `allow`, `ask` or `deny`. Shield uses
the configured alias of a matching server. For the alias `images`, the example writes
`mcp__images__image_edit` to `permissions.allow` in `.claude/settings.local.json`.

Shield publishes these entries during reviewed setup, policy activation and
first use in a registered folder. A new workspace that adopts the committed
Hub definition gets its native MCP permissions from the workspace's active
policy. First use never restores an entry you removed or grants approvals to a
server whose settings you changed; run `shield mcp setup` to review those.
When Hub manages the integration, Hub publishes the configured connections and
hooks, and Shield publishes the pack's native permissions. Run reviewed
`shield mcp setup` to reconcile entries after changing a server in Claude or
Hub directly. Shield preserves existing user entries and updates or removes its
own entries when the active declarations or bindings change. The existing pack
review lists changes to whole-tool declarations. For conflicting declarations,
Shield emits the most restrictive decision. Claude applies Deny before Ask and
Ask before Allow across its settings.

In Codex, Shield writes the decisions into the server's table in the project's
`.codex/config.toml`: Allow as `approval_mode = "approve"` and Ask as
`approval_mode = "prompt"` under `[mcp_servers.<alias>.tools.<tool>]`, and Deny
by adding the tool to `disabled_tools`. For the alias `images`, the example
writes:

```toml
[mcp_servers.images]
command = "acme-images"
disabled_tools = ["image_delete"]

[mcp_servers.images.tools.image_edit]
approval_mode = "approve"

[mcp_servers.images.tools.image_review]
approval_mode = "approve"
```

Shield writes these settings into the tables it projects from `mcp:` and into
tables that Hub or you define in the project file, and only for servers Codex
loads from that file alone. A server also defined in `~/.codex/config.toml`
gets no settings, and neither does a table Shield does not project that sets
`default_tools_approval_mode`, as Hub does when it manages tool approvals
itself. Shield keeps an approval mode you set for a tool and removes only the
settings it wrote.

A native permission applies to the entire named tool. For a call the Shield hook
receives, Shield still checks the arguments and returns applicable per-call Ask
or Deny. The agent applies native permissions whether or not the hooks load.

### Choose the decisions

A native permission only controls the agent's own prompt for the whole tool.
Shield's hook still decides each call it receives, as it does for commands
covered by [Codex prefix rules](policy-rules.md#codex-prefix-rules). Declare:

- **Allow** for every tool the pack allows or asks about. If the pack's rules
  ask before `image_edit` writes outside the project, Claude Code still asks
  for that call, and in projects with explicit policy, Codex refuses it with a
  one-time `request_approve` route. Projects with legacy policy handle the Ask
  through their [default mode](claude-project.md#codex-approval-handling), with
  or without the native setting. The Allow only removes the agent's duplicate
  prompt.
- **Deny** only for a tool the pack denies on every call. The agent then blocks
  or hides the tool before Shield sees it, so no Shield rule can allow a call.
- **No Ask.** A native Ask makes the agent prompt on every call, even calls
  Shield allows.

This relies on Shield's hooks running. Codex runs a project's hooks only after
you approve them with `/hooks`; until then, a natively allowed tool runs without
Shield's check.
