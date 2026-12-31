# Policy files and settings

Shield enforces exactly what your project's policy files say. There is no
saved copy to activate or repair: the next request after a file changes is
decided by the changed file.

## The files

The policy files live together in one folder, the authoring bundle: `.shield/`
by default. The table uses that location.

| File | Committed | Holds |
| --- | --- | --- |
| `.shield/config.yml` | Yes | Selected packs, pack settings and rule overrides, connections, shared settings |
| `.shield/rules.yml` | Yes | Your project's custom rules |
| `.shield/shield.lock` | Yes | The exact pack releases the configuration selects |
| `.shield/config.local.yml` | Ignored by default | Your own settings and pack values, layered over `config.yml` |
| `.shield/rules.local.yml` | No | Your own custom rules |
| `.shield/shield.local.lock` | No | Releases your local layer selects |
| `.shield/.gitignore` | Yes | Keeps the local files and `state/` out of Git |
| `.shield/state/` | No | Runtime state: pending requests, grants, history and proposals |

When `shield init` or first-run `shield setup` creates a policy bundle, it adds
`config.local.yml` to that bundle's `.gitignore`. Remove that entry if you want
to track the file. Later Shield operations preserve that choice. A copied, moved
or cloned folder gets runtime state on first use.

## Where the configuration lives

Shield uses the first of these that applies:

1. The file you pass with `--config PATH`.
2. `.shield/config.yml`.
3. `.config/shield/config.yml`, for projects that group tool settings under
   `.config/`.

The two default folders are never combined. When `.shield/config.yml` exists,
Shield uses it even if it is invalid, and reports the problem rather than
falling back to `.config/shield/`. A `--config` file that is missing or
unreadable is refused; Shield does not use a default instead.

The rules, locks and local files sit beside the selected `config.yml`, and
paths inside the configuration are relative to that folder. With the grouped
layout the bundle is `.config/shield/`, which gets its own `.gitignore` for the
local files:

```text
.config/shield/
  config.yml
  rules.yml
  shield.lock
  config.local.yml   # ignored by default
  .gitignore
.shield/
  .gitignore
  state/             # runtime state, always here
```

Runtime state stays in `.shield/state/` whichever configuration is selected.
`shield status` shows the selected file and any default file it is not using:

```text
Configuration: .config/shield/config.yml
```

`--config` works with every command, including `shield init`, which creates
the file there. A relative path is resolved from the folder you run the command
in. Without `--project`, the project is the nearest folder above you that
holds the `--config` file or Shield's own files, so a checkout whose only
configuration is that file works from its root or any subfolder. When you set agents up with `--config`, Shield adds the same file, relative
to the project, to the hooks and MCP entries it writes, so agents enforce the
same policy. That file must be inside the project. The Hub integration uses a
default location; use `.config/shield/` there instead of `--config`.

Folders that earlier releases set up keep their state in `.shield/review/`;
Shield renames it to `.shield/state/` the first time it opens the folder, and
adds `state/` to `.shield/.gitignore`.

## Declare project access

