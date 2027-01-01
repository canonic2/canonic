# Troubleshoot Shield

Run `shield status` and `shield doctor` in the affected project. Follow any
reported recovery command, or find your symptom below.
In an agent session, ask the agent to use the `status` and `doctor` MCP tools
and follow their in-session recovery route. Cache relocation and native
integration reconciliation have their own confirmation forms; terminal commands
remain available when you choose to use them directly.

| What you observe | Where to look |
| --- | --- |
| No apparent Shield checks in the agent | [Integration loading](#the-agent-does-not-seem-to-use-shield) |
| Old behavior after installing a new Shield | [Reload the new version](#the-agent-still-uses-the-previous-shield) |
| A command proceeds despite a recorded Ask | [Codex Ask handling](#a-command-runs-even-though-policy-says-ask) |
| An unexpected Allow or Deny | [Inspect the request and matching rule](#the-request-was-allowed-or-blocked-unexpectedly) |
| A hook refusal includes a code | [Hook refusal codes](#use-the-hook-refusal-code) |
| A read-only GitHub GraphQL query is blocked | [Check versions, scope and query form](#a-read-only-github-graphql-query-is-blocked) |
| A YAML edit has no effect or requests report invalid policy | [Check the policy files](#i-edited-a-rule-but-behavior-did-not-change) |
| An old proposal cannot be applied | [Stale proposals](#a-proposal-is-stale) |
| A pack proposal reports `candidate_error` | [Inconsistent pack candidate](#a-pack-proposal-reports-candidate_error) |
| Requests fail naming the compiled policy folder | [Compiled cache](#the-compiled-policy-cache-cannot-load) |
| Initialization fails while downloading | [Baseline acquisition](#initialization-cannot-download-the-baseline) |
| A pack, pack selection or lock is refused as unsupported | [Re-add packs in pack format 2](#a-pack-or-pack-selection-is-refused-as-unsupported) |
| Shield's project folder was moved or copied | [Portable policy](#the-project-was-moved-or-copied) |
| A change cannot obtain confirmation | [Terminal confirmation](#terminal-confirmation-is-unavailable) |
| The hook says Codex cannot request approval | [In-session approval connection](#the-hook-says-codex-cannot-request-approval) |
| Shield says state is briefly locked | [Concurrent updates](#shield-says-state-is-briefly-locked) |
| Shield is slow, or you need details for an issue | [Diagnostic logs](#record-diagnostic-logs) |
| A command in an agent's sandbox reports that access was not permitted | [Sandboxed commands](#a-sandboxed-command-cannot-inspect-everything) |

## A sandboxed command cannot inspect everything

An agent's terminal sandbox can stop `shield` from reading the agent's MCP
configuration or writing the project's Shield state. The files and the setup can
still be fine. `shield status` and `shield doctor` print a note for each, and
don't count it in `repair_needed`. In JSON, a configuration file's row in
`coverage.mcp_connections` has `configuration: "inspection restricted"`, and
doctor's `state_storage.writable` is `null`.

Ask the agent to use Shield's MCP tools, which run outside the sandbox, or run
the command in your own terminal. If the same message appears there, restore
your access to the named file.

## Shield says state is briefly locked

Project authority and shared registry-trust acquisition wait briefly for an
active writer. The shared trust guard retries contention for up to 500 ms
before refusing; it checks current trust after acquiring the lock. Waiting
does not replay a request or consume a grant.

Another Shield operation held a required lock beyond this request's bounded
wait. The command has not been dispatched, so retry the same request after the
other operation finishes. This message is contention, not a policy Deny or a
rejected approval. Final authorization remains blocked until its required
state can be checked.

Repeated refusals during ordinary parallel requests need investigation. Use
[diagnostic logs](#record-diagnostic-logs) to distinguish
policy evaluation, final handoff and optional bookkeeping.

## Record diagnostic logs

Logging is off by default. To turn it on for an agent session, set
`SHIELD_DEBUG_LOG_DIR` to a folder in the environment that starts the agent:

```sh
SHIELD_DEBUG_LOG_DIR=/path/to/shield-logs claude
```

For one command, pass `--debug-log-dir DIRECTORY`; `--no-debug-log` turns
logging off. Each hook call writes its own file, and the MCP server keeps one
file for as long as it runs. An agent that filters its child processes'
environment can drop the variable; no files then appear in the folder.

Each line is a JSON record with timings, the tool and request IDs, the policy
decision and the stage that took the time. Commands, arguments, tool results,
policy content, project paths and credentials are left out. Files are private
to your user and stop at 8 MiB; Shield keeps at most 32 of them and removes the
oldest finished ones. A logging failure never changes a decision.

## The hook says Codex cannot request approval

This message refers to the native command hook. A blocked approvable request
normally names `request_approve` and its request ID; Shield's MCP connection
then shows the human confirmation form. The native-hook message alone does not
mean an automatic reviewer rejected the request.

If the hook also says the approval connection is not registered, inspect
`shield status` in that exact checkout. An empty `registered_integrations` list
or an unowned MCP entry means the hook is checking requests without a registered
approval connection. Use the reported setup repair route and restart the agent
after publication. Keep unrelated hooks and MCP servers intact.

Hub definitions in a fresh worktree are recognized on runtime startup.
Harmless YAML formatting and the known retired tool entries are compatible;
changed launchers, hooks, permissions or a foreign private executable pin remain
subject to review. See [Hub setup](claude-project.md#set-up-through-hub).

## A pack proposal reports `candidate_error`

Shield could not align a candidate's selected packs with its artifact bytes.
The proposal changed no policy file. Its error identifies an internal candidate
consistency failure. Changing valid tool arguments or deleting project state is not a
recovery for this failure.

## The project was moved or copied

A Shield project is its files. After a move, rename or copy, and in a worktree or
clone, Shield keeps working with no follow-up command: the files in `.shield/`
are the policy, so the next request is decided by them. A moved or copied folder
keeps its project ID, history, settings and pending in-session approval
requests. Pending text-read and checked-run requests are dropped; the agent
repeats the request. A new clone or worktree starts with fresh history and no
agent registration; run `shield mcp setup` there to connect an agent. A one-time
approval is used once, whichever folder uses it first.

A clone that lacks a pack release its lock file names fetches it from the
registry on `shield status`. Invalid files and missing packs prevent ordinary
policy authorization. Supported native requests can use exact in-session
review, with the problem in the message; fixed paths remain closed.
Corrupt state and unsupported formats are
separate problems with their own recovery.

New launch entries resolve `shield` from PATH and the project from the agent's
session folder. Restart an older agent to load the current binary. Do not delete
`.shield/state/` or edit project IDs after a move.

## The agent does not seem to use Shield

For OpenCode, a Shield MCP connection published by Hub does not install the
enforcement plugin. `shield status` and `shield doctor` report this as
`mcp_only_integrations` with `plugin-not-registered`. Preview the plugin setup
with `shield mcp setup --agent opencode --dry-run`, then run the same command
without `--dry-run` and confirm. Through MCP, use `mcp_setup_preview` and then
`mcp_setup`, both with `agents: ["opencode"]`. A matching existing local Shield
launcher is preserved under its external owner, including on plugin removal;
unrelated Hub entries remain untouched. A changed launcher remains a conflict.
Restart OpenCode afterwards; saved plugin files do not prove live loading.

Check whether the agent is registered with `shield status`. If it is missing,
run `shield mcp setup --agent claude` or `shield mcp setup --agent codex` in an interactive terminal,
review the changes, and confirm.

Restart the agent, trust the project, enable native hooks, and approve the MCP
connection. Codex also requires reviewing hook definitions through `/hooks`.
Use `shield doctor` to check for missing or changed owned files and binaries.

In JSON output, `integration_state` reports `installed`, `defined-for-hub` or
`defined-for-hub` (the Hub definition exists but no published hooks were
found), `degraded`, or `not-installed`. `coverage.host_integration` describes
that definition, with `agent` naming `hub`. Policy-only inspection
reports `not-checked` because it does not inspect agent integration files.
`enforcement` reports the project's setting, `enabled` or `disabled`; disabling
it leaves `integration_state` unchanged, since the hooks stay installed.
Protected-file and operator guards remain in place while ordinary policy
enforcement is disabled, and session modes report `active: false`. Use the MCP
`enable` tool or `shield enable` to review enabling enforcement.

When Shield finds its Hub definition and no published Shield hooks, review
publication in the terminal when Shield offers it. With agents already selected
in Hub, `hub setup --server shield` publishes just Shield. Otherwise use
`hub setup --select` to choose agents. In an agent session, call Hub `setup`
with the returned `next.arguments`. Shield inspects the current hook files, so missing
hooks alone cannot tell you whether an earlier setup skipped Shield or the hooks
were later removed.

When Shield names agents whose Hub-managed hooks need repair, follow the report's
`next` action. It uses `hub --project <project> setup --repair-hooks --server shield`
with `--agent` for each affected agent. The equivalent Hub `setup` call supplies
`project`, `agents`, `servers: [shield]`, and `repair_hooks: true`. For a problem
with Shield's own definition, registered binary, or agent settings, review
`shield mcp setup --agent hub` in the project. An agent's `mcp_setup` call with
`repair: true` and the agents Hub manages reviews the same repair of Shield's
files. It names Hub `setup` only when Shield's own files are already current.

These checks cover Shield's own hooks and registration. For a Codex approval
prompt on another MCP server published by Hub, inspect that server's native
approval settings through Hub.

Use `hub setup --dry-run` to inspect a publication plan without applying it.
If Hub reports that published hooks were removed, review their restoration
with Hub's returned action or run `hub setup --adopt` in the same project.

`status` and `doctor` leave live loading and interception unchecked. Use
`shield history list` and `shield history show ENTRY` to inspect recorded
callbacks, timestamps and decisions.

Interrupted confirmed setup resumes on the next MCP request while preserving
unrelated settings. If an owned setting conflicts, the agent can request
`mcp_setup {"pending":"review"}` to show its replacement for your approval,
or `mcp_setup {"pending":"cancel"}` to review cancellation. Manual edits are
preserved unless you approve their replacement. The optional terminal routes
are `shield mcp setup --pending review` and `shield mcp setup --pending cancel`.
If the plan no longer matches the project, review cancellation first. After
confirming, rerun the setup or removal command with the intended agents.

Hooks must be loaded to check requests. A host may continue execution if it
skips, disables, kills, or times out a hook. See
[loading and coverage](claude-project.md#load-the-hooks).

## The agent still uses the previous Shield

Follow [Update Shield](installation.md#update-shield) and check the version in
the shell that starts the agent. Hooks launch Shield for each request, so they
always run the installed version. The `status` and `doctor` MCP tools report the
version and build of the running worker in `data.shield`; `shield status` prints
the same two for the command you ran.
In an enrolled MCP session with worker update support, finish any pending Shield
forms and check again. If the new version changes the MCP connection contract or the session started
before worker update support, reconnect Shield MCP or restart the agent.

In a session whose Shield is older than the installed one and can't load it
in place, the `status` and `doctor` tools say so: `state` is `attention`,
`newer_shield` names both versions, and `doctor` adds an `mcp_outdated` check.
`status` with `readiness_agent` includes `newer_shield` too. Hooks already run
the installed Shield, so they can refuse requests that the older session reports
as configured. Reconnect Shield MCP, then call `status` again.

Temporary policy approved in a session older than the installed Shield is saved,
but hooks don't apply it, because each approval is tied to the Shield version
that prepared it. This happens after any update, even when `status` reports
nothing. The
approval form and the `session_grant_*` results name both versions. Reconnect
first. If the access is still needed, ask for the temporary policy again before
considering a permanent policy change.

If `shield status` reports a changed installation, review repair for the
registered agent and follow any publisher action reported by `shield doctor`.

Policy files, proposals, history and approvals stay in place across updates.
Do not delete `.shield/state/` to recover; only the compiled cache is
disposable.

## Setup reports an MCP server conflict

If you copied a project, run `shield setup` and review the changes. Shield
can replace a copied Claude Code or Codex launcher when only its private
token differs. It keeps unrelated servers and settings.

If setup stops, the error names the alias, the file that holds the entry,
the settings that differ (names only, never their values) and the policy file
that declares Shield's connection, such as `.shield/config.local.yml`. For
example:

```text
MCP alias 'acme' conflicts with an existing entry in .mcp.json (different command,
args); Shield's connection for this alias is declared in .shield/config.local.yml
```

Find the alias under `mcpServers` in `.mcp.json` or `[mcp_servers.<alias>]` in
`.codex/config.toml`. Restore a Shield entry you edited. If a different
server uses that name, rename the server if you need both, or remove
just that entry if it is obsolete. If the declaration is the one to change,
edit it in the named policy file instead. Keep the rest of the file and run
`shield setup` again.

`shield doctor` reports the same conflict before you run setup. Each row of
`coverage.mcp_connections` gives the connection's `configuration`:

| `configuration` | Meaning | Next step |
| --- | --- | --- |
| `matches reviewed settings` | The entry is current | None |
| `hooks missing` | Shield isn't set up for this agent | Run `shield setup` |
| `missing` | The entry Shield wrote is gone | Review setup to restore it, or remove the connection from the policy files first to withdraw it |
| `outdated` | The entry is unchanged, but the policy files now declare different settings | Review setup to update it |
| `edited` | The entry Shield wrote was changed | Restore it, or change the declaration to match, then run setup |
| `conflicting entry` | Another server uses the alias | Rename or remove that server, then run setup |
| `shadowed by another scope` | Another scope the agent reads also defines the alias | Rename or remove that definition |
| `unreadable entry` | The file doesn't parse, or the entry uses settings Shield doesn't support | Fix or restore the file |
| `needs reviewed setup` | Setup hasn't prepared the connection for this agent yet | Run `shield setup` |
| `disabled` | The policy files turn the connection off | None |

`edited`, `conflicting entry`, `shadowed by another scope` and `unreadable entry`
block setup for that agent, so doctor names the entry rather than a setup
command. Its `diagnostic` field says which file or scope holds it.

## MCP cannot prepare a pack update

If `pack_update` reports `worker_unavailable`, retry in the same MCP connection.
Shield can prepare the update in that connection once it has confirmed the
worker has exited. The session's `doctor` tool reports this as
`mcp_pack_update_worker`. Reconnect Shield MCP to use the worker again.

If Shield cannot confirm cleanup or reports an installation problem, run
`shield doctor` from the project. An `mcp_installation` check reports a problem
with the executable or its MCP installation receipt. Follow its repair action,
then reconnect the Shield MCP session.

If the session's `doctor` tool reports `mcp_worker_startup`, its detail names
the step that failed, such as `the worker's private folder or socket could not
be created: manager socket path is too long`. The worker only speeds up some
read-only tools. The session's tools keep working without it, and hook
enforcement doesn't depend on it, so you can continue. Reconnect the Shield MCP
session to try again. If it keeps failing, repeat the Shield installation. The
agent's MCP server log has the full error and also records worker replacement
errors.

## Shield could not read a registry

A pack search, inspection, installation or update stops when an HTTPS registry
can't be reached, takes too long or sends an unusable response. The error says
which, for example:

```text
registry returned HTTP 503; an unencoded HTTP 200 response is required
```

For a connection failure, confirm that the registry host supports TLS 1.3
with X25519MLKEM768. Shield requires this hybrid key exchange for all HTTPS
registries, including custom hosts.

The policy files are unchanged. Check the connection, and the address if you are
adding the registry, then retry the request. If the registry keeps returning
another status or a `Content-Encoding`, its host needs to serve the files
directly, without redirects or compression.

## Shield could not save a pack in its user cache folder

Shield keeps the packs a change needs in your user cache folder:
`~/Library/Caches/Shield` on macOS, `~/.cache/shield` or
`$XDG_CACHE_HOME/shield` on Linux, and `%LOCALAPPDATA%\Shield\Cache` on
Windows. Check that your home folder, or the cache folder you configured,
exists. Make Shield's folder and its `packs` folder writable, check free disk
space, then retry. `shield pack restore` can't help here, because the new pack
isn't in a lock file yet.

## A tool completed, but its history could not be recorded

“Shield could not record the tool completion in history” means the completion
observation was unavailable. The tool's result and its original permission
decision remain in effect. History inspection must leave the missing outcome
unknown.

Shield retries a busy history lock for a short, bounded time when it records a
tool completion, a checked run or a hook decision for a single operation. A
hook call that covers several operations tries once, so its decision can be
missing while the lock is busy. Persistent storage,
permission or lock failures still produce the completion warning (or, for
checked runs, `Shield history unavailable; execution disposition is unchanged.`).
Use `shield doctor` and
`shield history list` to inspect history availability; an
[`integrity_warning`](project-review.md#request-history) explains what is
missing. When diagnostic recording
is enabled, `history_failed_busy`, `history_failed_io`, `history_failed_invalid`
and `history_failed_unavailable` distinguish the failure category without storing
raw operating-system messages.

## Use the hook refusal code

Search the exact code shown by the hook in the
[refusal code reference](hook-refusal-codes.md) to find its meaning and recovery
steps. For example, start with [`unsupported-shell`](hook-refusal-codes.md#unsupported-shell),
[`policy-deny`](hook-refusal-codes.md#policy-deny), or
[`runtime-busy`](hook-refusal-codes.md#runtime-busy).

## The request was allowed or blocked unexpectedly

Inspect the recorded request:

```sh
shield history list
```

Use an entry ID from that list in place of `ENTRY`:

```sh
shield history show ENTRY
shield rule list --json
```

Check the command, working directory, matching rule, failed requirements, and
active revision. Extra arguments or unknown options can stop a rule matching;
failed requirements can select its Ask or Deny branch.

If a request is blocked after you approve its folder, inspect the failed check
in history before approving anything else. A location rule can require a path
inside the project even when an external folder is approved. If Shield reports
that it could not verify a fact, check the resource evidence and correct the
request or its context before retrying.

For a blocked Codex patch, check the file named in the refusal. If Shield could
not resolve the target, check its parent directories and links. If the message
names allowed or excluded paths instead, inspect the matching rule and resolve
those paths before retrying the patch.

Check the host action too: in a project with legacy policy, an `allow-asks`
default or session mode can let a policy Ask proceed.

Ordinary `git diff` inspection, including `git diff --check` and staged diffs,
follows the active Git policy even when agent settings appear in the diff.
Shield does not add a separate credential-read review for those diffs. Output
files, helper execution and other Git content commands retain their own checks,
and read exclusions apply to the content they print.

Ordinary staging of shared `.shield/` policy files and agent settings follows
the active Git or Gate policy, and so does unstaging them with
`git rm --cached` or `gate rm --cached`. Force staging gets an additional
protected-path check because it can include ignored runtime files. Keep
`.shield/state/` out of the index.

For `rg` and `grep` searches and text readers such as `nl`, a missing file or
directory within permitted locations can proceed when the request meets the
other policy requirements. Shield checks its existing parent directories and
links, and the command reports the missing path. For example,
`rg clientId src/missing.ts` and `nl -ba docs/missing.md` can pass policy even
when that file is absent. The same checks apply to missing `rg` pattern files
(`-f`) and `--ignore-file` paths. Missing paths outside permitted roots or under
exclusions still fail policy. A missing recursive search directory is also
checked against excluded subtrees it could cover. A path is treated as absent only when nothing before or beside it in the request
could create it. Print-only, existence-test and read-only commands such as `[` /
`test` and `date` (see [policy rules](policy-rules.md)) do not invalidate
missing-file checks or later wildcards. Otherwise the refusal names the path,
the command that reads it and, when known, the earlier command or pipeline stage
that could create it. If an earlier step creates the file, run the read as its
own command after that step. Approving a folder doesn't help here. This applies
to the paths you name. Searching or listing a folder that exists is decided the
same way after another command that changes files as on its own. When the
refusal says an earlier `cd` can fail, the path exists in only some of the
folders the read may run in: join the two with `&&`, or use an absolute path.
When it says a `cd` names a folder that does not exist, check the folder it was
resolved from: the shell may already be inside the folder you named, so drop the
`cd` or use an absolute path. When an earlier command that may move or link
folders kept a later `cd` from resolving, the refusal names that earlier command
so you can run it separately first.

`grep` without `-r` and `nl` on a directory read none of the files inside it,
so Shield decides them like other permitted reads and the command reports the
directory itself. For `grep`, Shield checks the directory as `grep -r` would
walk it, so an excluded folder inside still blocks it; add `-r` to search the
files inside it, or narrow the path. For `nl`, name the files to number.

For a blocked search or read, filesystem access failures, invalid directory
components, unresolved links and unverifiable absences have separate messages
that name the operand. So does a path Shield cannot compare with the rule's
allowed or excluded paths, for example because an excluded path is a broken
link. Correct or drop the named path, or fix the access or link, before
retrying. Correcting one operand does not approve other paths or
unsupported options.

If the message asks for a rewrite, submit the supported literal form it names.

When Shield cannot check a `find -exec` child invocation, it blocks the request.
For a line count, list the files with `find PATH -type f -print`, then run
`wc -l` with the permitted file paths as explicit arguments. Shield checks each
request against the project's policy.
If it identifies an unsupported tool, a policy change cannot add that support.
Native Claude and Codex hooks defer unmodeled internal tools to host permissions;
the separate [read-only SDK adapter](claude-read-only.md) denies tools outside its
supported reads.
If policy returns Deny, ordinary approval cannot override it. Review a narrower
request or an appropriate policy change instead. See
[policy decisions](policy-decisions.md) for precedence and Ask handling.

## A read-only GitHub GraphQL query is blocked

1. Use `shield pack list` and `shield pack show PACK_SELECTOR` to check the
   installed GitHub pack's version and `repository` setting.
2. Open the recorded request with `shield history show ENTRY`. Check the
   matching rule or failed requirement. When a repository-root rule applies,
   check every query root for the same listed owner and repository. Shield
   checks the repository in the query itself.
3. Compare the request with the [GraphQL reference](rule-reference.md#graphql-requests)
   for supported inline fields, operation selection, and pagination. If the
   installed pack lacks the rule you need, review a
   [pack update](local-registry.md#change-an-installed-pack).

## A command runs even though policy says Ask

Check which host handled the request. In Claude Code auto mode, auto mode
decides a policy Ask unless
[`claude_auto_mode_review: true`](policy-files.md#settings) is set. In Codex,
a request that no Shield rule asks about follows Codex's own sandbox and
approvals. To refuse an operation whatever the host decides, review a matching
Deny rule.

In a project with [legacy policy](policy-files.md#migrate-a-legacy-project),
also check the default mode and the session's mode with `shield status`. Codex
setup there defaults to `allow-asks`, which lets valid Ask requests proceed,
including unmatched requests and pack rules that Ask. A session switched to
`allow-asks` or `allow-all` does the same on any host. History still records
the Ask and the `mode`, without individual operator approval. To hold one
session to policy, switch it to `deny-asks` ([session modes](session-modes.md)).
Explicit access policy ignores these settings.

See [policy decisions](policy-decisions.md#what-happens-after-ask) and
[requirements with an unmet branch](policy-rules.md#match-commands-and-enforce-requirements).
The [integration guide](claude-project.md) covers exceptions and saved default modes.

## Antigravity asks about a command that policy allows

Use `shield history list` and `shield history show ENTRY` to check the
whole request. An Ask for one part of a command chain can prompt for
the entire chain. If Shield approved the whole request, check Antigravity's
`/permissions` for an explicit Ask. Auto mode can also ask about a push
or another command that leaves the terminal sandbox.

To keep automatic workspace edits without that extra review, use
[Antigravity's startup preference](google-agents.md#start-antigravity-with-plain-agy)
in interactive Shield setup. It applies to every project and leaves your
command rules unchanged. Start `agy` normally and check that the status
bar shows `accept-edits`. Explicit Ask and Deny rules still apply.

## I edited a rule, but behavior did not change

Shield reads the policy files on every request, so a saved edit applies to the
next one. Run:

```sh
shield status
```

For an invalid policy, run `shield doctor`. Its report names the failing file
and layer when identified, and the rule ID when a rule fails validation. When
a file does not match the schema, the report adds what is wrong, naming a
missing field, and the line and column. A missing field is reported at the
start of the entry that needs it, and a problem inside a rule's conditions or
requirements at the start of that rule.
Capability errors list the missing or unused capability names and the rules
using each missing feature. Correct that file and run `shield doctor` again.
For a cached pack, follow the reported selection recovery instead of editing
its digest-named artifact.
Doctor reports that repair is needed until the policy loads. `shield setup`
also includes the policy error when it cannot continue.

Rule matches use `custom:project` or `custom:local`; the MCP `rule_list` tool includes the
rule's `layer`. Use that layer when proposing an edit or removal. Shield names
the actual layer if a policy proposal requests a rule from the wrong one. An omitted `packs`
key in either configuration means an empty pack list.

When policy loading fails and Shield finds Git conflict markers, it reports
the affected paths and opening lines in the shared configuration, local
`config.local.yml`, rules and lock files. Resolve the conflicts and run
`shield status` again. Shield resumes using the files as soon as they are valid.
A supported native request can still use `request_approve` and an identical
retry. Supported Git restorations can repair conflicted policy files through
that review. Direct policy edits, state and caches remain protected. See
[allowing one blocked request](project-review.md#allowing-one-blocked-request).
Otherwise inspect the request with
`shield history list` to see which rule decided it; another rule may take precedence.
Use `shield pack add` to acquire a new pack release rather than replacing its
artifact by hand.

`shield rule add`, `shield rule edit ID` and `shield rule remove ID` validate a
change and show it before writing. See
[policy files](policy-files.md) and
[project policy](project-review.md#custom-rules-and-proposed-changes).

## A proposal is stale

Another policy or setup change can make a proposal stale. Ask the agent to
inspect current state and prepare a fresh proposal. Wait for each application
result before preparing the next; do not reuse old approval arguments. See
[proposal review](project-mcp.md#proposals-and-operator-review).

## Another Shield operation is writing

A command that writes policy files holds a writer lock, released automatically
if Shield exits or crashes. A lock error means another operation is still
writing; retry after it finishes. If the files changed while a command was
showing its change, Shield refuses and asks you to run the command again.

## The compiled policy cache cannot load

Shield compiles missing, corrupt or mismatched plans from the policy files by
itself. A failure naming the compiled policy folder means Shield cannot use
the folder. Run `shield doctor`, then fix the folder's ownership or permissions,
or choose another with `shield mcp setup --cache-dir /absolute/path`. See
[compiled policy cache](compiled-cache.md).

## Initialization cannot download the baseline

Initialization with `--baseline` needs the pinned main registry. Check the
reported connection or verification error. Failed acquisition leaves a new
project unenrolled. Retry the requested setup after resolving that cause.
See [first setup](getting-started.md).

## A pack or pack selection is refused as unsupported

Shield reads permission packs in pack format 2. Each pack rule has one
decision, and packs declare `settings`. Shield can't load packs saved by an
older Shield, so pack commands report **The project's packs need re-adding**
and agent requests ask until you re-add them. The message starts with one of
these:

- `unsupported pack format 1`: an installed pack was written for an older
  Shield.
- ``pack selections name a `profile` or `variables` ``: a selection in
  `config.yml` or `config.local.yml` records a profile or uses the older
  `variables` key.
- `unsupported lock format`: Shield's saved review state, or a pending policy
  proposal, records pack profiles.

To recover:

1. Note each installed pack and the values of its `variables`, which you
   supply again as settings.
2. Edit `.shield/config.yml` and `.shield/config.local.yml`: delete the
   `packs` and `disabled` entries, or leave `packs: []`.
3. Re-add each pack with `shield pack add PACK_REFERENCE`, which installs a
   registry release in pack format 2, and confirm the review. Supply the
   values from step 1 when Shield asks for settings, or with `--set`.

A pack whose registry has no release in pack format 2 cannot be installed
until its publisher releases one. Your custom rules need no change. To change
one pack rule's decision, use a
[rule override](local-registry.md#pack-settings-and-rule-overrides).

## Terminal confirmation is unavailable

Run the command yourself in an interactive, cursor-capable terminal. Redirected
input, JSON mode, and intercepted agent tool calls cannot provide CLI operator
confirmation. Enlarge the terminal if a prompt cannot fit.

On a host that supports in-session confirmation, agents can prepare changes
with `policy_propose` and request approval with `policy_apply`. If confirmation
prompts are disabled, enable them for the session, then prepare a fresh change
if it is still needed. If the host cannot present confirmation for a prepared
review, close that attempt. Use `policy_show` to inspect its outcome.

For a host without a supported approval adapter, Shield returns
`operator_review_required` before creating a proposal. Inspection tools remain
available; active policy is unchanged.
See [terminal controls](operator-experience.md#controls-and-output).
