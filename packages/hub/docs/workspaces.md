# Coding workspaces

A Hub workspace keeps a coding task with its checkout, agents, executions
and persistent data. Create a [managed worktree](checkouts.md) when you
want Hub to prepare the checkout, or [attach a directory](#attach-a-directory)
you already have. Launch agents and application services separately when
you need them.

- [Create your first workspace](getting-started.md) and verify its saved goal.
- [See where you are](#see-where-you-are) or [inspect a workspace](#inspect-a-workspace).
- [Resume after an interruption](#after-a-crash-or-interruption) or
  [choose what to keep when you finish](#choose-what-to-keep).

The first create or attach also registers the project's root folder as `main`,
so `hub -- codex` works there immediately. An existing root registration keeps
its name and identity. If you attach the root itself, your chosen name is used
for that one workspace. The root stays borrowed: Hub can retire its registration
but cannot delete its checkout or branches.

You can run `hub workspace create feature --from HEAD` in a Git repository
without a Hub file. `hub setup` registers the current folder when connecting
agents. Existing projects without a root workspace get one on their next create
or attach. If `main` is already used for another checkout, explicitly register
the root under a free name first:

```sh
hub workspace attach source .
```

Removing the root registration is an explicit opt-out. Later create/attach calls
respect it, even after its history is cleared. Attach the root again to restore it.

A failed or interrupted creation can retain the root registration; its result
reports that root's ID separately. If root preparation itself fails,
`root_registration` identifies its workspace, operation and generation, with the
underlying cause. Inspect the named operation and `hub workspace show -w main` (or the
root's chosen name) to see what stopped it.

Workspace names accept 1–255 characters without control characters. Creation uses the
name as its default branch and folder suffix, subject to Git and filesystem name
rules. Long generated sibling folder names receive a stable shortened suffix.
Request IDs are generated automatically; supply one only to retry a specific
request. Repeating the same ready Hub creation returns the registered workspace.

## Create from a branch, pull request or task

Run these from the project that owns the work:

```sh
hub workspace create https://github.com/acme/app/pull/66
hub workspace create origin/issue-390-blank-first-screenshot
hub workspace create https://github.com/acme/app/issues/407
hub workspace create 'acme/app#407'
hub workspace create https://trello.com/c/Acme123/877-fix-toolbar
```

A local branch uses its existing tip. A remote branch is fetched and uses the
branch name without the remote prefix. Hub reuses a matching local branch, or
creates it when absent and makes it track the remote branch. A PR from the same
repository also tracks its branch while that branch is at the PR's head commit.
A local branch that differs from the selected remote
tip requires reconciliation first. Git's protection against checking out a branch
in two worktrees still applies. Workspace names keep the branch's case and
punctuation, replacing slashes with hyphens to make a single folder component.

In an ordinary Git checkout, a local branch named `feature` blocks
`feature/login`, and a local `feature/login` blocks `feature`. Hub names the
conflicting branch before fetching the base. Choose a different branch name,
such as `features/login`. Hub leaves the existing branch in place.

GitHub references need an authenticated `gh` command and exactly one project
remote matching that repository. A PR uses its head branch and commit, including
a fork PR's head acquired through the target repository's pull ref. Fork PRs
use `pr-NUMBER-HEAD` locally to avoid collisions with branches such as `main`.
Shorthand references pointing to PRs select their heads too. Issue URLs
and `owner/repo#number` use `issue-NUMBER-TITLE` for the workspace and new branch.
The title becomes the task goal and the canonical URL becomes its description.
Trello's full card URL uses `trello-NUMBER-CARDID-TITLE`; Hub reads the name
from the URL without contacting Trello. Title slugs are limited to 100 characters.

Explicit branch and revision options retain their selection semantics. With
an ordinary workspace name, those options bypass branch detection. With a task
URL, Hub still resolves the name and context; explicit options select the branch
and base. Explicit goals and descriptions take precedence over task metadata;
the description also retains the original selector on a final `Source:` line.
Repeating an accepted request ID uses its recorded selection before lookup,
even if creation has since made the branch or the remote is unavailable.
Use `--no-fetch` to use cached Git objects; GitHub metadata still needs access.
If a connection drops while reading a Git remote, Hub retries the interrupted
command once within its original deadline. A refused connection, a certificate
problem or an HTTP error stops the command. Check the remote and your access
with Git directly if you need its full diagnostic.
Malformed references, failed lookups and ambiguous project matches stop creation.
References do not open an interactive terminal automatically: add `--shell` or
`-- COMMAND` to enter the created checkout.

After you approve [project setup](agent-configuration.md), Hub publishes the
same agent configuration into each Git or Gate checkout it creates. When the
installed Hub adds its built-in native trace callbacks, new checkouts receive
them automatically when the project's approved Hub registration is unchanged.
This does not approve definition-supplied hooks or a different Hub connection.
If the checkout requires a different connection, hook, tool permission or other native
setting, Hub tries to publish the reviewed Hub and Shield integrations
separately and reports what remains to review. Agents can start while setup
is pending. `hub workspace show --json`
and `workspace_show` report the checkout's current setup under `agent_setup`.
After setup publishes the checkout's selected agent configuration, show reports
`configured`. Creation, workspace lists and operation results retain the
original status, setup actions and withholding reason, when recorded. The
`status` is one of:

| `status` | Meaning | What to do |
| --- | --- | --- |
| `configured` | The checkout's selected agent configuration is published | Nothing |
| `configuration_invalid` | An agent configuration source in the project or checkout failed validation | Fix the source named in `reason.message` in `next_action.project`, then run `next_action.then`. For a project-side error, `next_action.checkout_setup` finishes setting up the existing checkout |
| `project_review_required` | The project's setup hasn't approved configuration for new workspaces, the configuration changed since that review, or the project paused an approved tool grant | Run `project_review` (setup at the project root) so later workspaces are set up when created, then `next_action` for this one |
| `checkout_review_required` | The checkout's configuration differs from what the project approved, the checkout has its own setup choices, or publishing would change native agent files Hub doesn't own. Native files that already hold exactly the approved values, such as tracked ones, don't need review | Run `next_action` (setup in the checkout); `hub setup --dry-run` there shows what setup would do |
| `publication_failed` | Setting up the checkout failed or Hub could not verify its publication | Run `next_action` to inspect and finish it |

`configured` describes the checkout's publication. At launch, Hub checks
which connections still have project approval for that session.
To clear a recorded review, show verifies publication against the checkout's
discoverable configuration. A scoped setup that leaves entries to publish can
leave the review, action and reason visible. So can a source selected only with
`--agent-config`.

When show reports the recorded decision to withhold publication,
`agent_setup.reason` says why, and `hub workspace show` prints it on a `Why:`
line. Once show verifies full publication, it clears the review, setup actions
and reason from the current result. The creation record keeps the original
reason. `reason.kind` is one of:

| `kind` | Meaning |
| --- | --- |
| `invalid_source` | Setup rejected a source in `scope` (`project` or `checkout`). `code` and `message` match `setup_preview`. When the diagnostic identifies a file or directory, `path` is relative to the affected root |
| `project_not_approved` | The project root has no setup, or its setup hasn't approved new workspaces |
| `project_changed` | The project's setup changed, or had unfinished publication, while the checkout was set up |
| `grant_paused` | The project paused an approved tool grant |
| `entry_differs` | An entry differs from the one the project approved. `integration`, `agents` and `path` (relative to the checkout) name it; for a tool permission, `tool`, `approved_mode` and `proposed_mode` (`ask`, `allow` or `deny`) name the tool and both decisions. `tool` is the Codex tool name, or the Claude Code permission rule such as `mcp__acme__echo`; it is left out for a name with characters other than letters, digits, `_`, `-` and `.`. A mode is left out when that side has no such entry, or when Codex hides the tool through an `enabled_tools` list |
| `agents_differ` | The checkout selects other agents (`proposed`) than the project approved (`approved`) |
| `replaces_file` | Publishing would replace an existing value in the native file at `path` |
| `checkout_choices` | The checkout has its own setup choices, and publishing would change them |
| `ownership_conflict` | Publishing would change native entries Hub doesn't own |
| `owned_hooks_removed` | Hooks Hub published in the checkout were removed |
| `unreconciled_hooks` | `count` native hook entries need reconciling |
| `capability_unavailable` | An agent can't express the checkout's configuration |
| `selection_empty` | The checkout's setup selects nothing to publish |
| `not_project_root` | The checkout isn't a folder Hub configures |
| `configuration_differs` | The checkout's configuration differs from what the project approved |

`reason.message` is the same explanation as one line. After fixing an invalid
source at the project root and running setup there, apply any corrected private
agent sources in the existing checkout, then run `hub setup` there. A reason names source paths,
integrations, agents, tools, approval modes or checkout-relative native paths.
It never includes connection addresses, headers, credentials or file contents.
For example, a project that asks before `describe_table` and a checkout whose
definition allows it report:

```json
{"status": "checkout_review_required",
 "reason": {"kind": "entry_differs", "integration": "acme-db",
            "agents": ["codex"], "path": ".codex/config.toml",
            "tool": "describe_table", "approved_mode": "ask",
            "proposed_mode": "allow", "message": "..."}}
```

Workspaces created by Hub builds before reasons were recorded have no saved
reason.

The approval covers the project's configuration as you reviewed it. Republishing
the same configuration at the project root, for example after turning a server
off and on again, keeps it. While a connection, hook, tool permission or the
agent selection differs from what you approved, new workspaces need the
project-root review again.
Projects without agent configuration report no `agent_setup`.

A new Git or Gate checkout is set up before it is ready, in this order: Hub
publishes the approved agent configuration, Hub runs
[Shield's setup](agent-configuration.md#shield-setup) when the checkout uses
Shield, and then the [`after_checkout` hooks](hooks.md) run. In a project set up
with Hub and Shield, the first Claude Code session can use auto mode as soon
as the hooks and policy are ready. Codex gets the command rules the main
checkout already publishes. If the workspace needs others, `shield` lists
that under `advisories`. A Shield refusal
doesn't stop creation. Creation, `hub operation show` for a creation you didn't
wait for, and `hub workspace show` report `shield` beside `agent_setup`, with
the same statuses as `hub setup` except `review_required`: Shield's status
doesn't show setup changes waiting for review, so run `hub setup` in the
checkout to see those. The readiness summary names Shield's next command.
Hub asks Shield for this each time, so it shows `configured` once you
finish `next_action`. The action follows Shield's reported repair, such as pack
restoration or hook reconciliation; missing status evidence points to Shield
doctor instead of repeating an already completed setup. If this checkout
requires Shield, new Claude launches wait for verified enforcement. Shield reports its
own readiness even when Hub still has integrations to review.

Hub registers existing Git checkouts or non-Git directories and retains private
workspace data across CLI exit and manager restart. Attachment runs no checkout
hooks and copies no files from the project. In a Git worktree of a project that
uses Shield, it also [sets up Shield](#shield-in-an-attached-worktree).
[Managed Git worktrees](checkouts.md)
use the same manager and operation contracts. [Process services](processes.md)
adds explicit startup, stop and logs on macOS.

## Projects and their state

Hub keeps a project's workspaces with the project, the way Git keeps a
repository's history in `.git`. The project is the folder holding `hub.yml` or
`.hub/`, and its state lives in `.hub/local/state/`. `.hub/local/` is private to
you and holds a `.gitignore` of `*`, so nothing in it is committed.

Run `hub` anywhere inside the project or one of its workspace checkouts. Hub
walks up from the current directory, stopping below your home directory, and
uses the first folder that has a workspace link, `hub.yml` or `.hub/`. Each
workspace checkout outside the project folder, and each one in `.gate/worktrees`,
holds a link, `.hub/local/workspace.json`, naming its project, so running
`hub status` inside it reaches the same project. Outside every project, commands
refuse with `project_required`; run `hub init` in the project, or name it with
`--project PATH`. `--project` starts the same walk from `PATH`, so it can name the
project folder, a linked checkout or a folder inside either. `hub setup`,
`hub init`, `workspace create` and `workspace attach` can turn a folder into a
project, so for them `PATH` is the project folder itself, or a linked checkout.
`hub config`, `hub lint`, `hub doctor` and `hub mcp catalog` read configuration
and agent files from `PATH` itself, so give them the folder that holds the files.

Each project is independent: its own workspaces, limits and on-demand manager.
Two clones of one repository are two projects. Hub creates project state with
the first command that writes it, such as `workspace create` or `workspace attach`;
inspection creates none. In a project with no workspaces yet, `process run` and
`process exec` refuse with `workspace_not_found` and name both commands;
`process exec --all-workspaces` reports an empty selection.

You can inspect a workspace while another call in the same Hub MCP connection
prepares it. Inspection reports the live preparation state and does not wait for
or end the creating call's lifecycle. Each call settles only its own work.

## Attach a directory

```sh
hub --project /path/to/acme workspace attach feature /path/to/acme-feature
hub workspace list
hub workspace show -w feature
```

`--project` selects the source project; the attached path can be that same directory
or another existing directory. Attaching another directory writes its workspace
link in its `.hub/local/`; removing the workspace deletes that link again. A
directory linked to another project is refused. Symlink aliases resolve to the
same directory. Project and workspace IDs are opaque. Names are unique within a
project. Each directory binds to at most one workspace. Hub finds a workspace
directory at the path it recorded; if the directory is no longer there, Hub
reports it as missing until you move it back or attach it again
([moving and copying projects](#moved-and-copied-projects)).

### Shield in an attached worktree

On macOS and Linux, when you attach a Git worktree of a project that uses Shield,
Hub sets up Shield there, so agents can start in it as in a workspace Hub created:

```sh
git worktree add -b feature ../acme-feature
hub workspace attach feature ../acme-feature
```

Hub adds the Shield integration you approved for new workspaces with `hub setup`
at the project root, then runs [Shield's setup](agent-configuration.md#shield-setup)
in the worktree. It adds none of the project's other integrations; run `hub setup`
in the worktree for those.

Hub skips this setup when the worktree has a Hub setup of its own, or when adding
the integration would change an existing agent file. Shield leaves changes that
need your review to you. The worktree is attached in every case. If Shield isn't
working there yet, the result names the command to run next.

Other folders you attach get no setup: plain folders, worktrees of another
repository, and Gate worktrees attached without `--provider gate`. Attaching a
moved worktree again only updates its saved path. Removing the workspace leaves
the Shield files in the worktree.

### Follow a moved directory

If you move an attached directory, for example with `git worktree move`, attach
it again under the same name:

```sh
hub --project /path/to/acme workspace attach feature /path/to/acme/worktrees/feature
```

Hub updates the saved path and keeps the workspace's ID, task and data. Stop the
workspace's running work first. Another name is refused with `checkout_moved`,
which names the workspace the directory belongs to. The saved path of a checkout
that Hub created can't change: move it back to where it was.

Workspaces have an address, `project#name`, where the project is the source
folder's name; commands accept it, a name or an ID, and print it in results.
In a terminal the output is text with color (`NO_COLOR` turns color off and uses ASCII symbols);
piped output is the same text without color.

Attachment waits for its operation; Ctrl+C stops waiting, not the operation.
`--no-wait` returns after durable acceptance, and `--json` waits at most five
seconds before returning the handle. Disconnecting a CLI does not cancel accepted
work. Use `--json` for a version 2 envelope. Workspace failures exit 1, argument
errors exit 2 and cancelling at a confirmation prompt exits 130. Text output also exits 1 when the operation it reports ended failed
or with [blocked cleanup](#blocked-cleanup); with `--json` such a result exits 0
with `"ok": true` unless it is a stop whose cleanup is blocked or a selected
cleanup that ended partial, cancelled, failed or blocked, or could not delete
its history, so read the phase.
Administrative success can return pending work: inspect
the operation phase (`accepted`, `effect_pending`, `succeeded`, `cancelled`,
`failed` or `recovery_required`). The workspace's application `generation_id` is null; its
operation generation identifies registration work. Started workspaces additionally
expose their current application `generation_id` and redacted runtime receipts.

While waiting, Hub polls saved operation progress without running repository
checks. Explicit `workspace show` and `operation show` inspection also observe
repository state. If a reply times out, Hub reports `manager_timeout`; accepted work keeps
running. A failed progress reply includes its operation ID and the
`hub operation show ID` command to inspect before retrying creation.

## See where you are

`hub status` describes the project and your place in it:

```sh
hub status
hub --json status
```

It reports:

- the project, its root and how Hub found it (`selected_by`: the current
  directory, a workspace link or `--project`);
- the project manager: `running` or `absent`;
- where this process runs (`caller`): the current directory, the workspaces
  whose checkout contains it, and the executions hosting this process, with
  hosting evidence `verified` when native process births and ancestry match
  Hub's ownership records, `hinted` when only inherited Hub identity variables
  are available, or `unknown`;
- the workspace containing the current directory, otherwise the one hosting
  this process, with its task summary (goal, step progress and the
  latest notes), its processes and the agents working in it. `selected_by`
  says which of the two selected it. Outside every workspace, `workspace` is
  `null` and Hub picks none;
- the [agent configuration](agent-configuration.md#inspect-and-recover) state:
  an unfinished `hub setup` publication and the agents setup skipped, with a
  `!` line when a publication is unfinished.

Changing directories does not change hosting ownership. `status` reads saved
state and native identity only: it runs no Git, starts no manager or
application and creates no project state, and it inspects only the discovered
project. Nested foreground executions retain their verified enclosing execution
identities. Unknown evidence is not a guarantee that a stop will preserve the
caller. Use [`hub workspace show`](#inspect-a-workspace) for fresh checkout
observations of one workspace and `hub doctor` for tool checks.

## Retry and cancel

```sh
hub --project /path/to/acme workspace attach feature /path/to/acme-feature \
  --request-id 00000000000000000000000000000001 --no-wait
hub operation show 00000000000000000000000000000001
hub operation cancel OPERATION_ID --generation GENERATION_ID
```

Copy operation/generation IDs from the returned handle. Request IDs are 32
lowercase hexadecimal digits, generated with 128 bits of system randomness when
omitted. Reusing an ID with different arguments refuses. Repeated attachment of
the same project/name/directory returns the existing operation; new request IDs
remain durable lookup aliases.

Cancellation stops registration before storage creation when observed early.
Already-created storage is retained with its receipt. Completed operations are
unchanged; stale generations refuse. Poll the operation for the final outcome.

Work interrupted by a crash or a killed command needs no retry; Hub finishes or
settles it on its own (see [After a crash or interruption](#after-a-crash-or-interruption)).

When a managed checkout's creation is blocked, for example because its starting
revision no longer exists, [`workspace prepare`](checkouts.md#continue-a-blocked-creation)
retries it without recreating the workspace or its task:

```sh
hub workspace prepare -w 'acme#feature'
```

Hub retries the current attempt's recorded revision. If a choice is needed,
use `--from REV` for ordinary Git or `--repo-from REPOSITORY=REVISION` for Gate.
Status shows `retry_command` when the recorded selection can be retried.
A failed creation's output points to
`hub workspace show -w WORKSPACE` or that command. Each attempt retains its own operation, generation, selection
and outcome; earlier attempts remain inspectable.

## Inspect a workspace

```sh
hub workspace show                 # the workspace containing the current directory
hub workspace show -w acme#feature
```

`workspace show` reports one workspace: its checkout and provider, operations,
executions and their owners, cleanup blockers, the agents working in it and the
task summary. It reports checkout/data observations separately from recorded
state. Terminal lists show `PROGRESS` and `RUNTIME` separately;
`workspace show` labels its runtime state separately from `work`. Progress counts done leaf
steps against all leaf steps; a task without steps shows `no steps`. Unavailable work
metadata shows `unknown`. See [task progress](task.md#progress). JSON retains
`state` for runtime/lifecycle state and `work` for step progress, pending checks
and notes. A `stopped` runtime means no active Hub runtime; it does not mean
completed or abandoned work, and a task without steps does not establish whether
the work is finished.
An unreceipted Git checkout still preparing reports `unreceipted`.
Saved failures remain available in offline `workspace show`, list and operation
results, where checkout and data observations remain `unobserved`.
Missing or replaced paths are reported in those observations. `workspace list`
and `workspace show` do not modify the journal or run project commands.
With `--json` or over MCP, `workspace list` returns compact workspace summaries
by default (identity, checkout path, branch, creation time, runtime state, task
summary and preparation outcome); pass `--details` (`details: true` over MCP)
for full records, or use `workspace show` for one workspace. Use `--branch`
(`branch` over MCP) to filter workspaces checked out on a named branch.

`workspace show`, `workspace remove`, `workspace prepare`, `workspace data-reset`
and the `hub process` commands (`run`, `exec`, `shell`, `stop`, `logs` and `url`)
select a workspace with `-w`/`--workspace`. Each accepts an omitted workspace
when the current directory is inside a registered checkout. A checkout
nested inside another registered checkout, such as a workspace under
`.gate/worktrees`, wins over the enclosing one. Outside every checkout, or inside
two equally deep ones, they refuse with `workspace_selection`.
A retained managed checkout of a removed nested workspace reports
`workspace_removed` instead of selecting the project root. Removing a borrowed
attachment releases its directory to the enclosing workspace. If a name isn't
accepted, see [when a name doesn't select a workspace](#when-a-name-doesnt-select-a-workspace).

`workspace show` also lists active command, exec and shell commands and, for a
running generation, `configuration_changed`: whether the checkout's project
configuration now differs from the one that generation started with, parsed
statically.

```sh
hub workspace show -w feature
hub doctor
```

Use `hub workspace show -w WORKSPACE` to inspect current checkout health. `doctor`
reports the discovered project and its state, native runtime support, listener
inspection, the manager and gateway, installed Git, the project configuration
(`configuration` with `--json`, the `hub.yml` line in human output) and
`agent_hosts`, the human `agents` line: each known coding agent with
`detected: true` or `false`, found on `PATH` without running it. In JSON,
`cli_status` distinguishes `detected`, `missing`, `not_executable` (including
a directory or broken link), `unverified` (metadata unavailable) and
`no_command` (no unambiguous CLI name). This check reveals no agent
executable paths and makes no claim about versions or sign-in. For Compose
contexts the project configuration selects, it checks the Docker endpoint, Compose version and Linux containers with
the startup time limits. Doctor never starts a manager, runs project commands or
installs anything.

Doctor shows the running manager's build and protocol. When the manager predates
the installed Hub, let its active work finish or use the `hub manager drain`
command in the report, then retry the run. Draining stops the manager's owned
executions and closes admission to new work.

Doctor also reports processes still running for a workspace whose checkout
folder is missing or that was removed, such as a `hub shell` left open after
its checkout was deleted. Each `leftover` line names the workspace and
generation, then each process with its PID, program and terminal, and how to
end it. Once those processes exit, the next Hub command that changes something
settles the generation; there is nothing else to run:

```text
  leftover acme#feature (checkout missing) generation g1 still runs
    pid 4321 zsh on ttys004
    pid 4330 claude on ttys004 (child of pid 4321)
  next     End these processes: exit zsh on ttys004 or run kill -HUP 4321
  then     the next hub command settles the generation
```

With `--json`, each `leftover_processes` entry carries the same advice as
`next_action`.

### When a name doesn't select a workspace

A command that can't match your `-w` value to one workspace changes nothing and
says why:

```text
$ hub workspace show -w feature
hub: "feature" names removed workspace 7c1e5a90d2b84f36a1c0e9d85b72f643
-> the workspace is removed; hub workspace list --removed shows what it kept
  workspace_removed
```

The last line is the error code. Use it to choose what to do next:

| Code | What it means | What to do |
| --- | --- | --- |
| `workspace_not_found` | No workspace in this project has that ID, name or address. A workspace removed without `--keep record` also ends up here, because Hub forgets it. | Run `hub workspace list` and check the name. If the workspace belongs to another project, add `--project PATH`. |
| `workspace_removed` | Only a removed workspace matches. | Pass the ID from the message to `hub workspace show -w ID` to read its record, or to `hub workspace remove -w ID` to delete what it kept. To work on it again, create a new workspace. |
| `workspace_selection` | Several workspaces match. The message gives each ID and whether it is `registered` or `removed`. | Pass the ID of the one you want. |

When a current workspace reuses a removed one's name, the name selects the
current workspace. Use the removed one's ID to reach its record.

With `--json`, `error.context.matches` lists up to eight matching workspaces,
each with its `workspace_id`, `address` and `state`.

## After a crash or interruption

You do not need to do anything after a manager crash, a killed `hub` command or
MCP server, a closed terminal or a host restart. Hub keeps a journal of what it
started and what you confirmed, and settles whatever a lost owner left unfinished
the next time an owner starts: the manager, which Hub starts on demand, or, when
no manager runs, the command that changes the project. That owner:

- stops the lost owner's processes that are still running (hangup or TERM,
  then KILL for the processes Hub started), and verifies they are gone;
- releases their port leases and browser routes, and removes the Compose
  objects its receipts name;
- preserves previously recorded failures and ends interrupted executions
  without a saved failure as `cancelled` with reason `interrupted`;
- resumes interrupted checkout preparation, and finishes confirmed removals, data
  resets and copied checkout paths from their saved inventory, deleting only
  what you confirmed;
- resumes an accepted [closure](#close-a-workspace-from-inside-it).

Hub never relaunches your services or commands, reruns setup, or takes over an
earlier generation. Start what you need again with `hub process run`,
`hub process exec` or `hub shell`.

A command that opens its own owner waits up to 20 seconds for this before doing
its own work. A starting manager waits up to 3 seconds, then continues in the
background. Run and stop requests can trigger another pass. Inspection reads
the available state. A confirmed `process forget` claims cleanup for its
reviewed execution.

### Stopping and pending records

Until an owner settles them, inspection shows unfinished records as they are:

- Without a running manager, inspection reads saved receipts and can observe
  recorded native processes. An uncleaned Compose receipt keeps the generation
  unsettled until an owner verifies cleanup on the recorded engine. An unfinished
  operation keeps its saved phase and can show `reconciliation: "pending"`.
- With a running manager, a lost owner's generations and executions show
  `stopping` while the manager settles them.

Pending records settle automatically when Hub can verify cleanup. A blocker
may need action before a retry can settle it.

### Blocked cleanup

Hub deletes and releases only what it can verify. When it cannot verify that
something is gone, it keeps the record, with its receipts, port leases and
dependency holds, instead of guessing. Typical causes:

- a process that does not exit, or whose identity cannot be read;
- a process that left its process group and is still running;
- storage or receipts that were replaced by other files;
- a port lease marker that belongs to another owner;
- the recorded Docker engine is unreachable;
- containers in the Compose project that Hub did not create.

Live generation inspection can show `recovery_required`, and a run that needs
the generation can refuse with that code. Other workspaces and unrelated work
stay usable. Use the blocking operation ID to inspect the last cleanup error
and its next action. Follow the action, then let the manager retry or issue a
run or stop request to trigger a pass. See [cleanup diagnostics](processes.md#when-cleanup-is-blocked).

## Remove workspaces and reset data

`hub workspace remove` is the one command that deletes a workspace and what Hub
owns for it. Use it for every Hub workspace, including a checkout under
`.gate/worktrees/` or any folder holding `.hub/local/workspace.json`; deleting that
folder with Gate, Git or the file manager leaves Hub's record, branches and data
behind.

### Remove a workspace

Run the command from the project directory when you’re finished with the
workspace. For a read-only assessment of the default removal, start with
[`--dry-run`](#assess-before-removing).

```sh
hub workspace remove -w 'acme#feature'
```

To remove several workspaces, pass their names together.

```sh
hub workspace remove feature fix tests
```

Hub checks them in parallel. The prompt lists the workspaces it can remove
and explains each one it will skip, including a missing name, a checkout
with uncommitted changes or a busy worktree. Choose **Delete** to remove
only the listed candidates. If none can be removed, there is no prompt.
Hub reports each result in the order you supplied and exits with status 1
if any workspace failed. Resolve those blockers and retry just those names.

With `--json`, a mixed review lists the candidates under `workspaces` and
the failures under `skipped`. Repeat the same selection with `--confirm DIGEST`.
If the set of candidates or their inventories changed, review again.

In a terminal, Hub shows one short review of what it will delete, keep and stop.
Choose **Delete** to confirm. **Cancel** is selected first. By default it deletes:

| Resource | Deleted when |
| --- | --- |
| Managed checkout folder | Hub can verify ownership and the checkout has no worktree lock, tracked edits, or untracked files outside Git's ignore rules. Ignored files such as a workspace `.env` and the [files agents handed over](agents.md#keep-files-an-agent-hands-over) are deleted along with the folder. |
| Branches the workspace created | The source HEAD or a fetched remote default includes the changes, or a remote-tracking branch contains the tip. No worktree will have it checked out after removal. |
| Data, temporary files, named volumes and finished command history | They belong to this workspace's receipts |

Once the checkout and data are gone, Hub also forgets the removed-workspace
record: the goal, plan, notes, results and agents. To keep the record so you
can still read what the work was, add `--keep record`. Keeping the checkout or
the data keeps the record too, and so does a removal that could not delete
everything it planned to. `hub workspace list --removed` lists kept records
with their IDs; `hub workspace show -w ID` shows one.

Pass options such as `--keep data` before reviewing. Follow the review's
`Details` command to inspect that selection's full inventory. For scripts,
this example selects a removal that keeps data and deletes eligible checkout
and branch resources.

```sh
hub workspace remove -w 'acme#feature' --keep data --json
```

Review `data.targets` when `data.confirmation_required` is true. To apply
the reviewed deletion, use that reply's `data.digest` and repeat the same
workspace selector and resource options.

```sh
hub workspace remove -w 'acme#feature' --keep data --confirm DIGEST --json
```

| Option | Effect |
| --- | --- |
| `--keep checkout` | Keep the checkout folder |
| `--keep branches` | Keep the workspace's branches |
| `--keep data` | Keep data, temporary files, volumes and finished command history |
| `--keep record` | Keep the removed-workspace record with its task, plan and notes |
| `--discard-changes` | Also delete uncommitted files with the checkout |
| `--forget` | Require the record to be forgotten: refuse instead of keeping it |
| `--dry-run` | Assess everything without deleting; see [Assess before removing](#assess-before-removing) |

Repeat `--keep` to keep several resources. Keeping the checkout, branches and
data closes the registration without a confirmation prompt. For a read-only
assessment, use `--dry-run` before choosing what to keep.
`--discard-changes` conflicts with `--keep checkout`; `--forget` conflicts with
`--keep checkout`, `--keep data` and `--keep record`.

Deleting data follows the same entry checks as a
[data reset](#command-history-and-data-reset): an entry recreated after confirmation is
kept, and if Hub cannot read a birth time for the workspace's data, the review
refuses with `identity_unverifiable` before anything is removed. Remove the
workspace with `--keep data` instead.

`workspace remove -w` accepts an unambiguous name, `project#workspace` address
or ID; without `-w` it removes the workspace containing the current directory.
A current workspace takes precedence over a removed one with the same name.
A removed workspace with a kept record is selected only by its exact ID: running
`hub workspace remove -w ID` again deletes what its earlier removal kept and
then forgets the record. With `--keep record` and nothing left to delete, it
reports the earlier removal with the branches it kept under `kept_branches`.
Once the checkout is deleted, a repeated removal covers only the branch the
workspace was created with. Delete any other kept branch with Git.
Attached directories and their branches always stay yours; Hub deletes only its
own data for them.

Removing a workspace whose checkout preparation failed or was refused abandons
that preparation; it does not finish creation. The review lists only what the
provider proves Hub created, such as a partly prepared folder. Branches are not
listed: neither one you already had nor one Git created before the failure is
proven to be Hub's, so both stay, and a new workspace can use such a branch
with `--existing-branch`. When the provider refused before creating anything,
the review deletes nothing; confirming retires the record and frees the
workspace name and destination for a new `hub workspace create`, and the record
is forgotten as for any other removal. Keeping the checkout, branches and data at once cannot abandon an
unfinished preparation, so that removal refuses with `recovery_required` and
names `hub workspace remove -w ID`. For checkout details, see
[checkout deletion](checkouts.md#delete-a-managed-checkout) and
[Gate worktrees](checkouts.md#gate-worktrees).

### Running work

The review says when running services and commands will stop. Confirming stops
them first, as `hub process stop -w WORKSPACE` does, then removes the workspace.
When stopping only deleted entries the review listed, such as a stopped
service's temporary files, the removal goes ahead with what is left. If stopping
left anything the review did not list, nothing is deleted: the terminal shows
the new review and asks again, and scripts preview again. If the files or the
running work changed while you read the review, for
example because a running database wrote its data, Hub stops nothing: the
terminal shows the new review and asks again, and scripts and MCP callers get
`inventory_changed`. When the service keeps writing, stop it first with
`hub process stop -w WORKSPACE`. With `--json` or through MCP, Hub waits up to
five seconds for the stop. Work still stopping after that, or a stop that needs
recovery, refuses with `runtime_active`; follow the stop with
`hub operation show`, then remove the workspace again. These refusals list the
running executions under `executions`, and `next_actions` repeats the same
removal with the same `--keep` and `--discard-changes` choices.
A `hub shell` or `hub process exec` session still running in the workspace refuses
the removal until it exits, and a record whose cleanup is
[blocked](#blocked-cleanup) refuses with `recovery_required` until you remove
its cause.

If removal wins while a run, exec or shell request waits for admission,
that request fails. Reusing the workspace name does not redirect the waiting request
to the new registration.

### Close a workspace from inside it

An agent working in a `hub shell` or `hub process exec` of the workspace can close that
workspace when it is done. Run `hub workspace remove` from inside the session, as usual:

```sh
hub workspace remove -w 'acme#feature'                    # prints the review and digest
hub workspace remove -w 'acme#feature' --confirm DIGEST
hub workspace remove -w 'acme#feature' --keep checkout --keep branches --keep data
```

The same defaults and `--keep` choices apply; keeping everything closes the
workspace without a review. Hub stops the workspace's services and other
executions, then reports `closing`: the session keeps running, and when it
exits, the project manager drains and verifies its owned children before
removing the workspace and deleting the confirmed resources, after checking the
inventory again; anything written to the checkout after you confirmed keeps it.
A workspace closed from inside keeps its record, because the record outlives
the session that closes it, and `--forget` refuses here. To forget the record
later, run `hub workspace remove -w WORKSPACE_ID` from outside. Hub reports the outcome
when the session ends. Until then `hub workspace show` shows `closure`, and every new
run, shell or exec in the workspace refuses. The accepted request survives
launcher or MCP-server loss. An independent attached session remains a blocker.
Unverified cleanup preserves the workspace and its launch barrier; the closure
then reports `blocked` with its `blockers`. Remove those causes, as for any
[blocked cleanup](#blocked-cleanup), and the next Hub command that changes
something retries the closure with the same resource selection and
confirmation. Its previous attempt remains in history. When what the closure
would delete changed after you confirmed it, for example because the session
committed or fetched after asking to close, it completes only once the checkout
matches what you confirmed again. Otherwise cancel it with the command in its
message. Then, from outside the workspace, review and confirm the removal again.
While a closure is still waiting for its session or removing the checkout, a
second removal reports that the workspace is already closing; let it finish, or
cancel it with `hub operation cancel` and its exact operation. You can cancel a
closure while it waits for its session, while it checks the checkout
and when it is blocked. That reopens
launch and cleanup admission without undoing stops already requested. Once its
removal is recorded, or when that removal's cleanup is blocked, the closure cannot be
cancelled this way; it settles automatically or reports what blocks it.

Closure waits for the session to exit; no second removal command is needed.
Hub does not have a verified mechanism to make Codex or Claude Code finish its
response and exit automatically. Finishing an agent turn leaves its session
running, and the accepted close waits for that session to exit. A repeated
identical close keeps the accepted selection; a different selection
refuses while that close is pending.

`hub --json workspace show -w WORKSPACE_ID` includes `closure.state`:
`awaiting_session_exit`, `draining_session`, `verifying_cleanup`, `removing`,
`succeeded`, `blocked` or `cancelled`. If the manager is offline while a close is
active, inspection reports its persisted phase in `saved_state`, `live: false`,
`observation: "offline"` and `reconciliation: "pending"`: the next Hub command
resumes this exact closure. Settled states keep their recorded state offline.
Its `resources` choice and outcome remain inspectable after the agent and MCP connection exit, including
when a changed inventory prevents deletion. A blocked close retains the affected
resources; inspect its error before making a new removal request.

Add `--allow-self-stop` to end the session now instead; Hub closes the workspace
as soon as it exits. This signals the session and may interrupt the final tool
reply or agent message. A signal error keeps closure waiting for exit and never
permits deletion under a live session. Over MCP, the host asks you before
deleting resources or immediately ending the session. An execution
whose [cleanup is blocked](#blocked-cleanup) still makes `workspace remove`
refuse until you remove its cause, and so does a session of the same workspace
in another terminal.

A session launched by an older Hub must exit before you retry removal. Hub
refuses deferred closure for that launcher. An old saved close reports `blocked`
with a retry requirement; after the old session and runner exit, it no longer
blocks task edits or agent requests.

### Assess before removing

For a workspace you've selected for removal, `hub workspace remove -w WORKSPACE`
shows what Hub will delete and asks for confirmation. To inspect what remains
without opening the removal confirmation, use a read-only assessment.

```sh
hub workspace remove -w 'acme#feature' --dry-run
```

This read-only assessment includes workspace state and kept receipts, repository
changes and configured Git remotes, the records Hub still has to settle under
`unsettled` (steps with `workspace_id`, `operation`, `generation` and
`depends_on`), and under `removal` a
preview of the default removal, including resources it plans to keep.
In JSON, check `data.removal.ok`. If true, inspect
`data.removal.plan.targets` and use `data.removal.plan.digest` to confirm
that same default selection while the inventory still matches.
If that preview refuses, it also previews deleting the data alone under `independent_data`. Each
preview has its own `ok` and `plan` or `error`. It deletes nothing and does not
establish that the workspace or its PR is complete. When deciding which workspaces
are ready for cleanup, check the task's current goal, unfinished steps, pending
checks and latest notes. Use the configured remote to identify the repository.
Preserve active work. Age, stopped runtime, a clean checkout, a deleted upstream
and commits reachable elsewhere do not establish completion or abandonment.

For branch integration, verify the matching PR/merge request was merged into the
intended target and includes the current branch tip, or verify integration with
Git against that target. Later commits and reused branches need separate evidence.
Ancestry alone does not show squash or rebase merges; corroborate them through
hosting or equivalent content evidence. For Gate checkouts, check every repository.
If evidence cannot be obtained, keep the workspace and report the uncertainty.
Ignored checkout files are deleted with the checkout, as explained below.

The removal recomputes its inventory before confirmation. `--dry-run` asks for
no choices or confirmation and cannot be combined with `--keep`,
`--discard-changes`, `--forget`, `--confirm`, `--request-id`, `--no-wait` or
`--allow-self-stop`.

### Leave the checkout first

Deleting a checkout leaves every terminal or agent session inside it without a
working directory. The review warns about the processes it finds working there,
with their names and process IDs, and JSON lists them under `checkout_users`.
Move those sessions to the main checkout, then remove the workspace. The warning
doesn't stop you from confirming. Hub finds processes that run under your account
on macOS and Linux, so a review without the warning isn't proof that nothing
uses the folder.

### Choose what to keep

Use `--keep checkout`, `--keep branches`, `--keep data` or `--keep record` to
retain resources. Use `--discard-changes` to include uncommitted files in the
deletion. Hub includes those choices in the review. Esc cancels the review.

Code being merged does not mean the data or record are worthless: data,
volumes, plans and agent records can still matter after integration. Keep them
with `--keep data` or `--keep record` when in doubt.

Only branches made for or in the workspace are deletion candidates: the branch
the workspace was created with and, if you switched to another one, the branch
checked out when you remove it. For Gate checkouts this applies to each
repository. The review names the branches to delete and keep.
The JSON inventory adds each one's repository and the reason for keeping it. A branch is
kept, and the removal still succeeds, when it existed before the workspace (`branch_preexisting`), was
switched to but not created there (`branch_switched`), holds
commits that exist nowhere else (`branch_unmerged`) or is checked out in another
worktree (`branch_in_use`).

A remote-tracking branch contains the tip if it points to that commit or
a descendant. This can make a local branch eligible for deletion while its
pull request is still open. The remote branch and pull request stay on the
host. Choose `--keep branches` to keep a local branch for work you plan to
resume. Hub uses the remote-tracking refs from your last fetch.

A branch counts as integrated when the source HEAD contains it, or when merging
it would change nothing in the source HEAD, in the upstream of the source's
checked-out branch or in a remote default such as `origin/HEAD`. This recognizes
squash and rebase merges, also when the target changed the same lines again
later. Hub reads what you last fetched, so run `git fetch` in the source
repository after a merge; you don't need to pull. The reason for keeping a branch
names the places Hub looked in. Hub uses local Git 2.38 or later for this test.
Older Git checks containment only. A branch whose commits change no content,
such as one holding only empty commits, also changes nothing when merged, so
removal deletes it. The check writes nothing into your repository.

If you created a branch in the workspace with `git switch -c`, or renamed the
workspace's branch with `git branch -m`, Hub recognizes that from Git's reflog
and deletes the branch under the same conditions. A branch that existed before,
such as your local `develop`, is kept as `branch_switched`. So is one whose
reflog doesn't show it was created there, for example after `git branch topic`
followed later by `git switch topic`. Hub covers only the branch checked out when
you remove the workspace; delete others you created there and switched away from
yourself. Hub never force-deletes a branch or deletes remote branches.

The removal's result lists the branches its checks kept under `kept_branches`,
each with its reason, even when the record is forgotten. For an unmerged branch
of a Gate checkout, `next_actions` holds a Gate `branch_remove_preview` call
with the exact source project, repository and branch, and `force: true`. If you
explicitly choose to discard those commits, review that inventory, then call
`branch_remove` with the same arguments for ordinary host confirmation. This is a separate
Gate operation: Hub's `discard_changes` permits checkout-file loss and does not
force branch deletion. Checked-out branches and other holders must be released
through their own lifecycle; raw Git or filesystem deletion must not bypass them.

`checkout_dirty` protects your work: tracked and staged changes, and untracked
files that Git does not ignore. Ignored files, such as `node_modules`, build
output or `.env`, never block deletion and are deleted with the checkout,
including edits you made to them in the workspace. Its context includes bounded file
examples and `groups` with directory, kind and count; `blocker_count` and
truncation fields distinguish totals from examples. Untracked dependency trees
such as `apps/web/node_modules` are grouped at their root. Commit, move or
delete the reported files, or add generated ones to `.gitignore`, then preview
again. To abandon those files, add `--discard-changes` and confirm the previewed
loss. The default removal never discards them. See
[checkout disposal](checkouts.md#discard-uncommitted-files-with-the-checkout).

If a workspace folder was deleted outside Hub, checkout deletion verifies its source
receipts and previews removal of only its stale Git registrations. An already
absent registration counts as deleted. A replacement folder or registration
is preserved. No neighboring worktrees are pruned. A moved folder or an
unmounted volume looks deleted, so Hub keeps a registration whose HEAD is on
no branch, tag or remote branch: removing it would leave that HEAD's commits
unreachable. Restore the folder, or create a branch at the reported commit,
then retry.

### Results and interrupted removals

Confirmation binds the exact selection, checkout commits, branch tips and data
inventory. Changed inputs require a fresh review. After acceptance Hub deletes
the checkout first, then branches, then data and finished command history,
checking again before each effect and recording counted results. A resource
whose deletion fails is kept, with the error that stopped it, while the others
continue; the removal then ends `succeeded` with `detail: cleanup_partial` and
exits 1, and `next_actions` repeats it. Fix the cause, such as starting Docker
for a kept volume, then repeat `hub workspace remove -w WORKSPACE_ID` to delete
what was kept. When the Docker engine of a retained volume cannot be reached,
the review lists that volume as `unobserved` and the removal goes ahead; if
Docker still cannot delete it, the volume is kept the same way. Branches
planned as kept appear in `results` with a `kept` reason and do not make the
removal partial.

In JSON, check `data.outcomes`. A review has `phase: "preview"` and
`changes_applied: false`. After applying, look at `registration`, `checkout`,
`data`, and `history` to see what happened to each part of the workspace.
For `retained_or_unverified`, look in `resource_results` for an intentional
keep or a cleanup failure. Inspect `forget_error` if forgetting was refused.

The manager forgets the record itself once the removal finishes, so a removal
started with `--no-wait` forgets it too. `hub operation show` on that removal
afterwards reports it with `forgotten`, while the manager that ran it is still
running.

A repeated removal joins an unfinished one: its review shows the confirmed
inventory, and confirming that digest follows or resumes it. An accepted
removal interrupted by a crash resumes on its own from the saved inventory and
then forgets the record
([After a crash or interruption](#after-a-crash-or-interruption)). A partial or
cancelled removal keeps the record; once its cause is fixed, forget it with
`hub workspace remove -w WORKSPACE_ID`.

### Forget a removed workspace

A removal forgets the record once nothing of Hub's is left. To forget a record
kept earlier, remove the workspace again by its ID:

```sh
hub workspace remove -w WORKSPACE_ID
```

Forgetting accepts Hub's recorded checkout deletion or verifies that Git/Gate
completed removal independently. Independent verification performs inspection
only: the checkout and its provider registrations must be gone. Recorded Hub
deletion allows the old path to be reused without blocking forgetting.
A stale Hub `retained` marker does not require another deletion confirmation
after verified provider cleanup. An absent
folder with remaining or unverifiable registrations still refuses, preserving
the receipts needed to reconcile it.
Borrowed attachments keep their checkout. Forgetting also refuses while the record
still has data, temporary files or a named volume (`data_retained`), or a removal
or reset is unfinished. A
generation whose cleanup reported errors keeps its temporary files out of data
reset; forgetting names that folder, so you can check and delete it yourself. It deletes
the record with its goal, plan, notes and agents, its stop and cleanup controls
and Hub's private folder for the workspace, with its plans, receipts and logs.
Kept branches remain after forgetting. Kept records stay in the project's state
until you forget them, so forget old ones you no longer need.

### Command history and data reset

Each workspace keeps up to its newest 32 finished commands (`process exec`, `shell`
and `process run` of command targets), its newest 8 finished service runs with
their stopped service generations, and its newest 32 finished workspace stops.
When work finishes, Hub deletes the workspace's older finished work beyond
those counts with its records and logs. Their IDs are then unknown:
`hub operation show ID` reports `operation_missing` and `hub process logs --operation ID`
reports `runtime_log`, as for an ID that never existed. Work
whose cleanup is still unsettled or [blocked](#blocked-cleanup) is kept until it
settles, and a service generation another run still uses is kept with it.
Hub also keeps the last receipt and cleanup plan for each retained Compose volume
when its generation falls outside the usual history limits.
Removing a workspace without `--keep data` deletes all its finished work.
Registration and removal outcomes stay until the workspace is forgotten.

Finished work beyond each workspace's 4 most recent lives in the workspace's
history file in the project state, so the work a project is running, not its
history, decides how much Hub keeps in memory and reads when its manager
starts. `operation show`, `process logs`, `process list` and `operation list`
read the retained records on demand. No count of workspaces, runs, operations or
controls refuses new work; the project's 64 MiB state limit is the only bound.
Forgetting a removed workspace deletes its whole kept history.

To clear a live workspace's data without removing it, reset it:

```sh
hub workspace data-reset -w 'acme#feature'
hub --json workspace data-reset -w 'acme#feature'
hub workspace data-reset -w 'acme#feature' --confirm DIGEST
```

Without `-w`, it resets the workspace containing the current directory. In a
terminal, `workspace data-reset` summarizes the deletion and asks you to
choose **Cancel** or **Delete**. Use `--json` to inspect the
inventory and obtain a digest without deleting anything. Without a terminal,
the text summary also shows how to apply the reviewed inventory with `--confirm`.
The inventory describes the top-level entries of the
workspace's `data`, `config` and `cache` directories, the contents of temporary
directories of generations that stopped with verified cleanup, and Compose named
volumes from the workspace's own receipts that the recorded engine reports with the
same identity and no container using them (see [Docker Compose](compose.md#reset-named-volumes)).
`--confirm` recomputes the inventory and deletes it only when the digest matches;
otherwise it refuses with `inventory_changed`. The owned directories themselves
stay, with their identities, so later starts keep working. Symlinks are deleted as
entries and never followed. A removed workspace's data is reset by its workspace
ID: `hub workspace data-reset -w WORKSPACE_ID`.

For volumes managed by the Supabase CLI, use the
[workspace Supabase reseed workflow](processes.md#reseed-a-workspaces-supabase-database).

Reset never touches the checkout, branches, other workspaces, borrowed caches or
images. An entry replaced after confirmation, including one deleted and written
again at the same path, is kept and reported as `path_replaced`. Hub tells such
an entry apart by its birth time, which is as fine as the file system's clock:
an entry deleted and recreated within the same clock tick can still pass as
the original. If Hub cannot read a birth time for workspace state (for example
on an older tmpfs, ext4 with 128-byte inodes, or some network file systems),
the review refuses with `identity_unverifiable` and nothing is deleted. Keep
workspace state on a file system that reports birth times, such as ext4, XFS
v5 or Btrfs on Linux, or APFS on macOS. Results are
counted per target (`deleted`, `absent`, `failed`); a partial reset ends as
`failed` with `reset_partial` and the rest can be retried with a fresh
inventory. Unobservable engines, changed volume identities, non-UTF-8 entry names
or more than 65,536 top-level entries refuse before anything is deleted.

The confirmed inventory is written to a private file before the operation is
journaled, and the work runs in the manager; removals work the same way. The CLI waits for the outcome;
Ctrl+C stops waiting, not the reset or removal. `--json` waits at most 120 seconds
once the operation is recorded, and
`--no-wait` returns the handle. `hub operation cancel` stops between targets. If
the manager is lost, the next owner continues the operation from the confirmed
inventory, deleting only entries whose identity still matches
([After a crash or interruption](#after-a-crash-or-interruption)).
Until the operation finishes, other resets, starts and commands for the workspace
refuse with `cleanup_pending`. A repeated removal instead joins an
unfinished one: its review shows the confirmed inventory, and confirming that
digest follows or resumes it. To give up on an unfinished one, run
`hub operation cancel`: it ends `cancelled` without observing or deleting
anything more, also when its manager was lost first, and earlier results stay
recorded.

## State and lifecycle owner

Each project's state lives in its `.hub/local/state/` (see
[Projects and their state](#projects-and-their-state)). Per-user host port leases coordinate declared ports
across projects. Undeclared application resources are not coordinated across
projects.

Hub-owned directories use private permissions (0700); files/socket use 0600.
Symlinked owned entries refuse.

```text
<project>/.hub/local/
  .gitignore         `*`: nothing here is committed
  workspace.json     in a linked checkout: its project and workspace
  state/
    format.json
    manager.capability  random value the current writer requires of requests
    registry.json
    journal.jsonl
    manager-events.json  recent manager lifecycle records
    removal-forgets.json recent forgotten-removal outcomes for operation show
    manager-start.log  output from the last background manager start
    commands/<workspace-id>.lock  launcher lock checked before destructive cleanup
    workspaces/<workspace-id>/
      owner.json
      data/
      config/
      cache/
      cleanup/           confirmed removal and reset inventories
      generations/<generation-id>/   private plans, reports, logs and .tmp/
```

The manager's lease and sockets cannot live in the project: Unix socket paths are
limited to about 100 bytes. They live in your account's Hub folder, named by a
digest of the project state's path, so they exist before the state does and a
copied project never reaches its original's manager:

```text
~/.hub/projects/<digest>/
  manager.lock       kernel lease: one owner per project
  liveness.lock      used to check whether the manager is running
  manager.sock
  control.sock       reserved controls, independent of the request protocol
  t/                 short-lived shell attach sockets
  workspaces.json    the checkouts Hub created for the project, which agents
                     and Shield trust as Hub's
```

`workspaces.json` lists the project and the Git or Gate checkouts Hub created
from it, by their resolved paths. A repository can commit files into a
checkout or the project, but not into this folder. A checkout is listed only
once Hub has verified it as the Git worktree or Gate checkout its receipt
records, which committed files alone can't produce. Hub rewrites the list
whenever it opens the project's state and when a workspace changes, so
existing workspaces are listed on the next ordinary run and a deleted or
loosened list is restored. Hub never reads its own state back from it.

A folder you attached is listed separately, under `attached`, when it is a Git
worktree of the project. Agents and Shield then treat it as one of the project's
workspaces, but don't trust the agent configuration in it as Hub's. Other
attached folders aren't listed.

Project state uses format 25 and reads formats 8 through 24. The next state-changing
command converts earlier state to format 25 under the writer lock, moving each
workspace's older finished work to `history/<workspace>.jsonl` in the state
folder; inspection
uses an in-memory view without changing files and reports
`state_migration_pending`, which blocks nothing. A `state_version`
error identifies unsupported saved formats, the state directory and a recovery
command. For older unsupported state,
the error reports that automatic migration is unavailable; restore the Hub
executable that last opened the project for temporary inspection. For newer
state, use the build that wrote it or a newer build supporting that format.
Reconnect a running Hub MCP session to load a compatible build.
Run the error's `hub --project ... doctor` command with that executable.
Preserve the state files; changing a version marker does not convert their
records or checksums.

### Moved and copied projects

A project's Hub state is part of its files, the way a Git repository's history
is its `.git` folder. Moving, renaming or copying a project needs no Hub
command. Hub stores every location inside the project relative to it, and
checkouts beside the project, such as the default sibling worktrees, as
`../acme-feature`. The next command finds everything from the project's new
location.

Move the project together with its sibling checkouts so every link still
resolves:

```sh
mv /path/to/acme /path/to/acme-feature /path/to/archive/
cd /path/to/archive/acme
hub workspace list
```

A manager that is idle when you move the project exits at once, and the next
command starts one at the new location. A manager that is still running work
keeps it until that work ends; until then, a state-changing command at the new
location refuses with `project_busy`. Stop running work before you move a
project. Saved inspection stays available meanwhile.

With Git 2.48 or newer, Hub creates Git worktrees with relative links, so Git
keeps working when the project and its worktrees move together. With older
Git, run `git worktree repair` in the moved project for Git's own links; Hub's
records need nothing. A checkout attached from outside the project's parent
folder, such as one on another volume, is recorded by its absolute path and is
not affected by moving the project.

A recursive copy of a project, with or without its sibling checkouts, is the
same project with a copy of its state, like a copied Git repository. It keeps
its workspaces, goals, plans, notes, agents and history. From then on
the two are independent: changes in one never touch the other.

Because a copy is the same project, its Docker Compose groups use the same
Compose project and volume names as the original, including retained named
volumes. While the original's containers run, starting the same group in the
copy refuses with `compose_in_use_elsewhere` and names the other folder. Stop
that group in the other folder first, or run the group in one copy at a time.

Running Hub inside the retained checkout of a removed workspace reports
`workspace_removed` with its cleanup command.

## Missing folders and ownership warnings

If you move only the project, or only one of its checkouts, a recorded folder
no longer resolves. `hub workspace list`, `hub workspace show`, `hub status` and
`hub doctor` still
return the saved information and add a `path_missing` diagnostic that names
the folder relative to the project in `relative_path`, for example
`../acme-feature`. To fix it, move the folder back to that location, move
the project so the folder is there again, or, for a directory you attached,
[attach it from its new path](#follow-a-moved-directory). Hub never searches for
a folder.

Inside a checkout whose project is no longer where its link points, commands
refuse with `project_missing`. The error names the link relative to the
checkout in `context.link`, for example `../acme`, and its resolution in
`context.project`. It also says whether that folder is missing, has no readable
Hub state or holds a different project.

- If the project or the checkout moved, move it back so the link resolves, or
  run `workspace attach` from the project's current folder for a directory you
  attached.
- To delete the checkout, run `hub workspace remove` from the project.
- If the project is gone for good, nothing is left to run that command from.
  Only then, remove the checkout with Git or Gate.

Hub never treats the checkout as a project of its own.

Other ownership warnings work the same way: Hub returns validated saved
information and names the affected project or workspace and the actions it
cannot safely perform. A saved running record is not proof that its process
still exists. Corrupt files, unsafe permissions and redirected paths keep their
own read errors. None of these warnings means that a remote MCP login needs
reconnecting, and deleting `.hub/local/state` is not routine recovery.

A missing checkout can be retired with ordinary `hub workspace remove -w WORKSPACE`
once project state write authority and runtime retirement conditions validate;
its retained files and history keep their separate cleanup rules.

Data identity does not depend on the display name. Attachment runs in-process
unless `--no-wait` requests a manager or one is already running.
`workspace list`, `workspace show`, `status` and operation inspection read validated
committed records when the manager is absent, draining or exiting, without
starting one or creating project state. Offline observations do not establish that a saved process is live.
The manager exits after thirty seconds without executions, process generations,
queued work or cleanup obligations. Read-only inspection does not renew that
grace. Registered workspaces and the gateway setting alone do not keep it running.
These manager controls do not start a manager:

```sh
hub manager status
hub manager stop
hub manager drain
```

Hub starts the manager on demand through an internal command; there is no
user command to start one. Each project has its own manager, and one OS-backed
lease permits one writer per project. The
IPC protocol version controls wire compatibility; the project ID and state
identity separately bind each request to its manager. `hub manager status --json`
reports the running manager's `binary_version`. Status previews the work
keeping the manager alive, including executions, operations, and process
generations with their workspace IDs. Use
`hub manager blocker list` to [page through the full list](pagination.md)
if the reported total exceeds the preview. An incompatible IPC request
preserves the live owner. `hub manager stop` uses the manager's control
endpoint to retire an idle manager and
reports the manager stopped when none is running. Live work, workers and
unsettled runtime cleanup keep the manager running. This includes cleanup
inherited from a previous manager. The refusal names the retained work. When
that work has already ended, as right after a completed `agent_run` turn, stop
waits up to 10 seconds for it to settle before refusing.

`hub manager drain` stops the manager's executions and their services, refuses
new work, finishes admitted requests and exits once cleanup settles; it waits up
to a minute and otherwise reports what is still draining: each unfinished
execution with its workspace, its live processes (PID, program and terminal,
such as `pid 4321 zsh on ttys004`) and how to end them. An interactive shell
left open in a `hub shell` session keeps the manager draining until it exits:
type `exit` in that terminal, or run the `kill -HUP PID` the report names.
Run it from a terminal
outside Hub: from inside a Hub execution it refuses, because it would stop its
own session. A replacement manager retries cleanup of the previous manager's
generations, and drain waits for that cleanup to settle.

In a terminal, drain reports when it starts waiting, then reports the elapsed
time and any available blocker count and cleanup error about every five seconds.
With `--json`, read the final result. The MCP `manager_drain` tool sends
progress to hosts that supply a progress token.

If cleanup blocks retirement, run `hub manager blocker list` to find the generation
and `hub operation show GENERATION_ID --json` to inspect the cause. Clear the
blocker and let Hub retry. Before draining, you can also
[release a blocked execution](processes.md#release-a-blocked-execution) after
handling its leftovers. A draining manager waits for blocked cleanup to settle.

Stop and drain target the manager observed at the start of the command. If it
exits or is replaced during the request, they do not stop the replacement.
Drain waits for the observed manager's exit before reporting completion.

After installing a newer Hub release on macOS, `hub process run` and the
`process_run` MCP tool request handover before the older manager reads target
configuration or secret grants, even if both releases use the same IPC version.
Hub waits for the new manager and then sends the run. If handover is deferred,
the run reports the blocker and existing services keep running. For other
compatible changes and foreground commands, Hub can offer a handover after
admission. Native services, supported attached terminals and gateway streams
keep running during a supported transfer. Concurrent offers join the same
attempt. New work waits while admission is paused for a handover.
In a format 17 to 18 transition, the new client waits for handover before
sending its change. Running guards and foreground clients still need format 17
to supervise work or retrieve its outcome. Hub defers the upgrade while those
readers are active. Process stop and gateway disable can still reach the old
manager. Retry after the work settles.
Status, logs and other inspection never trigger an upgrade.
An already-running CLI keeps using its own build. An open MCP connection may
replace its worker for a compatible release or request a reconnect.
Live replacement accepts the same executable path and can verify a published
image from the same installation through its receipt and digest.

`hub manager status` reports the current handover or the latest retained outcome,
including the reason for a deferral. Terminal outcomes remain available across
replacements within the bounded history. A deferral leaves the compatible
manager serving, and status stops reporting it once the selected release or a
later one is running. A command that encounters paused admission waits at most 75
seconds for preparation, activation and readiness. Time spent waiting for
another Hub process to release the project's state doesn't count toward it.
If a mutation reply is lost, Hub inspects its stable operation ID when available
and reports the observation with the uncertainty. It never automatically repeats
that mutation or attaches a new foreground owner to it.

An older manager with compatible IPC can keep serving other compatible requests
if it lacks live transfer support. A process run from a newer release needs
handover or retirement, as does work using incompatible IPC. An empty older
manager retires automatically. Ordinary startup
converts supported earlier state after the old writer exits.
While an older manager drains, status keeps describing its unfinished work; the
next command starts this build's manager after it exits. A newer ordinary IPC
protocol refuses with `protocol_version`; use that build. Workspace data is retained.

A manager using the legacy `ctl.sock` endpoint cannot receive these controls.
When it still holds the project's lease, current clients refuse with
`protocol_version`, including `manager stop` and `manager drain`. Stop that
manager with the Hub build that started it before using the upgraded client.

Requests/responses are bounded to 1 MiB, with eight request workers, sixteen queued
connections and three-second socket I/O deadlines; `workspace show`,
`operation show`, `workspace attach --provider gate`,
`process run`, `process exec`, `shell` and `workspace data-reset` wait
up to 35 seconds for their
reply because they run bounded Git, Gate or Docker checks first. Workspace creation
and revised preparation allow 125 seconds for provider observations and their
shared 30-second base-query/fetch budget. A `workspace remove`
that deletes resources allows 90 seconds for its inventory checks;
agent requests allow 60 seconds for their host calls. Requests that
start a manager wait for readiness for up to 35 seconds. A startup timeout
names the project, confirms that no workspace request was sent, and gives retry and
doctor guidance.

Execution and checkout preparation start a manager: every `process run`, `process exec` and `shell`,
`workspace create` and `workspace prepare`,
a confirmed `workspace remove`,
plus `process gateway enable` and `--no-wait`. Portless sessions start no configured services. Without a running
manager, inspection reads saved records, and `workspace attach`, the review of a `workspace remove`, `workspace data-reset`, `operation cancel`,
`process stop -w WORKSPACE` and `process gateway disable` run inside the `hub` command
itself and finish before it exits. Such a command first settles interrupted
work, as described in [After a crash or interruption](#after-a-crash-or-interruption).
One command at a time can change a project's
state this way; another waits up to 120 seconds for it, then refuses with
`project_busy` without sending its request. While a manager runs, every command
uses it. A failed registration keeps its reason: `hub workspace show` shows it under
`failure`, including Git provider refusals. A manager prepares up to eight
new workspaces at once, retries included; more are accepted right away and wait
their turn, so running shells, commands and services never block creation. No
count of workspaces, runs, operations or controls refuses new work.
Oversized responses refuse; inspect a workspace/operation ID to narrow the result.

Snapshots and the checksummed append-only delta journal are bounded to 64 MiB. Admission reserves
space for pending outcomes. Full, corrupt, missing, truncated or incompatible
records refuse mutation; ownership records are never replaced by an empty
registry. Preserve damaged project state for investigation. No registry reset or
journal compaction command exists.

Each commit appends only its own changes to the journal, so committing costs
the same in an old project as in a new one. The snapshot is rewritten only
when the journal is compacted.

Hub automatically recognizes a historical JSON key-order defect in state from
before format 16 when every original checksum still verifies. Inspection reads
it without writing anything. Before another write, the state owner converts
the recovered state to format 25 in a new record set through an atomic switch,
keeping the original files, and the requested write then continues. Altered
values, incomplete journals and unverifiable state still refuse mutation; no
files need manual editing.

Writes flush files and directory metadata under host filesystem semantics.
Verification covers process interruption and replay, not power-loss survival or
hostile same-user filesystem races. Private permissions and ownership receipts
are not a filesystem security sandbox.

## Planning and agent context

Every workspace has one durable [task](task.md): its goal, steps, checks and
notes. The task is independent of runtime services and survives application-data reset.
[Agents](agents.md) are started explicitly with `hub agent start`; workspace
creation never starts one.