New projects use `schema_version: 2`. The project folder, the Hub-managed
worktrees Shield verifies for it and the agent's writable working files (such as
its temporary folders and skill libraries) are always readable and writable. The
agent's read-only working files, such as session output and installed plugin
assets, are always readable. Shield verifies the worktrees Hub creates, not
folders registered with `hub workspace attach`. A folder inside the project with
its own Shield configuration is a separate project, and commands
[started there](hook-refusal-codes.md#invalid-context) need a write access path
unless Shield verifies it. `access_paths` adds other locations and excludes
content. A write root also covers reads. To keep part of the project
read-only, list it in `deny_write`. In this example, the project gains a read-only reference folder
and certain files have explicit exclusions:

```yaml
schema_version: 2
packs: []
access_paths:
  read: [/srv/acme/reference]
  deny_read: [.env, private/]
  deny_write: [.shield/config.yml, .shield/rules.yml]
```

Everything inside a readable folder can be read, including another
checkout's `.shield/state/` and cache, and your own `~/.shield` folder if you
list it. Only `deny_read` and Deny rules take reads away. Writes to Shield's
state, cache and policy files stay protected in every folder.

In every list, `.` on its own names the project folder. Grants otherwise use
absolute native paths, and a `.` grant changes nothing because the project is
already included. Exclusions take project-relative or absolute paths and cover
descendants, and they win over every grant, including the project's own. For
example, `deny_write: [.]` lets agents read the project without changing it, and
`deny_read: [.]` keeps them from reading anything in it.
Use `config.local.yml` to add personal roots and exclusions. An exclusion
applies even when a matching command rule allows the request. `gate explain
.env` uses metadata. A diff reads content, and a real discard can write the
selected path. For effects Shield cannot verify or find in a declared scope,
explicit rules still apply and the host handles the remaining permissions.

### Directory access in agents

Shield also tells each connected agent which folders it may work in, so the
agent doesn't ask before writing where your policy already allows it. The
folders are your effective `access_paths.write` grants from both
configuration files and, when the project is a Hub project, its other
workspaces: the main checkout, every workspace Hub created and every Git
worktree of the project you attached to Hub. A `.` grant resolves to the project
folder. Read-only grants are not published, a folder
inside another listed folder is covered by it, and Shield's hooks still
enforce exclusions and policy rules inside every listed folder.

| Agent | Setting Shield writes |
| --- | --- |
| Codex | `.codex/config.toml`, `sandbox_workspace_write.writable_roots`. Restart Codex to load changes. This list doesn't change Codex's sandbox mode or approvals |
| Claude Code | `.claude/settings.local.json`, `permissions.additionalDirectories` |
| Gemini CLI | `.gemini/settings.json`, `context.includeDirectories` |
| OpenCode | `opencode.json`, `permission.external_directory`, only when the file uses that older permission map. Newer OpenCode configuration already allows folders outside the project |

GitHub Copilot CLI and Antigravity CLI have no project setting for this, so
they keep asking for folders outside the project. Restart a running agent
after its setting changes.

OpenCode applies the last pattern that matches a path, so Shield adds its
entries after yours and leaves your patterns in place. It doesn't grant a
folder whose name contains `*`, `?`, `[`, `]`, `{` or `}`, or a folder that one
of your patterns denies or asks about below it.

Setup, policy activation, local upkeep and Hub workspace changes reconcile
these settings. Shield preserves existing entries and other settings,
including entries inside an older generated Codex table. It records ownership
only of entries it adds. Revoking a grant, removing a workspace, disabling
Shield or disconnecting an agent removes only those owned entries. Entries
that existed before Shield connected remain yours to review and remove.
Invalid TOML or JSON, or a malformed list, requires repair before Shield can
publish; it is never replaced with an empty configuration.
The resulting files contain machine-local paths. Hub workspace folders go
only into a settings file Git ignores in that checkout; a file Git would
commit, because it is tracked or not ignored, gets your policy's write grants
alone, and Shield withdraws workspace folders it added there before. To give
an agent the workspace folders too, have Git ignore its settings file (for
example in `.git/info/exclude`), stop tracking it if it is tracked, and run
`shield setup`. Write grants are published wherever the agent reads them, so
an absolute grant also lands in a committed file; check tracked agent
settings before sharing them. Shield does not change your Git index or
ignore rules.
If publication is interrupted after adding entries, Shield refuses to infer
ownership from matching entries. Recovery lists potentially unmanaged entries.
Review those entries; keep user-owned roots. To return an intended grant to
Shield management, remove that entry manually and run `shield mcp setup` so
Shield can add and record it again. Repair malformed settings before retrying.

## Migrate a legacy project

`shield status` and `shield doctor` identify legacy project policy. Run
`shield policy migrate --dry-run --json` to inspect the planned change, then
`shield policy migrate` to review and confirm the exact candidate. Migration
keeps selected packs and their settings, authored rules, and shared and local
ownership. Existing configured roots become explicit grants. Session and
default modes and legacy argv grants stop applying to the project. Explicit
policy supports [temporary policy batches](session-grants.md) and
[conversation Ask modes](session-modes.md). Pack
and custom rules that test read or write roots keep the project, verified Hub
worktrees and agent working folders, plus your declared grants. Review the
roots the migration lists and any effects your host will decide before
confirming. Edits to valid policy files take effect
on the next request. Migration reconciles the generated Codex prefix file
against the active pack and custom rules. Review any host access listed by the
migration, then restart Codex to reload its permission rules. If a previous
migration left the file missing, use the reviewed [MCP setup](claude-project.md)
workflow to restore the projection.

## Stop publishing Codex prefixes

In schema v2, add `publish_codex_prefixes: false` to the project
`.shield/config.yml` to opt out of generating `.codex/rules/shield.rules`.
Publication defaults to enabled. The next request Shield handles removes the
file it generated. If someone edited that file, review `shield mcp setup` for
the installed integration to remove it. Restart Codex after the file is
removed, because an existing session can still use its loaded rules. Shield
keeps checking requests against the same project policy and can refuse a
request that a previously published prefix might still elevate. To restore
publication, remove the setting or set it to `true`, then review setup and
restart Codex.

## Change the policy

Change policy with the commands, which show the change, ask you to confirm it
once in the terminal and write the files:

```sh
shield pack add acme/node
shield rule add
shield policy review
```

`shield policy review` also reviews an agent's pending proposal. Confirmation
belongs to the person who owns the host or terminal. Shield applies the
project's ordinary path rules to policy source files. Private runtime state
and confirmation routes have their own protections.

You can also edit the files by hand. Shield reads them on the next request; an
edit that makes them invalid prevents policy from authorizing requests, and
`shield status` names the problem. When one custom rule is invalid, status,
doctor and the hook refusal name its file and rule ID, such as
`.shield/custom.json, rule acme-scripts`. For a file that does not match the
schema, they also give the problem with its line and column, such as
``missing field `kind` (line 1, column 1)``, without repeating the file's
contents. Supported native requests can still use an
exact one-time review through `request_approve`; fixed protected paths stay
closed. Other MCP servers' tools are refused until the files are repaired, while
Shield's own `status`, `doctor` and `policy_review` tools stay available to
diagnose the problem. For Git conflict recovery, see
[allowing one blocked request](project-review.md#allowing-one-blocked-request).
A command writes on top of your edit rather
than discarding it. If the files change between showing a change and your
confirmation, Shield refuses and asks you to run the command again.

`shield status` and `shield doctor` report missing locked packs without
fetching them. Run `shield pack restore` or call MCP `pack_restore` to fetch
the exact locked releases from their registered sources. Shield verifies each
artifact against its lock digest before storing it on this machine.

## Settings

Settings are keys in `config.yml` or `config.local.yml`. A key set in the local
file wins over the shared one, setting by setting, except `registries`, which
the local file replaces whole. Commands that change a setting write it to
`config.local.yml`; commit a value in `config.yml` to share it.

```yaml
# .shield/config.local.yml
enforcement: enabled
history:
  enabled: true
  limit: 5000
claude_auto_mode_review: false
```

| Key | Values | Default | Changed by |
| --- | --- | --- | --- |
| `enforcement` | `enabled`, `disabled` | `enabled` | `shield enable`, `shield disable` |
| `default_mode.<agent>` (legacy only) | `deny-asks`, `allow-asks` | `deny-asks` | `shield mcp setup` |
| `history.enabled` | `true`, `false` | `true` | `shield policy review` |
| `history.limit` | 1 to 10000 entries | 5000 | `shield policy review` |
| `registries` | `sources` by alias and an optional `default` alias | None | `shield registry add`, `remove` and `default` |
| `claude_auto_mode_review` | `true`, `false` | `false` | Editing the file |
| `approvals.<tool>` | `ask`, `allow` | Shield's built-in approvals | Editing the file |

`approvals` chooses which of Shield's own MCP tools ask you before they run.
Set a tool such as `pack_list` or `status` to `ask`. The agent's form then shows
the tool and its arguments, and the call runs only if you accept. Tools that
already ask with Shield's own approval always ask: `policy_apply`,
`request_approve`, `session_grant_approve`, `enable`, `setup` and the other
tools that change policy or settings. Setting one of them to `allow` stops the
MCP server with an error, as does a tool name Shield doesn't publish. Shield
reads `approvals` when its MCP server starts, so reconnect the server after
changing it. If the files can't be read, the built-in approvals apply.

Agent settings in approved folders, such as `.mcp.json`, `.claude/settings.json`
and `.codex/config.toml`, follow ordinary policy for reads and writes, including
in other workspaces. Explicit Deny rules and the `access_paths` exclusions
apply to them like to other files. New projects start with them in
[`deny_write`](project-review.md#protected-files). Shield ignores a `protection` key, and
`status` reports it until you remove it.

`claude_auto_mode_review` decides who handles a policy Ask in Claude Code auto
mode, when the session's [mode](session-modes.md) leaves it pending. With
`false`, Shield returns the Ask to Claude Code, and auto mode decides it as it
decides its own prompts. With `true`, Shield refuses the request and the agent
can ask you through
[in-session approval](project-review.md#allowing-one-blocked-request).
Shield's own protections ignore the setting: reads of the agent's own
configuration folder outside the approved folders, which may hold credentials,
and Git commands that may replace the policy files, are always refused in auto
mode with that same in-session approval.

The `access_paths` lists combine across the shared and local files. See
[Declare project access](#declare-project-access).

Settings do not change what a rule decides. An invalid setting does not
disable Shield: native requests ask until it is fixed. Legacy projects can
handle Asks for one conversation with a [session mode](session-modes.md).

Shield reads `enforcement: paused` as `disabled`. In legacy policy,
`ask_fallback.<agent>` means `default_mode.<agent>`, with `block` read as
`deny-asks` and `allow` as `allow-asks`; a `default_mode` key in the same file
wins. The next command that writes the setting replaces the old key. Claude
Code asks the person itself, so `ask_fallback.claude` has no effect. Until the
old keys are gone, `shield status` lists each one under `settings_notices`.
Explicit access policy ignores both keys, and `shield status` reports them
there until you delete them.

## Compiled plans

Shield compiles the files into a plan stored in your cache folder and reuses it
until a file changes. Deleting the cache changes nothing; the next request
compiles again. See [compiled policy cache](compiled-cache.md).

## Updating Shield

Shield converts older saved state the first time a command, MCP connection or
hook opens the project, writes any settings an earlier version held into
`config.local.yml`, and keeps a private recovery copy. Existing approvals keep
their scope, expiry and single use. `shield status` reports the conversion for
seven days.

Shield reads permission packs in pack format 2 and pack selections without a
profile. It refuses a pack in format 1, a pack selection in `config.yml` or
`config.local.yml` that names a `profile` or `variables`, and saved review
state that records pack profiles, and the message names the recovery: delete
the `packs` and `disabled` entries from both configuration files, then re-add
each pack with `shield pack add`, which installs registry releases in pack
format 2. See
[troubleshooting](troubleshooting.md#a-pack-or-pack-selection-is-refused-as-unsupported).

For recovery by symptom, use [troubleshooting](troubleshooting.md).
