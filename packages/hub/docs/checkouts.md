# Checkouts

<a id="create-and-inspect-git-worktrees"></a>

Hub creates a Git worktree from a committed revision. Each checkout gets
its own files and index. Git refs, stashes and remotes are shared, and
edits in the source checkout stay there. Run application services
[explicitly](run-a-service.md) when the new checkout is ready.

- [Pick the starting revision or branch](#choose-the-starting-point).
- [Copy selected ignored files](#copy-dependencies-and-local-files-into-new-workspaces)
  or [run workspace setup](#run-setup-after-checkout).
- [Continue a blocked creation](#continue-a-blocked-creation) or
  [use a combined Gate worktree](#gate-worktrees).

## Create a checkout

Interactive path and confirmation prompts use Canonic TUI. Use arrows and Enter
for choices, or edit a single-line field; Escape cancels. If the terminal cannot
provide cursor control, retry in a supported terminal. `NO_COLOR` keeps the same
controls without color. Scripts can supply explicit paths and confirmation flags.

From inside the repository, create a workspace from the current commit and
inspect its checkout path.

```sh
cd /path/to/acme
hub workspace create feature --from HEAD
hub workspace show -w acme#feature
```

Use the source folder's name in place of `acme`, or use `-w feature`
when the name is unambiguous. A create command can also open a shell
(`--shell`) or run a program in the new checkout (`-- claude`).
Optional [workspace hooks](#run-setup-after-checkout) can prepare the new
directory. Creation leaves application services and Git hooks idle.

`create` uses `checkout.provider` from the project's `hub.yml` when `--provider`
is not given. Git is the default for ordinary projects; initialized Gate worktrees
without a `hub.yml` use Gate. `directory` requires `hub workspace attach` instead.
The name becomes a new workspace branch. For a plain name the checkout goes
in `<repository>-<name>` beside the repository. Use `--path` to change it.
For other names Hub asks for a destination in a terminal. Supply `--path`
in scripts and MCP's `path` in tool calls. A plain name uses letters,
digits, `.`, `-` or `_` and cannot start with `.`.

```sh
hub --project /path/to/acme workspace create feature --path /path/to/acme-feature \
  --branch feature --from HEAD
hub --project /path/to/acme workspace create review --existing-branch review
```

`--branch` creates a fresh local branch. With no `--from`, Hub fetches the
integration branch configured in `checkout.base`, or the selected remote's default
branch, and pins its commit before acceptance. It chooses `origin` when present,
otherwise the sole remote. Configure a remote when that is ambiguous. With no
remotes and no configured base, Hub starts from committed HEAD. The creation
result shows the selected commit. If a configured remote cannot be fetched, Hub
reports the fetch failure.
When a remote-tracking branch
such as `origin/feature` has the new branch's name, creation refuses without
`--from`: pass `--from origin/feature` to start from the remote branch, or
`--from HEAD` to start a separate branch at local HEAD. `--existing-branch` requires an
unoccupied local branch and uses its pinned tip; it cannot combine with `--from`.
Git retains branch/worktree locks. Hub never resets branches, forces a branch
out of another worktree or overwrites an existing path (including an empty
directory or dangling symlink). Source discovery accepts repository subdirectories
and existing linked worktrees. Managed workspaces deduplicate project identity by
the canonical common Git metadata directory, independently of branch names.

### Choose the starting point

Set an integration branch when the remote's default is not where new work belongs:

```yaml
checkout:
  base:
    remote: upstream
    branch: develop
```

Both fields are optional. A configured remote without a branch uses its advertised
default; a branch without a remote uses `origin` or the sole remote. Local overrides
in `hub.local.yml` follow the normal configuration merge.

Use `hub workspace create optimization` for an independent task. To build on local
work, use `hub workspace create follow-up --from HEAD`; committed HEAD is resolved
in the selected caller checkout. From another checkout, add `--source feature`
to select a registered workspace. `--project` still selects the owning project;
`--source` changes only revision resolution. Uncommitted tracked work is not copied.

Explicit local branches, commit IDs and revision expressions resolve locally.
Exact remote-tracking branch names such as `origin/main` are fetched before use.
`--existing-branch` uses its local tip without fetching. A failed remote query or
fetch fails creation; Hub never silently switches to local HEAD or stale state.
For explicit offline use, pass `--no-fetch`: remote bases must already have cached
refs, including a cached remote HEAD when discovering the default branch. The
result labels these bases `cached`, instead of `fetched`; local selections are
labelled `local`. Creation and workspace inspection report base refs, pinned commits
and the copy source separately. A retry keeps the accepted commit even after refs
or base defaults change.

Fetching uses native system/user Git transport configuration for credentials,
proxies and URL rewrites, with terminal prompting disabled. Configure credentials
before creating a workspace. Hub disables Git hooks, recursive submodule fetching
and automatic maintenance. It does not pull or move the main workspace's branch.

A new branch created from the remote branch of the same name, such as `review`
from `origin/review`, tracks that remote branch, so `git pull` and `git push`
work without further setup. A branch started from the integration branch or any
other revision gets no upstream, and a local branch that already existed keeps
its own configuration. When several remotes have a branch of that name, name the
one to track: `hub workspace create review --from origin/review`, or
`--repo-from a=origin/review` in a Gate checkout.

Hub records a checkout beside the project relative to it, such as
`../acme-feature`, and one inside it relative to the project root. Move the
project and its worktrees together and both Hub and Git keep working; see
[moved and copied projects](workspaces.md#moved-and-copied-projects). With Git
2.48 or newer, Hub creates worktrees with `git worktree add --relative-paths`;
with older Git, Git's own links are absolute, so run `git worktree repair` after
such a move.

The private state root must be outside source, common metadata and destination.
The destination must be outside the source and common metadata. Paths require
UTF-8 without control characters; destinations cannot contain `..` traversal.
Gate worktrees without ordinary Git at the selected root refuse; Hub does not
choose one of their repositories. Attachment remains available without Git.

Creation resolves and pins its base before acceptance. Fresh remote transport
shares a 30-second budget, with provider observations admitted under the
125-second reply deadline. After acceptance, CLI JSON creation waits up to five
seconds for preparation. An MCP call waits up to 100 seconds, counted from its
start and including acceptance. If that wait
ends first, the reply returns the durable handle and the
[current step](mcp.md#continue-blocked-checkout-preparation). In a terminal, the command
waits for the outcome. Ctrl+C stops waiting, not the creation.

The project's background manager prepares every checkout, and creation starts it
when none is running. You can create several workspaces at once, from any mix of
terminals and agents: up to eight are prepared side by side, and later ones wait
their turn. `--no-wait` returns after base admission without waiting for
checkout preparation. Use
`hub operation show ID` to poll; `recovery_required` is an operation outcome,
meaning Hub could not finish the creation safely, even when the request itself
was accepted. `--json` uses the same version 2 envelope as attachment.
Preparation launches no services.

`create NAME -- COMMAND ARGS...` waits for successful creation and opens the same
direct terminal command as `hub -w WORKSPACE -- COMMAND ARGS...`, selected by the new workspace's
ID. Arguments are literal, and Hub exits with the command's status. `--shell`
opens the default shell. Failed or unfinished creation never opens the terminal.
These forms refuse `--no-wait`. The checkout remains after the terminal exits.
When creation succeeds without opening a terminal, the text result prints
copyable Claude and Codex launch commands using the project folder and the
returned workspace address. Run one in your terminal to start a new conversation
in the checkout. Creating the workspace does not move the existing conversation.
If a bounded JSON wait returns an unfinished operation, poll it explicitly; no
terminal command is scheduled for later execution.

## Continue a blocked creation

A blocked checkout keeps its task. `workspace show` and `operation show` report
`preparation.outcome`: `pending`, `ready`, `blocked` or `unknown`, with the
blocker and exact `next_actions`. A successful inspection envelope does not
mean checkout preparation succeeded. Offline inspection keeps saved failures
but reports readiness as unknown until it can verify the checkout.

### Retry a blocked creation

After resolving the blocker, retry the workspace. Hub selects its current
attempt and uses the revision already recorded for it:

```sh
hub --project /path/to/acme workspace prepare -w review
```

If the checkout is already prepared, the command changes nothing and reports it as
ready. Asking for a different revision then refuses with `preparation_ready`;
create another workspace instead.

`workspace show` gives the short command as `retry_command` when the recorded
selection can be retried. For a script tied to a particular observed attempt,
use its `next_actions` entry or pass `--operation ID --generation ID`. A new
admission refuses if another attempt has taken over. Retry again after a recorded
failure to make a new request. To replay an accepted request, reuse its explicit
32-digit lowercase hexadecimal `--request-id`.

A cancelled attempt cannot retry its recorded selection. Inspect the workspace
for the available actions.

If the blocker requires a source choice, inspect the options and supply your
selection:

```sh
hub --project /path/to/acme workspace prepare -w review --repo-from a=origin/review
```

When Gate reports that files several repositories share differ at the selected
commits, the same selection fails again. Choose a commit for every repository
at which those files match, and pass them all:

```sh
hub --project /path/to/acme workspace prepare -w review \
  --repo-from a=origin/review --repo-from b=origin/review
```

Gate uses a complete replacement
`--repo-from` selection; omitted repositories use its normal fresh-selection
defaults. An ordinary Git new-branch attempt uses `--from REV` instead.
The workspace identity, content and history stay intact. Pin the preceding
attempt when replaying a replacement that already created a new attempt.
Changed arguments under an explicit request ID refuse. Preparation runs no
application services or agents.

Hub accepts a revised selection only when provider inspection proves no
conflicting native preparation remains. Retained Gate plans, ambiguous effects,
foreign files and changed identities must be resolved first. An older Gate
without public preparation diagnostics refuses revised preparation. Existing
Git/Gate receipts and private data are preserved rather than replaced.
To give up on the checkout instead, remove it with confirmation; see
[Delete a managed checkout](#delete-a-managed-checkout).

## Run setup after checkout

Use a [workspace hook](hooks.md) to populate an ignored file such as
`.env.local` before a new managed checkout is ready. The guide covers setup,
local opt-out and retrying blocked actions in the same checkout.

## Copy dependencies and local files into new workspaces

A new checkout starts without the source's ignored files, so dependencies such
as `node_modules` or `vendor` need an install or an explicit copy. Use
`checkout.copy` to reuse files already on disk. Use
[an install hook](hooks.md#run-a-command-at-a-lifecycle-event) to install
dependencies against the new checkout's lockfile, or
[a declared secret input](process-secrets.md#read-an-ignored-env) to read a
credential at launch.

List the ignored paths `hub workspace create` should copy:

```yaml
# hub.yml
checkout:
  copy:
    node_modules: true
    apps/*/node_modules: true
    vendor: true
```

```yaml
# hub.local.yml (not committed)
checkout:
  copy:
    .env: true
    hub.local.yml: true
    vendor: false
```

Keys are checkout-relative paths, and `*` matches within one path segment.
`hub.local.yml` adds entries by key, and `false` turns off a shared one.
The local example adds `.env` to your copy list and creates a separate copy
of the file in each new checkout. Store personal copy rules in the ignored
override beside the selected `hub.yml`.

Copying is independent of the code's starting branch. The source defaults to the
registered project folder, even when creation starts inside a managed workspace.
Set `checkout.copy_source: feature` or pass `--copy-source feature` to copy from a
different registered workspace in the same project. The explicit flag wins. The
copy source supplies files; creation settings still come from the selected project
configuration. Its current branch does not need to match the selected code base.

`hub workspace create` copies each match after the checkout is ready and before it
reports success. On macOS it clones each match, including a whole folder tree,
with APFS copy-on-write, which is nearly instant and uses almost no extra disk.
A matched file, such as `.env`, keeps its access control lists; files inside a
cloned folder take the new checkout's inherited ACLs instead of their own.
When cloning is not possible, for example across volumes, it makes a full copy.

If the copy source has a different commit checked out than the one the workspace
starts from, generated files such as a database client may not match the new
code. Hub still copies them, warns that they may be stale, and names both
revisions in each copied path's `message`. Generate them again in the new
workspace, or update the source before creating it. For a Gate checkout, Hub
compares each repository.

When a copied dependency folder comes from a different lockfile than the new
checkout has, its `message` says that an install is needed and names the
lockfile, and the result repeats it. Hub checks `node_modules`, `.venv`,
`venv`, Composer's `vendor` and CocoaPods' `Pods` against the nearest lockfile
above each folder. It installs nothing itself. To install automatically, add an
[`after_checkout` command](hooks.md#run-a-command-at-a-lifecycle-event).

The result lists each path as `cloned` or `copied`, or says why it was skipped:

| Outcome | Meaning |
| --- | --- |
| `missing` | The pattern matched nothing in the source |
| `not_ignored` | The new checkout does not have the path, and Hub did not copy it: the source does not ignore it as a whole, or the new checkout would treat it as untracked work |
| `destination_exists` | The new checkout already has that path; nothing is overwritten. For a path that comes with the checkout, such as a committed file, the message says so and names its Gate repository |
| `unsupported_kind` | The path is not a file, folder or symlink |
| `failed` | The copy failed; the message says why |
| `cancelled` | The creation was cancelled before this path was copied |

Patterns may overlap. A path that several patterns match, such as
`apps/web/.env.local` under both `apps/*/.env*` and `apps/web/.env.local`, is
copied once and listed under each pattern with the same outcome in
`data.copies`. The summary `hub workspace create` prints counts and lists it
once.

A failed copy never fails creation. To review what happened later, run
`hub workspace show -w WORKSPACE --json` and inspect `data.copies`.
Copies reflect the source at creation time. If the source's own dependencies
were out of date with its lockfile, the copies are too, and Hub can't tell. An
install with the dependencies already in place is usually quick. Use
`hub workspace create NAME --no-copy` to skip copying for one workspace.

Each pattern is limited to 256 matches. When a 257th match is found, Hub
stops expanding that pattern and saves one `failed` summary for the remaining
matches, rather than listing them individually. Other patterns keep their own
allowance. Narrow an overflowing pattern to choose exactly which paths to copy;
the retained subset depends on filesystem traversal order.

Hub copies nothing it was not told to: dirty files, untracked work and
application data stay in the source. Common Git metadata and host tool caches
remain shared.

## Repeat a request and cancel creation

```sh
hub --project /path/to/acme workspace create feature --path /path/to/acme-feature \
  --branch feature --request-id 00000000000000000000000000000001
hub operation show 00000000000000000000000000000001
```

Keep the request ID when retrying: the same invocation returns the accepted
operation and original pinned commit, even if source HEAD has advanced. Changed
arguments with that ID refuse. A new request ID does not authorize adopting an
existing destination. `hub operation cancel ID --generation GENERATION_ID` cancels before
effects when observed early. During a Git call, completion/deadline precedes the
final cancellation outcome; completed checkouts and private data remain retained
with receipts. Cancellation never deletes a branch or checkout.

Accepted requests and effect intents are journaled. Hub creates a new empty
destination and durably checkpoints it before invoking Git.
It then verifies common metadata, linked-worktree administration identity, Git's
worktree inventory, the registration backlink, pinned branch/commit and clean
files/index before recording a provider receipt. Private workspace storage is
provisioned separately before publishing success.

### After an interruption

If the manager stops during preparation, for example after a crash or a host
restart, you do not need to do anything. The
next owner to start (the manager, or the `hub` command that changes something
when no manager runs) compares the checkout with its journaled checkpoint and
settles it: it publishes a verified complete checkout, and continues an accepted
request or a checkpointed empty destination as the original request. Hub never
reruns setup or launches services while doing so.

Incomplete/dirty unreceipted worktrees, mismatched registrations, or an
existing destination without a checkpoint stay `recovery_required` and retain
all evidence. This includes interruption between directory creation and
recording its checkpoint. Resolve the cause the status reports, such as moving
a folder back, and the next Hub command that changes something tries again. You
can also [retry the blocked creation](#retry-a-blocked-creation) yourself.
There is no force-adopt, automatic prune or reset command.

`workspace show`, `workspace list` and `operation show` inspect saved receipts against live Git
registration without writing registry state. Missing, externally moved, replaced
or re-registered worktrees report `recovery_required`; a replacement at the old
path is never adopted. Normal edits and commits after publication are allowed.
Moving a managed worktree on its own leaves Hub's record pointing at the old
location, reported as `path_missing`; move it back, or move it together with the
project.

## Delete a managed checkout

`hub workspace remove` deletes a managed checkout together with the workspace's
merged branches and data; [Remove workspaces](workspaces.md#remove-workspaces-and-reset-data)
covers every choice. To delete only the checkout, keep the rest:

```sh
hub workspace remove -w acme#feature --keep branches --keep data
```

In a terminal, Hub shows what it would delete and asks you to choose
**Cancel** or **Delete**. Several workspaces share one review and one answer.
Scripts and agents use the digest instead:

```sh
hub --json workspace remove -w acme#feature --keep branches --keep data                  # prints the digest
hub --json workspace remove -w acme#feature --keep branches --keep data --confirm DIGEST
```

Without `--confirm`, Hub checks a workspace with completed preparation:
the provider receipt must match, the worktree must have no tracked or staged
changes and no untracked files that Git does not ignore, and Git must not report
it locked. Ignored files, such as `node_modules`, build output or `.env`, never
block deletion and are deleted with the folder, including edits you made to
them in the workspace. It prints the checkout, its current commit, the branches
it deletes or keeps and a digest, and changes nothing; otherwise it refuses with
`checkout_dirty` or `checkout_locked`. Explicit discard is available below.

For ordinary Git, `checkout_in_progress` means a Git operation or write
lock remains. A paused rebase may hold your edits in an autostash even
when the worktree looks clean. Check `git status` in that worktree and
resolve the operation before trying again. Restore a moved or unmounted
checkout first. The same protection applies with `--discard-changes`.

For a removed workspace, pass its exact workspace ID with `-w` to the same command. Failed or
interrupted preparation can also be deleted when the saved intent and directory
or reciprocal Git receipts prove ownership. Hub previews only resources that
already exist, then cancels preparation when deletion is confirmed. It does not
finish checkout creation or launch configured targets. Missing or conflicting ownership
evidence preserves the resources for inspection.

`--confirm` repeats the checks and proceeds only when the digest matches. Hub
normally runs `git worktree remove` without force, so Git also refuses changes made in
the meantime, then verifies that the directory, its administration directory and
Git's registration are gone before the saved removal record reports
`"checkout": "deleted"`. The source checkout and other worktrees are never
touched. With `--keep checkout`, the worktree stays registered in Git.

A folder deleted outside Hub is a supported removal state. Hub verifies its
saved source and exact Git registration, previews the absent checkout, and
removes only the stale registration after confirmation. No neighboring
registrations are pruned. Already absent registrations count as complete;
replaced folders or metadata remain untouched. The scoped Git removal may use
force for a verified absent folder, because no checkout files remain to delete.
If the missing worktree's HEAD is on no branch, tag or remote branch, removal
refuses with `head_unreachable` so those commits are not lost: restore the
folder if it was moved or its volume is unmounted, or create a branch at the
HEAD it names, then retry.

### Discard uncommitted files with the checkout

To abandon a managed checkout containing staged, working or untracked changes,
select `--discard-changes` on both the preview and confirmation:

```sh
hub --json workspace remove -w acme#feature --discard-changes
hub --json workspace remove -w acme#feature --discard-changes --confirm DIGEST
```

The preview summarizes the files being lost without printing their contents.
Confirmation permanently deletes those files with the checkout. A file edit,
index change or new path after preview requires a fresh preview and confirmation.
Ignored files are deleted too. Locks, ownership checks and active-session guards
still apply; branch deletion keeps its own merge checks.

The default removal never discards, and `--discard-changes` conflicts with
`--keep checkout`. A removed workspace can be selected by exact
ID. Receipted failed preparation can also be abandoned without completing it.
Gate checkouts require a Gate CLI supporting `worktree remove --discard-changes`;
an older provider refuses before deletion. No separate Git restore is needed.

Discard evidence is bounded to 65,536 paths, 64 MiB per file and 256 MiB total
content. Unsupported file types or evidence exceeding those limits refuse;
these bounds include unchanged tracked files. Each preview and recheck reads
all tracked content so hidden working-tree edits invalidate confirmation.
Move large files out before previewing again. Ordinary Git discard also refuses
directory entries such as nested repositories and populated submodules: move
them out of the checkout before previewing again. Confirmation does not prevent a
separate process from writing between the final check and deletion; stop such
programs before confirming.

If the manager stops during a confirmed deletion, the next owner to start
resumes it from the saved inventory; you do not need to confirm it again. A
cancellation requested before the manager stopped ends the removal `cancelled`.
Repeating `hub workspace remove -w acme#feature` meanwhile shows the removal you
already confirmed, and confirming it with the same digest joins it. A removal
still running is followed instead of refused. An absent worktree is recorded as
deleted, an intact one is checked again (new work makes it fail with
`checkout_changed`), and anything in between stays `recovery_required` with
`checkout_ambiguous`: inspect the folder, restore or move it as the status
describes, and the next Hub command that changes something tries again.

A Gate checkout's removal completes once its registrations are gone. A process
still running in the checkout, such as an agent session, editor server or build
watcher, can keep writing files while it is deleted; the removal still succeeds,
and its result names the folder left behind with up to eight of its entries
(`left behind` in the terminal, `remaining` in the checkout result). Delete that
folder once those processes exit. Repeating the removal reports it as done and
names any folder still left; it does not delete it.

Attached directories refuse with `checkout_borrowed` because they remain
user-owned; even a Git directory attached with `hub workspace attach` never becomes a
deletable managed checkout.

## Git compatibility

Hub requires Git 2.31 or newer and checks that the installed Git supports the
options it uses. Managed checkouts are verified on macOS. Source repositories
must have a committed revision and be ordinary SHA-1 or SHA-256 repositories or their
linked worktrees. A remote must use the same object format as the repository. Bare,
unborn, shallow, partial/promisor and sparse-configured repositories refuse. So do
repositories with submodules, and repositories that use filters such as Git LFS,
whether local configuration defines the filter or a committed `.gitattributes`
selects one. Other `.gitattributes` settings, such as line endings or
`linguist-generated`, work. These checks happen before creating the destination.

To work on a repository Hub refuses without using your own checkout, add a
worktree yourself and attach it:

```sh
git -C /path/to/acme worktree add -b review ../acme-review
hub --project /path/to/acme workspace attach review /path/to/acme-review
```

Agents working in the project can then use the worktree
[like its other workspaces](agent-configuration.md#access-to-the-projects-other-workspaces).
Prepare its submodules or filtered files with your usual Git commands. Hub never
deletes an attached worktree; remove it with `git worktree remove` when you finish.

Git comes from the manager's PATH, with its executable path/version recorded in
the intent. Git-specific inherited environment overrides and global/system Git
configuration are excluded. Repository configuration is read for capability checks;
hooks, fsmonitor and recursive submodule operations are disabled. A Git subprocess
has a 30-second deadline and retains at most 4 MiB per output stream. Failed
commands report their exit status, operation, working directory and up to 1,024
characters of stderr on one line. Standard output is omitted. The stable error
code identifies the failed boundary.
Wrapped provider errors and saved operation failures share an 8,192-character
message limit, including context, so persistence does not shorten the provider's
bounded diagnostic further. Status retains that saved message online and offline.
Git must already be installed. Remote bases are fetched during creation; Hub
does not clone the repository or install Git.

Receipts protect cooperative ownership and let Hub settle interrupted work. They
do not promise hostile same-user filesystem containment, power-loss durability
or application/runtime isolation. [Workspace storage](workspaces.md) describes the
project state, bounds and manager lifecycle.

## Gate worktrees

Use Hub for workspace/runtime management in an initialized Gate worktree. Gate owns
repository policy in `gate.yml` and metadata under `.gate/`; Hub owns the project
configuration in `hub.yml` and optional `hub.local.yml`. Keep the installed `gate`
executable on PATH. The provider uses Gate's `worktree add`, `worktree list`,
`worktree status`, `worktree remove`, `status`, `remote show` and `explain --stdin` JSON
interfaces. Operations refuse when the installed Gate lacks a required command
or report field; branch cleanup and write-guard setup require public Git entry
paths, and branch cleanup also requires branch-creation provenance.

Hub records each repository's source directory and Git metadata by path at
creation and uses them for runtime checks and branch cleanup, preserving branch
ownership. After a `gate rename` changes the reported repository names, Hub
follows a repository whose source is still at its recorded path, or, in a
workspace of one repository, whose Git metadata still registers the
workspace's worktree. Otherwise runtime checks and cleanup refuse with
`gate_changed`; the checkout is preserved, so inspect it with Gate. A missing
source refuses cleanup.

Each Gate CLI call has a 60-minute deadline, which ends only a call that hangs.
Hub checks and removes separate ready Gate worktrees in parallel. When a
writer needs exclusive access to the project or the selected checkout is
busy, Hub reports `gate_source_busy` for the affected workspace. Retry it
after the writer finishes. Older Gate versions may wait for their own
lease timeout before reporting contention. If one scan needs exclusive
access, Hub can check busy workspaces once more after the other scans end.
It only does this when Gate can respond without queueing.

A `gate_timeout` error names the Gate CLI operation and reports the elapsed time.
When checking a remote times out, it also names the repository; that check only
reads settings, so repeat the command. If the removal
preview times out before Hub records an operation, retry the preview. If
confirmed deletion times out, inspect the saved operation with
`hub operation show ID`, then repeat the removal and confirm it with the same
digest to continue the same confirmed removal. Gate may have renamed the checkout
before deleting its copied dependencies, so an absent checkout path alone does
not prove completion.

In the main worktree's `hub.yml`, select the checkout provider:

```yaml
version: 2
checkout:
  provider: gate
services: {}
commands: {}
```

Run from the Gate main worktree:

```sh
hub workspace create feature
hub workspace show -w feature
hub workspace attach main . --provider gate
hub workspace attach existing /path/to/existing-gate-worktree --provider gate
```

Creation makes one combined checkout beside the main worktree, retaining its
independent repositories. It reuses an unoccupied local workspace branch where it
exists and creates it from the configured or remote default base where absent.
Each repository independently selects its remote and branch. Occupied branches refuse;
Hub never resets them. You can attach the Gate main checkout or a ready linked
worktree. Either attachment stays borrowed, so removing its Hub workspace
registration preserves the checkout and its branches. For a linked worktree, the
removal review shows the `gate worktree remove` command that deletes it, unless
you keep the checkout with `--keep checkout`. Run that
command after removing the workspace; Gate reviews the deletion and asks for its
own confirmation.
An initialized Gate worktree without `hub.yml` also selects this provider.
Use `--provider gate` to select it explicitly, or `hub init --provider gate`
to create a `hub.yml`. The project configuration's provider and an explicit flag take precedence
over automatic detection.

Use `checkout.bases` for repository-specific integration defaults:

```yaml
checkout:
  provider: gate
  bases:
    a: {remote: upstream, branch: develop}
    b: {remote: origin, branch: main}
```

To review selected repository revisions, use `--repo-from REPOSITORY=REVISION`
(repeat for multiple repositories). Omitted repositories use their integration
defaults; exact remote branches are fetched unless `--no-fetch` is selected.
Gate's `status --entries-only` must expose each repository's public `git_entry`; upgrade Gate when
Hub reports that capability missing.
Before fresh queries or fetches, Hub asks Gate to verify the remote's accepted
binding against Git configuration. Resolve binding refusals through Gate.
Explicit `--no-fetch` selects cached refs without contacting the remote.

```sh
hub workspace create review --provider gate --repo-from a=origin/review
```

Unselected repositories use their integration defaults. The selected trees must
have compatible committed Gate policy. Hub pins the selected revisions before
journaling acceptance, then Gate retains those exact commits in its native plan.
Source staged/dirty files stay
untouched. A failed preparation retains its evidence; resolve the reported issue
and run the `retry_command` from `hub workspace show -w WORKSPACE` to
[retry the recorded creation](#retry-a-blocked-creation). Ordinary retries reuse
their pinned commits without fetching. An explicit revised selection can fetch.
`--repo-from` conflicts with `--from` and `--existing-branch`. Pass `--branch`
with it instead: Gate uses that branch where it already exists and creates it in
the other repositories.

To place new workspaces inside the main worktree, add `location: gate` under `checkout`.
This selects a direct child of the real `.gate/worktrees` directory. Other
descendants of the main worktree, symlinked containers and existing destinations refuse.
Hub checks `gate worktree add --help` for this layout before reserving the
checkout. Upgrade Gate if Hub reports that `.gate/worktrees` is unsupported,
or use `--path` to select a sibling destination.

The same [copy configuration](#copy-dependencies-and-local-files-into-new-workspaces)
applies. Gate checks repository ownership and ignore rules in both source and
destination: a listed path can be copied when it has no owning repository or
every owner ignores it. Confirmed cleanup refuses
tracked and non-ignored untracked work, retains source work, and previews unowned
paths it will delete. Gate's removal preview determines which unowned paths are
listed; Hub does not send it copy patterns. Missing or interrupted preparations
use Gate's own worktree records for cleanup. Attached Gate checkouts refuse
checkout deletion.

Removal deletes the workspace's branch in each repository where it is merged and
unused. Hub must have retained the source Git identities and branch provenance
when it accepted the checkout. If it cannot verify those identities, it keeps the
branches and refuses branch deletion.

Remove a Gate checkout that belongs to a Hub workspace with `hub workspace remove`,
not `gate worktree remove`, so Hub's record, branches and data go with it. Gate's
repository commands remain available through `gate`; Hub exposes workspace and
runtime commands. See [Remove workspaces](workspaces.md#remove-workspaces-and-reset-data).
