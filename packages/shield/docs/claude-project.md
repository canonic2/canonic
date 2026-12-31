# Connect Claude Code and Codex

Shield setup registers native hooks and MCP tools for a project. Hooks check
supported tool requests; MCP lets the agent inspect policy and propose changes.
For your first installation, follow [the setup guide](getting-started.md).

## Which part does what?

| Part | What you use it for |
| --- | --- |
| Native hooks | Check supported requests from the agent's ordinary tools against active policy. |
| Shield MCP tools | Let the agent inspect policy, read guides, evaluate diagnostic requests, and prepare reviewed changes. |
| Operator CLI | Initialize the project and confirm settings or policy changes yourself. |

After setup, restart and trust the agent so it loads both integrations.
Use `shield history list` to inspect recorded requests and completion.

Shield's generated MCP and hook entries use `shield` on PATH and `--project .`.
They contain no developer home or checkout path. Shield discovers the current
project when it starts, so moving or copying a checkout requires no location
approval. Reviewed policy reuse and temporary approval isolation are described in
[troubleshooting](troubleshooting.md#the-project-was-moved-or-copied).

## Install or repair an integration

Run `shield setup` from the project directory for first use or to repair saved
registrations. Use `shield setup --agent claude` or `shield setup --agent codex`
to choose an agent explicitly. Repeat `--agent` to select both. The review shows
the project, agents, and proposed access or configuration changes. Choose
**Inspect details** in the terminal review to see the exact changes.

For guided registration maintenance, run `shield mcp setup`. Choose **Install
or repair** or **Remove owned registrations**, mark the integrations with Space
on **Select agents**, then press Enter. Installation includes a **Tool permissions**
page. Confirm with **Apply reviewed changes** on **Apply MCP setup?**.
**Cancel** is highlighted by default. Unmarked agents keep their configuration.

Claude uses `.claude/settings.local.json` and `.mcp.json`. Codex uses
`.codex/hooks.json` and `.codex/config.toml`. Setup changes project settings.
Shield generates `.codex/rules/shield.rules` from the prefix declarations in
active Allow rules, including selected permission packs and custom rules.
Setup and reviewed policy changes reconcile the file in both policy schemas.
If a project already migrated and the file is missing, review and confirm
`shield mcp setup` for the installed integration, then restart Codex to load
the generated rules. Hub workspaces [follow what the main checkout
publishes](policy-rules.md#codex-prefix-rules). Until publication, the missing file grants no host access.
Shield still guards commands a running session may have cached permissions for.
Use the [publication opt-out](policy-files.md#stop-publishing-codex-prefixes)
to keep the projection absent.
Codex loads it only for a trusted project. Shield never replaces a file
at that path that it did not write; status and the change's result say to move
such a file aside.
`shield doctor` also reports a stale file and hand edits, and `shield mcp setup`
repairs them. Setup and policy reviews list the prefixes a change adds or
removes. See [Codex prefix rules](policy-rules.md#codex-prefix-rules) for what a
hand edit to the policy files updates on its own.

Other hook groups, MCP servers, plugins, settings and Codex rules files survive
installation and removal. Repeating setup creates one registration per agent.
Missing entries can be repaired by selecting the agent again. Edited owned
entries conflict; Shield preserves them and requires resolution. `shield mcp setup`
can also be driven in-session with `mcp_setup`: use `repair: true` and an
explicit Claude or Codex target to review reconciliation of conflicting Shield
hooks and its native MCP registration. The exact changes need confirmation;
unrelated hooks and servers are preserved. `shield mcp setup`
without `--agent` resumes a confirmed interrupted plan. `shield mcp setup --remove`
removes the agents you select, and with every agent selected removes all owned
registrations while preserving policy, approvals and history.

To prepare repair from another connected project, call `mcp_setup_preview` with an
absolute enrolled `project`, explicit `agents` and `repair: true`.
Call `mcp_setup` with the same selectors to request the exact host confirmation.
For example: `{"project":"/projects/acme","agents":["claude","codex"],"repair":true}`.
The review names the target project; ordinary tools remain bound to the original
connection. Relative paths, unenrolled targets, removal and pending-plan actions
cannot use this target selector. When Hub publishes the selected hooks, the same
call reviews repairs of Shield's own files for Hub, and `agents: ["hub"]` selects
them directly. Once those files are current, review the hooks' repair through Hub
setup with the same project, explicit agents and `repair_hooks: true`.

## Set up through Hub

In a Hub project, Shield can prepare the integration for Hub to publish to
the agents each developer selects.

```sh
shield setup --agent hub
hub setup
```

Setup requires the Hub configuration created by `hub setup`. It writes
two files.

- `.hub/mcp/shield.yml` is the shared definition. It names `shield` on PATH,
  includes the reviewed tool approvals and defines native hooks for Claude
  Code, Codex, Gemini and Antigravity. For a new definition, Shield also
  offers Copilot CLI and OpenCode hooks when Hub has those agents selected.
  Removing either optional hook from the shared definition keeps it out of
  future repairs. OpenCode uses a reference to Hub's bundled plugin.
  Native tool approvals apply to Claude
  Code and Codex. Google hosts keep their own permissions.
- `.hub/local/mcp/shield.yml` pins the Shield executable locally. Shield
  restricts the file to the owner and creates a private parent directory
  when needed.

Hub setup through Shield requires POSIX hook commands. Use direct agent
setup on Windows. Run `shield doctor` to check for missing or changed files,
then review repairs with `shield mcp setup --agent hub`. Shield preserves
unrecognized definitions. A fresh worktree can recognize a committed
definition on first use if its connection, hooks and permissions match.

Hub setup takes over matching direct installations. Shield retains the
native entries during the handover and maintains Codex prefix rules.
Run `hub setup --adopt` to take ownership of existing matching entries.
Shield still owns its declared [project MCP connections](mcp-connections.md).
A direct setup can proceed after `shield mcp setup --remove --agent hub`
removes the owned definition. Hub manages the agent entries it published.

## Load the hooks

Restart the agent, trust the project, enable hooks, and approve the MCP
connection. In Codex, review hook definitions through `/hooks`. Shield cannot
override host trust or administrator restrictions.

Setup's Tool permissions page marks tools that can run without prompting.
All except `policy_apply` are marked by default; later setup preserves
your choices and labels them as a saved selection. To start from the current
defaults, run `shield mcp setup --reset-tool-permissions` (add `--agent hub` for a Hub definition). Add `--dry-run` to inspect the reset without changing files. Setup
still reviews the changes before confirmation.
Codex uses a `prompt` server setting with `approve` for marked
tools. Claude adds `mcp__shield__<tool>` entries to `permissions.allow` and
`shield` to `enabledMcpjsonServers` in `.claude/settings.local.json`.

MCP policy changes need separate approval. Claude opens a confirmation form:
Accept applies, while decline or cancel leaves the proposal pending. The form
works in `default`, `auto`, and `bypassPermissions` modes, independently of
ordinary tool approval. Clients without form elicitation cannot apply.
Codex uses its tool approval prompt; `never` approval policy refuses apply.
See [MCP review](project-mcp.md#proposals-and-operator-review).

Repeating setup repairs missing tool approvals. Unmarking a tool or removing
Shield deletes only approvals Shield added; other servers and existing approvals
are preserved. Check `shield doctor --json` for missing or changed files and
binaries. Status reports configured hooks with separate fields for host loading
and interception, both unchecked. Use `shield history list` to inspect retained
hook activity.
Hub-published callbacks appear with `managed_by: hub` when their settings match. Duplicate, changed or incomplete callbacks report degradation.
Follow the `next` action to review repair with the publisher that owns them.

## Intercepted requests

PreToolUse checks requests against the registered project's policy.

| Request | Check |
| --- | --- |
| Claude Read | File read. |
| Claude Write, Edit, MultiEdit, NotebookEdit | File write. |
| Claude Glob, Grep | Read of the search path. |
| Claude Bash and monitor commands | Shell policy. |
| Codex `view_image` | Image-file read; calls naming another environment block. |
| Codex `webrun` searches and direct URL opens | Web policy, as described below. |
| MCP calls matching installed packs or your own rules, and managed project MCP calls | Current MCP policy using configuration observations and full arguments. |

Installed pack policy applies automatically to matching configured servers;
see [MCP connections](mcp-connections.md). No manual association or host tool-name
approval update is needed. Calls no Shield policy decides retain host behavior. An unreadable, malformed or oversized shared
configuration file prevents that classification and blocks third-party MCP calls
when an MCP-integrating pack is active. Managed calls whose project settings drift are blocked until setup is
reviewed again. Codex's inner MCP calls from
code mode use the same per-call hook path.

Session-management tools pass through to the host's permissions. For Claude,
these include tool loading, task lists and stopping tasks, questions, plan mode,
scheduling, subagents, workflows, agent listing, skills, and MCP resource listing.
Invoked tools are checked normally, except in remotely running subagents or
workflows. Codex passes through plans, questions, permission requests, tool search,
timing (including the host's `clocksleep` tool), subagents, and MCP resource listing.

In every native agent integration, unmodeled internal tools defer to the agent's
own permissions. Claude examples include MCP resource reads, session messages,
worktrees, LSP, artifacts and WebSocket watches. Codex examples include
`read_mcp_resource`, plugin installation and interactive terminal input. This
also covers app tools without an MCP mapping and future internal tools.
Shield returns no decision, including at a permission prompt; it does not approve
the tool or record a policy Allow. Named `view_image` environments and unmodeled browsing actions also defer
to Codex. Searches and direct HTTP(S) opens in a mixed browsing call still receive
Shield policy checks. Recognized shell, file and MCP requests remain checked;
malformed requests for those mappings still block. Encoded `mcp__server__tool`
calls retain connection and policy checks rather than the internal-tool fallback.
Shield does not analyze commands typed through `write_stdin` into a running
interpreter, or actions requested through Claude's `SendMessage`. A Deny rule for
a shell command does not enforce those delegated actions.

### Web requests

Codex `webrun` supports `search_query` and `open` with direct HTTP(S) URLs,
including mixed batches of up to 16 modeled operations. Every modeled operation
must pass. An optional `lineno` only positions the view. Opaque result references,
clicks, screenshots, find and other unmodeled actions defer to Codex permissions.
If a mixed call's modeled operations may proceed, Shield returns no decision
for the call, including at a permission prompt; modeled refusals still apply.
The hook sees the initial URL, not later redirect destinations.

### Protected files and policy changes

Claude reads and changes project files, including agent settings such as
`.mcp.json` and `.claude/settings.json`, under active policy and the
developer's [access paths](project-review.md#additional-access-paths). New
projects start with the settings files [read-only](project-review.md#protected-files). Reads of
`.shield/state/` follow the same rules. Shared Shield policy files can be
committed. Agents change them through reviewed proposals. `.shield/.gitignore`
excludes runtime state and cache files. To let the agent make one blocked
change, accept its
[one-time request](project-review.md#allowing-one-blocked-request) in the
conversation. [Protected files](project-review.md#protected-files) lists what
Shield always keeps from agents.

Agents can request `shield --version` or `shield -V` with no other arguments,
and command help such as `shield history --help`, under ordinary command
policy. Help requests consist of plain lowercase words followed
by `--help` or `-h`, without other options or paths. Operator actions remain
blocked through agent shell tools. Agents inspect policy through MCP,
prepare proposals, and submit `policy_apply` with the returned
`apply_arguments`. You can also review proposals with `shield policy review`.
A proposal changes no permissions until accepted.

The first relevant Ask supplies candidate pack/rule guidance and a proposal
route separately from the user-facing permission message. Ordinary allowed
Claude requests and Shield MCP hook checks add no extra model context.
For project scripts, inspect definitions, lifecycle hooks, and arguments before
proposing a rule.

Shell denials name up to three denied command forms and their matching rule IDs
when that evidence is available. Inspect those rules with `rule_list` before
proposing an allowance. A command can be denied for its argument form even when
its input file is readable; folder-access suggestions require a matching
outside-location failure.

Claude Ask reads and shell requests use its permission prompt or SDK callback;
in Claude Code auto mode, auto mode decides policy Asks. With
[`claude_auto_mode_review: true`](policy-files.md#settings), pending Asks in
auto mode block instead, and eligible requests can use
[in-session one-time approval](project-review.md#allowing-one-blocked-request).
Reads of Claude's own configuration folder outside the approved folders, which
can hold credentials, and Git that may replace the policy files block in auto
mode with that approval whatever the setting.
Arguments containing only an unresolved exit-status expansion (`$?` or `${?}`),
such as `echo "exit $?"`, keep ordinary approval instead of requiring a rewrite.
Shield does not guess the status or propose exact literal arguments for it.
Explicit command denials still block these requests; other unresolved expansions
retain their existing rewrite requirements.

### File reads

Read-only text filters can use file-read policy when their only command match is
a yielding fallback or no rule matches. The supported `jq` forms include string
interpolation, arrays and objects (including shorthand fields such as
`{id, decision}`), slices, selections, regular-expression tests and output formats
such as `@tsv`. Shield checks files named by `--slurpfile NAME FILE`,
`--rawfile NAME FILE` and `-f FILE` under the same read policy as positional
input files, and reads a `-f` program file to check it like an inline filter.
Environment access, module loading, and extra-input helpers keep ordinary
command review. Explicit
command Ask and Deny rules retain precedence.
Pagers such as `less` and `more` require command approval or a command rule;
permission to read their input files does not authorize their execution.

### Skill folders

Native adapters observe their own skill folders and include them in the
read/write location union. Codex observes `skills/` under `CODEX_HOME`
(default `~/.codex`), `~/.agents/skills`, the project's `.codex/skills` and
`.agents/skills`, and `/etc/codex/skills` on Unix. Claude includes `skills/` under
`CLAUDE_CONFIG_DIR` (default `~/.claude`) and the project's `.claude/skills`.

Skill editing follows ordinary file and command policy, including skill folders
inside an agent's own configuration folder. Claude skills can contain hooks,
tool pre-approvals and shell templating; Shield does not inspect that content
or mediate every host-internal execution path. A user-library edit can affect
other projects. Codex's `/etc/codex/skills` can affect other users when OS
permissions permit writing there.

These roots open neither the enclosing configuration
folder nor another agent's user-level libraries. Existing project permissions
and explicit command denials still apply. Shield verifies existing ancestors
on each request, so new skill folders work without setup or a policy edit.
A symlink in the relative skill path cannot redirect this access to another folder;
links inside a library retain ordinary containment and protected-file checks.

### Temporary and session files

Claude and Codex native adapters observe the system temporary folders and
include them in the read/write location unions. On Unix this includes
existing `/tmp` and `/var/tmp`
roots plus the native per-user temporary directory; macOS aliases resolve to
their actual directories. Existing and newly created temporary files need no
folder proposal or session ownership check. An unquoted wildcard there, such as
`ls -d /tmp/acme-*`, is decided as the paths it matches. Explicit command/rule denials and
protected Shield files still apply. Removing or replacing a temporary root
itself is blocked. This access does not edit project `access_paths`.

Temporary environment overrides do not open the home directory, its ancestors
or its descendants, including `.ssh`, `.claude` and `.codex`. Shield checks the
resolved directory, so a symlink alias cannot bypass that boundary. Custom
scratch under home follows ordinary project access or an explicitly reviewed
`access_paths` grant.

The read union for Claude native hooks also includes the current session's
output folder, `projects/<encoded-project>/<session>/`, when the transcript path
matches the registered project or a folder inside it where the session started,
the session ID and the configured Claude directory. It
holds persisted tool results and subagent and workflow output, which the agent
can inspect through Read or supported text filters, by name or with an
absolute shell wildcard such as `<session>/tool-results/*.txt`. The session
transcript beside
that folder, other sessions, settings, credentials and writes receive no extra
access through this session scope. Directory or operand symlinks
cannot redirect this scope outside the verified session folder. The scope is
observed afresh for each callback and is unavailable to MCP diagnostic input.

Claude's auto-memory folder for the registered project,
`projects/<encoded-repository>/memory` under the configured Claude directory, is
readable and writable, including creating it, so Claude can keep its memory
notes. As in Claude, the folder belongs to the Git repository holding the
project, so its subfolders and linked worktrees share it; outside a repository
it belongs to the project folder. Other memory folders and the rest of the
Claude directory get no extra access. A folder chosen with Claude's
`autoMemoryDirectory` setting follows ordinary policy.

Installed plugins under `plugins/cache/` in
`CODEX_HOME` are readable but not writable, so Codex can open its plugins'
skills. Plugin staging folders, Codex's memory store, which Codex shares across
projects and updates itself, and the rest of the Codex home get no extra access.

Status lists `skills` among the supported working-file categories, `memory` for
Claude and `runtime_assets` for Codex. Setup's review names the memory and
plugin access of the agents it configures. Other runtime assets of Claude and
Codex, and their scratch folders outside temporary roots, are not automatically
discovered.

### Shell analysis

Bash source retains flags, quoting and compounds for conservative shell analysis.
A literal `cd` to the already known current directory, including `cd .`, keeps
that working-directory context and needs no extra approval unless an explicit
command rule asks or denies it. Literal POSIX directory changes such as
`cd packages/ui && command` use the observed target for the successful branch.
Across agents, ordinary relative targets resolve from the reported working
directory by default. A reported nonempty `CDPATH` or source-level environment
change retains unresolved handling for directory search; `./` targets bypass
that search. Unreported shell-local directory-search settings are outside the
shell preview contract.
`||` retains the failure directory. After `;` or a new line, a command that only
reads is checked from the folder `cd` changes to when that folder exists, and
any other command is checked from both folders, because it would run even if the
`cd` failed. A `cd` to a project folder that does not exist yet can run, and
commands joined to it with `&&` are checked as if they ran there. After `;` or
`||` they need approval, and the message names the folder the `cd` was resolved
from. Logical
and physical `-L`/`-P` behavior follows observed symlinks. A plain `cd ../..`
resolves when both give the same folder; after a `cd` through a link they can
differ, so use an absolute path there. Unknown environment,
directory shortcuts and preceding unclassified filesystem changes retain
conservative handling; returning to a path after an unresolved change does not
restore known context. A folder that `cd` has already reached stays known
after later commands that may change files, as the starting folder does, so
`cd packages/ui && acme build && git -C ../.. status` resolves `../..` from
`packages/ui`. A `cd` after such a command stays unresolved, `cd .` included,
unless the only changes were a plain `mkdir` or files written by a redirect,
as in `cat > notes.md <<'EOF'`. Explanations show the cwd used for each operation.
Heredocs and here-strings supply inline data without an extra approval requirement.
The command, output destinations, substitutions and shell interpreter bodies
still follow their own policy checks, so writing a quoted heredoc to an approved
project file can proceed when both the command and write are allowed.
Standalone `[` and `]` in tests such as
`if [ -f AGENTS.md ]; then cat AGENTS.md; fi` preserve the working-directory
evidence for the read. Shield checks every branch against policy; an existence
test does not authorize the read or skip checks on a missing file.
Codex permitted requests return brief model context without an explicit Allow
response or argument rewrite; an Ask handled by a mode retains the original policy decision.
Exact shell rules match the complete supplied vendor input and available context.
Protected-path checks resolve existing symlink targets, including ancestors of new files.
Agent shell tools cannot run Shield's operator actions or launch its
`mcp serve` startup sequence under another name, such as a copy, a build or an
unknown program. Gate, Hub, Testrun and Workbench `mcp serve` commands follow
ordinary policy. You can set variables in front of them, as in
`TESTRUN_DATA_ROOT=/tmp/acme testrun mcp serve`, except ones that change which
program or code runs, such as `LD_PRELOAD` or any name containing `PATH`. Set
them directly: Shield refuses the same launch through `env`. Help-only requests
follow ordinary policy and protected-path checks. Use the registered
Shield MCP tools to propose changes and request approval.
Under explicit policy, Shield passes unmatched requests to the host. Deny
refuses the command. When the only
explanation for an Ask is source Shield cannot inspect, such as `$(…)`, `eval` or
`sh -c`, the hook blocks the request and tells the agent which part to rewrite as
literal, separate commands; the rewritten request then gets its actual decision.
### Codex approval handling

Codex PreToolUse cannot request native approval. Under explicit access policy,
Shield leaves unmatched permissions to Codex. An applicable Shield Ask can
use exact review when the Shield connection supports it.

Under legacy policy, each Codex session starts in `default_mode.codex`.
Setup preserves a saved default mode
or defaults a new choice to **`allow-asks`**. The final review shows it without a separate picker. `allow-asks`
includes unmatched commands and explicit Ask rules; Deny, invalid requests and
protection failures are still refused, and so is an Ask on a command a Shield
prefix rule covers, which Codex would run outside its sandbox without asking.
Repeating `shield mcp setup --agent codex` preserves a saved `deny-asks` or
`allow-asks` choice. `allow-asks` lets the tool call proceed quietly. History
retains the policy Ask, its reasons and the `mode` it was handled under. A
[session mode](session-modes.md) replaces the default mode for one conversation. Use `suggestion_list` to inspect recorded requests for reusable policy.
Automatic Ask allowance is suspended while a confirmed setup plan needs repair;
run `shield mcp setup` to finish that plan.

Codex also installs PermissionRequest for approvals Codex independently raises.
Shield evaluates the request again against current policy. Deny blocks.
An ordinary Ask leaves Codex's approval flow in control. Under explicit
access policy, if a Codex prefix
could let a command run without a prompt, a blocked Ask still needs a
matching [one-time approval](project-review.md#allowing-one-blocked-request).
A legacy policy Allow can resolve the approval using the available host
context. An explicit workdir takes
precedence; otherwise Shield uses Codex's reported session cwd for all supported
commands. Missing workdir or tool IDs do not change policy Allow into Ask.
History records missing execution context as incomplete while retaining the
policy decision and its handoff. The reported session cwd is the available
evaluation context.
Under `deny-asks`, an Ask stopped at PreToolUse never reaches this event.
Neither abstention nor completion establishes that a person approved a request.

### Hold a delegated agent to policy

Under legacy policy, Claude Code normally shows its own prompt when policy asks. An agent you hand
a task to and leave running, for example in a disposable worktree, would wait
at every Ask until you attach. Start it in the `deny-asks`
[session mode](session-modes.md) instead: Allow still runs, Deny still refuses,
and an Ask refuses with Shield's guidance and no route that opens a form, so
the agent revises the request or reports what it needed. The mode applies to
that conversation only; your other sessions keep their prompts. The same page
covers `allow-asks` and `allow-all` for a session you watch yourself.

`node --check FILE`, `node -c FILE`, `sh -n FILE`, `bash -n FILE` and
`zsh -n FILE` are syntax checks, with an optional `--` before the single
filename (and safe parse flags such as `-v`, `-f`, `-o noexec`, Bash's
`--norc`/`--noprofile`/`--posix`, or Zsh's `--no-exec`/`--no-rcs`). This
applies to bare names and `/bin/*` or `/usr/bin/*`; other executable paths
follow ordinary command policy.
When the command has no specific rule beyond a yielding Ask
fallback, Shield decides the check through file-read policy. An ordinary readable
project source can therefore pass without an allowing mode or a permission pack
for Node or the shell. Explicit command Ask/Deny rules, outside-folder rules and
protected files still apply. Other flags, stdin, multiple filenames and
slashless shell filenames absent from the working directory retain ordinary
command evaluation.
When supplied environment metadata contains Node preload options in `NODE_OPTIONS`
(`--require`/`-r`, `--import`, `--loader` or `--experimental-loader`), Node
syntax checks retain execution review because startup code can run.

Submitted relative paths use known request cwd. After a cwd change the analyzer
cannot resolve, relative file redirections and supported destructive file operations
block because Shield cannot verify their targets. Ordinary file moves into the
project root follow policy; replacing or moving protected configuration blocks.
Redirections to `/dev/null` and between numbered descriptors, such as
`2>/dev/null` or `2>&1`, open no project file and need no policy.

Finite literal `for` loops check their commands through normal policy lookup.
A supported loop and its resolved `break` or `continue` do not require approval
on their own; an explicit policy restriction still applies. For example, if
`node src/server.js` needs approval inside a loop, Shield names that invocation.
A loop over project files, such as `for f in src/*.ts; do cat "$f"; done`, is
checked for each file the wildcard matches. When it matches too many files to
check one by one, Shield treats `$f` as unknown; narrow the wildcard or pass it
to the command directly, as in `cat src/*.ts`.
An `exit` without a status or with a number, as in `cargo test || exit 1`,
needs no approval of its own unless a rule names it.
A wildcard is checked as the files it matches. When an earlier part of the
command may have changed those files, as in `cp a.md docs/ && cat docs/*.md`,
run the command with the wildcard on its own. Writing to a file the wildcard
can't match, as in `echo done > build.log; cat docs/*.md`, needs no change. `**/`
matches one folder level in Bash and any depth in zsh, so Shield checks the
files of both for commands that only read, such as `cat`, `wc` and `grep`.
Write the paths out for other commands, or when `**/` covers a large folder such
as `node_modules`, which Shield can't list in full.
A variable set to a literal value, as in `f=docs/notes.md; cat "$f"`, needs no
approval, and the commands that use it are checked with its value. Shield asks
when the variable is already part of the environment, configures the shell or a
program, such as `PATH` or `HOME`, or names the program to run.
When Shield can't know a variable's value, `grep` can still search for it: write
`grep -e "$name" notes.md`, with quotes and `-e`. The paths are checked as usual.
A variable joined to other text, such as `logs/$name`, resolves without quotes
when its value has no spaces or wildcards and the script leaves `IFS` unchanged.
Quote the word, as in `"logs/$name"`, when the value can contain them. Put
braces around a name that a colon and a letter follow, quoted or not, as in
`"${image}:latest"`. zsh reads the `:l` in `$image:latest` as an instruction to
lowercase the value, so Shield treats the argument as unknown without them.
On macOS and Linux, `~/` and `$HOME` stand for the `HOME` the agent runs hooks
with, so `ls ~/Code/acme` is decided like the same command with the full path. A
`HOME` set earlier in the command replaces it. Another user's folder, such as
`~acme/`, stays unknown.
Unresolved command arguments or unsupported control flow can separately require
a rewrite or approval.
Using `PATH` as the loop variable separately asks because it changes which
executables the commands select.

For a simple background command such as `node src/server.js &`, Shield tracks
the runtime PID's origin through `$!`, `pid=$!`, and whole-variable copies such
as `copy="$pid"`. A supported `kill "$copy"` can therefore reach the normal
Ask flow instead of requiring a rewrite for an unknown operand. Known IFS must
preserve a single numeric field for unquoted targets; quoting avoids splitting.
Overwrites, uncertain branch values, unsupported mutations, arithmetic, indirect
references and values read from files do not establish this provenance.
Only positive PID references with supported literal signal options are modeled;
process-group and name-based targets retain ordinary evaluation.
The PID remains symbolic: Shield does not know its number or verify that the
original process is still alive. This analysis never grants policy Allow for
the kill; configured Ask handling still applies, including an `allow-asks` mode.
Runtime ownership enforcement requires a runner that owns the child process.

### Suggestions and history

Fetches that need permission return to the agent for a reusable domain review
before execution. The agent prepares `policy_apply` confirmation covering the
site and its subdomains, all paths, queries and ports. Localhost service names
share one allowance. If you decline saving permission, exact one-time approval
remains available. Explicit policy rules and an allowing mode keep
their decisions. See [web allowances](policy-rules.md#allow-searches-and-documentation-fetches).
Shield remembers a save offer per domain and session. Declining or cancelling
it suppresses further save offers in that session; individual requests keep
their existing permission requirements. This survives reconnecting and does
not depend on request history being enabled.

Native agents can receive an initial pack suggestion when a retained catalog
advertises the analyzed command. One pack can advertise several executable names;
multiple matches are alternatives to inspect, rather than a single chosen pack.
Suggestion guidance uses short names such as the `node` rule pack in conversation;
tool arguments retain the full reference. Publisher and registry names distinguish
packs that share a short name.
The full registry/publisher/name reference leads to `pack_info`,
`policy_propose` and user review through `policy_apply`. A relevant
pack may still ask or deny the invocation. Suggestions preserve the current
decision and change no policy; see [catalog refresh](local-registry.md#suggestions-for-commands).

Under `deny-asks`, Codex explains that native approval is unavailable.
The message can offer a rule for the exact command, web search or fetched host,
or an outside folder. The agent submits that change through `policy_apply`
for your approval, then retries once it is applied. CLI users can also use
`shield history list` and `shield rule add` directly. `shield request approve` does
not authorize a native hook retry. Policy Deny requires a policy change and cannot
be overridden by ordinary host approval. Web searches and fetches follow web
rules; see [policy rules](policy-rules.md). Git/Docker effect hints do not override
Allow merely because indirect effects are possible. Hooks use the submitted
command and available context; they do not verify execution.
Recognized fetches inside a container follow web policy.
The [native run](native-run.md) flow remains a separate checked execution path.

Shield MCP inspection and proposals remain available. Neither a proposal nor a
diagnostic Allow authorizes a command. PostToolUse and Claude PostToolUseFailure
record available observations without output/error payloads. After you
complete an Ask call, PostToolUse reports the host completion and why the call
asked. Completion alone does not prove individual approval. Claude can inspect
`suggestion_list` when you ask to review recurring permission interruptions.
One-time permission requests do not authorize lasting policy changes. Shield
publishes no MCP skills; its tools include the review guidance and examples.
Native completions
are unlinked when the pre-call receipt is unavailable. Shell exit success is
unknown unless supplied by a supported mapping.

## Failure boundary and coverage

An explicit native denial prevents dispatch. The installed command also exits 2
when the Shield process cannot start. A host that skips, disables, kills or times
out the hook may continue execution; installation cannot promise fail-closed
protection for those outcomes. Direct same-user processes remain outside isolation.

On Windows, Claude Code setup installs direct executable hooks with blocking
failure handling. Codex setup writes encoded Windows command hooks. Claude's
`PowerShell` tool and Codex's native default use the PowerShell grammar.

Shield checks literal calls to `git`, `rg`, `node`, `rustc`, `cargo`, `make`,
`just` and `shield`. PowerShell commands can use non-expanding quotes, the call
operator `&`, and semicolons or newlines between commands; cmd commands can use
`&`, `&&` and `||`. Shield refuses other syntax under every mode, and while
enforcement is disabled, including PowerShell `&&` and `||`, variable expansion,
redirection, cmdlets, batch files, empty arguments and embedded quotes.

Shield can read a command that runs other code, such as `node report.mjs`,
`node -e "…"` or `git bisect run`, but not what that code does. In PowerShell and
cmd it refuses these commands, with three exceptions:

- A rule [trusts the script](policy-rules.md#trust-a-bounded-command-that-executes-code)
  and it is the whole command.
- The session is in [`allow-all`](session-modes.md#modes). The command runs.
- [Enforcement is disabled](project-review.md#disable-or-enable-shield). Your
  agent's own permissions decide.

In the last two cases, Shield still refuses a command that it sees change a
protected file or run the `shield` CLI.

Gemini and Antigravity also have [native integrations](google-agents.md), with
their own tool mappings and host limits. Native hooks cannot consume
the separate runner's stored approval grants.

Claude evaluates policy before showing the prompt; Shield cannot revalidate a
changed policy when that host later accepts the answer. Native completion records
do not establish who approved the request. Codex's exec_command hook omits workdir
and other execution options, so its reported cwd may differ from the command's
effective workdir. Shield records the context the host actually supplies.
