# Shield in the terminal

Shield guides policy changes through terminal prompts. Inspection commands
print results directly. For setup, follow [your first project](getting-started.md).

## What initialization reviews

`shield init` asks which agent integrations to connect, then shows the policy
and settings changes for confirmation. `shield init --baseline` also selects
the Baseline pack. Existing pack selections are preserved.

The baseline comes from the pinned main registry, regardless of your default
source. Its artifacts, dependencies, and catalog checkpoint are written together;
a failed download or validation leaves a new project unenrolled. Use
`shield pack remove baseline` to remove it or `shield pack add main/baseline` to add it.

## Controls and output

Prompts appear below existing output and preserve scrollback. Arrows move the
highlight; Enter confirms. In multi-select lists, Space marks choices and Enter
continues. The footer shows the available keys.

Esc goes back and keeps your answers, or cancels on the first step. Ctrl-C
cancels from any step. Cancellation changes nothing and exits 130. Final
confirmation defaults to Cancel. Text fields support editing, undo, paste, and
Ctrl-J for newlines; oversized input is rejected.

Onboarding lists the supported agents as independent checkboxes. It marks the
agents you already set up, or Hub in a Hub project, or else the agent CLIs it
finds on `PATH`, without starting them. All agents remain available to select or
deselect; aliases and tools outside `PATH` are not detected. The list says which
agents get [Shield's MCP server without hooks](project-review.md#agents-without-hooks).
Repeat `--agent` to select agents directly with `init`, `setup` or `mcp setup`;
`init --no-setup` skips agent setup. Space or a number toggles each agent; Enter
continues with the marked agents. With none marked, Enter skips agent setup for
now. To remove integrations, use `setup --remove` or `mcp setup --remove`.

When enrollment is absent but generated Shield host entries remain, onboarding
can reclaim entries that exactly match the current binary, project and generated
configuration. The final review shows the captured files and adoption before any
write. Edited/unrecognised entries still conflict and name the configuration to
inspect; a label alone never establishes ownership.

On Unix, suspension releases terminal modes; continuing restores the prompt
and draft. Between prompts, signals keep their usual effect. Prompts require
cursor support and enough space: redirected stdio, `TERM=dumb`, failed cursor
reports, and tiny terminal regions cannot confirm. Set `NO_COLOR` for monochrome
output. Native terminal behavior is verified on macOS.

Reviews list what changes: packs added (`+`), removed (`-`) or changed (`~`)
with their version, rule count and short digest, custom rules, access
paths, and how command decisions change, with one example of a stricter or
broader decision. Initialization and setup reviews name the project, agents,
Shield binary, hook changes, and permission changes. Repeated file changes
are grouped by count. Select **Inspect details** in the terminal to see the
captured before and after settings. This view can show private values.
Installation and cache status are reported separately from live interception.

Errors name the failure, cause, and recovery step on stderr. Recovery commands
do not run automatically. Cancellation prints `Cancelled; nothing changed.`
Redirected stderr, `TERM=dumb`, and `NO_COLOR` disable ANSI styling.

`--json` prints the complete result for agents and scripts: every field, full
digests and identifiers, provenance and unchanged items. JSON errors carry their
`code` and `message` plus `details` (the cause) and every `recovery` step.
Policy-changing operations requiring confirmation refuse JSON/unattended
mutation, and Shield has no `--yes` to accept a review unattended.
`setup --dry-run --json` and `mcp setup --dry-run --json` return the setup
review without writing. Agents prepare changes as MCP proposals and request host
approval with `policy_apply`, or the operator can confirm with
`shield policy review`. Native hooks, MCP and SDK interfaces never acquire this
operator UI or emit human presentation.

## Add a pack

`shield pack add git` first asks how to set up the pack:

- **Use pack defaults** leaves optional settings unbound, using their declared
  defaults or leaving them unset. A later pack release can change an inherited
  default. Shield still asks for any required setting that has no default.
- **Customize settings** asks each setting of the packs this command adds.
  Packs you already installed are not asked again; use `shield pack configure`
  for them.

Both routes end in the same permission review, which defaults to **Cancel**.
`--defaults` takes the first route without asking. Values given with `--set`
are kept on either route and are not asked again. When the added packs have no
optional settings, Shield skips the question and asks only for the required
ones.

Choose **Use pack default** to keep a setting inherited; its row shows the
inherited value. For a multiple-choice list, confirming with nothing marked
inherits the displayed default. Existing values and project suggestions are
preselected when available.

When you customize, a pack you already installed may have answers this pack
can use: settings with the same name and type, holding a value this pack
accepts and that differs from its own default. Shield then offers
**Use *pack* answers**, with **Choose separately** highlighted. Copied answers
are never reused silently: the settings review lists each one as `from
pack`, and you can change any of them before the permission review. Settings
the other pack leaves at its default are not copied.

The settings review lists each setting with its effective value and where it
comes from: `your choice`, `from pack`, `already set` or `pack default`.
Choose a row to change it, or **Review permissions** to continue.

Agents use MCP `pack_add`: `set` binds values directly, and settings it
neither sets nor collects in its form keep their defaults.

## Command workflows

| Command | Workflow |
| --- | --- |
| `setup [--agent AGENT]... [--baseline] [--remove] [--dry-run]` | Initialize, repeat, repair or remove Shield using saved or detected choices; `--baseline` adds the Baseline pack to a new project |
| `init [--baseline]` | Review project configuration, select agents, confirm enrollment |
| `mcp setup [--agent AGENT]... [--remove] [--pending review\|cancel] [--dry-run]` | Install, repair or remove project hooks/MCP integrations; omission opens guided selection or resumes confirmed work; pending reviews conflicts or cancellation; removal keeps unselected agents; restart/trust the agent after registration changes |
| `status`, `doctor` | Inspect the policy files, history, registrations and reported problems |
| `pack search`, `pack info` | Discover releases and inspect source, compatibility, settings and rules before installation |
| `pack add`, `pack update`, `pack remove` | Review resolved changes before Shield writes them. `pack add` keeps pack defaults or [customizes settings](#add-a-pack); `--defaults` skips that choice. An unqualified update includes all direct selections, including pins. |
| `pack list`, `pack show` | List retained selections or inspect their exact source and artifact |
| `pack configure` | Set a selection's setting values and rule overrides, guided or with `--set`, `--unset`, `--override` and `--clear-override` |
| `registry list/add/remove/default [--scope user]` | Inspect or confirm project or user discovery changes independently of installed policy |
| `policy show`, `policy review`, `policy reject ID` | Inspect policy and proposal outcomes; review a live proposal or history settings; reject a pending proposal |
| `policy evaluate INPUT`, `policy compare --after SELECTOR` | Preview normalized requests or compare immutable policy snapshots without execution |
| `rule list`, `rule add/edit/remove [--local]` | Inspect rules or build/edit a validated shared or local rule and confirm the resulting policy |
| `request list`, `request show` | Inspect pending or unused grants and an exact request's scope |
| `request approve`, `request deny` | Review one exact stored request before one-time approval, denial or revocation |
| `session grant list/show/propose/approve/revoke` | Inspect, prepare, confirm or revoke [temporary conversation grants](session-grants.md); `apply` aliases `approve` |
| `session mode show/set`, `session token create` | Inspect or change one conversation's [session mode](session-modes.md), or issue a launch token for a new one; loosening asks on the terminal |
| `history list`, `history show`, `history configure` | Inspect observations; configure collection and retention or clear history with confirmation |
| `docs list/search/read` | Read the binary's embedded guides without project enrollment |

Use `--help` for command arguments and `--project PATH` for another project.
Project commands require enrollment; user-scope registry commands do not. See
[troubleshooting](troubleshooting.md) for recovery by symptom.

## Documentation and diagnostic inputs

`shield docs list --json` returns bundled paths. `shield docs search "pack update"`
searches literal text; `shield docs read project-mcp.md --limit 100`
reads a page. Each accepts `--cursor <CURSOR>` and `--limit <N>`, with the same defaults and
bounds as MCP. Human output prints the exact next-page command.

`shield policy evaluate request.json --json` reads a JSON object containing
normalized `input` and `context`, as described in
[diagnostic input](project-mcp.md#diagnostic-input-and-snapshots). It uses the current
policy files by default; `--proposal-id ID` evaluates a retained proposal's candidate.
Add `--details` for the full evaluation.
JSON input files are limited to 1 MiB.

`shield policy compare --before active --after proposal:ID --json` compares
the current policy files (`active`) with a retained candidate. `proposal:ID:before` selects that
proposal's captured base. `--domain sample --input request.json` compares one
request and lists each side's decision, deciding rules and unmet
requirements; add `--details` for the full evaluations. `literal_argv` is the
default domain and `supported_semantic` reports its supported coverage.
Results never authorize or execute a request.

`shield history configure --enabled false --limit 1000` reviews collection and
retention changes; `--purge` clears retained history after confirmation.
