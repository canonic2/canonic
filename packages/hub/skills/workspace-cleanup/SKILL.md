---
name: workspace-cleanup
description: Find completed, merged or stale workspaces to clean up, or remove a workspace the user selects.
---

# Clean up completed Hub workspaces

Use Hub to inspect and remove Hub-managed workspaces, including their Git or Gate
checkouts: a Gate worktree or any folder Hub created for a workspace is removed
with `workspace_remove`, never through Gate, Git or the filesystem. The one
exception is a checkout whose Hub project is gone for good, where commands refuse
with `project_missing`: if the user confirms that the project wasn't only moved,
remove it with Git or Gate. Use repository tools for standalone branches outside Hub
ownership. This workflow grants no additional deletion or process-stop authority.

## Remove a workspace the user selects

If your session works inside the checkout and Hub doesn't host it, move to the
main checkout first: deleting the folder leaves the session without a working
directory. The review lists other processes working there under `checkout_users`.
Tell the user about them before they confirm.

Call `workspace_remove` for the named workspace. The tool previews the exact
change and asks the user to confirm in the same call. Accept the user's statement
that the workspace is done. Hub checks ownership, branch preservation and other
blockers. Apply the user's resource choices and report what Hub removed and kept.
Borrowed checkouts and their branches stay automatically.
The review's Details command shows the full inventory. If the host cannot
confirm, give the user Hub's terminal command for the selected workspace and
options.
Use `workspace_remove_preview` when the user wants inspection alone. If Hub
reports an ambiguous selection, resolve it before removing anything.

If the user explicitly selects these workspaces for abandonment and authorizes
discarding their contents, assess ownership and live resources without requiring
proof of task completion or merge. Apply only the selected resource scope. An
explicit checkout discard does not by itself authorize losing unmerged commits.

A request to remove a workspace together with its branches selects the
workspace's local branches for deletion; do not keep one because its pull
request is still open. Hub deletes a branch whose commits exist elsewhere: the
source HEAD integrates them or a remote-tracking branch contains its tip. Remote
branches are a separate resource: deleting one closes its open pull or merge
request, so ask once before deleting it, then delete it with the repository's
own tools. Never hand a deletion the user requested back to them as a manual
step you could perform.

## Find workspaces to clean up within the requested project

Use the inventory and integration checks below when the user asks you to decide
which workspaces are ready for cleanup.

Use `status` to identify the caller's workspace and hosting execution, then
`workspace_list` with removed: true for the selected project. Keep exact workspace
IDs for later calls. Do not enumerate unrelated projects.
Follow the `next_cursor` of `workspace_list` with the same selectors and removed filter
until null before claiming a complete inventory. Status/show arrays preview at
most 16 records with totals and a named list tool; follow that tool's pages for
collections the assessment needs. `process_logs` continues by cursor in bytes
and reports `running`; one page is not a complete log.

Runtime state says nothing about the work. A stopped runtime, old timestamp,
clean checkout, missing upstream or commits preserved elsewhere does not establish
that work is complete or abandoned. A removed registration also retains resources
that may still matter.

Read `task_show` with section: summary for plausible candidates and inspect
relevant goals, unfinished steps, pending checks and latest notes. Preserve
explicitly active work. A task without steps or a default planned status
establishes no completion. A
recorded complete status is work evidence, not proof of branch integration.

### Establish completion and integration

Use `workspace_remove_preview` with the exact ID to inspect resources,
repository changes/remotes and blockers. Supply no other choices or request_id.
The assessment is read-only and its completion remains unknown; a successful
preview proves no work is finished.

Resolve the actual repository and intended integration target from configured
remotes and task/PR context, not folder names or the source's currently checked-out
branch. For each repository:

- When hosting tools are available, check the matching PR or merge request in the
  actual remote repository. Verify it was merged into the intended target and
  accounts for the current branch tip. Later commits or branch reuse need separate
  evidence. Closed without merging is not merged.
- With Git evidence, refresh relevant refs when available and verify the current
  tip is integrated into the intended target. Commits reachable on an arbitrary
  branch or tag only establish preservation. Ancestry alone may not recognize a
  squash or rebase merge; corroborate with hosting or equivalent content evidence
  rather than forcing deletion.
- For Gate checkouts, assess every participating repository. One merged branch
  does not establish completion of the whole workspace.

If evidence is unavailable, stale or contradictory, leave that candidate alone
and report what is unknown; continue assessing independent candidates. Do not
invent an age threshold for abandonment. Deleting unfinished or unmerged work
requires the user's explicit selection of that work for disposal and still must
respect Hub's guards. Do not mark work complete to make it a cleanup candidate.

