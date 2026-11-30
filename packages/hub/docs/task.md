# The workspace task

Every Hub workspace has one task. Use its goal and description to explain
the work, steps to track the plan, checks to record what success looks like,
and notes to hand off context. Reading or editing the task starts no agent,
service, or command.

- [Set the goal at workspace creation](#create-a-workspace-with-its-task).
- [Change an existing task](#edit-at-the-revision-you-read) or
  [record checks and evidence](#checks-and-evidence).
- [Record a preview check](#record-a-preview-check) to see a complete example.
- [Complete or reopen a task](#complete-cancel-and-reopen-the-task).

Task commands select a workspace with `-w, --workspace WORKSPACE` (an ID, an
unambiguous name or `project#name`). Without it they use the workspace whose
checkout contains the current directory.

## Create a workspace with its task

```sh
hub workspace create api --from HEAD --goal 'Verify the API health endpoint' --check 'GET /health returns 200'
hub task show --section summary -w 'acme#api'
```

Run these from a Git project with at least one commit. Use your project
folder’s name in place of `acme` or select the workspace by its
unambiguous name. The summary shows the saved goal and the pending check.

`workspace attach` accepts the same initial task options. `--goal-file` reads
UTF-8 goal text, `--priority` accepts `low`, `normal`, `high` or `urgent`,
comma-separated `--labels` adds labels and each `--check` adds a task-level
check. The initial task is frozen with the registration request: retrying it
does not replace edits made later.

## Edit at the revision you read

Every read returns the task's `revision`. Each change requires `--if-revision`
with the revision you read. Use the returned revision for your next edit.
If a concurrent change causes `task_conflict`, read again, reconcile your
edit with the new task, and retry at that revision. The examples below use
illustrative revisions.

```sh
hub task update -w 'acme#api' --if-revision 1 --work-status active
hub task step add -w 'acme#api' --if-revision 2 --title 'Inspect the API response'
hub task step list -w 'acme#api'
```

`hub task update` sets `--goal` (or `--goal-file`, or `--clear-goal`),
`--description` (or `--description-file`; an empty string clears it),
`--priority`, `--labels` (an exact replacement), `--work-status`, `--reason` and
`--result`. Omitted fields stay unchanged.

## Steps

Use the returned step ID with `task step update STEP` or `task step remove STEP`.

- `--parent ID` nests a step; `--top-level` moves it back to the top level.
- `--depends-on ID,ID` replaces its prerequisites. A parent's prerequisites
  also apply to every step inside it.
- `--before ID`, `--after ID` or `--position first|last` orders siblings.
- `--fields-json` supplies structured values, such as
  `'{"depends_on":[]}'` to clear prerequisites.

Step status is `todo`, `in_progress`, `done` or `cancelled`. Starting a step
needs every prerequisite done; a cancelled prerequisite does not count. Completing
a step also needs its children finished and its checks met or waived; a step
without checks needs a `--result` saying what was achieved. Cancelling, reopening
a finished step, or returning one in progress to `todo` needs a `--reason`.
Cycles, including ones created through nesting, refuse.

Editing a done step's description, prerequisites or checks, or adding a step
inside it, requires reopening that step in the same change. Its title and order
can change without reopening.

Reopening a done prerequisite changes nothing else: steps that depend on it keep
their status, results and evidence. `task step list` and `task step next` show
which done steps now wait for a prerequisite that is no longer done, and an
in-progress dependent appears as obstructed; decide whether to reopen them.

## Checks and evidence

A check is a "done when" condition of the task, or of one step with `--step ID`.

```sh
hub task check add -w 'acme#api' --if-revision 3 --step STEP --text 'Unit tests pass'
hub task check update CHECK -w 'acme#api' --if-revision 4 --state met \
  --evidence 'cargo test passed' --evidence-execution EXECUTION_ID
```

State is `pending`, `met` or `waived`. Met needs a `--result` or at least one
evidence entry; waived needs a `--reason`. `task check update` records the state,
result and evidence in one revision. Each evidence entry has a summary and at
most one reference: `--evidence-url` (http or https, without credentials),
`--evidence-path` (relative to the project), `--evidence-execution` or
`--evidence-operation`. Recording evidence runs nothing, and Hub never treats a
recorded claim as verified. `--remove-evidence EVIDENCE` removes an entry; use
`--fields-json '{"add_evidence":[...]}'` to add several at once.

Editing a check's text returns it to `pending`. A check's scope cannot change;
remove it and add a new one. Changing a check of a done step, or its evidence,
requires reopening that step. Changing the goal or description leaves checks as
they are: return a check to `pending` yourself when the change invalidates it.

[`hub plugin check`](plugins/speckit.md) can run a finite Hub command and record
its result as evidence on a check; it never marks the check met.

### Record a preview check

Use the workspace from [Run your first service](run-a-service.md#try-a-command-that-depends-on-the-service).
Once `hub process run preview-check` has printed the page and exited
successfully, record that result on the task. Run these from the workspace
checkout.

1. Run `hub task show --section summary` and use its revision in the add
   command.

   ```sh
   hub task check add --if-revision REVISION --text 'Preview serves the Acme page'
   ```

2. Run `hub task show --section checks` to find the new check ID and current
   revision. Substitute those values for `CHECK_ID` and `REVISION`.

   ```sh
   hub task check update CHECK_ID --if-revision REVISION --state met \
     --evidence 'preview-check exited zero and printed Hello from this workspace'
   ```

3. Run `hub task show --section checks` again. The check should be `met`
   and show the evidence you recorded.

## Notes

```sh
hub task note add -w 'acme#api' --if-revision 5 --text 'Health endpoint responds. Next, check startup under load.' --related STEP
```

A note is plain text up to 16 KiB, with optional related step and check IDs.
Notes are listed newest first, and `task show --section summary` includes the
latest three, so an agent resuming the work sees where it stands. Notes can be
added, edited and removed on complete or cancelled tasks.

Agents in the workspace add their reports with `hub agent report`, and prompts
sent to an agent's terminal are recorded beside them. List both with
`hub task show --section messages`; see [Hear from an agent](agents.md#hear-from-an-agent).
You can't edit or import them.

## Complete, cancel and reopen the task

```sh
hub task show --section summary -w 'acme#api'
hub task update -w 'acme#api' --if-revision 6 --work-status complete --result 'API implementation verified'
hub workspace list --work-status complete
```

Work status is `planned`, `active`, `complete` or `cancelled`, separate from
runtime state: stopped services do not complete a task, and completing a task
stops nothing. Completing needs every step done or cancelled and every task-level
check met or waived; with no steps and no checks it needs a `--result`.
Cancelling needs a `--reason`. A complete or cancelled task is reopened with
`--work-status active` (or `planned`) and a `--reason`.

You can amend `--result` on a complete task without reopening it, for example to
record the final commit before
[closing the workspace](workspaces.md#close-a-workspace-from-inside-it). Hub keeps
its status and completion time and saves the previous result in history. Other
changes to a complete or cancelled task, except notes, labels and priority,
require reopening it in the same change.

`hub workspace list` shows separate `WORK STATUS`, `PROGRESS` and `RUNTIME`
columns. Progress counts done leaf steps against all leaf steps, for example
`2/5`; a task without steps shows `no steps`. Progress does not establish
completion.

## Change lists and retries

`hub task import --file changes.json` applies an ordered change list atomically:
an array of changes, or an object holding only `changes`. Each change names an
`op` (`update`, `step_add`, `step_update`, `step_remove`, `check_add`,
`check_update`, `check_remove`, `note_add`, `note_update` or `note_remove`) and
its `fields`. An addition can declare a `key`; later changes refer to it as
`@key`.

```json
[
  {"op":"step_add","key":"inspect","fields":{"title":"Inspect deployment"}},
  {"op":"step_add","key":"configure","fields":{"title":"Configure the server","depends_on":["@inspect"]}},
  {"op":"check_add","fields":{"scope":{"kind":"step","step_id":"@configure"},"text":"https://staging.example.com/health returns 200"}}
]
```

The whole list succeeds or changes nothing. The apply result maps each key to
its new ID. `--dry-run` validates without writing and summarizes the added,
changed and removed records. Use `--inspect change:0` to read the first proposed
change or `--inspect record:ID` to read one affected prior record. The equivalent
MCP preview argument is `inspect`. For a large item, concatenate the returned
JSON text pages, following `next_offset` with `--offset` or `offset`.

Keep the same input and `--if-revision` when inspecting or applying.
`--preview-digest DIGEST` binds the next call to the reviewed proposal. Give a change
that may be retried a fresh 32-character lowercase hexadecimal `--request-id`:
an identical retry returns the original outcome, and a changed one refuses.
Retry records are bounded; an expired request refuses with
`task_request_expired`, so read and reconcile before a new change. MCP clients
use `task_update_preview`, `task_import_preview` and the other `*_preview` tools for the same review.

## Read, export and import

`hub task step next` shows steps ready to start, parent steps whose own completion
is outstanding and obstructed work. It distinguishes a task with no steps, steps
that are all finished (task-level checks may still be pending), obstructed work
and a finished task. `hub task step next --all` covers every workspace in the
project, ordered by priority. `hub workspace list` accepts `--work-status`,
`--priority`, `--label`, `--obstructed` and `--runtime-state` filters.

`hub task show --section` accepts `summary`, `steps`, `checks` or `notes`.
Without a section, it shows the task's own fields. The summary reports the
existing manager's runtime state when available. In JSON, `runtime_observation`
is `live` for that reading and `saved` when `runtime_state` comes from the
committed workspace record. An incompatible manager or a build that lacks the
runtime query also yields a `saved` observation. A removed workspace reports
`removed` with a `saved` observation. Reading the summary starts no manager or
services.

`hub task history` returns bounded task edit history. Collections return pages
with `--limit` and `--cursor`. A cursor resumes after the last returned key.
Steps and checks use ID order. Notes are ordered by descending updated
revision and creation time, with ID as a tie-breaker.
See [paged results](pagination.md) for limits and cursor errors.

`hub task export --format json|markdown` returns one revision as text chunks.
`--output export.json` writes a complete file instead, refusing an existing file
unless `--overwrite` is given; readers of the old file keep its complete
contents. MCP export returns data and writes no file. To assemble an exchange
from pages, collect the `objects` strings in order, following `next_cursor`
until it is null; use `--json` when doing this programmatically.

`hub task import --file export.json --mode merge|replace` applies a JSON export
at `--if-revision`, with `--dry-run` to preview. IDs from another workspace are
remapped with their links. Both modes apply the export's step order. Merge keeps
the destination's goal, description, priority and labels when the export omits
them; `goal: null` clears the goal and empty values clear the others.
Replacement uses defaults for omitted fields and removes what the export does
not contain. The task's result and reason are copied even when the work status
matches. Ordinary rules still apply: an import cannot mark a check met without a
result or evidence, or change finished work without reopening it.

Exports leave out the workspace's [agents](agents.md), and imports never
change them.

The task survives application-data reset and stays readable after the workspace
is removed, by its exact ID. Forgetting a removed workspace deletes its task with
its history. Corrupt saved task data refuses inspection instead of being reset.
