# Hook refusal codes

Look up the exact code shown in a native hook refusal. Start with
`shield doctor` in the affected project when the message points to
registration, policy state, or storage. From a connected agent, use
the corresponding Shield MCP tools and follow the reported recovery action.

The message you see starts with the version of Shield that decided the request, such as
`Shield 0.95.0: denied.` If that isn't the version you expect, see
[the agent still uses the previous Shield](troubleshooting.md#the-agent-still-uses-the-previous-shield).

## Requests and permissions

### `policy-deny`

Active policy denied the request. Inspect the recorded request and its matching
rule in [history](troubleshooting.md#the-request-was-allowed-or-blocked-unexpectedly).
Use Shield's reviewed policy workflow for an intended permission change. In a
project with legacy policy, you can also
[allow only this request](project-review.md#allowing-one-blocked-request) when
the agent asks.

When a rule needed a check that Shield couldn't complete, the message says which
command it was for. The agent also gets the name of the check and the history
entry to inspect with `history_show`. If the decision wasn't recorded, for
example because history is off, the agent is told so and corrects the request
from the check's name.

### `unsupported-shell`

Shield could not verify file effects in the submitted shell dialect. Check the
shell and command form in the [shell analysis guide](policy-rules.md#understand-wrappers-and-shell-commands).
Use a supported file tool for a file operation or have the operator perform it.
In PowerShell and cmd, this also covers scripts and other code that no rule trusts; see
[failure boundary and coverage](claude-project.md#failure-boundary-and-coverage).

### `unsupported-operation`

Shield withheld a tool outside the integration's supported operations. Check
the [agent's coverage](introduction.md#supported-agents) and choose an operation
the integration supports.

### `invalid-context`

The working directory was unavailable or outside the project's permitted
context. Check that the directory exists and that the project's access settings
cover it. An external shell working directory needs write access. Review new
access through [project policy](project-review.md).

If the message says the working directory no longer exists, the session's folder
was deleted, for example with the worktree it was in. Start the command with
`cd` to an existing absolute folder, such as `cd /work/acme && git status`. File
tools, web tools and MCP tools still work in that state.

If the message says the directory is in a separate Shield project inside this
one, the folder has its own `.shield` configuration. This is common for a Git or
Gate worktree kept inside the project. Shield doesn't stretch this session's
policy over it. Claude Code is the exception: while the policy is on and valid,
its Bash, file, web and MCP tools keep the starting project's policy as the
working folder moves. Choose the first route that fits:

- Run the command from the project's root and name the files by path, such as
  `cat worktrees/feature/README.md`.
- Start the agent in that folder. Run `shield setup` there first if the folder
  isn't set up.
- Create worktrees with `hub workspace create`. Shield recognizes them as part
  of the project. It doesn't recognize a folder registered with
  `hub workspace attach`.
- Add the folder as a [write access path](project-review.md#additional-access-paths).
  Read access lets file, web and MCP tools work from the folder, but not
  commands.

### `invalid-input`

Shield could not parse or validate the tool input. Check the tool's argument
names and types and correct the request before retrying. For a shell command
Shield can't parse, the refusal names the mistake. For example:

> Shield 0.95.0: refused. Shield could not check this command: unfinished backtick
> substitution (invalid-input).

A backtick inside double quotes starts a command substitution. Put a pattern
that contains one in single quotes.

### `invalid-host-input`

The hook received invalid data from the agent host. Check the
[agent integration](introduction.md#supported-agents) and the hook configuration
if the ordinary tool arguments are valid.

### `invalid-host-event`

The hook could not validate the event supplied by the host. Check that the
installed callback belongs to the right event in the supported
[agent integration](introduction.md#supported-agents).

### `operator-cli`

The request ran a `shield` command that changes settings, policy,
registration or approvals, or started a separate Shield MCP server. An agent
can prepare a
[reviewed change through MCP](project-mcp.md#proposals-and-operator-review),
or you can run the command from your terminal. Read-only commands such as
`shield status`, `shield doctor`, `shield rule list` and any `--dry-run` run
from an agent's shell like any other program.

## Project state and runtime

When Shield cannot read or write its own state, the refusal names the step that
failed and the cause, then the fix. For example:

> Shield 0.95.0: refused. Shield could not load its project state: the disk is full.
> Free disk space, then retry (runtime-unavailable).

A full disk, an exceeded storage quota, a read-only file system or missing
access to the project's `.shield` folder is outside Shield: fix it, then retry
the request. The agent reports it to you rather than changing those files. The request
is refused until then, and `shield doctor` reports the same problem as its
`state_storage` check. When the refusal names no cause, run `shield doctor`.

### `runtime-busy`

A writer holds a state lock. [Check for concurrent updates](troubleshooting.md#shield-says-state-is-briefly-locked)
and retry after the writer finishes.

### `runtime-unavailable`

Shield could not load runtime state or confirm the current policy. Follow the
cause the refusal names; otherwise run `shield doctor` in the affected project
and follow its recovery instructions. Preserve the project's state files.

### `policy-changed`

Policy changed, or a rule expired, during the check. Retry the identical request
to evaluate it against current policy.

### `handoff-failed`

Shield could not verify authorization at handoff. The refusal names the step
that failed, such as reading the agent mode settings, checking a read
approval or checking session grants, and its cause when known. Follow that
cause; otherwise run `shield doctor` and resolve the reported problem before
retrying.

### `mcp-binding-changed`

Shield could not verify the configuration of a bound MCP server. The refusal
names the alias and what it found:

- **Missing from a project file**, such as `.mcp.json`: review Shield setup to
  restore it.
- **Not the reviewed connection**, with the names of the settings that
  differ, such as `url` or `args`: use the `doctor` MCP tool. It says whether
  setup can update the entry or someone must resolve it first.
- **Also defined in another scope the agent reads**, such as the user scope of
  Claude Code's `.claude.json` or the user's Codex `config.toml`: the agent may
  use that server instead, so rename or remove that definition.

Calls to other MCP servers that still match their reviewed settings keep
working.

Claude Code loads MCP servers from the folder the session started in, so a
`cd` elsewhere, such as into one of the project's Hub workspaces, doesn't
affect MCP calls. When the refusal says the agent's working directory is
outside the bound project, the host didn't report that session folder: change
back to the project folder and retry. Doctor has nothing to repair for it.

### `project-changed`

Shield could not verify the original project context at handoff. Check
`shield status` in the intended checkout. If the project moved, follow
[project recovery](troubleshooting.md#the-project-was-moved-or-copied).

### `compiled-cache-unavailable`

Shield could not use its compiled policy folder. Follow
[compiled cache recovery](troubleshooting.md#the-compiled-policy-cache-cannot-load)
before retrying the original request.

### `protection-failure`

Shield could not verify the hook's project state. When the refusal names a
cause, such as a full disk, fix it and retry. Otherwise inspect `shield doctor`
or `shield status`, then follow the reported
[integration repair](troubleshooting.md#the-agent-does-not-seem-to-use-shield).
Preserve the project's state files.

## Files and Git

### `protected-access`

The request reached protected policy, runtime state, cache, or agent
configuration. Use [the reviewed project workflows](project-review.md) to
inspect or change the relevant settings.

### `cwd-unresolved`

A shell redirect names a relative or unresolved path at a point where Shield
could not resolve the shell's working folder, so its target is unknown. For
example, after `;` following a `cd` into a folder that does not exist, after a
`cd` into a missing folder outside the project, `cd -` without a
known previous folder, `cd` through `CDPATH`, or a `cd` after a command that may
have moved or linked folders. Use an absolute literal path, or create the folder
in an earlier command. A `cd` into a folder that only an earlier `mkdir` in the
same command creates, such as
`mkdir -p /tmp/acme && cd /tmp/acme && echo hi > t.sh`, resolves and is checked
like any other write. A folder that `cd` has already reached stays known after
later commands that may change files, so
`cd /tmp/acme && acme build && echo hi > t.sh` writes to `/tmp/acme/t.sh`
and is checked there.

### `sensitive-read`

The request includes settings that may contain credentials, so a person must
approve the read. A refusal means this hook could not ask for that approval. Use Shield's `status` or `doctor` for
integration information. If inspection of the file is essential, have the
operator inspect it directly.

### `project-read-denied`

The request can read content covered by the project's
[read exclusions](project-review.md#additional-access-paths). Use a request
whose scope leaves that content out. When Shield can't tell what a command
reads, it refuses it and names one excluded path the command may reach; name the
files to read instead. To let agents read excluded content, change
`access_paths.deny_read` in the project's
[configuration](policy-files.md#where-the-configuration-lives), in `config.yml`
or `config.local.yml`.

### `project-write-denied`

The request would change or remove a file covered by the project's
[write exclusions](project-review.md#additional-access-paths). Make the change
yourself. To let agents make it, change `access_paths.deny_write` in the
project's [configuration](policy-files.md#where-the-configuration-lives), in
`config.yml` or `config.local.yml`.

### `policy-file-unknown`

The Git operation would change a file Shield protects, or Shield could not
establish whether it would. Check the named paths and the
intended operation. Use the exact approval form if Shield offers it, or use the
[policy review workflow](project-review.md) for a policy edit.

This check applies even when a rule allows the command, so a new rule or pack
doesn't lift it. A `git pull` can be split into a form Shield can check: run
`git fetch` on its own, and when it finishes, run `git merge --ff-only` or
`git rebase` as a separate command.

With explicit access, Shield can check a single [saved text patch](project-review.md#applying-a-saved-git-patch)
when you run `git apply path/to/file.patch` on its own at the worktree root.
If Git cannot list all the files the patch will change, Shield asks for review.

### `git-stash-paths-unverified`

Shield could not verify the stash path selection. Check where Git gets the
pathspecs and which files the operation would include. Preserve the intended
snapshot scope and follow the hook's guidance for a supported literal selection.

### `git-stash-index-unverified`

Git can include the staged index in a stash with pathspecs. Shield could not
verify that protected index entries were unchanged. Preserve the existing
staging and ask the operator to inspect the index before proceeding.