## Choose what to keep and remove

For a workspace the user asked to remove, use Hub's normal removal defaults:
delete its managed checkout, eligible local branches, data, volumes and finished
command history, after exact host-user confirmation. Once those are gone, Hub
also forgets the removed-workspace record with its goal, plan, notes and agent
records.

Pass `keep` with checkout, branches, data or record for resources the user wants
preserved or excluded from the requested scope. Pass `keep: ["record"]` when the user
wants the task kept or its notes hold results recorded nowhere else. If the
assessment or task notes identify data that must be preserved or may contain
work that exists nowhere else, resolve that choice before requesting deletion
confirmation; keep the affected resource while it is unresolved. A merged
branch alone does not settle that choice. A branch Hub keeps is listed under
`kept_branches`; follow its `next_actions` only when the user asked to delete it.

When closing the workspace hosting this agent, save the final result as a
closing note with `task_note_add` first. Call `workspace_remove` with the
selected `keep` choices; the record is kept, and `forget` is refused from inside. When the response
returns `closing: true`, Hub has accepted closure for after this session exits.
Finish the response and end the session; Hub completes removal after exit
without another call. Automatic graceful agent exit is unavailable.
`allow_self_stop` permits immediate signaling after host-user confirmation and
may interrupt the final response. Never retry a refusal with that override
automatically. Read `workspace_show` by exact workspace ID to inspect `closure` if the
reply is lost; a pending close is not completed cleanup.

Hub drains the verified session family, including owned MCP servers and nested
commands, before removal. Independent sessions remain blockers. A blocked closure
keeps launch admission closed; inspect its reported blockers and relay what
clears them, or cancel its operation, before starting new work. Shared managers retain their independent owners.

Present concrete candidates with step progress, integration evidence, blockers and
the resources proposed for deletion. Preserve active work even when an earlier
PR was merged. If the requested scope depends on an unresolved decision, ask
about that candidate while continuing independent assessment.

Unpreserved (`branch_unmerged`), in-use and preexisting branches, and ones the workspace only
switched to (`branch_switched`), are kept automatically and
reported with a reason; that is not a partial removal. When the user asked for
branches to be removed and Hub keeps one as `branch_unmerged`, fetch the source
repository and remove the workspace again if its work may have been merged since
the last fetch. If Hub still keeps it, name the commits
that exist nowhere else and ask once whether to discard them. Do not keep everything as a workaround for a blocked
checkout deletion. A removed workspace stays selectable by exact ID, and a later
`workspace_remove` deletes what it kept.

When the user explicitly selects unfinished or uncommitted work for disposal,
add `discard_changes: true`. It permanently loses those files after host
confirmation; the default never discards. Do not restore files first or weaken
file protection to make deletion possible. An unavailable or timed-out
confirmation grants nothing; use the returned Hub terminal command.

Apply through `workspace_remove` and its exact host-user confirmation. If the
confirmed stop changed the inventory, preview again. Hub settles unsettled
records itself; for blocked cleanup, relay the reported cause to the user and
act only within the authorized scope. Do not stop another session or delete directly through Git/Gate or the
filesystem to bypass a Hub refusal. A hosting-service merge does not override
Hub's local branch checks, which use the source's current HEAD and local
remote-tracking branches: a branch the HEAD contains, or already holds through a
squash or rebase merge, is deleted, and so is one a remote-tracking branch
contains. Update the source to the merged target, or fetch, first. Report kept branches with their
reasons. A branch kept as branch_switched was checked out in the workspace, but
Git's reflog does not show it was created there; leave it unless the user asks
for it to be deleted. Branches Hub does not report are not evidence of workspace ownership.

When the user explicitly authorizes discarding unmerged branch commits, complete
provider checkout reconciliation first, then read `workspaces.md` for the Gate
branch disposal procedure. Gate's retained-branch result supplies the concrete
call; review its inventory before ordinary host confirmation.
`discard_changes` permits checkout-file loss; it does not force branch deletion.
Checked-out branches and other holders must still be released through their
own lifecycle. Do not use raw Git or filesystem deletion to bypass those guards.

Inspect outcomes before reporting success: distinguish registration removal,
checkout deletion, branch deletion, data clearing and record forgetting. Report
partial removal, kept resources and unknown effects. Reconcile cancellations
or lost replies before retrying; cancellation does not prove nothing happened.
