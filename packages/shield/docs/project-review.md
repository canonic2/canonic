# Project policy, approvals and history

Use this guide to manage an initialized project: inspect policy, connect agents,
review changes, and investigate requests. If this is your first setup, follow
[your first project](getting-started.md) first. For the meaning of Allow, Ask,
and Deny, read [policy decisions](policy-decisions.md).

## Choose a task

| You want to… | Start with |
| --- | --- |
| See what is active | `shield status`; use `shield doctor` for a problem. |
| Turn native checks off or on | [Disable or enable Shield](#disable-or-enable-shield) |
| Decide Asks for one conversation | [Session modes](session-modes.md) |
| Connect or repair an agent | [Native hooks and MCP setup](#native-hooks-and-mcp-setup) |
| Add a reusable permission pack | [Find and install a pack](local-registry.md#find-and-install-a-pack) |
| Change one project-specific permission | [Custom rules](#custom-rules-and-proposed-changes) |
| Review a change prepared by an agent | `shield policy review`, or the host's Shield approval prompt. |
| Let location rules include another directory | [Additional access paths](#additional-access-paths) |
| Understand a past request | [Request history](#request-history) |

Inspection commands report state. Commands that change policy show a review
and require confirmation. The examples below run from your project directory;
replace illustrative IDs and paths with values from your own project.

## Inspect your project

Run Shield in a project directory, or add `--project /path/to/acme`. Inspection
finds the nearest enrolled ancestor; a nearer enrollment owns its own boundary.

```sh
shield status
shield doctor
shield policy show --json
shield rule list --json
```

`status` is the everyday overview. Use `doctor` when something looks wrong: it
checks the policy files, registry checkpoints, pack artifacts, the
binary your agents run, and whether Shield can write its project state, and
gives repair commands when needed. JSON output provides full structured
details for scripts and agents.

Hook decisions write the project's state, so a full disk or a read-only
`.shield` folder makes Shield refuse the agent requests it decides. Doctor
writes and removes one small file in that folder to check this. When the write
fails, the summary names the cause, `repair_needed` is `true`, and
`next_action` gives the fix, such as freeing disk space. The `state_storage`
check leads `checks` with the same detail. `repair_route` names the fix too,
unless an agent integration also needs repair, in which case it keeps that
integration route. A write that a sandbox around doctor blocks says nothing
about the hooks, so doctor only notes that it couldn't check. See
[Sandboxed commands](troubleshooting.md#a-sandboxed-command-cannot-inspect-everything).

Status and doctor can inspect a validated historical checkpoint without saving
its conversion. `checkpoint_upgrade_pending: true` reports that the upgrade is
still unsaved. If the review directory is read-only or the disk is full, restore
write access or free space before retrying the operation. Hooks and changes
require the conversion to be saved before proceeding.

Doctor distinguishes agent integration repair (`shield mcp setup`) from
problems in the policy files, which `policy_files.error` names; fix those in
the files. Follow the command for the reported problem.

A pack can require a Shield version through `engines.shield`. When it excludes
the Shield that is running, `policy_files.code` is `engine_mismatch`, and
`pack`, `required` and `running` name the pack, its requirement and the
running version:

```text
pack acme/tools requires Shield >=0.90.0, newer than the running Shield 0.89.1
```

The files are fine; the running Shield is the problem. An MCP server or agent
session started before you upgraded Shield keeps running the old binary, so
restart or reconnect the Shield MCP server (or the agent session) to run the
installed Shield. If the installed Shield is also too old, install a release
that satisfies the requirement. Agent tools and hooks report the same pack,
versions and recovery.

## Disable or enable Shield

```sh
shield disable
shield enable
shield status
```

Each change shows a review and requires confirmation in your terminal. Agents
can request the same change with `disable {}` or `enable {}`;
Shield shows you a confirmation form and changes the setting only if you accept.
JSON mode and redirected input cannot confirm it.

The command writes `enforcement: disabled` or `enabled` to your uncommitted
`.shield/config.local.yml`, so other developers keep their own setting; a value
committed in `config.yml` applies to everyone who has not set their own. See
[settings](policy-files.md#settings). Policy, packs, history, grants and agent
registrations remain in place. `status` and `doctor` report `enforcement` as
`enabled` or `disabled`.

While disabled, native hooks retain protected-file and operator-command guards.
Agents cannot use a disabled checkout to edit runtime state, forge grants or
invoke the operator CLI. Saved protected-file Allow choices remain in force;
other protected accesses are refused. Shell commands are refused when Shield
sees them reach a protected file or run the operator CLI, or when it can't read
their shell dialect. It can't see what a script does or what an unknown Bash
variable expands to, so it doesn't refuse a command for using them. In
PowerShell and cmd, Shield reads only the
[literal calls it supports](claude-project.md#failure-boundary-and-coverage), such
as `node report.mjs`, and refuses other syntax. A Codex command that names its
own shell is refused the same way, enabled or not, because Shield can't read
what that shell loads. Requests can run in a folder outside the project when
`access_paths` approves it, as with enforcement on: shell commands need a
`write` entry, file reads a `read` entry. An approval you confirm while disabled
applies to the next request, and the protections above apply there too. If
Shield can't read the policy files to check the approval, it refuses with
`protection-failure`. Other
requests return no permission decision and follow your agent's own permissions
and sandbox. Project rules and [session modes](session-modes.md) are not
applied, and Shield records no native request history while disabled.
`shield session token create` refuses, so Hub's mode presets refuse too.
Its MCP tools remain available, with human confirmation still required for
administrative changes. Explicit checked runs and SDK consumers continue to
enforce policy.

Hooks inspect submitted requests; they do not isolate same-user processes or
authenticate edits made outside interception. The enable review makes explicit
that enabling applies the policy files as they are, including any edits made
while disabled.

Disabling removes Shield-generated Codex permission rules; enabling restores
them from the policy files. Restart connected agents when the result requests it,
so they refresh cached rules. Native hooks read the setting on their next
invocation; a toggle does not cancel requests already underway. Enabling
requires readable policy files. If restoring permission rules needs repair,
checks are already enabled and the result names `shield mcp setup`.

## Initialize or revisit setup

Run `shield setup` to initialize a project or repair its integrations. It reuses
saved choices and detects a publisher or a native agent for a new project. Use
`--agent` to select explicitly. `shield init --no-setup` initializes policy
without setting up an integration. Add `--dry-run` to see the review without
writing anything, or `--remove` to uninstall agent integrations.
`shield mcp setup` exposes the guided registration and removal options.

New projects start with no packs. Use `shield setup --baseline` to
select the signed Baseline pack. Download or
verification failure leaves a new project unenrolled.

Existing packs, pack settings, rules, and removals are preserved. Use
`shield pack remove baseline` for later removal. See
[terminal controls](operator-experience.md).

## Native hooks and MCP setup

Add the agent you want to use, then restart and trust it:

```sh
shield mcp setup --agent claude
shield mcp setup --agent codex
```

Each command installs hooks and MCP while keeping the other agent registered.
`shield mcp setup` without `--agent` asks which agents to install or repair, or
resumes an interrupted confirmed plan. `shield mcp setup --remove` asks which
agents to remove, or takes `--agent`, and preserves policy, approvals, and
history. Add `--dry-run` to see the review without writing anything. To reconcile
conflicting Shield entries for Claude or Codex, use `shield mcp setup --repair`
with an explicit `--agent` and review the replacement.

The CLI and MCP show the project, scope and material changes in one review.
Accept applies the captured plan after checking that its inputs are still
current. Decline or cancel discards the review. If the host cannot convey the
material effects, Shield returns the command for a fresh operator review. In
the terminal, select **Inspect details** to see the exact captured settings.
That view can show private values.

In explicit access policy, Codex uses its own sandbox and permission flow. A
matching Shield Ask can use Shield's exact approval workflow. In a legacy
project, first Codex setup reviews `allow-asks` and later setup keeps the saved
choice. Status and doctor show the effective legacy default mode. Finish an
interrupted installation with `shield mcp setup`. [Ask handling](policy-decisions.md#what-happens-after-ask) ·
[Integration guide](claude-project.md)

### Agents without hooks

For these agents, setup registers Shield's MCP server in the project settings
and installs no hooks:

| Agent | `--agent` |
| --- | --- |
| Cursor | `cursor` |
| GitHub Copilot in VS Code | `copilot-vscode` |
| Kilo | `kilo` |
| Kiro | `kiro` |
| Kimi | `kimi` |
| Qwen | `qwen` |
| Amp | `amp` |
| Droid | `droid` |
| Augment CLI | `augment-cli` |

```sh
shield mcp setup --agent cursor
```

The agent can read the policy and propose changes for your review. Shield does
not check the agent's own commands, file edits or tool calls, so your policy is
not enforced there. Keep using that agent's own permission settings.

## Protected files

Agent settings in the project, such as `.mcp.json`, `.claude/settings.json`
and `.codex/hooks.json`, are ordinary project files. Agents read and change
them under active rules and `access_paths`, like any other file in an approved
folder. The project folder is approved, and in a Hub project so are its other
checkouts. These files include the hooks that connect agents to Shield, so an
agent allowed to change them can disconnect itself from Shield.

A new project's `config.yml` therefore lists them, Shield's own policy
files and the [tool decisions Hub hands to Shield](mcp-connections.md#apply-hubs-tool-decisions)
in `access_paths.deny_write`: agents can read them but not change them.
Remove an entry to let agents change that file under your other rules. Shield
doesn't add the entries to a project that already has a policy, or put back
ones you removed. To protect such a project's files, or to keep agents from
reading a file, list it yourself
([additional access paths](#additional-access-paths)):

```yaml
access_paths:
  deny_read: [.mcp.json]
  deny_write: [.codex/hooks.json, .claude/settings.json]
```

Policy with `schema_version: 1` has no `deny_write`; there, a Deny rule whose
path filter names the file keeps agents from changing it.

Reads of Shield's own files in the project, including policy, runtime state and
caches, also follow active rules and read exclusions. Shield always blocks these
for agents:

- Direct edits of the policy files in `.shield/`. Agents change policy with
  `policy_propose`, which you confirm. In explicit access policy, project
  policy files follow the same access grants, exclusions and rules as other
  project sources.
- Changes to `.shield/state/`, Shield's review state, compiled caches, the
  `.shield` folder itself and `.shield/.gitignore`.
- Shield operator actions. Help-only requests follow ordinary policy.
- Changes to the agent's own configuration folder, such as the one
  `CLAUDE_CONFIG_DIR` or `CODEX_HOME` names, when it lies outside the approved
  folders. Reads there ask first, because it can hold credentials. Verified
  session-output reads keep their separate scope.

Git merges, rebases, branch switches and other commands that change the working
tree check the same protected files. A change to one of them needs review, and a
session grant does not override that check. Some results can't be known in
advance, such as those of `git pull`, `git rebase -i`, or a tree-moving Git
command chained after a mutating command like `git fetch && git merge --ff-only`.
In explicit access policy your rules decide routine pulls and unchanged tree
moves. In legacy policy they need review, even when a rule allows them, so a
new rule doesn't remove the prompt. To update a branch without it, run
`git fetch` on its own. When it finishes, run `git merge --ff-only` or
`git rebase` as a separate command. Shield can then check the fetched commits,
and this check asks only when they change one of its files.

Shield ignores a `protection` key in `config.yml` or `config.local.yml`.
`status` reports it until you remove it.

### Applying a saved Git patch

With explicit access, run `git apply target/feature.patch` on its own from
the worktree root. Shield asks Git to list the files without applying the
patch. Your rules decide the command when all the targets are ordinary
writable files. Protected paths and your read and write exclusions still
apply. Shield checks the saved patch at request time. Keep it unchanged
until Git finishes.

Save the patch as a regular file in an approved read folder or the agent's
temporary folder. Shield can check one UTF-8 patch up to 4 MiB that edits,
creates or deletes up to 256 text files. Patches on standard input, renames,
binary changes, and commands with path-changing options still need review.
Legacy policy requires review for working-tree patches. Commands such as
`git am` and `git rebase --exec` need review in both.

### Allowing one blocked request

If policy files contain conflict markers or another error, use `status` or
`doctor` to inspect the problem. Supported native requests can still use
`request_approve` and an identical retry. The form explains that policy is
unavailable and warns about any policy replacement. A supported Git
restoration can repair a conflicted file this way; direct policy edits, runtime
state and caches stay protected. Pending and approved native requests remain
usable under their existing expiry and exact-request checks.

If the agent also has no registered Shield approval connection in this
checkout, repair the policy files yourself first, for example by resolving their
Git conflicts in your terminal. Then run `shield mcp setup` and restart the
agent session. Setup also requires valid policy.

You don't need to change policy to let an agent do one blocked thing.
When Shield blocks a change to the agent's own configuration folder, a Git
command that may replace the policy files, a credentials read the agent cannot
ask about, a policy Deny in legacy policy, an Ask in Codex, an Ask Shield
refuses in Claude Code auto mode (see
[`claude_auto_mode_review`](policy-files.md#settings)), or a Codex tool Shield
cannot check, the agent can ask you in the
same conversation. It calls Shield's `request_approve` tool, and your agent
shows Shield's form with the exact action, the folder, why Shield blocked it
and what allowing it can do. If you accept, the agent repeats the identical
request once within five minutes; anything else is still blocked. Approval
creates no standing permission. If you decline, the agent
continues without it.

If `request_approve` returns `not_found`, check which project the refusal
names. If the agent's Shield connection serves another checkout, start the
same agent in the named project and submit the operation there for a fresh
review. Use the new request ID and retry in that session. The terminal
command `shield request approve` cannot approve a native hook request.

Codex can ask to run outside its sandbox after Shield has approved a
command. When both callbacks omit the sandbox option, Shield leaves that
prompt to Codex. Check the options on Shield's form. A command-only approval
doesn't cover `sandbox_permissions: require_escalated`. If Shield blocks
that extra permission, repeating the command-only approval won't help.
Review the command and working folder yourself before deciding whether
to run it in your own terminal.

In [legacy policy](policy-files.md#migrate-a-legacy-project), you can allow a
request that a Deny rule blocked. The form says that accepting overrides a deny
and names the rule. The rule stays in place and denies the next matching
request. In `request_list` and `request_show`, such a request has
`policy.overrides_deny: true`, with the denying rules in `policy.rules`. The value
is `false` when something else blocked the request, such as an Ask or one of
Shield's own checks.

In explicit access policy, a Deny has no one-time approval. Change the rule, or
review a [temporary policy change](session-grants.md) for the conversation.

The full one-time approval form has a 12,000 UTF-8 byte limit. For a patch,
that includes its exact text, affected paths and review details. Shield shares
the limit when the agent connects. If the edit will need approval, split it
into smaller complete patches before submitting. The hook reports the measured
size when a form exceeds the limit. Patches allowed by policy can proceed
without a one-time approval form.

In legacy policy, a Git merge, branch switch or other Git operation that may
replace Shield's policy files also offers this route when Codex cannot ask at
its hook. The form warns that the command may change permissions or turn off
protection. You approve the exact submitted command once, including its options
and working directory. The Git revision and resulting policy edit are outside
that exact command binding.

For conflict resolution, supported `git checkout`, `git restore` and
`git checkout-index` forms can restore explicit files after `--`, including
policy files. For example, `git checkout --ours -- :/.mcp.json :/.shield/shield.lock`
can request review in a known worktree. A known worktree can also be named with
`--git-dir` and `--work-tree` inside the project or one of its Hub checkouts,
as in `git --git-dir=.git --work-tree=. checkout --ours -- :/.shield/shield.lock`
run in the checkout. To unstage an explicit policy path, you
can also use `git restore --staged :/.shield/shield.lock` with the staged flag
as the sole option. Source revisions, ours/theirs and supported index
restoration use the same route. The form names the actual target
worktree and warns about the policy change. Accepting authorizes
one identical retry; changing the target or command needs fresh approval. Broad
selections, unknown options, runtime state, caches and `.shield/.gitignore`
keep their protected boundary. Git refs and file contents are not frozen by approval.

When one task needs several blocked requests, such as deleting the same branch
in two repositories, the agent can ask about up to eight of them in one form,
subject to a 12,000-byte limit for the complete confirmation. It should include
only requests still needed for the task. If a group is too long, Shield approves
nothing and returns `retry_arguments` for a prefix that fits, plus
`remaining_request_ids` to review separately. Each new call still needs your
confirmation. The agent can also ask about just one request, for example
`request_approve({"request_id":"hook-request-acme-1"})`, using an ID from its refusal.
The form starts by saying how many one-time permissions accepting creates and
how many override a deny, change an agent's own configuration folder or may
replace Shield policy,
then shows each request in full. Accepting allows each listed request once; the agent repeats each one
identically within five minutes, in any order. If any request in the group can
no longer be allowed, for example because it expired or your policy changed
while the form was open, nothing is allowed.

Codex shows the form only when its approval policy allows prompts. If the
agent reports that it could not ask you, choose an approval policy that allows
prompts with `/permissions` in the same Codex session; the agent then asks
again.

Writes and removals of runtime state, caches, the `.shield` folder and its
ignore file are never offered, even once, and neither is a request that also
performs those changes. Project reads retain their ordinary permissions.

## Custom rules and proposed changes

Custom rules express project-specific permissions. For a worked example, see
[your first rule](policy-rules.md#your-first-rule).

### Add, edit, or remove a custom rule

```sh
shield rule add
```

Choose the matching form and decision, then review its scope. After confirming,
find the rule's ID with `shield rule list --json`. To edit or remove a rule named
`inspect-status`, use the appropriate command:

```sh
shield rule edit inspect-status
shield rule remove inspect-status
```

The default **Recurring command** form collects the executable, operation words,
reviewed flags and values, operands, and working-directory scope. **Exact command
arguments** binds one argument array to the project root. **Structured rule**
accepts a complete rule in the [rule format](policy-rules.md) for advanced
matching or requirements. **Complete request** can bind normalized input,
vendor fields, cwd, environment, and observed executable for a deliberate exception.

Editing shows the existing rule; empty answers preserve its conditions.
Confirmation writes the validated change to the policy files; cancellation leaves
them unchanged.

### Review an agent's proposal

Agents can propose packs, rules, domain permissions, or folder access. Recurring
command reviews include sample decisions for the triggering invocation, another
valid variant unless the rule allows one fixed command, and a nearby request
that still asks or is denied. Compare the
samples and scope to the operation you want covered. The agent prepares the
change and requests approval in the conversation.
Accept applies it; decline rejects it. Cancellation, disconnection, a host that
gives up on the question, or the end of the agent session closes an unapplied
attempt. The end of a turn leaves it open, so the person can answer in the next
turn. Changes to its base make it stale.
Closed attempts cannot be accepted later.

For a direct operator review of a live change, run:

```sh
shield policy review
```

Choose the live change explicitly. The review shows the change, agent's reason,
originating command, and permission comparison. Tab opens the complete change,
including pack rules. Choose Accept, Reject, or Cancel review; cancellation
withdraws that attempt. There is no oldest-first approval queue.

Agents can also submit a proposal's exact `apply_arguments` to
`policy_apply` for host approval. `policy_show` reads a proposal's outcome.
Deferred work is saved as intent only when you request it, and needs fresh
preparation and approval when resumed.
See [MCP review](project-mcp.md#proposals-and-operator-review).
A proposal builds on the policy files as they are, including your hand edits,
and keeps them when applied.

Changes to the policy files, setup or registry settings can invalidate
a proposal. Ask the agent to prepare a fresh one, even if the policy revision
has not changed. Independently confirmed protected-file settings remain current.
For successive proposals, wait for each result before preparing the next.

### Edit the policy files by hand

The policy files are the policy. An edit to configuration or rules applies to
the next request; inspect `shield rule list --json` for the result, and
`shield status` for an error if the edit made the files invalid. Use
`shield pack add` or `shield pack update` to acquire releases rather than
editing pack artifacts. See [policy files and settings](policy-files.md).

When Shield writes a change, it preserves comments, blank lines, and layout outside changed entries.
Removing a rule or pack also removes its preceding comments. If a change cannot
be made in place, such as reordering rules, Shield rewrites below the opening
comments. The review identifies files that will be rewritten or lose comments.

## Additional access paths

If your agent needs a reference folder outside the project, you can add that
folder to the roots used by location rules. Adding a root does not itself allow
every operation there; the active rules still decide what the agent may do.

Project configuration can bind reusable location rules to additional folders or
existing files:

```yaml
access_paths:
  read: [/path/to/reference]
  write: [/path/to/scratch]
  deny_read: []
```

Add these lists to the `access_paths` mapping in `.shield/config.yml`, or add the
mapping if the file has none. Keep any `deny_write` entries already there, and
the file's `schema_version`, `packs` and `rules`. The next request uses it. An agent can also propose
one additional read or write root at a time with the MCP `access_path_add`
change, which you confirm in the host. These settings are retained when
installing, updating or removing packs and when changing custom rules.

Rules with `{root: read}` use the project, verified Hub worktrees, every
adapter working folder and the declared read and write roots. `{root: write}`
uses the project, verified Hub worktrees, the writable working folders
(temporary folders, scratch and skill libraries) and the declared write roots;
read-only working files such as session output and plugin assets stay out of
it. A `.` entry names the project, which is already included. When no rule
applies, Shield allows an operation whose verified effects all fall in these
roots and leaves the rest to the host's own permissions. Each checkout has its own Shield policy
for sessions launched there. The access mapping accepts at most 64 entries
across its lists. A configured root that does not exist when evaluated contains
nothing, so it leaves the union and the remaining roots still decide. Exclusions
retain missing roots, protecting entries created through a containing root.
An approved file contributes that file alone. A location rule's path filter can
match its filename. An access path that cannot be inspected leaves the location
check unverified.

`deny_read` starts empty, and `deny_write` starts with the
[policy and agent settings files](#protected-files). Edit both in `config.yml`
or `config.local.yml`. Explicit policy accepts project-relative and absolute
exclusions, and `.` for the whole project folder. Legacy policy accepts
project-relative read exclusions. A directory name may end in one `/`. An entry
covers its named path and descendants, including paths that exist only in Git
history. Entries from both files apply. Duplicate paths within a list,
including equivalent spellings with and without the final slash, are invalid.
Traversal components, empty path components elsewhere, NULs, null lists and
unknown fields are also invalid.

The native and bounded SDK read checks enforce exclusions even when a
`read` or `write` root, a command rule or an approval would otherwise allow
the request. Native checks cover modeled file tools, shell reader operands,
input redirections, explicit search inputs, and Git patches, blobs and content
searches. A recursive search that can reach an excluded path is blocked as a
whole. Search filters do not narrow that check. Names-only listings and Git
metadata such as commit subjects, file names, object IDs and author identity
follow ordinary policy. Verbose Git status and patch-producing history
commands can read content.

Use a literal Git pathspec after `--` to scope content output. Shield checks
historical revision paths against the targeted worktree even when a file has
been deleted. An unscoped patch, object read by ID, or pathspec that Shield
cannot resolve is checked against the full potential scope. The fixed shell
and Git models cover submitted operands. They cannot trace arbitrary programs,
Git configuration and attributes, raw object stores, hard-link aliases,
or paths an earlier command changes before execution. Shell and Git decisions
do not bind the host's later filesystem operations.

Write exclusions apply to modeled writes and removals. A dry run is evaluated
for its read and metadata effects. Under explicit policy, a grant can cover
verified effects where no rule applies, and the host handles other unmatched
permissions. Native policy checks also accept an existing working directory inside an
additional read or write root. The session's owning project and policy stay the
same; a read grant does not authorize writes, and explicit cwd restrictions
still apply. Unapproved, missing and file-only roots cannot supply an external
working directory. Protected Shield/operator configuration remains guarded.

## Action approvals

Use this workflow only for stored requests from the restricted SDK text-read
integration or bounded native runner. To handle an ordinary Claude or Codex
permission prompt, use the host's approval flow. To change future permissions,
review a policy change instead. See
[approval scopes](policy-decisions.md#approving-a-request-versus-changing-policy).

```sh
shield request list
shield request show REQUEST
shield request approve REQUEST
shield request deny REQUEST
```

These commands cover restricted text-read and checked native requests together.
Approval confirms one stored Ask request for an exact retry, with a five-minute
grant. Request resources, origin, project and active policy must still match.
`shield request approve` cannot override a policy Deny. For a request that an
agent's hook blocked, the agent can ask you in its own session: see
[allowing one blocked request](#allowing-one-blocked-request), which also says
when that can override a Deny.
`shield request deny` cancels a pending request or revokes an
unused grant. A consumed grant cannot authorize another execution.

Read, checked-run and native-hook terminal outcomes remain available for up to ten minutes
within a separate bounded receipt store. Repeating the original decision returns
the closed outcome without issuing permission. All-terminal groups can reconcile
without another form; approve only the live IDs when a group mixes live and closed
requests. Older or evicted IDs report unavailable.
For native hooks, reporting a consumed outcome leaves its separate one-use
follow-up callback available for the original 60-second window. Reporting never
renews that window or authorizes another execution. Unreadable optional outcome
metadata stays preserved locally and unavailable; it does not prevent valid policy
or live grants from loading.

Fresh approval requires a controlling terminal or the registered host's Shield
confirmation form. Redirected stdin, JSON flags and intercepted tool input do not
supply operator confirmation.

## Request history

List requests, then copy an entry ID into `shield history show ENTRY`:

```sh
shield history list
shield history list --denied
shield history list --approved --agent claude
shield history list --denied --session-id SESSION_ID
shield history list --decision ask
shield history show ENTRY
```

`--session-id` selects one agent conversation by the session ID its host
reported, such as the ID in a Shield hook message. `--decision` selects what the
policy decided, `allow`, `ask` or `deny`, whatever happened afterwards. Use
`--decision ask` to find every request that asked, including those nobody
approved and those the agent had to rewrite. Filters combine: an entry must
match all of them.

Agents use the `history_list` and `history_show` MCP tools. `history_list`
accepts the same filters, with `session_id` for one conversation, and returns
compact rows: entry ID, time, agent, session, a bounded command, decision,
disposition and code, approval state, outcome status and the deciding rule.
`command_truncated` marks a shortened command. Each row's `details` names the
`history_show` call that returns the full evaluation, request and
observations. Their optional
`project` argument can name the absolute root of an already enrolled worktree
inside this connection's project, for example:

```json
{"project":"/srv/acme/.gate/worktrees/feature","agent":"codex","denied":true}
```

This selects history for that read only. Results identify the selected project,
and `details` and observation-page routes retain it. Repeat the same project and filters for
cursor continuation. The connection retains its policy and approval target.
For a target outside the connection's project, connect Shield in that target
project instead; the selector does not widen the connection's filesystem scope.
A `project_not_found` error names a selected folder that doesn't exist. Check
where the worktree is, then retry with its current path.

If history is still busy after a short wait, the command or tool call fails and
can be retried. The saved entries are unaffected.

When Shield knows that history is incomplete, the list adds an
`integrity_warning`:

| `reason` | What it means |
| --- | --- |
| `records_not_saved` | Some records could not be saved. The list still shows the others. `status` and `doctor` report this warning too |
| `interrupted_write` | The last write did not finish, so its record is missing |
| `unreadable_history` | The saved history is damaged, so the list shows no entries |

`affected` gives the interval, where `null` or `unknown` means that Shield can't
tell. `affected.from` is when the first failure happened. While history is
incomplete, a period without entries doesn't prove that nothing was asked.

Entries combine request decisions, operator decisions, and reported completion.
The denied filter includes requests that Shield blocked during handoff, even
when the policy evaluation allowed the request. When history is available,
`shield history show` displays the saved refusal code and explanation.
The MCP tools return the explanation in the entry's `refusal` field.
An identical native retry covered by a one-time approval is shown as approved
and allowed, with its original policy evaluation and the approval IDs retained.
Approval alone leaves execution unobserved. Older records without an explicit
approval-to-retry link remain separate.
Policy changes are recorded by the policy files themselves; use your version
control to see how they changed. `shield policy show` lists recent proposal
outcomes.

Configuration changes are not request entries. Shell entries show the submitted
source: the list shows its first line, and `show` prints the full command and
deciding rule. File entries show the action and path, such as
`write /srv/acme/app.js`.

A decision alone does not establish execution. Completion without a reported
exit code stays without one; a blocked command is shown as not run. Rewrite
refusals appear as `ask → blocked (rewrite required)`, with the explanation
and suggested form in the detail view.

### Recording and retention

Initialization retains up to 5,000 requests. The history action in
`shield policy review` changes the limit to 1–10,000, disables recording, or clears
optional history. Clearing starts a new generation; increasing retention cannot
restore deleted records. Policy and authorization records are separate, so
clearing history neither removes active policy nor restores consumed grants.

In an agent session, `history_configure` offers the same controls through a human
form. If the optional history lock's permissions have drifted, confirming a
control restores private permissions on the existing owned lock before applying
it. Declining changes neither permissions nor settings. Shield waits for a live
history writer and refuses linked, foreign or replaced lock files; it never
deletes a lock to force a control through. Changing retention still requires
valid journal content. Use the confirmed clear control to reset corrupt optional
history while preserving policy and grants.

History uses checksummed segments of at most 1 MiB, capped at 64 MiB per current
generation. Recovery files, retention rewrites, and readers holding old files
can use more storage. Segments reach stable storage on creation and when full;
a crash can lose buffered records from the current segment. Observations can
be visible before their receipt is recorded.

On rotation, segments containing only requests beyond retention are removed.
At the storage cap, the oldest segments are removed even if their requests
are within retention. The list then reports `evicted_history` and may contain
fewer entries than the configured limit.

### Completion links and missing data

Completions link only to a retained allowed request or Claude Ask handed to
host approval with matching operation, agent, session, tool-call ID, surface,
and cwd. Without a Shield reference, the complete host identity and operation
must identify exactly one request. Missing identity or reused IDs leave the
completion unlinked; matching command text alone is insufficient.

Linking completion to Ask preserves that decision and its prompt disposition.
It reports host execution, not individual operator approval. Shell exit status
stays `unknown` without structured exit evidence.

Displayed entries are limited to 8 KiB; `truncated` and `missing` identify omitted
details. Identical deliveries appear once. Changed content under one delivery
ID is marked `delivery_conflict`; torn writes are preserved as degraded history.
`status` reports unavailable optional history separately. Expired and terminal
authorization request state is reclaimed independently.
