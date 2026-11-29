---
name: workspace-progress
description: Resume, checkpoint or finish a saved Hub task.
---

# Continue and checkpoint workspace work

## Recover the working context

Call `task_show` with section: summary first when starting or resuming a saved
task, including a request to fix its PR. Omit project and workspace for the
current checkout. Use the saved goal, description, checks and notes as input to
the requested work. Use `task_step_next` when choosing the next step.

Read more only when needed. The summary names the tool or task section with
the rest. Follow `next_cursor` with the same selectors and filters for more
results. On `invalid_cursor`, restart the read and reconcile current work.

Reconcile the saved task and the latest notes with the user's latest
instructions, current code and relevant execution results before continuing. A
note is context, not proof its assumptions still hold. Ask only about a material
ambiguity that the available context cannot resolve. Reading a task does not
authorize starting it when the user only requested inspection.

Keep the existing steps when they still fit. A small task can use its goal and
checks without adding steps. For larger work, update only the steps,
prerequisites or checks needed to represent the requested work. External plugin
tasks remain externally owned. Use `plugin_context_show` for references and
pass `artifact` with a listed path when the work needs its text.

## Save meaningful progress

Checkpoint at a meaningful result, obstacle or session boundary, rather than
writing a log of every tool call. Use `task_step_update` for step progress and
`task_note_add` for a decision, obstacle or next action the next session needs.
A prerequisite belongs in the step's dependency edges, not in a note.

Use the task revision returned by the read or latest change. On a revision
conflict, reread and reconcile other edits before retrying. Use `task_import`
with a change list when related edits should succeed together; a checkpoint need
not be many calls.

When a task change needs review, use its preview tool, such as
`task_import_preview`. Pass `inspect` only to read a selected change or prior
record. Apply the reviewed input with the same revision and `preview_digest`.

Record the checks you actually ran with `task_check_update`, giving
`add_evidence` entries a summary and, when useful, the execution, operation, URL
or project path that shows the result. `plugin_check` runs a finite Hub command
and records its result on a check for you. Distinguish passed, failed and
unexecuted checks. Recording evidence executes nothing; an accepted run or
successful service startup does not establish that the requested behavior
passed. Preserve remaining verification gaps explicitly.

## Finish or leave the next session ready

Assess the requested outcome against its checks, steps and prerequisites. Mark a
check met or a step done only for results supported by the work; do not waive
checks merely to finish. When a reopened prerequisite leaves done steps waiting,
decide whether they need reopening. Finished steps do not automatically complete
the task: use `task_update` when the task's requested outcome is established.

For unfinished work, add a note with `task_note_add` saying what was done, the
concrete next action and the obstacle or verification gap that changes what the
next session should do. The latest notes appear in the task summary, so a new
note supersedes stale ones; remove or edit a note that would send the next
session to repeat finished work. Do not mark blocked work complete or reopen
completed work merely because another session begins.

A note messages no agent and moves no session. Checkpointing or completion
does not imply starting another agent, committing or pushing code, stopping
services or deleting the workspace. Report the actual outcome and any remaining
work within the user's requested scope.
