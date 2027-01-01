# AI agents (MCP)

<a id="use-shield-from-an-agent-mcp"></a>

MCP lets an agent inspect Shield policy, explain decisions, read guides, and
propose changes. You approve changes through the host or terminal. Native hooks
check ordinary tool requests separately; MCP alone does not install enforcement.

For third-party servers and pack-contributed MCP permissions, see
[project MCP connections](mcp-connections.md).

## Start with a task

Use `mcp_setup_preview` to inspect proposed agent registration changes without
approval or publication. It accepts the setup selectors and always runs a dry
run. Use `mcp_setup` to apply after confirmation.
The preview is published as read-only and approved by fresh setup. Saved host
permissions remain authoritative. Both MCP setup tools reject `dry_run`; the
CLI retains `--dry-run`.

| You want to… | Start here |
| --- | --- |
| Set up or repair Shield | Call `setup` on a fresh or enrolled connection. Follow the returned publication or reload action. |
| Check the active policy and setup | Call `status` with `compact: true`. Use `readiness_agent: "claude"` instead to inspect one agent. |
| Find a suitable pack | `pack_search`, then `pack_info` to inspect a result. |
| Understand an existing rule | `rule_list` with its owner-qualified reference. |
| Learn to write a rule | [Read the bundled guides](#reading-shields-documentation). |
| Change policy | [Propose and review a change](#proposals-and-operator-review). |
| Approve repeated operations for this conversation | [Session grants](session-grants.md). |
| Evaluate a hypothetical request | [Use diagnostic input](#diagnostic-input-and-snapshots); this does not execute it. |

For a pack walkthrough, see [reviewing an available pack](#reviewing-an-available-pack).

## Connect the server

Register MCP together with native hooks through the operator CLI. Run
`shield setup` in your project. To choose explicitly, pass the agent's ID:

```sh
shield setup --agent claude
```

Use `shield setup --agent codex` for Codex. Restart and trust the agent as described in
[your first project](getting-started.md#2-load-the-agent-integration). The
server uses that project's confirmed active policy. You do not need to start
it manually when using these registrations.

For client implementation, see [transport details](#responses-and-transport-lifetime).

### Initialize from an agent session

A project connection launched with `shield mcp serve` also works before the
project has Shield configuration. Call `setup` with no arguments to use the
detected publisher or agent. Supply `agents` to choose targets and
`baseline: true` to add the Baseline pack. Review and confirm
the captured setup in the host. A failed
baseline download, declined review or unavailable confirmation initializes
nothing. When confirmation is unavailable, `error.operator_action` gives the
terminal command for the user to run. The normal tools become usable on the
same connection after acceptance.
Existing or malformed project state retains its normal inspection and repair
path; first-run setup does not overwrite it.

For a Hub project, call Shield `setup`, then follow its `next` action to call
Hub `setup` with the returned project arguments. Hub's `setup_preview` can show
the publication plan first. Confirm changes in Hub's own review, and follow
any operator action it returns if the host cannot show a form. After
publication, use Shield `status` to check the hooks and `doctor` for any repair.
Both tools accept `compact: true` for a short configuration check. Omit it
for full evidence and use ordinary `status` for a policy comparison handle.
`configured` describes saved policy and hook files. Check history for actual
requests. A returned `operator_action` is for the user. Use Shield tools on
the connection for the named project. Hub accepts a project argument.
For direct setup use native IDs, for example
`agents: ["claude", "codex"]`. Reload affected agents to load new hooks.
An existing MCP connection lets the agent finish configuration in-session;
adding a connection to a running host may require a host reload before its tools
appear. `--skills-only` remains static discovery and cannot initialize a project.

| Category | Tools |
| --- | --- |
| Status | `status`, `doctor` |
| Packs and registries | `pack_list`, `pack_show`, `registry_list`, `registry_add`, `registry_remove`, `registry_default`, `pack_search`, `pack_info`, `pack_add`, `pack_configure`, `pack_update`, `pack_remove`, `pack_restore` |
| Policy and rules | `policy_show`, `rule_list`, `rule_add`, `rule_edit`, `rule_remove`, `suggestion_list`, `review_defer`, `policy_propose`, `policy_review`, `policy_apply`, `policy_withdraw`, `policy_defer`, `policy_draft_list`, `policy_draft_remove`, `policy_reject` |
| Approvals and history | `request_list`, `request_show`, `request_approve`, `request_deny`, `history_list`, `history_show`, `history_configure` |
| Session grants | `session_grant_list`, `session_grant_show`, `session_grant_propose`, `session_grant_reconsider`, `session_grant_approve`, `session_grant_revoke` |
| Administration | `setup`, `enable`, `disable`, `mcp_setup` |
| Diagnostics | `policy_evaluate`, `policy_compare` |
| Patch preparation | `patch_prepare` |
| Documentation | `docs_list`, `docs_search`, `docs_read` |

Packs, rules, policy, approvals and history support list/show through optional
selectors (`reference`, `rule_ref`, `proposal_id`, `request_id`, `entry_id`). A
selector cannot coexist with list filters. Lists accept a limit of 1–100
(default 50; suggestions default to 16). Copy `next_cursor` into `cursor` on
the same tool with unchanged filters. Page size may change. Cursors are
stateless and work across connections; invalid cursors return `invalid_cursor`
and say to restart without a cursor. Pages end early at 256 KiB of serialized
items. A null `next_cursor` marks the end. CLI lists have `--cursor` and
`--limit`; human output gives the exact next command.

Lists use stable identity order with a unique tie-breaker. Insertions before the
last returned key do not repeat earlier rows. Rules use owner-qualified
references: custom rule ID, or installed pack selector plus rule ID.
History returns joined request entries; configuration proposals and diagnostics
create no request entries or action requests.

Status, doctor and individual records preview at most 16 members of a collection.
Each preview has a sibling total and a route to the rest. For example,
`doctor {"section":"/agents"}` pages its agents; follow the returned nested
section routes for an agent's diagnostics. `history_show` with `entry_id` and
`section: "observations"` pages a request's observations by recorded time and
event ID. The CLI equivalents are `shield doctor --section /agents` and
`shield history show <ENTRY> --section observations`.

`rule_list` returns rule bodies. Exact lookups pass `rule_ref` with optional
`candidate_id` only and reject paging (`limit`, `cursor`) and list filters. To
page the rules and preconditions of one installed pack, pass its `pack:<uuid>`
selector from `pack_list` as `pack_selector`. Follow `shared_list` to page
shared definitions, or use `section: "shared"` with an optional
`pack_selector`. The `invocations` and `command_sets` sections each require a
`pack_selector`.
`scope: "custom"` lists only the project's custom rules and `scope: "pack"`
only pack rules. `query` keeps rules whose ID, executable or reason contains
its text, ignoring case; a filtered page omits `total`. Both combine with
`pack_selector` and continue through `next_cursor`.
CLI callers use `shield rule list --section shared`,
`shield rule list --section invocations --pack-selector <SELECTOR>` and
`shield rule list --scope custom --query node`.
`policy_show` with a proposal ID previews its rules and authorization events;
the event route uses `section: "authorization_events"`. CLI callers can also
page suggestions with `shield suggestion list` and deferred intent with
`shield policy-draft list`.

## Prepare a Git diff for Codex

Read the saved patch through the host's normal file-read controls. Pass the
resulting text inline to `patch_prepare` in `patch`. Omit `checkout` to select
the enrolled project root. To use a Hub-managed checkout of that project, pass
its absolute root in `checkout`. Shield verifies the live Hub registration and
checks that every destination is an existing regular file without links.

```json
{"patch":"diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-draft\n+ready\n"}
```

The result's `data.target_root` identifies the selected root.
`data.apply_patch` holds the `{ "command": "..." }` input seen by the Codex
hook. If Codex presents `apply_patch` as a text tool, use the `command` value
as its patch text. Submit the whole patch in one native `apply_patch` call in
the same local environment. The absolute file headers bind the payload to the
selected checkout. Shield's existing native hook checks every file as one
batch. Codex matches the old text and performs the edit using its own tool and
sandbox rules. Codex has a separate MCP result budget. If it truncates the
result, prepare a smaller Git diff and submit only a complete command.

Preparation reads file metadata and project registration evidence. It opens
neither the saved patch nor the target file contents, grants no permission and
makes no edits. Numeric Git hunk locations are checked for consistency and
omitted from the Codex payload. Codex matches hunks by text, so repeated or
changed text can affect where a hunk matches. Inspect the resulting edits.
For a saved patch in an explicit-access project, Shield can also
[check a direct `git apply`](project-review.md#applying-a-saved-git-patch).

The tool accepts LF-terminated UTF-8 `git diff` sections with `a/` and `b/`
prefixes, up to 128 KiB, 32 files and 256 hunks. Use unquoted paths made from
ASCII letters, digits, `.`, `_`, `-` and `/`, with no empty, `.` or `..`
components. Each hunk needs old text to match, which can include unchanged
context. A malformed or unsupported section refuses the whole patch. This
includes creations, deletions of files, renames, copies, mode changes, binary
or combined diffs, missing-final-newline markers, and paths used for project
or Hub registration. Shield also refuses a payload that its result redaction
would change.

Patch preparation is available on macOS and Linux in Shield builds that list
`patch_prepare`. Use a Codex host with hooks enabled and the native
`apply_patch` hook input used by Codex CLI 0.166.0. Windows and hosts with a
different patch or hook format are outside this workflow.

## Administration and recovery

Administrative tools show one short review of a captured plan. Tool permission
and a chat response cannot confirm the change. If the summary exceeds the form
limit or private settings need inspection, ask the user to run
`error.operator_action`. The operator can select **Inspect details** for the
exact capture. Stale reviews require a fresh decision.

- `disable {}` pauses native interception for this project;
  `enable {}` resumes it. Each requires Shield's human confirmation form,
  including while disabled. Policy and registration are preserved. Disabled
  hooks retain protected-file and operator-command guards, then defer other
  requests to host permissions. MCP remains available. Restart agents when
  requested to refresh generated permission rules.
  See [disable or enable Shield](project-review.md#disable-or-enable-shield).
- `registry_add` accepts `name` and a local directory or HTTPS `location`.
  Omit either to collect the missing detail. Scope defaults to `project`.
  Set `review: true` to continue to a separate trust form after input. If the
  host needs a separate call, follow `review_action` using its opaque reference.
  Input collection only supplies details. Discovery and trust review are separate.
  It discovers and validates the source, then asks the person to review its
  canonical location, registry identity, signing-key fingerprint and trust basis.
  Discovery grants no trust; acceptance enrolls exactly the reviewed source.
  Relative directories resolve against this project. `registry_remove` and
  `registry_default` accept `name`. Optional `scope` defaults to `project`;
  `user` explicitly changes discovery for other projects too. Installed policy
  is preserved.
  If a pack needs an unenrolled dependency source, use `registry_add` for that
  source and retry the pack request after acceptance. Ask for its location if
  unknown. Registry trust and permission-policy approval are separate reviews.
- `policy_reject` asks the user to reject a pending `proposal_id`.
- `history_configure` accepts `enabled`, retention `limit` (1–10000) and
  `purge`. Clearing history requires confirmation.
- `mcp_setup` accepts registered `agents` and optional `remove`.
  `mcp_setup_preview` returns the captured review without writing. Setup is project scoped;
  restart the affected connection after changing its registration.
  For conflicting or duplicate Shield hooks or a conflicting native Shield MCP
  registration, pass `repair: true` with explicit `claude` or `codex` targets.
  The user reviews the exact replacement before publication. Other hooks,
  including entries in the same group, and other servers survive.
  An absolute `project` may select another enrolled root for explicit agent
  repair only. The review and frozen plan bind that target; the connection's
  policy tools retain their original project. Inspect with `mcp_setup_preview`
  before requesting confirmation. Hub-managed hooks use Hub's `setup`.
  If cross-project publication is interrupted, the result uses
  `repair_route: operator_cli`. `operator_recovery` names the target project and
  gives `review` and `cancel` commands as executable/argument records. Ask the
  operator to run the chosen command; unqualified pending recovery on this
  connection would select its original project. A separate prefix-rule failure
  provides a target-project `setup` command instead. Each command requires the
  ordinary operator terminal and confirmation.
  For the connection's own project, interrupted confirmed setup resumes automatically on the next mutating MCP request,
  including `mcp_setup {}`, preserving unrelated settings added since confirmation.
  Status, doctor and documentation calls preserve pending setup and host files.
  If an owned fragment conflicts, use `mcp_setup {"pending":"review"}` for a new human review of
  its replacement, or `mcp_setup {"pending":"cancel"}` to review cancellation.
  If the saved plan is too old to review, request cancellation. Once confirmed,
  repeat the intended setup or removal with the current policy.
  Cancellation preserves manual edits and policy, approvals and history.
  Declining or dismissing the confirmation leaves pending work available for
  another decision. Unchanged committed private connections remain usable while other
  setup work is pending.
  Selecting agents updates only those integrations; omitted agents keep their
  settings and registrations, even when their files need attention. Status
  reports each agent separately. Changes to a shared launcher location or the
  saved tool permissions include the affected integrations in a broader review
  with an explanation before anything is published.
- If `status` or `doctor` reports a missing locked pack, follow its
  `next` action to `pack_restore`. This fetches the versions and digests
  already named by the project's locks into the local artifact store.
- Shield compiles the policy files itself. If a result
  reports `cache_unavailable`, call `doctor` and ask the user to fix the folder
  or choose another with `shield mcp setup --cache-dir`.

`status` summarizes saved policy and integration configuration. Use `doctor`
for the affected settings and the next repair step. Their `next` value names
the project, tool and arguments or the scoped operator command when one is
available. Configured hooks leave host loading and live interception unverified.
Use `history_list` for retained interception evidence. Both name the Shield that
answers the call in `data.shield`, with its `version` and `build`. A
`compact: true` or `readiness_agent` result can leave it out.

Use `request_list({"approvable_only":true,"limit":10})` for recent requests
this connection can submit for review. Add an exact `session_id` to limit
results to one conversation. Keep the filters when following a cursor.
`history_show` reports the approval route for a linked hook refusal. A
`verification` record identifies unavailable evidence. `full_evaluation` in
`missing` means history shortened the record. A successful integration repair
does not verify the operation's inputs.

`request_list` and `request_show` include native hook requests as well as read
and execution requests. `request_deny` asks the user to deny a pending request
or revoke its unused grant; consumption and revocation are mutually exclusive.
For a native hook request, `policy.overrides_deny` says whether approving it
overrides a Deny rule, and `policy.rules` names the denying rules.
The complete one-time review of an edit fits up to 12,000 UTF-8 bytes, including
paths and review text. Split a larger change into complete patches at file or
hunk boundaries so each patch can be shown in full.

Only the agent that made a native hook request can approve it, and only when
this project has that agent's integration. A copy carrying Shield's runtime
state retains its registration, including direct Claude/Codex setup, while its
agent entries still match the recorded ownership. In a Hub project, a Git
worktree, clone or copy carrying Shield's generated MCP definition is registered
automatically when MCP starts, before the first tool hook. The definition and
any private binary pin must match Shield's generated configuration. A folder
with fresh runtime state and only direct agent entries needs `shield mcp setup`.
Without a matching registration, refusals do not offer `request_approve`, the
tool returns `agent_not_connected`, and listed requests show `approvable: false` with an
`approval_route`. Run `shield mcp setup` in that folder, restart the agent
session, and repeat the refused call.

Pack installation accepts known typed settings through a `set` object, also
inside each batch selection. Forms collect remaining required or requested
values. `pack_update` collects settings introduced by a release; an unchanged
update returns `unchanged` without asking for approval. Bare `pack_configure`
guides settings and rule overrides; explicit edits support values or larger
configurations that cannot fit the bounded form.

## Reading Shield's documentation

The executable bundles every Markdown page under Shield's `docs/` directory at
build time, including nested pages. The bundle is compressed and decoded in
memory by Shield; no external decompressor is needed. These tools work offline
and return the binary's version; they do not read project files or fetch online documentation.
Page paths are relative to that directory, such as `policy-rules.md`.

Fresh integrations approve the documentation tools without asking by default.
Existing integrations keep their saved tool approvals. After installing a build
with additional tools, rerun `shield mcp setup --agent codex` or `shield mcp setup --agent claude` and
mark the documentation tools on the Tool permissions page, then restart the
agent session. Rerunning setup preserves saved selections until you change them.

- `docs_list`: list page paths, titles and line counts. Optional `cursor`
  continues a page; `limit` is 1–100, default 50. Continue with `next_cursor`.
- `docs_search` finds guide lines containing every whitespace-separated query
  term, ignoring case. `.*` and `[` match themselves. Surrounding whitespace
  makes the whole query literal. Queries must be 1–1024 bytes, contain text,
  and have no line breaks. Optional `path` selects one listed page. Results
  contain `path`, one-based `line` and the matching line's `text` without its
  line break, in path and line order. Use `cursor` and `limit` as for listing;
  continue with `next_cursor` and the same query and path.
- `docs_read` reads a listed `path` with an optional zero-based `offset` or
  continuation `cursor`. `limit` is 1–400 lines, default 100. The result includes
  `start_line`, `end_line`, `content`, `total_lines` and `next_cursor`. `content`
  holds the lines exactly as stored, line breaks included, so joining the
  `content` of successive reads reproduces the page.

`limit` is a maximum: a result also ends early at 256 KiB of serialized rows or line strings,
so continue from `next_cursor` until it is null.
Every result includes `version`, the Shield version whose guides it returns.
Unknown arguments are refused.

An unknown page returns `not_found` and directs the agent to `docs_list`;
these are exact catalog paths, not filesystem paths, so `../README.md` or a
differently cased name is not found. Searches with no matches return an empty
list. Cursors bind the tool, filters and exact bundle digest. Keep filters
unchanged; `invalid_cursor` means restart without a cursor. Search omits `total`
and stops at the page boundary; a conservative cursor may lead to an empty final
page. A first item larger than the page budget is returned alone within transport
bounds. Reads without a cursor begin at line 1.

When the custom-rules skill's examples do not cover a command's grammar,
`docs_search` finds the matching guide and its examples. Inspect the current
rules with `rule_list` so reviewed variants can extend an existing custom rule.

### Example: find the argument-matching guide

Call `docs_search` with these arguments:

```json
{"query":"operands"}
```

The result includes matching page paths, line numbers, and text. Choose a
relevant match in `policy-rules.md`. To read that guide from its beginning,
call `docs_read` with:

```json
{"path":"policy-rules.md","limit":100}
```

The result's `content` contains Markdown. Pass a non-null `next_cursor` as
`cursor` to continue reading with the same path. `start_line` is returned
metadata; search line numbers identify matches within this installed bundle.

For a new reader, read `introduction.md` or `README.md` first. These tools
expose the same public guides used by people configuring Shield.

## Bundled skills and prompts

The server advertises the MCP skills extension for modern clients, which use
MCP `2026-07-28` per-request metadata. For example, send this
newline-delimited request to the registered server:

```json
{"jsonrpc":"2.0","id":1,"method":"skills/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
```

The list names each bundled skill and its files; the tools and documentation
work without activating any of them. Each skill is served at
`skill://shield/<name>/SKILL.md`, and each change it proposes still needs your
approval in the form:

- `project-setup`: initialize Shield, connect agents or Hub, enable enforcement
  and check setup; configure additional permission packs and rules when requested.
  For requested permission configuration, it reads each package's development
  commands and checks what each one runs,
  then asks you to approve two changes: the packs that match the project's
  tools, and project rules for the development commands no pack covers, listed
  one line per command. It only adds, and anything it leaves out keeps asking.
- `custom-rules`: your agent writes a project rule when Shield keeps asking
  about work that will come up again, or when you ask to allow, block or always
  ask about something.
- `policy-audit`: ask your agent to audit or clean up the project's policy. It
  finds expired, unused and redundant custom rules, packs the project no longer
  uses and overrides that repeat or loosen a pack, and flags a custom rule as
  dangerous only with a concrete harmful command it allows. It lists the
  findings, then proposes removing or narrowing them in one change. Rule use
  comes from this machine's request history, so it keeps rules that look
  unused but whose target still exists.
- `pack-update`: ask your agent to update the installed packs. It refreshes
  release metadata, prepares one on-demand update of installed packs, including
  pins, and tells you each version change and which commands now decide
  differently before you approve it. Settings, overrides and pin modes are
  preserved at the reviewed versions. A release that needs a newer Shield is reported rather than
  installed; no pack updates automatically.

The server also publishes the `install_pack` prompt through
`prompts/list` and `prompts/get`. Discovery and reads return private cache
scope and zero TTL.

To expose only the static bundle without an enrolled project, launch
`shield mcp serve --skills-only`. This mode opens no project and advertises no
policy tools. The installed executable contains the bundle and works offline.

## Reviewing an available pack

`pack_search` matches pack IDs, not the commands or rules within a pack.
Use `{"query":"main/","limit":100}` to browse the main registry, or a
pack-name substring to narrow it. An empty result means no pack ID matched.

`pack_info.reference` accepts `name`, `publisher/name` or
`alias/publisher/name`, optionally followed by `@version`. Separate the alias
with a slash, as in `main/canonic/node`. To inspect an installed
`pack:<uuid>` selector from `pack_list`, use `pack_show`.

Call `pack_info` with a `reference` for a compact summary: the selected release
and provenance, description, rule count, declared outcomes (`outcomes`, with
rule and unmet-requirement outcomes and examples), permission groups with their
`decision` and `on_unmet_decision`, settings, preconditions and dependencies. Repeated command
variants share an explanation and count. These are declared rule outcomes;
conditions, requirements, configuration and other active policy still apply.
The summary contains no full rule bodies and stays within 16 KiB. Large summaries
identify omitted sections in `missing` and set `truncated`.

For exact evidence, use the same tool with `rule_id`, or set `view` to `rules`
and optionally `query` to filter rule IDs and reasons. Rule listings default to
50 entries per page; `limit` accepts 1–100. Continue with `next_cursor` and the
same reference, view and query. A `rule_id` accepts `view: "rules"` or no view,
without filters or paging. Rule pages include only their referenced shared
definitions. Use `view: "settings"` with `section` to page settings,
preconditions, dependencies, MCP integrations, invocations or command sets.
Without a section, settings preview at most 16 items per collection and name
the route to the rest. Permission groups use `section: "permission_groups"`.

Summary and settings results include `setup`: whether configuration is available,
installation arguments, and a `settings_arguments_template` for requesting
settings with `pack_add.settings`. Replace the placeholder with only declared
names needed for the user's request. Missing required values are collected
automatically; unrequested optional values stay unchanged. Inspect each setting's
type, group and constraints; known values unsupported by forms can be supplied through
the selection's typed `set` object.
If a release has no settings, installation cannot add a requested
target restriction. Do not offer an unrestricted pack as a scoped installation.
The `local` layer chooses storage on this machine; it does not restrict remote
repositories or accounts.

Tell the agent the restriction you want, for example “install AWS requiring the
acme-read-only profile.” It inspects the pack's declared settings, selects the
matching optional names and opens the
settings form before final approval. A plain install without a requested
restriction keeps the pack's defaults for unrequested optional settings. If the selected
release cannot represent the restriction, the agent should explain that gap.

For a pack declaring an optional `manager` setting, request it with
`{"reference":"acme/settings","settings":["manager"]}`. The user supplies
the value in the form; one final approval writes the installation and setting
together. Use only names declared by the selected release; do not guess fields
or search general rule-authoring docs for undeclared pack settings.

```json
{"reference":"main/canonic/node"}
{"reference":"main/canonic/node","view":"rules","query":"install","limit":5}
{"reference":"main/canonic/node","rule_id":"npm-install"}
```

Review through these tools directly; exporting the complete pack to a file or
processing it with shell tools is unnecessary. Inspection and proposal preparation
need no policy approval. Explain the relevant permissions, propose the change,
then submit its exact `apply_arguments` to `policy_apply` for the user's
approval. Declining leaves the active policy unchanged.

### Example: propose a pack installation

After searching and inspecting a pack, call `pack_add` with the
following shape. Replace `PACK_REFERENCE` with the exact reference you reviewed:

```json
{
  "reference": "PACK_REFERENCE"
}
```

Answer any required settings form. The response includes the proposal ID and
`apply_arguments`; policy is unchanged.
Explain the scope, then copy `apply_arguments` unchanged into `policy_apply`.
Wait for the host approval and result. A successful application writes the policy files and
returns the outcome; declined or unavailable approval writes nothing. A stale proposal
needs fresh preparation. See the [review reference](#proposals-and-operator-review).

## Install a pack with guided settings

Ask the agent to inspect the registry pack with `pack_info`, then call `pack_add`:

```json
{"reference":"acme/settings","layer":"project"}
```

Omitted `layer` selects `project`. Use `local` for a personal installation;
requested setting values then use local overlays.

Shield resolves and verifies the packs and their dependencies, then asks for required
settings that have neither a value nor a declared default. Fields identify their
pack and setting; field keys such as `setting_0` are private to that form. Answer
every field explicitly. To ask about optional settings during installation, pass
`settings` with the exact names from `pack_info`'s `settings` view. Requested
settings are asked even when they already have a value or declared default;
other optional settings remain unchanged. For example:

```json
{"reference":"acme/settings","settings":["manager"]}
```

Use `packs` to install up to 16 selections together. Each selection accepts
`reference`, optional `settings` and an optional `set` object of known values.
The top-level `layer` applies to every selection and its newly added dependencies:

```json
{
  "packs": [
    {"reference":"acme/git"},
    {"reference":"acme/settings","settings":["manager"]}
  ],
  "layer":"local"
}
```

Supply either a single `reference` with its `settings` and `set`, or `packs`;
do not mix those selection fields. Select each installed pack only once, including
when it is also another selection's dependency. Required dependency settings
and requested settings appear in one form, with shared dependencies asked once.
The response contains one proposal for one final approval and one write.
If no required or requested input needs answering, preparation opens no settings
form. Unknown setting names or a failed selection leave no partial proposal.
Installed settings can also be changed later with `pack_configure`.

The form retains the exact acquired releases. A registry change while it is open
does not substitute another release. A changed project policy or review context
requires a new `pack_add` call and fresh answers. Submission prepares the exact
pack versions, values and scope for approval. With `review: true`,
Shield requests approval or returns the next `review_action`. Otherwise use
`policy_review` when ready. Declining, dismissing or failing to open the settings
form creates no proposal. If any `pack_add`
reply is lost, inspect `policy_show` before retrying, including when no settings
form opened. A fresh call can create another proposal; do not reconstruct private
form answers.

Guided installation supports the same field types and protocol compatibility as
the settings forms below, with at most 16 required/requested fields in total and 4 MiB of
retained candidate source per interaction. Supply known values through `set`
to avoid unsupported form fields or free-text lists. Split larger guided
interactions into separately reviewed changes within these bounds.

Hosts supporting MCP prompts can also discover `install_pack` through
`prompts/list` and retrieve it with `prompts/get`. Its string arguments are
`reference` (required) and `layer`. It supplies a conversation starter
for this workflow. Its tools require an enrolled-project MCP connection; a
discovery-only connection can retrieve the prompt but cannot install a pack.
Retrieving it performs no acquisition, proposal creation or approval; the
`pack_add` tool remains available without prompts.

## Update or remove installed packs

`status`, `pack_list` and `pack_show` return cached `data.pack_updates` with
`availability` (`available`, `none`, `partial` or `unknown`), release
rows, checked `sources` (each with `freshness`, nullable `observed_at` showing
when the cached metadata was last fetched or `null` when no usable snapshot
exists, and `reason`), direct-selection and excluded-dependency counts,
total/fresh counts and truncation. Cached `"fresh"` metadata stays valid for up
to 24 hours, bounded by its signed expiration, and may predate newer published
releases, so `availability: "none"` reflects the cached observation at
`observed_at` rather than a live registry check. Rows name the installed
`selector`, source identity, installed and advertised versions,
observation/expiry times and `compatibility: unchecked`.
When a result shortens the list, `items_total` counts every row and `items_list`
names the `status` section that pages through them.
The reference form of `pack_list` restricts this inspection to that selection.
Pinned direct selections participate in inspection and notices. `direct_total`
counts direct selections in scope; zero means there are no direct selections to
check. A pin keeps the installed version fixed until an explicit reviewed update.

A successful `status` or `pack_list` can additionally carry
`data.pack_update_notice`, with up to three rows, a remaining count, message and
authority information. Updating is optional and requires the user's request;
availability does not establish compatibility. The notice creates no proposal or approval
prompt. Delivery is throttled per project and conversation, with connection scope
when a conversation identity is unavailable; reconnecting does not reset the
daily/version limits. Explicit inspection remains available after suppression.

Use `pack_search` with `{"query":"main/"}` to refresh main metadata explicitly,
or substitute the relevant enrolled alias. Inspection makes no update-related
network requests. Old or missing evidence is unknown, rather than a guarantee
that installed packs are current. The operator can launch Shield with
`SHIELD_PACK_UPDATE_CHECK=off` to disable unsolicited notices. See
[cached availability](local-registry.md#check-for-pack-updates) for freshness and
terminal behavior.

On a connection that supports in-session approval, call `pack_update` with `{}` to
update all direct packs, including pins, or with `{"reference":"gate"}` to update
one selection and its dependencies. Use `{"reference":"main/canonic/gate@0.2.7"}`
to request an exact release. Call `pack_update` directly for a known selection.
It fetches the catalog metadata it needs. Settings, overrides and pin modes are retained,
and applying changes requires review and approval.

An update that changes nothing returns `unchanged: true` without a proposal.
Its `summary` says whether the selected packs are current, newer releases exist
that the update did not select, or availability could not be confirmed.
It also names any installed pack whose requirement holds a release back.
`pack_updates` lists those releases and the registries checked.

Call `pack_remove` with
`{"reference":"gate"}` to remove one project selection using the same dependency
checks as `shield pack remove`. Pass `layer: local` with an explicit reference
to remove the selection from your local configuration.

To let the person choose installed packs, call `pack_remove` with `{}`. The form
shows exact installed selectors and accepts 1–16 selections from a list of at
most 64 packs. Submit them together to prepare one removal proposal. Shield
checks the selected set as a whole, so selecting a pack and its dependents does
not depend on display order. A remaining dependent still blocks removal. Shield
refuses a question that cannot fit its bounds rather than omitting choices.

Multiple selection requires MCP `2025-11-25` or modern `2026-07-28`. Older
clients can use explicit single-pack references; Shield never narrows the list
silently. Empty, duplicate or unknown choices refuse. If policy or review
metadata changes while the form is open, request a fresh form and new answers.

Set `review: true` to request human approval. Follow any returned `review_action`.
Omit `review` to prepare an inactive proposal, then use `policy_review` when ready
to ask the person to approve it. Use `pack_show` with a `reference` to inspect one
installed selection, its source and retained rules.

An update with many changes can return a `review_action` without
`apply_arguments`. See [large changes](#review-a-large-change). The form shows
a count and preview of whole-tool MCP permission changes and links to the full
list.

## Choose installed pack settings

When settings need your input, an agent can call the `pack_configure` tool to
show a form and prepare a proposal from your answers. First inspect
the installed pack with `pack_show` and its `reference` selector to find its
setting definitions. For an installed Acme pack declaring these settings,
the tool arguments look like:

```json
{"reference":"acme/settings","settings":["manager","regions"],"layer":"project"}
```

`settings` selects 1–16 distinct declared names. `layer` is `project` by
default; `local` writes personal configuration when the proposal is approved.
An unknown setting returns `invalid_input`; inspect the installed selection
with `pack_list` to find its declared names before retrying.
Forms support text/path values, booleans, single choices and lists of choices.
Free-text lists use the direct settings arguments described below instead.
Every selected field needs an explicit answer; omitted fields do not inherit
defaults. Pack constraints and credential checks still apply to submitted values.
Do not enter credentials.

Multiple selections require MCP `2025-11-25` or modern `2026-07-28`.
A connection negotiated as `2025-06-18` can collect compatible primitive fields,
but a form containing a list of choices returns `input_unavailable` without
preparing a proposal. In that case, collect the values in conversation and use
the ordinary proposal route. Do not turn the list into one selected value.

With `review: true`, submitting the form prepares a proposal for human approval.
Follow `review_action` if the settings result requests a separate call. Omit
`review` to prepare an inactive proposal. Declining or dismissing the settings
form before submission ends the offer. A changed selection needs a new form and
proposal.

If the host cannot display the requested form, ask for the settings in the
conversation and call `pack_configure` with direct `set` arguments.
Final approval still requires the host's confirmation. Never infer missing answers.
A policy change while the form is open makes its answer stale; prepare a fresh
settings review. Modern clients must support the form mode on each request and
return the exact tool arguments, issued `requestState` and the `settings` input
answer on retry. Pending modern forms stay open until answered, cancelled or
the connection closes, allow at most eight rounds and are private to the
connection. At most eight can be open at once; answer or cancel one to ask another. Replaying a consumed form refuses.

## Proposals and operator review

For a requested installation, update, removal or rule change, set `review: true`
on the pack or rule tool. Shield collects required inputs if needed, then asks
the person to approve the exact captured plan. When the host needs a separate
call after collecting inputs, follow `review_action` with the opaque proposal ID.
An existing proposal can be reviewed with `policy_review {"proposal_id":"…"}`.
Omit `review` to prepare an inactive proposal for inspection. On a host that
only supports native tool approval, pass that proposal's `apply_arguments`
unchanged to `policy_apply`. Previews and drafts have their own tools and do not
authorize a write.

Known settings can be passed directly to `pack_configure` without a form, using
the CLI's operations as JSON fields: `set`, `unset`, `override` and
`clear_override`, with optional `layer`. For example:

```json
{"reference":"acme/settings","set":{"manager":"pnpm"},"override":{"build":"ask"}}
```

To remove those choices, use `{"reference":"acme/settings","unset":["manager"],"clear_override":["build"]}`.
Do not mix direct values with `settings`, which selects a user-input form.
Both modes require approval before writing policy.

`policy_propose` accepts one tagged `change` or a `changes` array of
1–16 changes. A batch applies in order to one candidate; approval writes all
changes together or none. Optional fields include a reason, history and
supersession links, and an ASCII `idempotency_key` of 1–128 characters.

| Change | Purpose |
| --- | --- |
| `rule_add`, `rule_edit`, `rule_remove` | Add, replace, or remove a custom rule. |
| `pack_add`, `pack_update`, `pack_remove` | Install, update, or remove a pack and its dependencies. |
| `pack_configure` | Set settings or rule overrides on an installed pack. |
| `access_path_add`, `access_path_remove` | Add or remove one absolute read/write directory. |

Pack updates retain the selections' existing scope. The other changes accept
`layer: project` (default) or `local` for uncommitted local configuration. Rules
use the project condition schema.

A proposal is built on the policy files as they are, hand edits included, and
applying it keeps those edits. If the files change between proposal and
approval, `policy_apply` returns `stale_revision`. Call `status`, then submit
any still-needed change again to prepare it on the current files. If the original
call set an `idempotency_key`, use a new one. For a preparation task, submit the
original changes rather than the old `preparation_task_id`.
The semantic comparison covers supported command decisions; file, web and
pack-precondition decisions are not compared. The prompt reports incomplete
comparison coverage, and its summary can abbreviate large changes. Use
`policy_show` to inspect the retained proposal and its evidence links. Changes to
MCP connection settings use a host confirmation form on both Claude and Codex.
The form shows captured before/after settings, keeping private local values out
of public proposal arguments and comparisons. Approval also writes the owned
connection entries for registered agents. Interrupted publication resumes
automatically on a subsequent mutating MCP request or cached launcher invocation; unchanged
connections remain usable. Conflicting owned settings can be reviewed through
`mcp_setup {"pending":"review"}` or cancelled in the same session. New agent
registration uses `mcp_setup`. Host connection reload behavior determines
when an already running connector is replaced.

The `policy_propose` change with `kind: "pack_configure"` requires an installed `reference` and at least one of `set`,
`unset`, `override`, or `clear_override`. Overrides map rule IDs to `off`,
`allow`, `ask`, `deny`, or `{on_unmet}`.

Pack proposals use CLI resolution and verified acquisition. They require enrolled
sources and capture the full compatible dependency set for offline confirmation.
Pins, settings and overrides are preserved. Removal prunes unused dependencies;
a required pack returns `dependency_required` with its dependents. Packs cannot
enroll sources or change trust keys. See
[registry workflows](local-registry.md#updating-and-removing-dependency-packs).

### Apply the reviewed proposal

Follow `review_action` when the proposal returns one. Otherwise, copy the
returned `apply_arguments` object unchanged into `policy_apply`. Shield compares
the complete object with the saved proposal. A failed attempt needs fresh
preparation. `policy_show` recovers the approval route only for your current
live review.

Claude receives the proposal ID, digest, change list, and review summary.
Codex receives readable `change`, optional `details`, and a short `reference`.
Detailed evidence remains available through proposal inspection.

Executable-prefix reviews group pack declarations by pack and show every name.
Rule prefixes retain their command patterns and Node script trust notes. Invisible
formatting characters, including bidirectional controls and zero-width characters,
are shown as escapes so that the exact names can be reviewed.

These reviews still have byte limits: setup confirmation forms allow 12,000 bytes,
and inline proposal responses reserve about 15 KiB for the approval and its metadata.
A valid 256-prefix pack with 128-byte names can exceed those limits; names are
never hidden to make it fit. The user can review setup through `shield mcp setup`
in the operator terminal, or install the pack with `shield pack add`, inspecting
the full details before accepting. A single pack cannot be split into proposals.

After an upgrade, inspect a still-live proposal with `policy_show` to get its
current approval arguments. Known older cached summaries are rebuilt from the retained
proposal; obsolete arguments are refused rather than accepted with a different review.

The host confirmation describes pack, rule, setting, or folder changes.
It shows permissions and comparison limits, including before/after matching
scope and removed restrictions. Supplied rule names are labeled as such;
shortened or omitted constraints are identified.

| Host | Approval |
| --- | --- |
| Claude | An MCP confirmation form. Accept applies, decline rejects, and cancel withdraws the attempt. |
| Gemini CLI / Antigravity CLI | MCP form confirmation when the client can present it. Unavailable forms close the attempt and report the missing in-session capability. |
| Codex | The per-call tool prompt for ordinary policy; an additional Shield form for connection settings. If prompts are disabled, enable them with `/permissions`, then prepare fresh in the session. |
| Other or unrecognized host | Shield refuses preparation with `operator_review_required` before a proposal exists. Use inspection tools and report that in-session approval is unavailable. |

#### Review a large change

When a change's approval arguments are too large for the inline result, such as
an edit to a rule that lists many scripts, hosts that confirm with Shield's form
receive a `review_action` in place of `apply_arguments`:

```json
{"tool":"policy_review","arguments":{"proposal_id":"COPY_THE_RETURNED_PROPOSAL_ID"}}
```

Call it to open the form for the exact saved proposal. `policy_show` returns
the same action to the interaction that prepared the change. With
`review: true`, Shield opens the form directly when it can. The form shortens
long lists and links the [full changes](#read-a-proposals-full-reports). If the
form is unavailable, Shield closes the attempt and leaves policy unchanged.

Preparation returns `proposal_review_too_large` and saves nothing when the form
itself or its full changes report would exceed their limits. Codex approves the
arguments themselves, so any change that doesn't fit inline returns the same
error. Split the change into smaller proposals, and update several packs one at
a time. One pack's change can't be split: review it in a terminal with
`shield pack add PACK` or `shield pack update PACK`.

Claude's form works in `default`, `auto`, and `bypassPermissions` modes and
requires its own Accept response, independently of ordinary tool approval.
The client must advertise form elicitation or apply returns
`approval_unavailable`. Only one form can be open per connection; on legacy
connections it stays open while the request and connection are live. It waits outside the worker
so other calls can finish. Codex controls its prompt's heading, buttons, and field rendering.

For modern requests, Claude's apply returns `resultType: "input_required"`
with a confirmation form and opaque `requestState`. The host obtains the user's
answer and retries the same tool and arguments with a new RPC ID, echoed state,
`inputResponses: {"confirmation":{"action":"accept"}}` (or `decline`/`cancel`),
and current per-request form capabilities. Agents must never manufacture answers.
State belongs to one connection, stays usable however long the user takes, and
is consumed by one retry. Changed arguments, consumed state or missing
capabilities cannot apply policy. At most eight modern confirmations can wait
per connection; a confirmation whose proposal has closed, for example because a
newer proposal [superseded](#replay-and-withdrawal) it, frees its place. When all eight are open, the call
returns an error and the proposal stays pending; answer or cancel one, then retry.
Disconnect revokes them. Cancelling a completed interim RPC ID does not revoke a later retry;
the host must discard the state or submit a decline/cancel response.

Shield rechecks arguments and current policy before committing. Stale or changed
candidates need a fresh proposal and approval. Success writes the policy files
and returns the outcome; repeating an applied proposal returns that outcome. Agents keep approval inside
the conversation; sending the user to a terminal is a product bug.

Inspection and proposal preparation run without prompts by default; setup
preserves any tool-permission choices you changed. Native hook messages keep
proposal payloads separate from their user-facing explanation.
Native hooks leave Shield's own MCP tools reachable even when the hook's
project state is missing or unreadable. The MCP server still checks its own
project authority and requires approval for changes; ordinary tools remain blocked
when the hook cannot verify their authorization.

### Replay and withdrawal

Without an idempotency key, identical arguments return the same proposal, unless
a policy change made it stale: they then prepare a new one. Changed arguments
always create another. With a key, the same input recovers its saved
identity or closed outcome; changed input is refused. Reconnect cannot take over
a candidate. Closed attempts return no apply arguments. To try again while still
authorized, prepare with a new `idempotency_key` or `supersedes_proposal_id` and
obtain a fresh decision.

A connection can hold several pending proposals, for example one from a
Claude Code session and one from its subagent. A new proposal closes an earlier
one from the same connection as `superseded` only when it names it in
`supersedes_proposal_id` or changes the same thing: the same rule ID, the same
pack or the same access path. Any reference to an installed pack (its name,
`publisher/name`, an alias or its `pack:` selector) counts as that pack; a pack
that is not installed yet is matched by `publisher/name`, and `pack_update`
without a reference counts as every pack. Proposals for other rules, packs and
paths stay pending. Applying one of them changes the policy revision, so the
others then refuse with `stale_revision` and need preparing again.

Each proposal lists what it changes in `links.targets`. The superseded proposal
records the replacement in `links.superseded_by`; `policy_show` shows both.
Applying it refuses with `invalid_input` and `operator_route` `policy_show`,
naming that proposal; call `policy_show` with that `proposal_id` and, while it is still
pending, [apply it](#apply-the-reviewed-proposal) from that result. `policy_withdraw` on a proposal
that is already closed changes nothing and says so: its result keeps the
recorded `status` and `closed_reason` and adds `already_closed: true`.

If the reply to `policy_propose` is lost, its proposal may already be saved.
Retry the identical arguments on the same connection to recover its
current outcome. Only a live review owned by that interaction returns approval
arguments. Use `policy_show`, with `proposal_id` for a known review, to inspect
it. A timeout does not establish that the
proposal was absent or that policy changed. Report unresolved failures; if the
attempt is closed, inspect its outcome before preparing fresh.

Only the original registered proposer can withdraw a proposal. Repeating an
owned withdrawal makes no further change. Unrecognized hosts can inspect and
propose, but advertising form support does not grant authority to change policy or
install native hooks. A prepared review stays pending while the connection
that prepared it is live, however long the user takes. A later proposal on the
same connection replaces it only when it names it in `supersedes_proposal_id` or
changes the same rule, pack or access path (see
[Replay and withdrawal](#replay-and-withdrawal)), and a change to the policy files
makes it stale.
Disconnect or process death closes its candidates, and the agent session ending
(its SessionEnd hook) closes unapplied reviews associated with that session.
The end of a turn leaves them open, so the user can answer in the next turn.
Updated hook registration
requires `mcp_setup` through its in-session review. When the host supplies no
session association, the connection still bounds its lifetime.
`policy_apply` on a closed review says why it closed and what to do next:
after a decline, do not prepare again unless the user asks; after a
replacement, [apply the newer review](#apply-the-reviewed-proposal); otherwise call the
tool that prepared it, such as `pack_update`, again with a new `idempotency_key`.

`policy_show` with `proposal_id` returns applied, rejected, withdrawn, stale and
failed outcomes. It never reopens them. Recovery evidence is retained through
24 hours after the review closes. Capacity is 128 live reviews and 1,024 retained outcomes. Older eligible
outcomes are reclaimed when admitting new work; capacity never asks a person to
clear an approval queue.

Only explicit user deferral creates a draft: call `policy_defer` with `intent`,
optional `constraints`, an `idempotency_key` and optionally the owned
`proposal_id` to withdraw. Use `policy_draft_list` to retrieve intent and
`policy_draft_remove` to discard a draft created by the current session. At most
128 drafts are retained, and drafts expire after 30 days. Drafts hold
no candidate, base revision or approval. Resuming requires current inspection,
fresh preparation and immediate approval.

## Rule suggestions

Use `suggestion_list` to inspect recurring permission requests or when the user
asks about reusable policy. Supply `session_id` when selecting a session. The
list includes requests allowed quietly by an allowing mode. Each row
shows the reason, count, any pack request for a project rule, and observed
`request.executable`, `arguments`, and optional `cwd`. Each command in a
compound request appears separately. Command rows supply evidence for drafting rules.

Check `coverage` before treating the list as complete. Disabled, unavailable,
evicted or item-limited history can leave missing evidence. The scan reads the
whole retained history, so other sessions' newer requests don't hide the
selected session. `coverage.oldest_scanned_at` gives the time of the oldest
record read; a session that started earlier was not fully covered.
`coverage.complete` covers the saved records only. When Shield knows that some
were not saved, `coverage.integrity_warning` gives the reason and any known
[affected interval](project-review.md#request-history).
`coverage.skipped_previous_policy` counts Asks recorded before the latest policy
change that have no command to recheck. Partial command
analysis appears as `review_status: unsupported`, with a history-inspection
`next_action`; it does not produce an inferred argv or rule draft. Lists default
to 16 rows. Copy `next_cursor` into `cursor` with the same `session_id` and
`limit` to continue the same view.

`times_asked` counts recorded decisions, not user approvals. The separate
`intentional_invocations` count excludes duplicate tool identities and explicit
sandbox escalation retries. Missing identity makes recurrence unknown and keeps
`eligible_for_offer` false. A group with two intentional invocations is eligible
for a grouped custom-rule review; an explicit request for reusable permission
also supports review. Review timing belongs to optional skills and project rules.
Unique pack advisories describe available packs without requiring installation.

Each row includes a stable `review_id`, `next_action` and `review_status`.
When distinct commands match the same closed operation grammar and observed
scope, their row names the operation, related rule, and up to eight observed
`variants`. Earlier modeled variants remain inspectable after a policy write.
Recheck them against active policy before using them. Earlier requests alone
cannot trigger a new automatic offer. Commands without a modeled family remain
individual evidence.
Structured results also include complete canonical `authoring_examples` and
host-specific `approval_guidance`, so an ordinary review does not need a docs
search. Inspect effects and relevant existing rules before adapting an example.
Copy `next_action.proposal_context` (`source_entry_id` and `review_ids`) into the
proposal alongside its canonical `change` or `changes`. A linked pending offer
returns its proposal-inspection route instead of another automatic offer.

To defer an unchanged review, call `review_defer` with its `session_id`
and an array of current `review_ids`. Deferral survives reconnect and history
clearing; it changes no policy or approval. Storage holds at most 1,024 deferred
IDs and returns a capacity error rather than silently forgetting a choice.
Declined approval must not be retried without a new user request. A cancelled
form (`approval_cancelled`) is not a decline: the host may not have shown it.
Propose again only if the user still wants the change.

Recognized read-only curl/wget downloads instead include a web-fetch
`suggested_change`, grouped by site. Local-server suggestions cover
`localhost`, `127.0.0.1`, and `[::1]` on any port.

### Draft reusable rules

Offer rules for recurring tasks, skipping one-off lookups such as help output.
Start from `authoring_examples` or the complete examples in
`policy_propose`'s `inputSchema`.
The schema describes argument and path predicates at their definitions. Use
`docs_search` and `docs_read` for additional grammar details.
Inspect scripts, lifecycle hooks, and option effects before proposing. Group
reviewed variants in one rule, and inspect `rule_list` before adding a
duplicate. If effects are unknown, investigate or skip the offer.

For example, suppose `acme-check verify` reads the project and its options only
change reporting. Adapt this `policy_propose` call to your executable and
checkout. Cover the operation's reviewed variants with one rule:

```json
{
  "change": {
    "kind": "rule_add",
    "rule": {
      "id": "acme-check-verify",
      "decision": "allow",
      "conditions": {
        "domain": "argv",
        "executable": "acme-check",
        "arguments": {
          "kind": "options",
          "prefix": ["verify"],
          "flags": ["--verbose"],
          "values": [{"name": "--format", "match": {"one_of": ["text", "json"]}}],
          "operands": false
        },
        "cwd": {"within": {"root": "project"}}
      }
    }
  },
  "agent_reason": "The verified report options preserve the operation's read scope.",
  "command_checks": [
    {"input": {"kind": "argv", "executable": "acme-check", "arguments": ["verify", "--verbose"], "original_input": {}},
     "context": {"cwd": "/workspace/acme"}, "expected": "allow"},
    {"input": {"kind": "argv", "executable": "acme-check", "arguments": ["verify", "--format=json"], "original_input": {}},
     "context": {"cwd": "/workspace/acme"}, "expected": "allow"},
    {"input": {"kind": "argv", "executable": "acme-check", "arguments": ["verify", "--write"], "original_input": {}},
     "context": {"cwd": "/workspace/acme"}, "expected": "ask"}
  ]
}
```

Shield evaluates 3–33 normalized argv or Bash and POSIX shell samples within
16 KiB against both the active policy and the proposal. Use at least two
different allowed argument vectors and one Ask or Deny boundary. When every Allow
rule in the proposal has `exact` arguments, and it adds, updates or configures no
pack, one allowed vector is enough; fill the other samples with boundaries. Samples
that can't meet this are refused before preparation starts. A shell sample
contributes the arguments of its only command, or of the one command whose
assignments a [command environment rule](policy-rules.md#allow-explicit-environment-assignments)
covers. Web rules decide `curl` and `wget` only in shell samples, so use those
to check a web fetch rule.
Use `input.kind: shell` with `source`, `dialect` and `original_input` to test
both literal prefix assignments and `env` launches. `context.environment`
describes inherited environment for predicates that use it. For an executable
pattern, write `"executable": {"glob": "**/tools/target/debug/acme-check"}`.
An executable string is a literal selector. For each linked command family
with multiple observed variants, include two of its observed argv variants
as Allow checks.

A failed expectation stops the proposal before confirmation. The error names
the sample number, expected and actual decisions, an applied rule with its
pack when available, and an unmet requirement from that rule when Shield can
identify one. The error omits command text, environment values, and
rule-authored guidance. Successful checks appear in the review.
Copy the returned `apply_arguments` unchanged into `policy_apply` for approval.

Project and local custom rules can use absolute paths in conditions and
requirements, including an exact script argument such as
`node /home/acme/code/acme-registry/scripts/release.mjs`. Use the local layer
for personal paths. For shared rules that should work across checkouts, use
root-relative predicates such as `cwd within {root: project}` where they
express the intended match.

After reviewing a test script and its watch option, this argument grammar covers
`npm test` and `npm test -- --watch`:

```yaml
arguments:
  kind: options
  prefix: [test]
  flags: []
  values: []
  operands:
    match: {exact: --watch}
    min: 0
    max: 1
```

The rule also fixes `executable: npm`. After `--`, the watch flag is an operand
matched literally. Other scripts, flags, extra operands, and repeated watch flags
miss this rule. Optional flags that load code, write elsewhere, or change
credentials need separate review.

### Submit for approval

After the task, explain each suitable rule's scope and examples, propose it,
then submit its `apply_arguments` directly to `policy_apply` before the
final reply. The host's approval prompt is the question; no preliminary question
is needed. Wait for each result before the next proposal. Declining or cancelling
keeps the existing policy. Unique pack offers use the same flow, once per
conversation.

Stored action requests
are separate: inspect `request_list`, then use `request_approve` or `request_deny`
for in-session confirmation.

`request_approve` supports native-hook requests, SDK reads and checked commands.
It shows the stored action to the person; Accept creates a one-time permission
without executing it or changing policy. Follow the returned `next_action`.
A replay of a consumed approval reports the closed outcome without creating a grant.
Checked commands retry with `--approval-request REQUEST` and unchanged command,
agent, session and tool attribution. SDK reads retry through the same factory,
session and read window. SDK applications use the explicit
[interactive read session](claude-read-only.md#approve-reads-in-the-sdk-session).
Read and checked-command grants satisfy Ask; native-hook forms can also review
supported Deny overrides. Resource changes and expiry require a fresh request.

Pass `request_ids` to review up to eight distinct pending requests together,
including different kinds from the same identified session. Accept issues all
grants atomically; an invalid member issues none. A request with no recorded
session can be reviewed individually with `request_id` on its matching channel.

## Diagnostic input and snapshots

`status` and `policy_show` expose `policy_candidate_id`, a handle on the current
policy files. Submission or inspection of a proposal exposes
`before_candidate_id` and `after_candidate_id`. Handles identify immutable
bytes; later edits to the files cannot retarget them.
Pending reviews preserve their exact captures. Under storage pressure, old
inspection handles may expire; `candidate_unavailable` means to request fresh
handles through `status` or `policy_show` on the same connection. Unknown and
foreign handles also refuse. Each connection retains at most 256 snapshots;
capacity is reserved before persisting a proposal that needs new handles.

`policy_evaluate` accepts typed input, its preserved vendor `original_input`, a
cwd, and a nullable explicit environment map. It selects active policy by
default, or a retained `candidate_id`. The cwd is a folder in the enrolled
project or, for a command, in an approved write path, one of the project's Hub
worktrees or the enrolled agent's temporary folder, where agent hooks also
decide commands.

For shell and file input, the preview also applies the fixed protections an
agent hook applies after policy, such as the review of reads from the agent's
own settings folder. When one overrides the rules, `data.decision` is what the
hook would decide, and `data.protection` holds:

- `code`: the [refusal code](hook-refusal-codes.md#files-and-git) the hook uses.
- `decision`: `ask` when a person can approve the request, `deny` when the hook
  refuses it.
- `policy_decision`: what the rules alone decide.
- `group`: the kind of path the request reaches, when Shield can name it.

A rule can't change these results. The preview assumes the conversation's
default [session mode](session-modes.md), and checks a recursive file request
as a search of file contents. `policy_compare` and `command_checks` test the
rules alone.

If `context.cwd` is in a
[separate Shield project inside this one](hook-refusal-codes.md#invalid-context),
hooks refuse the request for every agent except Claude Code. For those agents
the preview returns `deny`, and `data.working_directory` holds the refusal
`code` and the `policy_decision` the rules reach. A connection that doesn't name
its agent keeps the rules' decision and explains the difference in
`data.next_action`. Previews leave out session grants, so an active grant with
write access to that folder can still let the request run.

`data.next_action` warns when a preview can't match the live hook:

- `context.cwd` is in another Shield project. The preview applies this
  connection's policy, as for an agent started here; an agent started in that
  project follows its own policy, so preview from a Shield connection there.
- The decision depends on an environment requirement and `context.environment`
  is omitted. Agent hooks report the environment, so pass the agent's
  environment to preview the live decision.

When a compound request asks solely because it chains a literal interpreter
command that active policy allows on its own, `data.next_action` identifies the
command and suggests running it separately in the same working directory and
environment. Preserve the original order and any conditions on when the command
runs. Each new request goes through normal policy evaluation.

For an enrolled agent, Shield observes the MCP server host's verified native
temporary directories. `data.temporary_roots_observed` reports whether that
observation was available. Preview `read` and `write` roots include those
directories. Sample comparisons use the same discovery. The diagnostic environment map
supplies request facts for policy matching. Other session-specific working
files require live host observations, except Claude Code session output: a
request that names a file in an existing session folder of this project, such
as a saved tool result, can read that folder, as the hook allows for that
session.

```json
{
  "name": "policy_evaluate",
  "arguments": {
    "input": {
      "kind": "argv",
      "executable": "git",
      "arguments": ["status"],
      "original_input": {"command": "git status"}
    },
    "context": {
      "cwd": "/workspace/acme",
      "environment": {"PATH": "/usr/bin:/bin"}
    }
  }
}
```

This shows a tool call; pass the inner `arguments` object when your client
already selects the tool by name. Replace the example cwd with an existing
directory inside the registered project, or for a command inside an approved
write access path outside it, where commands are decided as in the project.
Supply the environment available for the request you are investigating. The result depends on that project's
active policy; `git status` is not universally allowed.

Read `data.decision` for the result. `rules` lists the rules that decided it,
`competing_rules` the other matching rules, `unmet_requirements` the checks that
failed, and `guidance` what a rule's author suggests instead. When the rules
decide anything but Allow, `summary` explains it in a sentence or two. Shell
input adds `commands`, with the same fields for each command or file effect. Lists hold up to 8 entries,
and the `_total` fields count them all. Pass `details: true` (CLI
`shield policy evaluate --details`) for the full evaluation, with its request,
requirement evidence, pack inventory and shell analysis. Keep `candidate_id` if you want to
inspect rules from that same snapshot. Changing the arguments or cwd may change
the result. This diagnostic does not run Git or supply permission for a later
tool call. When active policy allows the request, submit it through the normal
tool so the host can run its checks.

Supported input kinds are argv, shell, file, web, mcp and unknown. Literal argv and
structured POSIX/Bash analysis reuse the Rust evaluator. Exact-request conditions
bind typed input, all vendor fields, canonical cwd, environment and derived launch
path. Unknown context cannot establish an exact allowance. Broader file/web effect
matching and complete semantic comparison have incomplete coverage and do not
manufacture permission. Powershell/Cmd analysis is unsupported.

For `mcp` input, `server` is the server name the calling agent uses, such as
`acme` for its `mcp__acme__search` tool. When an installed pack matches that
server automatically, Shield reads the calling agent's MCP settings from the
request's cwd, applies the pack's rules as the agent's hook does and returns the
match in `data.mcp_match`, including the configured alias, the settings scope
and the matched pack, version and integration. Use
`data.mcp_match.server` for a custom rule's `conditions.server`. For example,
an automatically matched alias `acme` uses `host:acme` in the rule and
`acme` in the diagnostic input. The match describes the observed settings.
You can also pass `host:acme` as `server`.

A server no pack matches is evaluated the same way when
[Hub handed a decision](mcp-connections.md#apply-hubs-tool-decisions) for the
tool or [your own rule](mcp-connections.md#write-your-own-rules-for-a-server)
names it: `data.mcp_match` then names no pack, and the explanation's reason is
`hub-tool-decision` where Hub's decision settled the call. When nothing decides
the call, or the agent's settings hold no such server, `data.left_to_agent` is
`true` and the agent's own permissions apply. `data.decision` is then `ask`,
because Shield allows nothing.

For a project-managed connection, pass its stable connection ID as `server`.
A connection that doesn't name its agent evaluates the submitted server name
literally.

`policy_compare` selects two handles and `sample`, `literal_argv` or
`supported_semantic`. Only sample accepts input/context. A sample is one witness;
matching sample decisions cannot prove whole-policy equivalence. Unsupported
normalized comparison regions explicitly return incomplete/unknown evidence.
Sample reports keep the overall relation unknown and identify any decision change
inside the request witness. Each witness side lists its decision, reason,
applied rules and unmet requirement checks, and for shell input each command's
decision. Pass `details: true` (CLI `shield policy compare --details`) for
the full evaluations, with their pack inventory and shell analysis.
Diagnostic Allow has preview disposition and supplies no execution or grant.

## Responses and transport lifetime

### Durable preparation tasks

Clients using per-request MCP `2026-07-28` can declare
`capabilities.extensions["io.modelcontextprotocol/tasks"] = {}` in their modern
request metadata. A concrete `policy_propose` call may then return a task handle
instead of waiting for preparation. Legacy calls and calls without that extension
keep their ordinary synchronous result. Guided settings forms keep their existing
workflow. Shield checks each change on its own before creating a task: a rule's
contract and patterns, that `rule_edit` keeps the
rule's `id`, that an added access path is an absolute root without `.` or
`..`, and that `command_checks` include enough samples. A change that fails these checks returns the ordinary `invalid_input`
result at once instead of a task, even when it repeats the arguments of a task
an earlier Shield version created.

Keep the returned `taskId`. Send `tasks/get` with `{"taskId":"RETURNED_ID"}`
to read status and, after completion, the original tool result. Reconnect to the
same enrolled project to continue polling. If the creation reply was lost, repeat
the identical `policy_propose` arguments, including the same idempotency key when
supplied, to recover the original handle. Automatically derived keys include the
current policy base and engine, so the same concrete changes prepare afresh after
the base changes. An explicit key continues identifying its original task; use a
new explicit key when fresh preparation is needed.

Completion captures policy and comparison evidence without creating an applicable
proposal. Copy the completed result's `data.review_arguments` into
`policy_propose`, for example:

```json
{"preparation_task_id":"RETURNED_ID"}
```

This creates a fresh review for the current connection after checking the retained
capture and current policy base. Inspect that review, then pass its unchanged
`apply_arguments` to `policy_apply` for the person's separate confirmation. A
completed task, polling response or task input message cannot approve a change.

Use `tasks/cancel` with the same `taskId` to request cancellation. Completion may
win the race; inspect the subsequent status. Shield's preparation tasks collect
no user input through `tasks/update`; well-formed unissued answers are ignored.
Do not restart cancelled or failed work automatically. If it is still needed,
prepare a new request with a new `idempotency_key` after inspecting the failure.

A failed task's error has the cause in its message and a code in `data.code`,
with `data.policy_changed: false`. When preparation refused the change, the code
is the one the synchronous call returns, and the message is the synchronous
message followed by the task's own recovery, for example:

```json
{"code":-32000,"message":"Invalid input: access path already present. For a task, prepare again with a new idempotency_key; repeating the same arguments and key returns this failed task.",
 "data":{"code":"invalid_input","policy_changed":false}}
```

A failed task stays retained for 24 hours. Repeating the same arguments with
the same explicit key returns that task. An unkeyed repeat returns it while
the base policy and engine version still match. Reusing an explicit key with
different arguments is refused. To retry, correct the change if the message
asks for it, and use a new `idempotency_key`. Messages are limited to 4 KiB.
A longer synchronous message is cut at a character boundary and marked with
`…` before the task's recovery.
For pack diagnostics, the reason precedes the setting list so it remains
visible when the list is shortened.

`interrupted` means the preparing process stopped before it finished.
`preparation_failed` means the preparation could not start, stopped
unexpectedly or could not record its result; its message says why and how to
retry. Tasks recorded without a code report `preparation_failed`.

Tasks retain results for 24 hours after settlement. Each project admits at most
32 retained tasks and two running preparations; a full reservation selects the
synchronous path before work starts. Captures are limited to 16 MiB and results
to 1 MiB, within a 640 MiB project task-store bound. Oversized captures fail
without creating a proposal. Published work runs while its worker owns the task.
It can finish after a connection closes, and explicit cancellation stops it at
its next checkpoint. If its process exits, reopening reports the interrupted
task as failed without replaying it.
Polling does not extend retention or restart work. It settles an unowned working
record as failed even if the polling server was already running when its owner died.

Any connection authorized to that local project enrollment can inspect or cancel
a known handle; client names do not establish identity. Unknown, expired and
foreign handles return not-found. Unusable task storage falls back to synchronous
preparation, including for Tasks-capable calls. Host presentation of tasks depends on the client.

### Operation progress

MCP clients can include `_meta.progressToken` in `tools/call` parameters to
receive `notifications/progress` while Shield acquires registry content or
compares policy. Tokens may be strings or integers. For example:

```json
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"pack_info","arguments":{"reference":"main/canonic/node"},"_meta":{"progressToken":"pack-review-7"}}}
```

Messages identify stages such as reading and verifying the registry catalog,
release history or pack artifact, preparing policy inputs, comparing permissions
and preparing a review. Registry enrollment can report identity/key
discovery before its separate trust confirmation. Stage messages contain no
registry URLs, command text, settings or credentials.

The increasing `progress` value counts stages within that RPC; it is not a
percentage, and Shield omits `total`. At most 64 stages are offered per RPC.
Legacy settings forms retain the count after input; modern input retries are
new RPCs with their own tokens and counts. Calls without a token send no progress.

Progress is best effort: queue pressure or request completion can drop stages.
Notifications never follow the request's final reply. Use the final tool result
to determine the outcome. Progress cannot approve a proposal, extend
a deadline or revive a cancelled operation. Whether a host displays notifications
depends on that host.

### Client startup

Shield exposes project inspection, approved policy changes, and diagnostic
evaluation over stdio using MCP `2025-06-18`, `2025-11-25`, and per-request
`2026-07-28`. Other clients can
launch `shield mcp serve --project /workspace/acme` explicitly, replacing
the example path with the selected project. A project without policy starts with
in-session initialization available. Startup failure exits 1 with a
fixed stderr diagnostic and empty stdout.
A `--project` that names a folder always selects that project, whatever the
working directory and environment the server inherits. Without `--project`, or
with `--project .` as Shield's own setup writes it, Shield serves the nearest
configured project holding the agent's session folder, or else its working
directory, so a moved, copied or worktree folder serves itself. When an
explicit `--project` serves a different project from the one holding the
agent's session folder, `status` reports the session's project under
`session_project`.

A launch may supply an agent and an explicitly mapped host session through
internal registration arguments; tool input cannot appoint either. Client names
are declarations. Shield generates a new connection ID on each launch.

The client initializes with a supported protocol version, sends
`notifications/initialized`, then uses `tools/list` or `tools/call`. The server
supports ping and cancellation and advertises tools, resources and prompts.
`skills/*` requires modern metadata. Every tool publishes
strict input and output schemas, with authority annotations. Shield echoes a
supported requested version. For other version strings it offers `2025-11-25`;
the client decides whether it supports that version.

### Result format and limits

For compact packs, `rule_list` lists canonical rule bodies. The `shared`
section lists each selected pack's invocation groups and command sets.
Bindings are pack-only source fields. For a rule present in the active policy,
a `rule_ref` selects the materialized rule, including its matched leading
arguments and command member, without listing every invocation combination.
Pass the evaluation's `candidate_id` with `rule_ref` to inspect that exact retained
snapshot, including an old active generation or pending proposal. Omitting the
handle selects active policy at lookup time. Lists also accept `candidate_id`;
preserve it with the other arguments when following `next_cursor`. Exact rule
selection accepts the handle but no paging arguments. An unavailable handle
returns `candidate_unavailable` without selecting another snapshot.
Custom-rule inspection includes shared and local rules;
a local rule with a shared rule's ID replaces it in lists and exact lookups.
Inspection uses the same strict source parser and budgets
as policy admission.

### Read a proposal's full reports

Proposal results and `policy_show` include `report_resources` for the captured
policy comparison and retained review evidence. Hosts that confirm with Shield's
form also get a changes report with the full structural diff from the retained
proposal. Codex gets it for pack updates. Exact proposal
results also include MCP `resource_link` blocks. Text-only clients can read the
same addresses from text block 1. Use MCP `resources/read` with the returned URI:

```json
{"uri":"COPY_THE_RETURNED_REPORT_URI"}
```

The JSON comparison report preserves coverage, unknowns and before/after
evidence. The evidence report includes attribution, reasons, linked requests,
current disposition and outcome, and any authorization events. Private
connection settings and secrets are redacted. To apply a change, follow the
proposal's approval route and complete host confirmation.

Report addresses belong to one enrolled project and exact proposal candidate.
They can be read after reconnect while the proposal remains retained. Evidence
reflects its latest retained disposition; a URI never switches to a different
candidate or project. A foreign, unknown or reclaimed report returns a resource
not-found error. Discover the address shape with `resources/templates/list`;
`resources/list` continues to list bundled static resources. Reports exceeding
the response limit return an error rather than partial evidence. Project reports
are unavailable on the project-free static server.

### Tool result format

Results retain the complete envelope in `structuredContent`. Text block 0 gives
short guidance; text block 1 is bounded JSON with `data`, `error`, `missing` and
`truncated`. Inspection tools include requested data there. Proposal/withdrawal
text includes IDs, status, candidate handles and report addresses; use the report
links or `policy_show` to inspect the proposal. Text-only clients parse block 1
rather than block 0. The shared
envelope has schema_version, project_id, nullable policy_revision, data, missing,
truncated and nullable error. Allow/Ask/Deny diagnostics are successful results.
Failures set `isError` and use fixed safe codes/messages with an applicable operator
route. Secrets are redacted from exposed evidence; credentials cannot be embedded
in project rule conditions.

JSON-RPC framing uses newline-delimited UTF-8, with no batches or Content-Length
headers. Duplicate decoded keys, NULs, positional parameters, invalid IDs and
unknown fields refuse. Arguments that do not match a tool's input schema return
an `invalid_input` tool result. Frames are limited to 524,288 bytes plus the
newline; responses to 4 MiB plus newline. Pages have a 256 KiB serialized-items
budget and end early when it is reached. Each connection's snapshot handles
may pin up to 1 GiB of source and compiled bytes, enough for the largest bundle
and plan that policy limits allow. Cursors retain no result data. Pending-review captures
remain protected. A session accepts at most 1,024 inbound messages; the next one
ends it with `-32000` "Session message limit reached".

One worker processes tool calls in arrival order while the dispatcher handles
input and ping. At most 64 tool calls may be outstanding, including queued calls
and any legacy call waiting for confirmation. Additional calls receive `-32000`.
Duplicate outstanding IDs close the session.
Bundled reads use a separate worker with eight outstanding reads, allowing them
to finish while the policy evaluator is busy.
Task management uses two separate workers with eight outstanding requests, so
status and cancellation remain reachable while preparation runs.
Queued calls, active work and confirmation waits stay live while the request
and connection are open. Clients may impose their own time limits. Client
cancellation suppresses pending responses and stops work at its next checkpoint.
A worker blocked in native I/O can hold up the queue until that I/O returns.
Lost `policy_propose` replies can be recovered by resubmitting the same
arguments. For any lost `pack_add` or `pack_configure` reply, inspect `policy_show`
before retrying, even if no form opened. Consumed form state cannot be replayed
and private answers must not be reconstructed.

Keep stdin open until you have the replies you need. When it closes, queued
policy mutations, including `policy_review` and `policy_apply`, are refused
with `-32800`. Shield withdraws pending confirmations and gives running work
a 250 ms grace period before requesting cancellation. Queued reads can drain
with the same grace period per call.

Closing stdin drains admitted work and joins the worker before exit 0. Framing or
transport failure cancels and joins work and exits 1. Resident clients complete
each call from its correlated envelope; process exit supplies no missing result or
permission. Native blocking stdin readers end at process exit after early failure.
