# Use Spec Kit in a Hub workspace

The optional [`speckit` plugin](README.md) connects Spec Kit specifications, plans
and tasks to a workspace. Its adapter reads Spec Kit artifacts,
launches native tools and tracks explicit workflows with the selected feature context. Spec Kit keeps
its files and process; Hub keeps the checkout, application services and workspace
content. Hub works without Spec Kit or any enabled plugin.

- [Bind an existing feature](#discover-enable-and-bind) to the workspace.
- [Prepare an agent launch](#prepare-or-launch-an-agent) or
  [run and resume a workflow](#run-resume-and-recover-workflows).
- [Review MCP and compatibility](#mcp-and-compatibility) for the installed adapter.

## Discover, enable and bind

Start in a Hub project with an existing registered workspace named `api`, whose
checkout contains a Spec Kit project and `specs/001-api/spec.md`. Use
[workspace creation](../checkouts.md) or [attachment](../workspaces.md) to register it.
Install and initialize Spec Kit independently; plugin enablement installs nothing.

```sh
hub plugin list --workspace api
hub plugin show speckit --workspace api
hub plugin enable speckit
hub task show --section summary --workspace api
```

Detection reads markers without running tools or changing configuration.
Enablement writes `.hub/plugins/speckit.yml` in the selected Hub project's root;
it starts no agent or service. `show` lists external features when enabled.
Without `--workspace`, discovery inspects the Hub project root. `--root PATH`
inspects an explicitly selected member root; it does not enable it.

Read the current task revision, then bind the feature. This example assumes
the returned revision is zero; substitute the actual revision:

```sh
hub plugin binding add speckit specs/001-api --workspace api --if-revision 0
hub plugin context show speckit --workspace api
```

The binding returns its stable ID and the new task revision. Context lists
artifact paths, short excerpts, byte counts, digests and any launch conflicts. It treats Spec
Kit task state as external information; a checked Spec Kit task does not meet a
Hub check or create an editable Hub step. Task summaries include binding
references. Read one artifact by its listed path:

```sh
hub plugin context show speckit --workspace api --artifact specs/001-api/spec.md --json
```

Follow `artifact.next_offset` with `--offset` until it is null. A nonzero offset
requires `--if-digest DIGEST` using the preceding result's context digest. For
MCP, use `plugin_context_show` with `artifact`, `offset` and
`if_digest`.

Several bindings can coexist. Select one with `--binding ID` when reading context
or preparing a launch; Hub refuses ambiguity. The adapter requires `spec.md` and
reads available `plan.md`, `tasks.md`, `research.md`, `data-model.md` and
`quickstart.md`. Missing optional files are omitted. Hub accepts regular UTF-8
artifacts up to 512 KiB each and returns at most 16 KiB of text per read.
Artifact reads accept only listed paths within the bound feature.

## Prepare or launch an agent

Native launch preparation reads installed Bash, Python or PowerShell context
resolvers for the explicit
project-root, feature-directory and no-persist environment interfaces listed
below. Customized scripts and publisher upgrades can use the same interface;
Hub requires no particular release or script fingerprint. Discovery looks for
supported environment-variable accesses; names appearing only in comments do not
enable launch. This is a static interface hint. Discovery executes
nothing and does not verify the executable or every extension's behavior.
Installations without those context interfaces can still supply artifact context.
If `common.sh` is present, it must support those interfaces itself. Unreadable,
linked or oversized optional resolvers do not prevent artifact discovery.

```sh
hub plugin prepare speckit --workspace api -- codex
hub plugin launch speckit --workspace api -- codex
```

`prepare` returns literal arguments, environment and a copyable `terminal_command`;
it runs nothing. The digest covers all of the bound artifacts, including their
full contents. The handoff includes that digest and refuses
changed inputs when used later. `launch` runs the selected native program through
Hub's existing workspace shell on Unix. The terminal runs in the workspace
checkout and retains Hub's ordinary shell ownership and exit behavior.

The adapter supplies the selected tool root and feature through
`SPECIFY_INIT_DIR`, `SPECIFY_FEATURE_DIRECTORY`, `SPECIFY_FEATURE` and
`SPECIFY_FEATURE_NO_PERSIST=1`. It replaces inherited feature selections and
does not rewrite `.specify/feature.json`. To require a previously inspected
snapshot, pass `--if-digest DIGEST` to `prepare` or `launch`.

If Spec Kit's Git extension has active branch-creation/initialization hooks, or
its hook configuration cannot be established, launch refuses with
`plugin_conflict`. Inspect its configuration and coordinate those hooks with
Hub's managed checkout before retrying. Disabling the conflicting hooks leaves
the installed extension and its artifacts intact. Hub does not edit Spec Kit's
settings or native agent skill files.

## Run, resume and recover workflows

Hub uses Spec Kit's `workflow run`, `resume` and `status` JSON interface and
validates the returned run identity and status. Recorded acceptance used 1.3.1.
Select an installed workflow ID or a YAML file relative to the bound tool root.
The executable defaults to `specify`; select an isolated installation with a
private option when needed:

```sh
hub plugin enable speckit --local --option executable=/path/to/specify
hub plugin workflow run speckit review --workspace api --request-id 11111111111111111111111111111111 --dry-run
hub plugin workflow run speckit review --workspace api --request-id 11111111111111111111111111111111
hub plugin workflow list --workspace api
hub plugin workflow show 11111111111111111111111111111111 --workspace api
```

Use a fresh 32-digit lowercase hexadecimal request ID for each new attempt. A
retry with the same ID and inputs returns its receipt and never reruns accepted
effects. Changing the inputs under that ID refuses. `--if-digest DIGEST` requires
the inspected feature snapshot; `--timeout-ms` bounds the attempt (default ten
minutes, maximum one hour). Execution uses the existing foreground Hub owner;
ending the caller releases that execution. Workflow shell steps and agent turns
remain Spec Kit's responsibility, including their dependencies and credentials.

A paused gate retains Spec Kit's message and choices. Hub does not approve it.
After reviewing the gate, resume its exact external run as a new attempt with
explicit native inputs, for example:

```sh
hub plugin workflow resume 11111111111111111111111111111111 --workspace api --request-id 22222222222222222222222222222222 --input verdict=approve
```

The input name and value are defined by the selected workflow. Failed runs can
also resume through Spec Kit; aborted runs cannot. Resume the latest attempt
for that external run; an older paused receipt cannot start another branch.
An interrupted attempt or
unreadable outcome becomes `unknown`, never an inferred success. Reconcile its
runtime receipt and native status before deciding what to do next:

```sh
hub plugin workflow reconcile 11111111111111111111111111111111 --workspace api
```

If the original output lost the native run identity, inspect Spec Kit's retained
runs and pass its exact ID with `--external-run ID`. Hub cannot safely infer a
newly created run. Reconciliation works after disablement and never replays the
workflow. `workflow abandon ID --workspace api --reason TEXT` acknowledges a
stopped unresolved receipt; it deletes no artifacts and cancels no external run.
Completed, paused, failed and aborted outcomes cannot be abandoned.

MCP workflow run/resume asks for confirmation with the resolved program and
arguments. If the selected program or feature context changes before acceptance,
Hub refuses the stale review. A dry run starts no process and needs no confirmation.

To run a finite named [Hub command](../processes.md) and record its result as
evidence on a [task check](../task.md#checks-and-evidence), use:

```sh
hub plugin check speckit verify --check CHECK_ID --workspace api --request-id 33333333333333333333333333333333 --workflow-operation 11111111111111111111111111111111
```

The outcome and an evidence entry on that check (the command and its exit
status, linked to the execution) are saved together; you need no task revision.
The check must belong to open work: a check of a done step, or of a complete or
cancelled task, refuses before the command runs. The related workflow is optional
and must use the same feature binding. Retries return the same receipt and never
add the evidence twice. A plugin check never marks the check met or completes the
task; record that decision with `hub task check update`. Failed, aborted and
unknown operation outcomes return a nonzero CLI status with a retained receipt.

## Member projects and developer overrides

For a Spec Kit project in `apps/api`, explicitly enable and bind that root:

```sh
hub plugin enable speckit --root apps/api
hub plugin binding add speckit specs/001-api --root apps/api --workspace api --if-revision 1
```

The revision is illustrative; read the current one first. Repeat `--root` when
several roots should be enabled. Each root is relative to the selected workspace
checkout, so independent checkouts receive their own feature environment.

Shared configuration has this strict shape:

```yaml
schema_version: 1
plugin: speckit
enabled: true
roots:
  - apps/api
options:
  executable: specify
```

`--local` on `enable` or `disable` writes a complete private selection to
`.hub/local/plugins/speckit.yml`. It overrides the shared selection; shared
changes do not copy private roots into committed configuration.
Spec Kit accepts only the literal `executable` option; it is one program path,
not a shell command. Keep host-specific paths in private selections.

```sh
hub plugin disable speckit --local
hub plugin reset speckit
```

Disabling blocks new context/launch operations while retaining bindings,
artifacts and running processes. Reset removes only the developer's override
and restores shared intent. Configuration commands accept `--dry-run`.

To remove a binding, use `hub plugin binding remove ID --workspace api --if-revision REV`.
Binding edits support the same `--dry-run`, `--preview-digest` and `--request-id`
options as [task changes](../task.md#change-lists-and-retries).
Bindings follow the task's retention and forgetting; they are excluded from task
export and import, which cannot grant authority in another checkout.
Operation snapshots and expired request IDs are also excluded. Up to eight
unsettled operations and 32 settled receipts are retained, with additional byte
bounds; unsettled effects are never retired to make space. Recently retired IDs
refuse reuse. Inspect the native tool before using a new ID after retention.

## MCP and compatibility

Agents use `plugin_list`, `plugin_show`, `plugin_enable`, `plugin_disable`,
`plugin_reset`, `plugin_binding_add`, `plugin_binding_remove`, `plugin_context_show` and
`plugin_prepare` through the same service as the CLI. MCP preparation returns a
terminal handoff for interactive agents; it starts no agent turn.
`plugin_workflow_run`, `plugin_workflow_resume`, `plugin_workflow_list`,
`plugin_workflow_show`, `plugin_workflow_reconcile`, `plugin_workflow_abandon` and
`plugin_check` expose the explicit operation lifecycle through the same core.

The plugin registry is compiled into Hub; project markers do not load executable
plugins or install packages. Spec Kit is the first production adapter. Explicit
feature context supports Git, directory and Gate checkout providers on Unix;
it does not require branch-name inference. Real Claude/Codex model invocation,
managed Git/Gate acceptance and cross-platform acceptance are separate from the
focused native workflow fixtures. Customized scripts or extensions need their
own compatibility evidence.
