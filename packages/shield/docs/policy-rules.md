# Writing policy rules

Custom rules set project-specific permissions. For a recurring operation, write
one rule that covers its reviewed arguments, options and paths. Use the
[rule reference](rule-reference.md) for field definitions and
[policy decisions](policy-decisions.md) for precedence.

Read the first two sections for your first rule, or choose a topic:

| You want to… | Read |
| --- | --- |
| Reject an operation when an option is missing | [Commands and requirements](#match-commands-and-enforce-requirements) |
| Accept optional flags, values, or forwarded script arguments | [Text and argument matching](#match-text-and-arguments) |
| Constrain working directories or affected files | [Path restrictions](#restrict-paths) |
| Understand a compound shell request | [Wrappers and shell commands](#understand-wrappers-and-shell-commands) |
| Permit a documentation host or search | [Web rules](#allow-searches-and-documentation-fetches) |
| Publish configurable, reusable rules | [Pack settings](#pack-settings-preconditions-and-templates) and [shared rule bodies](#share-rule-bodies-in-a-pack) |

## Your first rule

Suppose you have reviewed a tool's `verify` operation and want to allow its
ordinary and verbose forms.
We use the fictional executable `acme-check`; substitute your own reviewed tool.

In an initialized project, run `shield rule add` and choose **Recurring command**.
Enter ID `verify-project`, executable `acme-check`, operation words `["verify"]`,
and reviewed flags `["--verbose"]`. Leave option values and operands empty.
Choose **Project and subdirectories** and **Allow**, then confirm the review.
Choose **Exact command arguments** when the intended permission is one fixed
invocation. Choose **Structured rule** to enter advanced requirements.

For YAML, use this complete document. Its cwd condition also covers project
subdirectories:

```yaml
schema_version: 1
kind: custom
capabilities: [structured-rules-v1, argument-rules-v1, location-v1]
rules:
  - id: verify-project
    decision: allow
    conditions:
      domain: argv
      executable: acme-check
      arguments: {kind: options, prefix: [verify], flags: [--verbose], values: [], operands: false}
      cwd: {within: {root: project}}
```

Merge the rule and capabilities into the file selected by `.shield/config.yml`.
For a new shared file, save it as `.shield/rules.yml` and set `rules: rules.yml`
in the existing configuration. The next request follows the saved file; run
`shield status` to check that the files are valid.

`domain: argv` matches an executable and argument list. Here, `acme-check verify`
can take `--verbose` and run anywhere inside the project.
`capabilities` declares the syntax used: structured rules, arguments, and locations.

| Submitted command | Does this rule match? |
| --- | --- |
| `acme-check verify` inside the project | Yes; the rule contributes Allow. |
| `acme-check verify --verbose` inside the project | Yes; the rule contributes Allow. |
| `acme-check verify --write` | No; the argument list differs. |
| `acme-check report` | No; the operation differs. |
| `acme-check verify` outside the project | No; the cwd condition fails. |

A miss leaves the decision to other rules, or Ask if none matches. Protected-file
checks and other operations in the same shell request still apply. Inspect the
active rule with `shield rule list --json`, or preview a request through
[MCP diagnostics](project-mcp.md#diagnostic-input-and-snapshots) without executing it.

Imported rules can carry `historical_matcher` or `historical_normalized` fields
that preserve their original matching behavior. Leave such a rule unchanged
when editing other rules. To replace it, write the complete intended scope using
current `conditions` and remove the historical annotation; reviews reject new
or modified annotations and copies into another configuration layer.

## Choose the right matching style

Use `exact` when only one complete argument list should match. Use `options`
when you have reviewed optional flags or value-taking options. Use `prefix`
only when every remaining argument may be unrestricted. For example, allowing
the prefix `verify` also allows `verify --write`; it does not infer which flags
are read-only.

For example, if you have also reviewed `acme-check verify --format json`, add a
value-taking option with the reviewed values:

```yaml
arguments:
  kind: options
  prefix: [verify]
  flags: [--verbose]
  values: [{name: --format, match: {one_of: [text, json]}}]
  operands: false
```

The base command and reviewed report formats match. The flag and format are
optional. `acme-check verify --write` and `acme-check verify report.txt`
still miss because the grammar declares neither that flag nor operands. Keep
the executable and cwd conditions, then save the edit as before.

Unless marked complete, examples below are fragments for the `rules` array.
Add their [required capabilities](rule-reference.md#capabilities) to the document.

## Match commands and enforce requirements

Suppose the fictional `acme-db` tool must use `--read-only`. Matching that flag
in conditions would leave invocations without it to other rules. Put it in
requirements to decide what happens when it is missing.

Merge this complete example into your configured rule file, as in
[your first rule](#your-first-rule):

```yaml
schema_version: 1
kind: custom
capabilities:
  - structured-rules-v1
  - argument-rules-v1
  - requirements-v1
rules:
  - id: database-readonly
    decision: allow
    conditions: {domain: argv, executable: acme-db}
    requirements:
      arguments:
        kind: options
        prefix: []
        flags: [--read-only]
        values: [--user]
        operands: false
        require_all: [--read-only]
    on_unmet:
      decision: deny
      message: Add --read-only and submit a revised request.
      alternatives: [acme-db --read-only]
```

Conditions match every `acme-db` invocation. Requirements demand `--read-only`,
accept an optional `--user` value, and reject operands. Failure returns the
`on_unmet` decision, Deny:

| Request | This rule's result | Why |
| --- | --- | --- |
| `acme-db --read-only` | Allow | The required flag is present. |
| `acme-db --read-only --user analyst` | Allow | The optional value-taking option is declared. |
| `acme-db --user analyst` | Deny | The required flag is absent. |
| `acme-db --read-only --write` | Deny | The requirement does not accept `--write`. |
| `another-db --read-only` | No match | The executable condition does not match. |

Other matching rules and protected-state checks still affect the
[final decision](policy-decisions.md#how-rules-combine). Verify the real tool's
behavior before treating an option as read-only.

### Require a particular option value

A valued option can also require a specific value. This rule allows
`aws logs filter-log-events` with the `acme-read-only` profile and denies the
same operation with any other profile or none:

```yaml
  - id: logs-read-only-profile
    decision: allow
    conditions:
      domain: argv
      executable: aws
      arguments:
        kind: options
        leading: {flags: [], values: [--profile, --region]}
        prefix: [logs, filter-log-events]
        flags: []
        values: [--profile, --region, --log-group-name, --filter-pattern,
                 --start-time, --end-time, --limit, --output, --query]
        operands: false
    requirements:
      arguments:
        kind: options
        leading:
          flags: []
          values: [{name: --profile, match: acme-read-only}, --region]
        prefix: [logs, filter-log-events]
        flags: []
        values: [{name: --profile, match: acme-read-only}, --region,
                 --log-group-name, --filter-pattern, --start-time, --end-time,
                 --limit, --output, --query]
        operands: false
        require_all: [--profile]
    on_unmet:
      decision: deny
      message: Use --profile acme-read-only for log filtering.
```

The conditions declare the operation's grammar without a profile value, so
every request using those options reaches the rule, whether `--profile` comes
before or after the operation. The requirements repeat the grammar and add the
value: the match applies to every `--profile` occurrence in both phases, and
`require_all` counts both phases together. Another profile, a missing profile
or a second, different `--profile` gets the Deny. A request with an option the
grammar does not declare does not match the rule; other rules decide it.
A pack can replace the literal profile with `{setting: profile}` so each project
chooses its own, as described in pack settings below.

### Conditions versus requirements

Conditions determine whether a rule applies. Requirements determine its successful
or unmet outcome. `on_unmet.decision` is Ask or Deny, and may carry a short message
and up to three static alternatives. Alternatives are candidates that must be
evaluated again. They cannot rewrite requests, approve execution or bypass another
rule. Put exclusions in requirements when failure should block with an explanation.
For an unmet requirement, feedback offers an `access_path_add` alternative only
when the same rule and operation report a verified target outside an unqualified
`read` or `write` root. A subpath, selector or exclusion needs separate review.
Project-only and absolute requirements need a path that satisfies the rule.

## Match text and arguments

Use a **text selector** to match one field, such as an executable name or one
argument. Use an **argument selector** to describe the whole list after the
executable. For `acme-check verify --verbose`, the executable is `acme-check`
and the argument list is `["verify", "--verbose"]`.

Text selectors accept a literal string or one of `exact`, `prefix`, `one_of`,
`glob` or `regex`. Regex matches the entire field, including alternatives and
inline flags. Glob matches individual fields; `*` does not cross a path separator,
and an argv glob never expands into more arguments. Each argument stays separate.
Use recursive stars as `**/name`, `dir/**`, `dir/**/name`, or bare `**` for the
whole field. Other adjacent-star placements, including `a**b`, `***` and bare
`**` inside a brace alternative, are refused. Use `[*][*]` for two literal stars.
Brace alternatives may contain character classes, such as `{[ab],c}`; empty
or nested alternatives are refused.
Argument kinds are `any`, `exact`, `prefix`, `sequence`, `options` and restrictive
`risk_tokens`. Options declare arity, leading global options, value predicates,
presence/forbidden checks, repetition and parsing settings explicitly.
With `prefix-leading-v1`, a `prefix` selector can also declare `leading` options.
It consumes those options and their values, matches the operation immediately
after them, and leaves the suffix unconstrained. This lets an administration
restriction cover unknown suffix options without matching words in option values
or later operands.

Many CLIs accept their global options after a subcommand too, such as clap
options declared `global = true`. Set `interleaved: true` in `leading`, with
`interleaved-leading-v1`, to also accept the declared leading options between
prefix words. This rule then denies both `acme-vcs --json branch remove old` and
`acme-vcs branch --json remove old`:

```yaml
id: no-branch-removal
decision: deny
conditions:
  domain: argv
  executable: acme-vcs
  arguments:
    kind: prefix
    values: [branch, remove]
    leading: {flags: [--json], values: [--project], interleaved: true}
```

Only declared leading options are skipped between words. An undeclared option
or `--` there makes the rule miss: `acme-vcs branch --verbose remove` is decided
by your other rules. Use this setting only when the tool accepts every declared
leading option, with the same meaning, at each level of the prefix; `git -C`
means something else after `git commit`.

For reusable allowances, choose a grammar for the operation rather than copying
one observed argv. `exact` matches only the complete literal argument vector.
`prefix` leaves every later argument unrestricted, so it is unsuitable when only
reviewed optional flags should be allowed. `sequence` fixes initial token
selectors in `prefix` and declares a `rest`: `{kind: none}`, `{kind: any}` or
`{kind: each, match: SELECTOR, min: N, max: N}`. Counts default to 0–256.

An `options` grammar fixes the initial operation in `prefix`, declares boolean
options in `flags`, value-taking options in `values`, and positional arguments in
`operands`. Declared options are optional unless required explicitly; unknown
options fail matching. `operands: false` rejects positional arguments;
`operands: true` accepts them without restriction. A bounded operand object
declares `match`, `min` and `max`. The `--` separator ends option parsing, so flags
forwarded through it must be modeled as operands.

An options grammar can set `unknown_options: skip` with `unknown-options-v1`
to inspect declared options while leaving unrelated options unmodeled. Following
tokens remain operands or declared options; skipping does not hide them.
With `short_clusters: false`, only the first letter of a single-dash token is
checked as a short option. This prevents Go-style names such as
`-future-display` from being mistaken for a cluster containing a declared `-r`.
With clustering enabled, any declared letter in a cluster still forces parsing
so an unknown leading letter cannot hide a checked option. Skipping does not
establish the effects of the options passed over.

### Example: permit a project test script and its watch option

Suppose your project's `package.json` defines `test`, and you have reviewed both
the script and its `--watch` behavior. Inspect any `pretest` and `posttest`
scripts too, because npm can run them as part of the command. Use this rule
fragment to cover the base command and that optional forwarded argument:

```yaml
id: npm-test
decision: allow
conditions:
  domain: argv
  executable: npm
  cwd: {within: {root: project}}
  arguments:
    kind: options
    prefix: [test]
    flags: []
    values: []
    operands:
      match: {exact: --watch}
      min: 0
      max: 1
```

This covers `npm test` and `npm test -- --watch`, including the empty forwarding
form `npm test --`. Other scripts, flags, extra operands and repeated watch
arguments do not match. Review script definitions, lifecycle hooks and argument
effects before proposing; an allowance permits future edits to the script too.
Read [rule suggestions](project-mcp.md#rule-suggestions) for the MCP workflow.

## Restrict paths

Use path predicates when the same command should be treated differently depending
on the files it affects. A command's working directory and its target files are
different checks: running inside a project does not prove that every operand is
inside it.

Choose the check according to what you need to establish:

| Check | Question it answers |
| --- | --- |
| `cwd` | Where does this command start? |
| `targets` | Are the affected paths that Shield can model inside an allowed location? |
| `argument_paths` | Do the explicit path arguments satisfy the declared restrictions? |
| `command_environment` | Do explicit environment assignments name declared variables and use permitted values? |

For example, a command started inside the project can still name
`/path/to/another-project/file.txt`. A cwd check alone does not constrain that
operand. Path checks depend on the supported operation model described below;
they do not turn an arbitrary executable into sandboxed code.

Locations use `exact`, `within` or `outside` path predicates with `project`,
`absolute`, `read` or `write` roots. The latter two bind the approved root unions
from [project configuration](project-review.md#additional-access-paths) and require
`access-paths-v1`. `outside` means outside the entire union; an exclusion applies
under every referenced root. `within` can include a root-relative text match.
When Shield verifies a location mismatch, it identifies the checked path
and the applicable roots when it can display them safely. Otherwise it names
the rule's root designation, such as `project` or `read`, and the relevant
`access_paths` setting for additional read or write roots.

For a command limited to the project root, use
`cwd: {exact: {root: project}}`. To include subdirectories, use
`cwd: {within: {root: project}}`. The value of `exact` is a path-reference object,
not a path string. Project rules use the portable `project` root rather than a
machine's absolute checkout path; changing `exact` to `within` broadens the rule.

A command whose working directory is outside the project, inside an approved
[write access path](project-review.md#additional-access-paths) or a verified Hub
worktree of the project, is decided as the project would decide it: every
`project` reference in its checks covers that folder as well as the project.
`cwd: {within: {root: project}}` passes there, `outside` excludes it, trusted
script operands may be files in it, and the project's own exclusions, such as
`.shield`, still apply. Only the working directory selects the folder. A command
started in the project that names a file in that folder, such as
`node /path/to/root/build.mjs`, is decided as an outside path; run it from that
folder instead. A Hub worktree counts only when Hub's own record for the
project lists it and the checkout still matches that record; without Hub, or
with an unreadable record, sibling folders stay outside the project. A folder
registered with `hub workspace attach` doesn't count, even inside the project:
if it has its own Shield configuration, it is
[a separate project](hook-refusal-codes.md#invalid-context). Read
access paths, agent temporary folders, a folder that contains the project and a
folder that overlaps Shield's own files or a protected agent folder grant no
command location. Of nested folders, the innermost holding the working
directory is used. File, web and MCP tool requests still check `project`
against the project alone, and session grants and `shield run` launches keep
the project as their location.

An Allow must cover all affected resource actions. Fixed native rm/rmdir/cp/mv
forms and typed file operations account for source and effective destination
paths. Bounded native `cat`, `head`, `tail`, `wc` and `ls` forms model
read operands; unsupported options and helpers retain incomplete coverage. Bare
`ls` reads the current directory. The other four commands use `-` for stdin.
GNU listing options such as `--time-style=long-iso`, `--sort=size` and
`--zero` leave path checks in place. An optional value, as in `--color=auto`,
must be attached. Shield treats the next word after `--color` as a path.
`ls -R` and `ls --recursive` read each operand's visible descendants. With
`-a`, `-A`, `-f`, `--all`, `--almost-all` or a macOS or BSD superuser, the
check covers hidden entries too. An excluded path the listing can reach
blocks it. Shield cannot verify recursive walks with `-L` or `--dereference`.
The BSD options `-T` and `-D FORMAT` only change time output.
GNU `ls -T COLS` takes the next word as its tab size when the first `T` ends
the option word. Shield keeps BSD's interpretation of that word and also checks
the current folder for GNU's default listing. `-w` and `-I` work the same way.
The first `D` in a BSD option word takes the remaining characters as its format,
or the next word if `D` is last. GNU `ls -D` takes no value, so Shield checks
attached letters as flags, including `R` in `-lDR`. A separate format leaves
the read unchecked if it is missing, starts with `-`, follows an operand, or
names an existing path. GNU treats a plain format word as an operand, so Shield checks later dash
words as paths too. Unknown options, unresolved paths and recursive copies
cannot establish positive containment. Observations are fresh per request.
Fixed operations use direct path facts. Bounded search metadata checks are
described below. These checks are verified on macOS only.

Fixed `find` metadata listings check each start point recursively (existing
entries only) and each reference path of `-newer`, `-anewer`, `-cnewer`,
`-Bnewer`, `-mnewer` and file-based `-newerXY` (`X` and `Y` in `a`, `B`, `c`,
`m`) as a non-recursive read target. For example, `find src -newer package.json`
checks `src` as a walk and `package.json` as a reference; a reference that is a
symbolic link is checked where it points. Listing actions such as `-print`,
`-print0` and `-ls` are modeled, while deletion, command execution (`-exec`,
`-execdir`, `-ok`, `-okdir`), file-output actions (`-fprint`, etc.) and
timestamp `-newerXt` forms remain unmodeled.

### Check paths in command arguments

`argument_paths` checks paths explicitly supplied to a tool without claiming a
complete resource model for everything that tool executes. It requires
`argument-paths-v1`, `argument-rules-v1` and `location-v1`; read/write root unions
also require `access-paths-v1`. For example, in a rule's requirements:

```yaml
argument_paths:
  grammar:
    kind: options
    prefix: [build]
    flags: [--locked]
    values: [--manifest-path, --target-dir]
    operands: false
  options:
    --manifest-path:
      path: {within: {root: read}}
    --target-dir:
      path:
        within: {root: write}
        exclude: [{root: project, path: .shield}]
      recursive: true
```

The grammar must parse the complete invocation. Every occurrence of each selected
option is checked with physical symlink/ancestor resolution; unknown syntax or
unresolved context fails the requirement. `operands: {path: ...}` beside `options`
checks positional operands. Absent options introduce no paths; use `require_all`
in the grammar when one must be supplied. These checks do not constrain implicit
configuration, build scripts, imports or runtime file access. The rule still
needs its own execution decision and `on_unmet` branch.

Relative paths resolve from the folder the command runs in. For a tool that
resolves them from a folder another option names, list that option and its
aliases in `relative_to`. This requires `argument-path-folder-v1`. Here
`acme --cwd packages/example --config ../../acme.config.mjs` reads a file at the
project root:

```yaml
argument_paths:
  grammar:
    kind: options
    prefix: []
    flags: []
    values: [--cwd, -d, --config]
    operands: false
  options:
    --cwd: {path: {within: {root: project}}}
    -d: {path: {within: {root: project}}}
    --config:
      path: {within: {root: project}}
      relative_to: [--cwd, -d]
```

Each listed option needs its own path check, as above, without `relative_to`.
The grammar must refuse unknown options, and its prefix can only hold literal
words that are not options. A relative path stays unverified when the command
uses more than one listed option, or when the folder isn't a plain path. If the
folder is a link, the path has to pass whether the tool follows the link before
or after it applies `..`.

With `argument-path-indices-v1`, add `operand_indices: [0]` beside `operands`
to check only the first parsed positional operand, such as the script in
`node FILE status`. Indices are zero-based after prefix and option parsing;
each selected operand must be present. The complete argument grammar still
parses the request. Leave the list out to check every operand.

A rule with [execution trust](#trust-a-bounded-command-that-executes-code) can use `[0]` for
a project script that takes its own arguments. The rule and path check must share
a grammar with `parse: stop_at_operand`, at least one operand, no prefix, and no
options other than `flags`. This custom rule allows
`node tools/check.mjs status ../out.json` from the project root, and the same
script by its absolute path:

```yaml
id: project-tools-with-arguments
decision: allow
trust_execution: true
conditions:
  domain: argv
  executable: node
  cwd: {exact: {root: project}}
  arguments:
    kind: options
    prefix: []
    flags: []
    values: []
    parse: stop_at_operand
    operands: {match: {regex: '.+'}, min: 1}
requirements:
  environment: {unset_or_empty: [NODE_OPTIONS]}
  argument_paths:
    grammar:
      kind: options
      prefix: []
      flags: []
      values: []
      parse: stop_at_operand
      operands: true
    operand_indices: [0]
    operands:
      kind: file
      path:
        within: {root: project}
        match: {regex: '^tools/.+[.]mjs$'}
on_unmet: {decision: ask}
```

Keep the script's `match` narrow. Some tools read a bare first word as a
subcommand even when a file has that name: `node inspect FILE` debugs `FILE`.
Requiring a folder and a file extension excludes those words. Execution trust
covers everything the script does with its remaining arguments.

To accept flags before the script, list them in `flags` in both grammars. For
Python, `flags: [-B, -u]` covers `python3 -B tools/check.py --verbose`. Shield
doesn't know what a flag does, so list only flags that leave the tool running
that one script. Leave out `--test`, whose later operands are more test files
that must all be checked, and Python's `-i`, which reads more code afterwards.
Options that take a value, such as `--import FILE`, can't be used with `[0]`
because the value could be code.

An option that names a Git repository, such as `git --git-dir`, can set
`accept: verified_main_checkout` on its selection. Shield then checks the
named folder and every folder Git reads repository data from through it. A
value naming a file must be a linked worktree's Git file whose administrative
folder links back to it. In a Hub workspace, a `within: {root: read}` or
`within: {root: project}` check also accepts repository folders in the main
checkout that Hub confirms the workspace belongs to, outside its `.shield`
folder and Shield's protected paths. This requires `argument-path-git-file-v1`
and cannot be combined with `recursive` or `kind`. The work tree is not part
of this check; select `--work-tree` as its own path.

```yaml
argument_paths:
  grammar:
    kind: options
    leading: {flags: [], values: [--git-dir]}
    prefix: [log]
    flags: [--oneline]
    values: []
    operands: false
  options:
    --git-dir:
      path: {within: {root: read}}
      accept: verified_main_checkout
```

When a command option may point to a file either in the project or in a
temporary folder Shield verifies belongs to the requesting session (such as an
executable test configuration passed to `--config`), set
`accept: verified_session_temp` on a bare `within: {root: project}` selection.
This requires `session-temp-root-v1` and works with `kind: file`, `exclude`,
and `match`. Antigravity's verified conversation `scratch/` folder currently
supplies this root (see
[Antigravity's session files](google-agents.md#session-files-mcp-tool-schemas-and-built-in-skills));
other agents currently supply none, so the selection accepts only project paths
there. Shared temporary folders (`/tmp`, `/var/tmp`), external
`access_paths.write` roots, symlinks resolving outside the verified scope, and
protected paths still fail the check. When no session temporary observation is
available (such as in offline previews), project files still pass while paths
outside the project fail cleanly instead of falling back to `write`. Any path
predicate can also target verified session temporary folders directly with
`{root: session_temp}`.

```yaml
argument_paths:
  grammar:
    kind: options
    prefix: [test]
    flags: []
    values: [--config]
    operands: true
  options:
    --config:
      path: {within: {root: project}}
      kind: file
      accept: verified_session_temp
```

For GNU Make, Shield also checks directory changes in command-line order. Each
relative `-C` or `--directory` value resolves from the previous directory. Shield
checks other selected paths, such as `-f` makefiles and `-I` include directories,
from the final directory, even when those options precede a directory switch.
Declare a path selection for each directory option spelling your grammar permits,
and let the grammar parse those options individually.

### Search files with grep and ripgrep

Shield models a bounded set of GNU and BSD `grep` options. Options that only
shape matching or output, such as `-A1`, `-o`, `-m 3` or `--color=always`, need
no listing. The checked paths are the files grep reads: explicit regular files
and directories, plus `-f` pattern files and `--exclude-from` files. Without
`-r`/`--recursive`, grep reads none of the files inside a directory operand, but
Shield checks the directory as `grep -r` would walk it, since an ambient
`GREP_OPTIONS` can add recursion. A missing operand or pattern file inside
permitted locations is checked through its existing parent directories and
links, and grep reports it. A pattern given with `-e` or `-f` makes every
operand a path. A grep that names no file, such as `git show HEAD:yarn.lock |
grep -n -A1 PATTERN`, reads only its input and meets a read requirement. A
recursive search reads every existing entry below each directory, hidden ones
included, and follows no descendant links; without a path it checks the working
directory. `--include`, `--exclude` and `--exclude-dir` are accepted but do not
narrow the checked footprint. An unquoted `--include=*.prisma` reaches grep
unchanged when no file in the working directory matches it, as in the shell;
when a file does match, Shield asks for a rewrite that quotes every such filter
so grep receives it literally, for example `--include='*.prisma'`. Options can
follow the operands, as in `grep -n PATTERN -A 45 FILE`, when the option and a separate value name no
existing path; under `POSIXLY_CORRECT` grep would read those words as files.
`-R`, BSD `-S`/`-O`, a bare `-C` or `--context`
(write `-C3` or `--context=3`), ambiguous abbreviations and options outside the
modeled set remain unverified. `-d`/`--directories` accepts exact lowercase
`read`, `skip` or `recurse`; other values remain unverified. Fixed `rg` forms search a pattern in explicit files or
directories, the working directory when none is given, or list them with `--files`.
Options are read the way ripgrep reads them, anywhere before `--`, so
`rg -n PATTERN src -g '*.ts'` checks `src`. Options that only shape matching or
output, such as `--sort`, `-o`, `--json` or `-e PATTERN`, need no listing.
`-f` pattern files and `--ignore-file` files are checked like explicit files.
Walks follow no descendant links; explicit operands still follow links and receive
containment/exclusion checks. Content searches can honor ignore files and glob
filters or search hidden files with `--hidden`. Their footprint conservatively
includes existing hidden descendants; declared policy exclusions still apply.
Native callbacks check explicitly named protected paths and auxiliary files,
without scanning search descendants or imposing directory-size or depth limits.
A search of an approved folder follows policy even when protected files exist
below it. Inside the project, direct reads and listings of Shield's project
policy, runtime state, caches and agent settings follow ordinary policy and
declared read exclusions. This applies to both policy versions and the bounded
SDK text reader. Agent settings changes follow ordinary policy too; the write
and removal protections for Shield's policy files and state still apply. Shield's per-user state
and caches outside the project stay blocked.
`--no-ignore` without glob filters supplies a visible-only footprint.
A `--files` listing supports `--hidden` and globs and skips the native
content check; declared policy exclusions still apply. Shield recognizes a
listing the way ripgrep parses it, so `rg -e --files src` is a content search
for the text `--files`. The program a listing runs is checked like a write, so
an executable inside Shield's project state stays blocked. Hidden listings retain
the existing-entry footprint even with `--no-ignore`. A `-` operand, helper programs (`--pre`,
`--pre-glob`, `-z`, `--hostname-bin`), `-L`/`--follow`, informational modes such
as `--version` and options ripgrep does not define remain unverified. `--no-config` is optional. Shield trusts ambient ripgrep configuration
and evaluates the submitted arguments; flags injected by `RIPGREP_CONFIG_PATH`
are outside these checks. Use `--no-config` when config-free execution is desired.

### Approved file and folder paths

Paths approved for writing are also readable; a separate read approval is not
needed. Access paths can name files or folders. An existing file grants access
to that file, while a folder covers its contents. A file entry does not prevent
access through other approved paths. If Shield cannot verify a path, it reports
the failed check rather than asking for another folder approval.

For explicit access policy, configure roots and content exclusions in
[policy files](policy-files.md#declare-project-access). To select a write that
can reach a path within a recursive effect, use
`targets: {action: write, any: {reaches: {root: project, path: private/}}}`.
Declare `path-reaches-v1` with `location-v1` in documents that use this
predicate.

### Write Git diff output

Shield checks explicit output files as write targets for `git diff`,
`git show`, `git log`, `git diff-tree`, `git diff-index` and `git whatchanged`.
For example, `git diff HEAD --output=review.diff` can satisfy
`targets: {action: write, all: {within: {root: write}}}` when the output
resolves inside a writable root. Relative destinations use Git's working
directory, including changes from `-C` that the policy normalizes. The model
accepts one leading `--no-pager` or `-P`, then one no-op editor setting
(`-c core.editor=true`, `-c core.editor=:`, `-c sequence.editor=true` or
`-c sequence.editor=:`), and leaves other global options unverified.

Shield checks every `--output=FILE` and `--output FILE` before `--`.
Recognized options such as `--line-prefix` consume their values first.
Unknown option syntax, missing or empty output values, apparent output options
after `--`, and earlier shell operations that may change the filesystem leave
the write footprint unverified. A direct file comparison can read outside the
repository even without `--no-index`. When `git diff` can compare files directly,
a writable output alone supplies insufficient coverage. One of the first two
operands that names no file, such as the revision in
`git diff main --output=review.diff -- src` or `HEAD~1...HEAD`, rules the
comparison out, because Git refuses it before reading either file. That
operand must not share the output's name, since Git creates the output first.
Commands without `--output` supply no write evidence. In a pack, use a
precondition that matches the output option so Git commands that print
to standard output continue through the pack's ordinary rules.

### Read and transform file content

Fixed `sed`, `awk`, `jq`, `sort`, `uniq`, `cut`, `diff` and `cmp` forms model
explicit regular-file inputs, including contained symlink targets. Read-only
forms accept missing inputs too, unless an earlier command in the same request
could create them: Shield checks their paths and lets the
tool return its normal file-not-found error. `nl` also accepts a directory
operand, which it reports without reading the files inside. Outside or excluded
paths, dangling symlinks and other unverifiable inputs remain restricted. Sed supports
scripts of `p`, `d`, `n`, `N`, `s`, `y`, `w`, `W`, `r` and `R` commands and
`{…}` blocks (including nested and addressed blocks), separated by `;` or
newlines, each with an optional numeric, `$` or slash-delimited regex address
or range, including mixed ranges, escaped slashes, `I`/`M` regex flags and `!`
inversion. For example, `sed -n '/start/,/end/p' FILE` reads only FILE.
Supply a positional script or one or more `-e` expressions before the input
files. Shield checks the expressions in order as one script.
`s` accepts the
`g`, `p`, number, `i`/`I`, `m`/`M` and `w` flags. Files a script writes (`w`,
`W`, the `w` flag) are write targets and files it reads (`r`, `R`) are read
targets; a file name runs to the end of its line, so inside `{…}` a closing
`}` after one goes on the next line. In-place editing (`-i`,
`-iSUFFIX`, `--in-place[=SUFFIX]`) makes each input a write target too, plus
its backup when a suffix is given; when either name is a symbolic link, the
write target is the link itself, which sed replaces. For `-i WORD`, BSD sed
takes WORD as the backup suffix. GNU sed can take WORD as its positional script
or as an input when `-e` supplies the script. Shield checks the combined file
targets of both readings. For example, `sed -i '' 's/a/b/' notes.txt` can name
`s/a/b/` as an additional input. With `sed -i '' -e 's/a/b/' notes.txt`, GNU sed
can parse `-e` as an option or take the remaining words as input names when
option scanning stops at the empty word.
When the whole command is that one sed invocation, with literal words and no
redirections or variable assignments, it is checked through an agent hook, and
it keeps no backup and writes no `w` file, sed creates nothing it could then
edit, so a named input that does not exist adds no target. A backup or `w` file could create a later
input, and so could anything else the command runs, so in those cases a missing
input leaves the edit unmodeled. `-iSUFFIX` means the same to both.

A missing name that only GNU sed would edit, such as `s/a/b/` in
`sed -i '' 's/a/b/' notes.txt`, also adds no target in a longer command when
every earlier step is one of these:

- a step Shield knows changes no files, such as `cd`, `echo` or a read-only
  `sed` or `sort`, as in `cd docs && sed -i '' 's/a/b/' notes.txt`;
- another such edit with no backup or `w` file, as in
  `sed -i '' 's/a/b/' a.txt && sed -i '' 's/c/d/' b.txt`.

After any other step, including `sed -i.bak`, `ln`, an output redirection and
commands such as `make`, the missing name leaves the edit
unmodeled. So does running the edit in a loop or a background job, beside a
pipeline stage that may change files, or after a `cd` that follows an edit. Run
the edit as its own command instead.

Rules decide these targets like any
other read or write, so an Allow limited to project reads does not cover an
edit. The `e` command and flag, empty or unbalanced blocks, blocks nested
deeper than 32 levels, and GNU's `*` backup
suffixes remain unmodeled; awk supports print statements of
numeric fields, optionally with `-F`; jq supports expressions that compute only
from supplied data, such as field lookups, `select`, `map`, `sort_by`, `@tsv`
and variables from `as` or `--arg`. `--slurpfile NAME FILE` binds an array of
parsed JSON values and `--rawfile NAME FILE` binds text. Rules that check read
targets see each binding file, including one named `-`, alongside the
positional input paths.

jq can also read its program from a file named right after `-f` or
`--from-file`, as in `jq -r -f filter.jq data.json`. The program file is
another read target, and Shield checks its contents like an inline program.
The form stays unmodeled when the file is missing, isn't a regular file, is
larger than 64 KiB, or could be changed by an earlier command in the same
request. Shield reads the file when it decides the request, so a change made
between the decision and the run isn't checked.

Environment and input builtins (`$ENV`, `env`, `input`, `inputs`), function
definitions and modules (`import`, `include`, `-L`) remain unmodeled, inline or
in a program file.
Sort output files, uniq's second output operand and arbitrary programs
remain unmodeled. Options precede the program and file operands, except that
jq accepts them in any position before `--`, as in `jq '.name' -r data.json`.
A positional `-` reads standard input. Packs decide whether to allow these forms
or ask.

On macOS and Linux, `diff` accepts `/dev/null` as an empty input, so
`diff -u /dev/null new-file.txt` needs access only to `new-file.txt`. Only that
exact path counts: other devices, and links or files that resemble it, get the
usual checks.

### Base64 transformations

Base64 encoding and decoding model file operands and input options as reads,
and output options as writes. Standard input/output and `-` name no file.
A rule can check both read and write targets: a complete stream transformation
proves when either collection is empty. GNU `-i` ignores garbage; macOS `-i`
names an input file. The model handles decoding, wrapping, attached values,
short clusters, repeated file options and `--`; unknown options and malformed
arguments remain unverified. Every file still needs its usual path permission,
including resolved symbolic links. Windows Base64 semantics are unmodeled.

For example, baseline coverage can allow `COMMAND | base64 -d | grep PATTERN`.
The producer and every downstream command keep their own policy decisions;
decoding grants no permission to execute the decoded data.

### Create directories and files

Fixed `mkdir`/`touch` forms model writes;
`mkdir -p` supports new paths but operands containing `..` remain unverified.
Touch reference/date options and its special `-` operand remain unverified.
For these four models, options precede operands; a leading `--` admits literal
option-like operands. These models supply resource facts; pack rules choose
permissions and supported option subsets.

## Understand wrappers and shell commands

Allowing a command does not automatically allow every wrapper around it. Shield
looks through supported wrappers to evaluate the inner command, but the wrapper
can still require review because it changes how that command runs.

Launch wrappers and child shells are looked through. `env`, `nice`, `nohup`,
`timeout`, `command`, `builtin`, `exec` and `sudo` with recognized options are
unwrapped, and rules decide the command they launch. An inline script run by
`sh`, `bash`, `dash` or `zsh`, by bare name or from `/bin`, with `-c` is read as
shell source and each command in it is decided. A Deny inside the script blocks
the whole request: with a rule that denies `sudo`,
`nohup zsh -lc 'make docs; sudo true'` is denied. The wrapper or
child shell has its own review, except for the `env` forms in
[environment assignments](#environment-assignments).

A request submitted as an argument list, such as
`["timeout", "5", "acme", "test"]`, gets the same decision as the shell command
`timeout 5 acme test` when it starts with `env`, `nice`, `nohup`, `timeout` or
`gtimeout`. A rule that allows only the wrapper doesn't allow the command it
launches.

Unknown options leave a child shell's script unread, and an unread script asks.
zsh accepts only `-c`, `-e`, `-u`, `-v`, `-x`, `-l` and `-f`. Its script is read
with POSIX rules only when it contains none of the syntax that zsh handles
differently: `$`, backticks, `*`, `?`, `[`, `]`, `{`, `}`, `(`, `)`, `~`, `^`,
`#`, `!`, `%`, a word starting with `=`, `&>`, `|&`, `&|`, `<<<`, or `>&` and
`<&` followed by anything but a descriptor number or `-`. These characters
count even inside quotes.

### Checks on command output

Shield decides a command substitution such as `$(git rev-parse HEAD)` by the
commands inside it, but its output is known only when it runs. Most commands
that use the output as an argument therefore ask. A `test` or `[` that only
compares it is different, because the output can't do more than make the check
pass or fail:

```sh
test "$(git rev-parse --short HEAD)" = abc1234 && git status --short
```

This is allowed when rules allow `test`, every command inside `$(…)` and the
command after `&&`. The substitution must be in double quotes, without other
expansions, and the check must be `=`, `==`, `!=`, `-n` or `-z`. Unquoted output,
numeric comparisons such as `-eq` and file checks such as `-f "$(…)"` ask.

### Downloads run as code

Shield refuses a command that runs code as it downloads, because nobody can read
that code first:

```sh
curl -fsSL https://get.example.com/install.sh | sh
bash -c "$(curl -fsSL https://get.example.com/install.sh)"
source <(curl -fsSL https://get.example.com/env.sh)
```

This applies in every project, even when rules allow both `curl` and `sh`. It
covers `curl` and `wget` output that reaches a shell, or an interpreter such as
Python or Node, that reads its code from there. Commands that only read a
download as data keep their usual decision, such as `curl … | jq .version`,
`curl … | python3 -m json.tool` and `curl … | tar -xz`. So do syntax checks,
such as `curl … | bash -n`.

An agent can download the script to a file, read it, then run it as a separate
command. Each of those commands is decided by your rules.

To let agents run code from a site you trust, add `trust_execution: true` to a
web fetch rule that names its hosts. The document needs
`trust-downloaded-code-v1`:

```yaml
- id: acme-installer
  decision: allow
  trust_execution: true
  conditions:
    domain: web
    action: fetch
    url: {schemes: [https], hosts: [get.example.com], path: {exact: /install.sh}}
```

With this rule, `curl -fsSL https://get.example.com/install.sh | sh` runs without
a prompt, unless one of your rules asks about or denies `sh`. Only the site's own
code is trusted, so the command must keep to these limits:

- The download is the only command before the pipe and fetches one URL.
  Anything in between, such as `tee`, could change the code.
- `curl` prints only the script. Options that add to it or select part of it,
  such as `-w`, `-i` and a `Range` header, are refused.
- The shell takes only arguments for the script, as in `sh -s -- --yes`.
- The web rule decides the download, so the command must be a
  [recognized fetch](#allow-searches-and-documentation-fetches). `wget` needs
  `--no-hsts`, and a rule for the `curl` command itself, a `~/.curlrc` or proxy
  settings can keep web rules from applying.

The `bash -c "$(…)"` and `<(…)` forms ask, and so does a shell inside a group or
function. The script can still load files from the current folder, as a Python
`import` does.

The rule trusts whatever the site serves, now and later. Name a path when you
can. `curl -L` follows redirects to other hosts; to rule that out, add
`request_fields: {/redirects: {exact: none}}`.

To allow one exact command instead of a site, approve an exact-request rule for
it. Neither exception overrides a rule that denies one of the commands.

Shield follows the text of the command, so it can't see a download made inside
a script or container, by another program, or in a PowerShell pipeline such as
`irm … | iex`, which asks.

### Environment assignments

A literal `NAME=value COMMAND` and an `env` that only sets literal values or
clears variables are decided on the command they launch. `TMPDIR=/tmp cargo
test`, `env TMPDIR=/tmp cargo test` and `env -u NAME -i cargo test` get the
same decision as `cargo test`. `env` may use `-i`, `--ignore-environment`,
`-u NAME`, `--unset NAME`, `--unset=NAME` and `--` before its assignments.
`env -C DIR` and `--chdir` also unwrap, but the command runs in a folder that
Shield does not observe, so the user decides. `env -S`, other options, a value
known only when it runs, such as `NAME="$VALUE"` or `NAME=$(…)`, and a name
that is not a variable name keep their own review.

Shells match no files against a value set before the command, so an unquoted
`?`, `*` or `[` there is literal:
`DATABASE_URL=postgresql://127.0.0.1/acme?schema=test npm test` is decided like
the quoted form. After `env` the same text is an argument; quote it there.

Assigning a variable that changes what a program runs asks and names the
variable:

- Shield's loader and startup variables: `PATH` (and zsh's `path`),
  `DYLD_*`, `LD_*`, `GCONV_PATH`, `GLIBC_TUNABLES`, `BASH_ENV`, `ENV`,
  `ZDOTDIR`, `SHELLOPTS`, `BASHOPTS` and `PS4`.
- Shield's configuration and helper variables: `HOME`, `XDG_CONFIG_HOME` and
  `XDG_CONFIG_DIRS` change which configuration files other programs read, and
  those files can run commands, such as Git's pager or hooks.
  `SSH_ASKPASS` and `SUDO_ASKPASS` name a program that runs when a password
  is needed. `HOME=/tmp/acme git status` asks and names `HOME`.
- Variables a selected pack declares under `code_variables`, named with the
  pack. A tool's pack declares the variables its tool runs as code, such as
  Cargo's `RUSTC_WRAPPER`, Git's `GIT_SSH_COMMAND` or Node's `NODE_OPTIONS`.
  A declaration applies to every command while the pack is selected, because
  child processes inherit the variable.

```yaml
# In a pack
capabilities: [code-variables-v1, structured-rules-v1]
code_variables:
  - name: RUSTC_WRAPPER
    reason: Cargo runs this program in place of rustc.
  - name: CARGO_TARGET_*_RUNNER
```

Other variables, such as `TMPDIR` or a test's `ACME_TEST_DIR`, need no rule.
A tool variable that no selected pack declares is treated the same way.
Native hooks still check assignment values that name protected paths. A rule
for the launched command that requires environment evidence, such as
`environment`, is not satisfied by a submitted assignment.

### Allow explicit environment assignments

Add `command_environment` to an argv rule's `requirements` to explicitly
allow assignments that would otherwise ask, such as a reviewed value of a
variable that Shield or a pack treats as code, in `NAME=value COMMAND` and
`env NAME=value COMMAND` Bash and POSIX shell requests, and in argument lists
that start with `env`. When the rule
matches, it checks every submitted assignment, and its `on_unmet` decides any
it does not cover. Each variable name maps to one constraint. Use `exact` for a literal
value, including the empty string, or `within: {root: read}` for a path within
the [approved read roots](project-review.md#additional-access-paths).

```yaml
id: run-acme-fixture
decision: allow
conditions:
  domain: argv
  executable: acme
  arguments: {kind: exact, values: [test, catalog]}
requirements:
  command_environment:
    ACME_MODE: {exact: fixture}
    ACME_REGISTRY: {within: {root: read}}
on_unmet:
  decision: ask
```

The same rule covers `ACME_MODE=fixture ACME_REGISTRY=./fixtures acme test catalog`
and `env ACME_MODE=fixture ACME_REGISTRY=./fixtures acme test catalog` when the
path is within the approved roots. Relative paths start at the launch working
directory. Shield follows symlinks when checking containment, and native
hooks keep their protected-path checks.

The rule that supplies the Allow must cover every submitted assignment,
including repeated variable names. Declared variables are optional, so the
rule can also cover `acme test catalog`. An undeclared name or a disallowed
literal value uses `on_unmet` when Shield can inspect the launch. Expansions,
unsupported `env` options, and other shell effects keep their own review.
The separate `environment` predicate still requires available environment
evidence. A submitted assignment alone cannot satisfy it.

To run your test commands with a temporary `HOME`, add
`HOME: {within: {root: read}}` to the test command's `command_environment` and
approve a scratch folder such as `/tmp/acme-scratch` as a read root. Then
`HOME=/tmp/acme-scratch/home acme test catalog` is allowed, while a `HOME`
outside the approved roots asks. As with any rule that has
`command_environment`, every variable the rule doesn't name, such as
`TMPDIR`, also asks, so list the ones your tests set. Configuration files in
the folder `HOME` names then act as code for the command. The read roots
include the project and the write roots, which agents can write to, so
`HOME=. acme test catalog` is also allowed and runs any configuration an agent
wrote in the project. When your tests always use the same folder, use
`HOME: {exact: /tmp/acme-scratch/home}` instead. `within` checks the whole
value as one path, so don't use it for a list of folders such as `PATH` or
`XDG_CONFIG_DIRS`. A `HOME` that a test harness sets on a process, rather than
a shell assignment in the request, is not affected.

When writing a policy document directly, include `command-environment-v1` and
`requirements-v1` in its capabilities. The read-root form also uses
`location-v1` and `access-paths-v1`.

### Pin an executable by BLAKE3 digest

Add `executable_blake3` to an argv rule's `requirements` to pin a canonical
absolute executable inside the project by its 64-character hexadecimal BLAKE3
digest. The rule must specify an absolute `executable` path, `arguments.kind:
exact` and `cwd: {exact: {root: project}}`. Shield hashes the regular file at
decision time (up to 512 MiB, without following symlinks) and takes `on_unmet`
when the file is missing, redirected, larger than 512 MiB or has a different
digest. Combine it with `requirements.command_environment` to review a local
build alongside explicit environment assignments. When writing a policy
document directly, include `executable-blake3-v1` and `requirements-v1` in its
capabilities.

### Other rule domains

Rules also cover `shell`, `file`, `web`, `mcp` and completely bound
`exact_request` inputs. File rules permit SDK reads, for example:

```yaml
id: notes
decision: allow
conditions:
  domain: file
  action: read
  sources:
    all: {exact: {root: project, path: notes.txt}}
```

This rule needs `location-v1` and `structured-rules-v1`. See the
[capability reference](rule-reference.md#capabilities) for other features.
Pack documents also declare identity and release metadata. Pack and custom rule
decisions are each one of `allow`, `ask` or `deny`.
A pack rule can set `fallback: true` so it applies only when no other pack
decides the request, such as a broad review rule a tool-specific pack replaces.

### Trust a bounded command that executes code

Set `trust_execution: true` on an Allow rule when you want Shield to permit
the code run by a matching invocation, including its imports and child
processes. The rule needs a literal executable or
[a check on its folder](#trust-python-in-any-virtual-environment), a working
directory inside the project or an approved write folder, and an argument
grammar that checks the complete command. A policy file using this field declares `trust-execution-v1`.

These argument grammars are bounded:

| `arguments.kind` | Accepted when |
| --- | --- |
| `exact` | Always |
| `sequence` | `rest.kind` is `none` or `each` |
| `options` | `operands` is `false` or a matcher, and `unknown_options` is not `skip` |

`options` can also use `operands: true` with `parse: stop_at_operand` to
[trust the program a command launches](#trust-programs-a-command-launches).
`any`, `prefix` and `risk_tokens` leave arguments unchecked, so Shield refuses
them with `trust_execution` and names the field to change.

A plain Allow rule accepts any of these grammars. `trust_execution` only adds
trust in the code the command runs. Leave it out when Shield already allows the
command with the plain rule, and add it when Shield still asks because it
can't inspect that code.

Use literal arguments or finite choices for fixed tokens. To use a pattern
matcher in a sequence tail or an options grammar's operands, include a fixed
token such as a script or subcommand whose choices are all nonempty and start
with a character other than `-`. The grammar's count limits still apply.

An options grammar can also use a pattern matcher with an `argument_paths`
check that requires every operand to be an existing regular file in the
project (`root: project`) or in any approved write folder, including the agent's
temporary folders (`root: write`). A shared temporary folder such as `/tmp` can
also hold files the agent didn't write, so match a narrower path when that
matters. Declare `kind: file` on the path operand selection and use the same
prefix and option parsing in both grammars. If the prefix is empty or only
`--`,
require at least one checked operand. At the top level, omitting a parser
setting is equivalent to supplying its default. The path grammar can use
`operands: true` when the rule's argument grammar already sets the operand
selector and count. For a script that takes its own arguments, `operand_indices: [0]`
can [check only the script](#check-paths-in-command-arguments).

This rule trusts one project test operation. The same rule can cover multiple
test files when its [argument and path checks](#check-paths-in-command-arguments)
describe their shared scope.

```yaml
id: project-python-tests
decision: allow
trust_execution: true
conditions:
  domain: argv
  executable: python3
  cwd: {exact: {root: project}}
  arguments: {kind: exact, values: [-I, -m, unittest]}
```

For a folder of project scripts, match one operand and check that it resolves
to an existing regular file inside the trusted folder. This custom rule covers
`node tools/status.mjs` and `node ./tools/nested/check.cjs` from the project root.
It requires an observed empty or unset `NODE_OPTIONS` so the invocation cannot
preload additional code through that variable.

```yaml
id: project-tools
decision: allow
trust_execution: true
conditions:
  domain: argv
  executable: node
  cwd: {exact: {root: project}}
  arguments:
    kind: options
    prefix: []
    flags: []
    values: []
    operands: {match: {regex: '^(?:[.]/)?tools/.+[.](?:js|cjs|mjs)$'}, min: 1, max: 1}
requirements:
  environment: {unset_or_empty: [NODE_OPTIONS]}
  argument_paths:
    grammar:
      kind: options
      prefix: []
      flags: []
      values: []
      operands: {match: {regex: '^(?:[.]/)?tools/.+[.](?:js|cjs|mjs)$'}, min: 1, max: 1}
    operands:
      kind: file
      path:
        within: {root: project}
        match: {regex: '^tools/.+[.](?:js|cjs|mjs)$'}
on_unmet: {decision: ask}
```

To update an existing project rule, run `shield rule edit RULE_ID` and provide
the complete rule as JSON with the existing ID. Shield shows the change for
confirmation. For a YAML policy document, declare `structured-rules-v1`,
`argument-rules-v1`, `argument-paths-v1`, `argument-path-file-kind-v1`,
`location-v1`, `regex-v1`, `requirements-v1`, `environment-unset-or-empty-v1`,
and `trust-execution-v1`.

When this rule applies, its Allow takes precedence over a generic pack Ask and
covers the interpreter's code execution. The same applies to `sh`, `bash` and
`zsh` when they run a checked script file. Shield blocks shell trust if it
observes a nonempty `BASH_ENV` or `ENV` (for `sh`/`bash`) or `ZDOTDIR` (for
`zsh` without `-f`/`--no-rcs`); add `environment: {unset_or_empty: [...]}` to
the rule when you also want to require environment evidence when none was
reported. `-c` scripts Shield can't read, `-s`, `-i`, `+` options, login or
rc-file options, and scripts on standard input keep asking. A missing file, a
link that resolves outside `tools/`, or unavailable environment evidence still
requires review.

In Bash and POSIX shells, the same rule can cover a direct literal invocation
in a sequential or `&&` list, or as a stage of a `|` pipeline. For example,
`node tools/check.mjs && git status --short` can be allowed when both commands
pass their respective checks. Every operation in the list or pipeline still needs coverage
and permission, and the other members can have their own redirections. A command
after `cd folder &&` is checked from that folder with the same environment.
Earlier commands can invalidate evidence a later command needs. For example,
`export` or `source` can change variables, so a rule that checks the environment
asks for a command that runs after them.

A trusted stage can read the output of the stage before it, as in
`git status --short | node tools/check.mjs`. Shield treats that input as data
for the code the rule trusts. So don't set `trust_execution` on a rule for a
command that reads code from its input, such as an interactive interpreter
(`python3 manage.py shell`) or a script operand of `-`.

Pipeline stages run at the same time, so one stage can change files while another
starts. A rule that checks files, like the `project-tools` example above, works
as a stage when Shield knows that every other stage only reads, as in
`node tools/check.mjs | head -50`. Read-only, print-only and check-only commands
such as `date` (without setting the clock), `uptime`, `sleep`, `whoami`, `id`,
`hostname` (without setting it), `uname`, `[` / `test`, metadata-only `ps`, `du`,
`which`, `rustfmt --check`, `git grep`, `git branch` listings, read-only `gate`
commands and `NAME --version` or `NAME --help` also preserve file evidence for
later commands. So do these commands in the forms that can't change files:

| Command | Preserves file evidence | Counts as a possible change |
| --- | --- | --- |
| `awk` | A program given as an argument that only filters and prints | `system`, pipes, output files, `@` and program files (`-f`) |
| `file` | Identifying files | `-C`, `-z` and `-Z` |
| `sqlite3` | `-readonly` with queries as arguments, such as `sqlite3 -readonly acme.db "SELECT 1"` | Anything without `-readonly`, other statements, calls to `writefile`, `edit` or `load_extension`, dot-commands, `-cmd`, `-init` and SQL on standard input |
| `cargo` | `cargo fmt --check` and `cargo deny check` | `cargo deny check --graph` and other Cargo commands |
| `hub` | `hub config check` and a command's `--help` | Other Hub commands |

A literal output redirection to a file provably
disjoint from a command's checked existing input files preserves `argument_paths`
file checks for non-interpreter commands (for example `rustfmt --check
src/main.rs > target/format.log`); script interpreters keep requiring review
because a script can import files written earlier in the same request. Beside or
after a command that may change files, such as `tee report.txt` or a program
Shield doesn't know, the rule asks, and the message names that command or stage
when it can. Run the command on its own instead. A rule without file checks,
like one that lists `tools/check.mjs` as an exact argument, works beside any
stage your rules allow.

Trust applies to a literal invocation without redirections, assignments,
wrappers or substitutions of its own. A file wildcard counts as the files it
matches, so `cd app && node --test tests/*.test.mjs` is checked like the same
files written out. Shield asks when an earlier command or another pipeline stage
may change which files match. Name the files or run the command on its own. Your
shell may also sort the matches differently from Shield, so a rule that checks
only the first operand shouldn't trust a wildcard with several matches. Write
out other expansions, such as `$FILE` or `{a,b}.mjs`.

`|&` pipelines, `||` lists, groups, subshells and background jobs keep their
usual review. When Shield still asks, its message says why: for example, the command's form, its own redirection, or
an environment requirement it couldn't check. `policy_evaluate` checks an
environment requirement only when you pass the agent's environment in
`context.environment`; Claude Code and Codex hooks report it. For Codex access outside
its sandbox, review a separate [prefix permission](#codex-prefix-rules).

### Trust Python in any virtual environment

A virtual environment's Python has a different path in every project, and often
several in one. Instead of listing each path, match the executable with a
pattern and check its folder with
[`executable_location`](rule-reference.md#executable-location). This rule runs
the tests with any environment in the project or an approved write folder, such
as `.venv/bin/python -m unittest` or `services/api/env/bin/python3 -m unittest`:

```yaml
id: environment-python-tests
decision: allow
trust_execution: true
conditions:
  domain: argv
  executable: {regex: '(?:.*/)?bin/python[0-9.]*'}
  cwd: {within: {root: project}}
  arguments: {kind: exact, values: [-m, unittest]}
requirements:
  executable_location:
    path: {within: {root: write}}
    marker: {file: pyvenv.cfg, levels_above: 2}
    resolve: folder
on_unmet: {decision: ask}
```

`resolve: folder` is needed because `bin/python` usually links to a Python
installed outside the project. The marker requires the `pyvenv.cfg` file that
every virtual environment has, so `bin/python` in another folder still asks. So
do an environment in a folder the agent may only read, and one reached through a
folder link that leaves the approved folders. Use `root: project` to leave out
write folders such as a shared `/tmp`, where other programs can also create
environments.

Name the environment's Python in the command. A plain `python` after
`source .venv/bin/activate` names no folder, so this rule doesn't cover it and
your other rules decide. Location checks aren't available on Windows.

A policy file with this rule declares `structured-rules-v1`,
`argument-rules-v1`, `regex-v1`, `location-v1`, `access-paths-v1`,
`executable-location-v1`, `executable-location-v2`, `requirements-v1` and
`trust-execution-v1`.

### Trust directly supplied inline code

Set `trust_inline_code: true` on a bounded Allow argv rule when you want Shield
to permit directly supplied literal inline programs such as `python3 -c CODE`
or `node -e CODE` (for any interpreter you name, in custom rules or packs). A
policy file using this field declares `trust-inline-code-v1`. Keep asking by
default: omitting `trust_inline_code` leaves inline interpreter commands subject
to approval in shell hooks.

`trust_inline_code` cannot be combined with `trust_execution`, requires
`decision: allow`, a non-fallback rule, a literal `conditions.executable`, a
`conditions.cwd` exact or within `project` or `write`, and a bounded argument
grammar:

- `exact` with a nonempty first token;
- `sequence` with `rest.kind` `none` or `each` and a nonempty literal first
  `prefix` token (such as `-c`); or
- `options` with `operands` `false` or a matcher, without `unknown_options: skip`,
  and either a nonempty literal `prefix` or a required value option in
  `require_all` or `require_any` (such as `values: [-c], require_all: [-c]`).

```yaml
id: inline-python-code
decision: allow
trust_inline_code: true
conditions:
  domain: argv
  executable: python3
  cwd: {within: {root: write}}
  arguments:
    kind: options
    prefix: []
    flags: []
    values: [-c]
    require_all: [-c]
    operands: false
    short_attached: false
    short_clusters: false
requirements:
  environment: {unset_or_empty: [PYTHONPATH, PYTHONHOME, PYTHONSTARTUP, PYTHONINSPECT]}
on_unmet: {decision: ask}
```

When approved, the review states plainly that the rule trusts any inline program
supplied by the caller, including the files it changes and the programs it
starts. Trust applies only to directly supplied literal inline-code invocations
of a recognized interpreter (`python3 -c`, `node -e`/`-p`/`--eval`/`--print`,
`bun -e`/`-p`, `deno eval`, `ruby -e`, `perl -e`/`-E`, `lua -e`) — standalone,
in `;` or `&&` lists, in `|` pipelines, or inside an allowed container command
such as `docker exec app python3 -c CODE` (commands inside `sh`, `bash` and
`zsh -c` scripts still follow their own rules). File, module and standard-input
invocations (such as `python3 script.py`, `python3 -m mod`, `python3 -`,
`node --test FILE`, or `node --require FILE`) never receive inline-code trust.
Code Shield cannot read directly (`python3 -c "$(…)"`, unresolved variables
such as `"$CODE"`, wildcards, redirections, or `curl … | python3 -`) and
startup overrides (`NODE_OPTIONS`, `NODE_PATH`, `BUN_OPTIONS`, `PYTHONSTARTUP`,
preload flags such as `node --require FILE -e CODE`) keep asking. Shield blocks
inline trust when it observes a nonempty startup variable; keep
`requirements.environment` on host rules when you also want absent environment
evidence (such as an offline preview without `context.environment`) to ask.

Inside an allowed container command such as `docker exec app python3 -c CODE`,
`conditions.cwd` checks the host folder the container command is launched from,
while host-file predicates and host `requirements.environment` are unavailable
(so a rule with `requirements.environment` still asks in a container; omit
`requirements.environment` on a rule intended for containers). Container flags
that inject environment or change the working directory (`-e`, `--env`,
`--env-file`, `-w`, `--workdir`) keep asking.

### Trust programs a command launches

Some commands run another program you name, such as
`docker exec app make test` or `git bisect run make test`. Shield checks that
program as its own request, and asks when no rule covers it. To trust what a
launcher runs, end the rule's grammar where the program starts with
`operands: true` and `parse: stop_at_operand`, and set `trust_execution: true`.
The prefix must still name the operation and every option must be listed.

This rule trusts programs started with `docker exec` on the `acme` context:

```yaml
id: acme-container-exec
decision: allow
trust_execution: true
conditions:
  domain: argv
  executable: docker
  cwd: {within: {root: write}}
  arguments:
    kind: options
    prefix: [exec]
    flags: [-i, --interactive, -t, --tty]
    values: [-u, --user, -w, --workdir]
    operands: true
    parse: stop_at_operand
    leading:
      flags: []
      values: [{name: --context, match: {exact: acme}, repeat: forbid}]
    require_all: [--context]
```

With it, `docker --context acme exec app make test` is allowed even when no
rule covers `make test`, and so are scripts such as
`docker --context acme exec app sh -c 'make test'`. An explicit Ask or Deny
for the launched program still applies, as do the rules for redirections and
other commands on the host. An override that changes another rule's Ask into
Allow doesn't trust what it launches. Trust covers everything the launcher can
reach: here, every container on the `acme` daemon. Shield doesn't contact
Docker or check which container a command reaches.

## Allow searches and documentation fetches

Use web rules to describe the searches or hosts an agent may access. A fetch
allowance can name one documentation host without allowing every URL.

Web rules decide Claude's WebSearch and WebFetch and Codex's searches and
direct HTTP(S) URL opens. An open is a typed fetch with method GET. Each search
or open in a supported Codex batch is evaluated; Deny blocks the whole call,
and Ask follows the configured host approval behavior. Unsupported forms block
before policy evaluation. Initial-URL permission does not cover unobserved redirects.
This pair allows any search and fetches from one documentation host, and needs
`regex-v1` and `requirements-v1`:

```yaml
- id: search
  decision: allow
  conditions: {domain: web, action: search, query: {regex: "(?s).*"}}
- id: docs
  decision: allow
  conditions: {domain: web, action: fetch}
  requirements:
    url: {schemes: [https], hosts: [docs.example.com]}
  on_unmet: {decision: ask}
```

Hosts match exactly by default. Set `subdomains: true` in the URL predicate to
include a domain's subdomains; this requires `url-subdomains-v1`. IP addresses
still match exactly.

The `canonic/baseline` pack allows web searches. A matching custom rule, such
as `search` above, takes precedence over the pack in either direction, for
example to ask before a search that could carry project text in its query.

Fetch rules also decide plain `curl` and `wget` downloads in shell commands.
Allowing a fetch doesn't allow [running it as code](#downloads-run-as-code).
With the `docs` rule above and a writable project folder,
`curl -fsS -o guide.html https://docs.example.com/guide` is allowed: Shield
checks the fetch against web rules and the output file against file rules.
This covers GET and HEAD requests with literal URLs (up to 64 for curl, one for
wget), inspection options
such as `-fsSL`, timeouts, retries and `-o` for curl, and `-q`, `--spider` and `-O` for
wget. wget must also pass `--no-hsts`, because otherwise it rewrites
`~/.wget-hsts`; without `-O` or `--spider` it is excluded. curl long-option values
must be separate arguments, such as `--output guide.html`; wget also accepts
`--output-document=guide.html`. Curl's `-G`/`--get` also accepts repeated inline
`--data-urlencode` values in any option order, including `name=value`, `=value`
and bare content. Shield evaluates the URL with its encoded query included.
`@file`, `name@file` and `@-` inputs stay outside this fetch model, as do data
values without `-G` (which send a request body). Inline curl headers for content
negotiation, caching, conditional reads, and ranges use the same URL policy.
For example, `--header 'Cache-Control: no-cache'` works with an allowed registry
URL. Requests to `127.0.0.1` and `localhost` names accept other headers too,
such as `Origin`. Uploads, request bodies, other headers to remote hosts,
credentials, cookies, explicit configuration files and proxy options such as
`--proxy` leave the command to your argv rules, as do explicit argv rules for
curl or wget.

Native hooks check for startup files such as `~/.curlrc` and `~/.wgetrc`. A
command named `wget` can run GNU Wget2, so the hooks also check for
`~/.config/wget/wget2rc` and the legacy `~/.wget2rc`. A wget request goes to
argv rules if a startup file is present, a configuration location override
such as `XDG_CONFIG_HOME` or `WGET2RC` is observed, or `~/.netrc` exists and
wget can use it. With both `--no-config` and `--no-netrc`, Shield skips the home
and user configuration checks. `SYSTEM_WGET2RC` still sends wget to argv rules
because Wget2 can read that system configuration with `--no-config`.

Fetches carry `client` (`agent` for WebFetch and Codex opens, `shell` for curl
and wget) and, for shell clients, `redirects` (`follow` or `none`), so a rule
can cover only one of them. Every URL in a curl batch must pass web policy; one denied host
blocks the command. A single `-o` applies to the first URL, with later bodies
going to stdout, following [curl's output rules](https://curl.se/docs/manpage.html#--output).
Repeated output options, mixed `--url` and positional URLs, and `--next` remain
outside this model.

This rule allows shell downloads from one HTTPS host.

```yaml
- id: docs-downloads
  decision: allow
  conditions:
    domain: web
    action: fetch
    url: {schemes: [https], hosts: [docs.example.com]}
    request_fields: {/client: {exact: shell}}
```

For local smoke tests, restrict shell fetches to loopback hosts and require
redirects to be disabled. This keeps a localhost URL from granting permission
to follow a redirect to another host:

```yaml
- id: local-smoke-tests
  decision: allow
  conditions:
    domain: web
    action: fetch
    url: {schemes: [http, https], hosts: [localhost, "127.0.0.1", "[::1]"], subdomains: true}
    request_fields:
      /client: {exact: shell}
      /redirects: {exact: none}
```

Ordinary curl GET/HEAD requests match this rule. Requests to `127.0.0.1` and
`localhost` names can also carry headers such as `Origin`. `curl -L`, wget
requests that follow redirects, and requests with credential headers such as
`Authorization` require another matching rule or approval.
This includes service names such as `auth.workspace.localhost` on every port.
Quote IPv6 URLs in the shell, for example `curl -I 'http://[::1]:3000/health'`.
Shield's generated localhost suggestion uses this same scope and requires
`url-subdomains-v1` in the custom document's capabilities.

Curl fetches can use `--noproxy 127.0.0.1` or `--noproxy '*'` with `-q` first
when every URL uses the literal `127.0.0.1` host and redirects are off. A
reported proxy environment setting can still require argv review. Fetch and
output checks also apply. See [curl's proxy bypass option](https://curl.se/docs/manpage.html#--noproxy).

When a modeled fetch needs permission, Shield returns it to the agent before
execution and directs it to open a reusable domain review with `policy_apply`.
The draft covers HTTP and HTTPS, all paths, query strings and ports, and the
site's subdomains. Shield uses a bundled Public Suffix List to choose the site:
`api.example.co.uk` suggests `example.co.uk`; `alice.github.io` stays separate
from `bob.github.io`. IP addresses remain exact. All localhost service names
share the local-server draft above. Existing explicit policy rules still decide
their matching requests, and an allowing session or default mode still applies.

Review the proposed scope before confirming it. Preparing a proposal grants
nothing. If you choose not to save permission, the agent can request exact
one-time approval through `request_approve`; that does not save a domain rule.
Shield offers saving once per domain, agent and session. Declining, dismissing
or cancelling the confirmation suppresses further save offers for that domain
in the session, including after reconnecting, and the agent cannot propose any
other allow rule for that domain in that session, even a narrower one. To add
one anyway, run `shield rule add` yourself. Later requests still follow
policy and can need one-time approval. A new session can offer saving again.

## Directory options

Many tools take an option that only says where to work, such as
`npm --prefix DIR`, `git -C DIR` or `make -C DIR`. A pack or your project's
rules can declare such an option under `directory_options`, with the
`directory-options-v1` capability. When no rule decides a command as written,
or only a fallback such as Baseline's catch-all for unclassified commands
does, Shield then matches it as the same command without the option, run from
that folder. Shield retries after Baseline's catch-all refusal only if it
recognizes the pack's exact digest and the rule has no override. Each Shield
release recognizes the Baseline releases published before it. With a newer
Baseline, the written form keeps Baseline's refusal until you update Shield or
an explicit rule covers the command. Other fallback refusals decide the command
as written.

The declaration and rule below allow `npm start` and `npm --prefix . start`
from inside the project, and `npm --prefix /path/to/project start` from any
folder. `npm --prefix /somewhere/else start` falls through to the rest of the
policy.

```yaml
directory_options:
  - {executable: npm, option: --prefix, position: anywhere, paths: follow}
rules:
  - id: npm-start
    decision: allow
    conditions:
      domain: argv
      executable: npm
      arguments: {kind: exact, values: [start]}
      cwd: {within: {root: project}}
```

`paths` is required: `follow` when the tool resolves other relative paths
against the chosen folder, `unchanged` when it does not, as with
`cargo --manifest-path`; then only a folder equal to the current one is
normalized. An option whose value names a file, such as a manifest, sets
`value: file` and lists the default names in `files` (`files: [Cargo.toml]`);
a value naming any other file leaves the command as written.

`paths: selector` declares an option that selects what the tool works on while
the working folder stays the same, such as `git --git-dir`. Shield matches
the command without the option in the same folder when each value is an
existing folder inside the working folder, following links, and outside
`.shield`. The folders Git reads repository data from through a `commondir`
file or `objects/info/alternates` must pass the same check, and a
`core.worktree` the folder's configuration sets must name the working folder.
A link, `commondir`, alternate or work tree pointing elsewhere, a quoted
alternate, a configuration Shield cannot read fully (such as one with an
include), a missing folder or a repeated selector leaves the command as
written. So does a selector after an earlier command in the same request that
may change files, because those files can change before Git reads them.

A selector value can also name a linked worktree's Git file, such as
`.gate/repos/public/.git` in a Hub workspace. Shield follows the file's
`gitdir:` line to the worktree's administrative folder, which must link back
to the same file, and then checks the repository folders as above. A relative
`gitdir:` line is read from the folder of the path in the command, as Git
reads it. Shield accepts the Git file only when its work tree is the working
folder: the `core.worktree` the worktree's configuration sets, or, when none
is set, the folder that holds the Git file must be the working folder. In a
Hub workspace, the repository folders can also be in the
main checkout that Hub's private workspace record and the live checkout
confirm the workspace belongs to, outside that checkout's `.shield` folder and
Shield's protected paths. So from the root of a Hub workspace, a rule for
`git log` also decides
`git --git-dir=.gate/repos/public/.git --work-tree=. log`, for commands that
write as well as read. A Git file whose administrative folder does not link
back to it, a different work tree, or a repository outside the working folder
without Hub's confirmation leaves the command as written. Hub confirmation is
available on macOS and Linux.

When a declared `repeat: chain` option
such as `git -C` comes first, Shield moves to the folder the chain selects and
keeps any following selectors and `unchanged` options as written. Git reads
those options from the new folder, so Shield evaluates
`git -C scripts --git-dir=../.git log` as `git --git-dir=../.git log` in
`scripts`. Shield evaluates the command as written if a selector or `unchanged`
option appears before or between chain options, or if the chain is mixed with
a different declared `follow` option. A selector names one folder and keeps
`value: directory` and `repeat: refuse`. Selectors combine with `unchanged`
options that name the working folder itself. Declare `git --work-tree` as
`unchanged`, because Git resolves paths from a work tree other than the
working folder. For example, with these declarations a rule for `git archive`
also decides `git --git-dir=meta/acme/.git --work-tree=. archive HEAD`, but
not `--work-tree=meta/acme`:

```yaml
directory_options:
  - {executable: git, option: --git-dir, paths: selector}
  - {executable: git, option: --work-tree, paths: unchanged}
```

Other fields set the value forms, position and how repeats combine:

| Field | Values and default |
| --- | --- |
| `forms` | `separate`, `equals`, `attached`; long options default to separate/equals, short options to separate/attached. Attached values require a single-letter short option. |
| `position` | `leading` (default) or `anywhere` before `--`. |
| `value` | `directory` (default) or `file`; file values require `files`. |
| `repeat` | `refuse` (default), `last`, or `chain` to resolve each relative value against the previous one. |
| `paths` | Required: `follow`, `unchanged` or `selector`. |

A rule written for the command as typed keeps deciding it. Values with
`~`, `$` or backquotes left after shell analysis, missing values and undeclared
forms leave the command as written.

Unknown keys, source nulls, duplicate keys, and unsupported schemas are rejected.
See the [rule reference](rule-reference.md) for fields and capabilities.
Policy comparisons outside the finite literal model report incomplete.

## Pack settings, preconditions and templates

A pack can declare typed `settings` that each project sets for its own
selection, such as a package manager or a cloud profile. A rule or precondition
uses `{setting: NAME}` wherever a text selector is accepted, and `when` tests switch
entries on for particular values. Shield fills in values when it prepares the
policy, so hooks evaluate ordinary literal rules. An entry that refers to a
setting without a value is inactive: unset means no check.

`preconditions` gate the whole pack. When a precondition's conditions match and
none of its `requires_any` objects holds, the pack answers with its `on_unmet`
Ask or Deny, even if a more specific pack rule would allow the request. When one
object holds, the pack's ordinary rules decide as usual. A precondition never
allows anything. In packs that declare `templates-v1`, reasons, guidance and
`on_unmet` text can include `{{NAME}}`, which is replaced by the value.

```yaml
capabilities: [structured-rules-v1, argument-rules-v1, settings-v1, preconditions-v1, templates-v1]
settings:
  package_manager:
    type: choice
    description: Package manager agents use
    values: [npm, pnpm, yarn]
    suggest: [{file: pnpm-lock.yaml, value: pnpm}]
preconditions:
  - id: package-manager
    conditions: {domain: argv, executable: {one_of: [npm, pnpm, yarn]}, arguments: {kind: any}}
    requires_any:
      - executable: {setting: package_manager}
    on_unmet:
      decision: deny
      message: This project uses {{package_manager}}.
rules:
  - id: npx-with-pnpm
    when: [{setting: package_manager, equals: pnpm}]
    conditions: {domain: argv, executable: npx, arguments: {kind: any}}
    decision: deny
```

Setting types are `choice`, `string`, `list`, `boolean` and `path`. Use `choice`
with `values` for a fixed selection, `string` for text, `list` for several text
values, `boolean` for conditional activation, and `path` for a location.
Each declaration includes a `description`; `required` and `default` control
whether the project must supply a value. An optional `group` is a short heading,
at most 64 bytes on one line, that gathers related settings: setup questions
show it before the setting's name, and the MCP `pack_info` settings view lists
it with each setting.
See [pack configuration](local-registry.md#pack-settings-and-rule-overrides) for
setting values without editing the pack.

Settings are also the pack's setup flow: `shield pack add` asks one question per
setting in the order the pack declares them. An optional `setup` object words
the question. `question` replaces the description as the question text,
`unset` labels the answer that leaves an optional setting unset, and `value`
and `placeholder` label the typed row of a string, path or free-text list.
`ask_when` takes `when` tests on settings declared earlier and asks only when
they hold:

```yaml
settings:
  profile:
    type: string
    description: Read-only profile agents must use
    group: AWS access
    layer: local
    setup:
      question: Allow log filtering only with a specific profile?
      unset: Any profile (no check)
      value: Only this profile
      placeholder: acme-read-only
  region:
    type: string
    description: Region agents must use with that profile
    setup:
      unset: Any region
      value: Only this region
      ask_when: [{setting: profile, set: true}]
```

A skipped question keeps the setting's current value. A required setting
without a default cannot use `unset` or `ask_when`.

### Parts of a setting

A pack can use one string setting for a compound CLI name and its separate MCP
fields. With `setting-parts-v1`, this text selector selects a zero-based component:

```yaml
fields:
  /owner: {text: {setting: repository, split: {separator: /, index: 0}}}
  /repo: {text: {setting: repository, split: {separator: /, index: 1}}}
```

For `repository: acme/web`, the fields must equal `acme` and `web`. The result is
literal text, never a pattern. Declare a string `match` constraint to require the
complete setting's shape. Separators contain 1–16 bytes without NUL; indexes are
0–15. Missing or empty selected parts refuse preparation. An unset setting leaves
the referencing entry inactive, as with ordinary setting selectors. Parts apply
to string and choice settings, and to lists inside a precondition's
`requires_any` ([several values](#several-values-in-one-check)); booleans and
paths cannot be split.

### Prefixes built from a setting

A setting is often one piece of a longer argument, such as the repository in a
GitHub API path. With `setting-prefixes-v1`, a `prefix` text selector can list
parts: literal text and string or choice `{setting}` references, including `split`
parts. Shield joins them into one literal prefix when it prepares the pack:

```yaml
arguments:
  kind: options
  prefix: [api]
  flags: [--paginate]
  values: []
  operands: {match: {prefix: [repos/, {setting: repository}, /]}, min: 1, max: 1}
```

For `repository: acme/web`, the operand must start with `repos/acme/web/`; end the
parts with a separator so `repos/acme/web-other/` does not match. The joined text
is never a pattern. With `setting-exact-parts-v1`, an `exact` selector joins its
parts the same way and matches only the whole text, so
`{exact: [repos/, {setting: repository}]}` matches `repos/acme/web` and nothing
longer. An `exact` list without a setting reference stays a literal value. A part list holds 1–16 parts and at least one reference; an
unset reference leaves the entry inactive. Booleans and paths cannot be parts;
lists can inside a precondition's `requires_any`
([several values](#several-values-in-one-check)).

### Literal values in a regular expression

With `setting-regex-parts-v1`, `settings-v1` and `regex-v1`, a pack can
match a setting inside a longer argument. For example, to check each name
in a comma-separated list of repositories, use this text selector.

```yaml
regex: ['(?:repo:', {setting: repository}, '(?:,|$))+']
```

Shield treats the strings in the part list as regular expressions and
escapes the setting values. A dot in a repository name matches a literal
dot. Each occurrence can match any item of a list, so a request can name
two different listed repositories. Put each reference where a complete
group belongs. The assembled expression must fit in 4,096 UTF-8 bytes.
An unset reference makes the entry inactive.

### Values that ignore letter case

GitHub treats `Acme/Web` and `acme/web` as the same repository, but Shield
compares text exactly. With `ignore-case-selectors-v1`, wrap the reference in
`ignore_case` so either spelling matches the project's value:

```yaml
values:
  - {name: --repo, match: {ignore_case: {setting: repository}}}
```

`ignore_case` also takes a `split` reference or a list of prefix or exact parts.
It can't wrap an [optional check](#optional-checks), `{setting: NAME, unset: any}`.
Leave it out for values that differ by case, such as file paths on Linux.

### Several values in one check

A project often works with more than one value of a setting, such as a fork and
its upstream repository. Declare the setting as a list of strings and project it
inside a precondition's `requires_any`. With `setting-list-branches-v1`, Shield
repeats each branch that splits a list or uses it as a prefix part once per
item, so every part in one copy comes from the same item:

```yaml
settings:
  repository:
    type: list
    description: Exact OWNER/REPO values
    items: {type: string, match: {regex: "[A-Za-z0-9-]+/[A-Za-z0-9_.-]+"}}
    max_items: 8
preconditions:
  - id: repository-scope
    conditions: {domain: mcp, server: github, tool: {glob: "*"}}
    requires_any:
      - fields:
          /owner: {text: {setting: repository, split: {separator: /, index: 0}}}
          /repo: {text: {setting: repository, split: {separator: /, index: 1}}}
    on_unmet: {decision: deny, message: "Use one of {{repository}}."}
```

For `repository: [acme/web, example/web-fork]`, a request for `acme` and `web`
or for `example` and `web-fork` passes; `acme` with `web-fork` is denied because
no single item supplies both parts. Each copy counts toward the 16
`requires_any` alternatives at the list's `max_items`, so declare a `max_items`
that fits. Rules and precondition `conditions` cannot split a list or use it as
a prefix part. A single string written for a list setting is a one-item list,
so changing a setting from a string to a list keeps existing bindings.

### Optional checks

A `{setting}` reference turns its whole entry off while the setting is unset. To
keep the rule and drop only one check instead, an option grammar accepts two
forms:

- `match: {setting: NAME, unset: any}` on a valued option accepts any value while
  `NAME` is unset, and only the bound value once it is set.
- An item of `require_all`, `require_any` or `forbid` can be
  `{name: OPTION, when: [TESTS]}`; the option is listed only while the tests hold.

With these, one rule allows `aws logs filter-log-events` with any profile and
region until the project sets them, then requires each value that is set:

```yaml
  - id: logs-filter
    decision: allow
    agents:
      codex:
        prefixes:
          - [aws, logs, filter-log-events]
    conditions:
      domain: argv
      executable: aws
      arguments:
        kind: options
        leading: {flags: [], values: [--profile, --region]}
        prefix: [logs, filter-log-events]
        flags: []
        values: [--profile, --region, --log-group-name, --filter-pattern]
        operands: false
    requirements:
      arguments:
        kind: options
        leading:
          flags: []
          values:
            - {name: --profile, match: {setting: profile, unset: any}}
            - {name: --region, match: {setting: region, unset: any}}
        prefix: [logs, filter-log-events]
        flags: []
        values:
          - {name: --profile, match: {setting: profile, unset: any}}
          - {name: --region, match: {setting: region, unset: any}}
          - --log-group-name
          - --filter-pattern
        operands: false
        require_all:
          - {name: --profile, when: [{setting: profile, set: true}]}
          - {name: --region, when: [{setting: region, set: true}]}
    on_unmet:
      decision: deny
```

The rule has no `message`, because a template naming an unset setting would
turn the rule off. Agents are told what failed instead, for example
`--profile must be acme-read-only.` or `Missing required option: --profile.`

Shield checks a pack's rules with every conditional item listed, whatever its
`when` tests. An option that one item requires and another forbids is refused
even when their tests can never hold together.

### Codex prefix rules

Shield publishes Codex prefixes so that Codex does not prompt for the commands
they cover and passes them to Shield, which decides:

| Shield's decision | What happens to a covered command |
| --- | --- |
| Allow | It runs without a prompt, outside Codex's sandbox. |
| Ask | Shield refuses it, even under `allow-asks`. With explicit policy it offers a one-time `request_approve`, so you still review it. A [session grant](session-grants.md) that allows the command does not change this. |
| Deny | Shield refuses it. |

A prefix never allows a command by itself; Shield's rules make every decision.
The same applies to [native MCP tool permissions](mcp-connections.md#choose-the-decisions),
which remove the agent's prompt for a tool while Shield decides each call.
Two things to keep in mind:

- An allowed covered command runs outside Codex's sandbox. That lets commands
  such as `aws` reach the network, and it means Shield's Allow rules are the
  only check on it.
- Prefixes rely on Shield's hooks running. Codex loads `.codex/rules/` only
  for a trusted project, and runs a project's hooks only after you approve them
  with `/hooks`. Until then, a covered command runs without Shield's check.

`agents.codex.prefixes`, which needs the `agent-outputs-v1` capability, lists
the command prefixes for one rule. Shield publishes declarations
from selected packs after applying their settings, conditions and overrides,
and from active custom rules. An effective Allow with a declared prefix
contributes to `.codex/rules/shield.rules`. Ask, Deny and disabled rules
contribute nothing. An ordinary Allow needs a prefix declaration to grant
Codex host access. With explicit policy, a workspace without the file stays
healthy and `shield status` points to `shield setup` to review and publish
the prefixes. A stale or edited file still needs repair.

When you edit the policy files by hand, the next request Shield handles updates
the file:

- An edit that only removes or narrows prefixes takes effect without a review.
- With explicit policy, an edit that adds or widens a prefix waits. `shield doctor`
  reports that the file differs from the policy, and Shield refuses Codex's
  shell commands until you review the change with `shield mcp setup`.
- With explicit policy, Shield leaves a file someone else edited as it is, and
  `shield mcp setup` shows what would replace it.

Switching to a branch with fewer prefixes, setting `publish_codex_prefixes: false`
and disabling enforcement also take prefixes away. Undoing any of them adds the
prefixes back, so it needs a review.

Restart Codex after the file changes to load the new rules. `shield status`
doesn't compile policy, so right after an edit it says that it did not compare
the agent files and points to `shield doctor`.

A Hub workspace gets the file, and later updates to it, without another review
when the main checkout already publishes every prefix it needs. If the
workspace needs a new prefix, publish it in the main checkout with
`shield mcp setup`, then run `hub setup` in the workspace. You can also review
it in the workspace itself. If you edited or deleted the workspace's file,
Shield asks for a review there instead of replacing it. Restart Codex
afterwards to load the rules.

A position can list alternatives:

```yaml
    agents:
      codex:
        prefixes:
          - [aws, logs, filter-log-events]
          - [aws, logs, [tail, get-log-events]]
```

Each prefix must start with the rule's own executable and argument prefix, and
may add tokens after it. A rule matching `aws logs` can list
`[aws, logs, tail]` but not `[aws]` or `[aws, s3]`. The rule's executable and
argument prefix must be literals or a `one_of` of literals.

In an explicit-policy project (`schema_version: 2` in the project configuration),
an argv rule with `arguments: {kind: any}` can publish the executable alone.
Use `[acme]` for one name. To cover several launchers, list the accepted names
in a single position, as in this custom rule:

```yaml
  - id: acme-launchers
    decision: allow
    conditions:
      domain: argv
      executable: {one_of: [acme, acme-cli, ~/bin/acme]}
      arguments: {kind: any}
    agents:
      codex:
        prefixes:
          - [[acme, acme-cli, ~/bin/acme]]
```

This rule allows every argument list, including a bare launch, `acme --version`
and `acme-cli --profile work run`. Review that scope before granting host
access. Shield checks the full request, including requirements and more
specific Ask or Deny rules. A prefix grants no Node execution trust.
For `kind: any`, use only one-position prefixes. Each name must appear
literally in the rule's executable selector. Shield adds
`codex-rule-executable-prefixes-v1` alongside `agent-outputs-v1` when it
writes the rules document. Older readers reject this capability, so update
Shield and restart running servers before sharing the rule. Legacy projects
publish only rule prefixes that include arguments.

In explicit-policy projects, a selected pack can also declare a prefix
independent of a rule. This hands every invocation of the executable to Shield,
whether its rules allow it or ask, so you see Shield's approval instead of a
Codex prompt. List one literal basename, `~/` path or project-relative path per prefix.
A pack can list up to 256 unique prefixes, each at most 128 bytes. Basenames
must not start with a period or tilde, or contain whitespace, control characters,
slashes, backslashes or colons, except the literal `:`. Names such as `[` are
accepted as literal tokens. Declare `codex-executable-prefixes-v1` for any
nonempty declaration. Also declare `codex-executable-prefixes-v2` when the pack
lists more than 16 prefixes or uses a basename outside the v1 grammar: an ASCII
letter or digit followed by ASCII letters, digits, periods, underscores or hyphens.
The v2 capability supplements v1 and is required only for those extensions. Also declare
`codex-home-executable-prefixes-v1` when any prefix starts with `~/`, and
`codex-relative-executable-prefixes-v1` when any prefix is a project-relative path.
The per-rule `agents.codex.prefixes` limit stays at 16.

```yaml
codex_executable_prefixes:
  - [git]
  - [~/.local/bin/acme-tool]
  - [./vendor/bin/acme-test]
```

This matches CLI invocations with leading options, such as `git -C repo log`.
Shield reviews publication with the pack change and checks the complete
invocation at runtime. Policy rules supply the Allow, Ask or Deny decision.
MCP calls use the connection and tool approval hooks.
The published rules omit narrower prefixes for the same executable spelling.

A project-relative path contains a slash and can start with `./`. Its other
components follow the rules for `~/` paths below. Codex compares the text of
the command, so `./vendor/bin/acme-test` does not cover `vendor/bin/acme-test`:
list each spelling people use. The same text names another file when the command
runs in another folder, so limit the rules that allow it with `cwd`.

Use the same `~/` path in the Shield executable selector for a tool
installed under each person's home folder. Use slash-separated path components
without empty segments, `.`, `..`, backslashes, colons or control characters.
For a rule-level prefix, use the same spelling in its prefix as well.

```yaml
    conditions:
      domain: argv
      executable: ~/.cargo/bin/cargo
      arguments: {kind: prefix, values: [xtask, install]}
      cwd: {exact: {root: project, path: packages/cli}}
    agents:
      codex:
        prefixes:
          - [~/.cargo/bin/cargo, xtask, install]
```

Shield matches the account's absolute executable path. It also matches shell
tilde expansion when the shell's home is known and resolves to that path.
Use the absolute spelling in Codex when Shield cannot verify the shell's home.
Shield writes both spellings as Codex alternatives and adds a Git ignore entry
for the generated rules file. If a Git index already tracks
`.codex/rules/shield.rules`, Shield refuses to publish the home-relative prefix.
Remove the file from the index, then rerun `shield mcp setup`. In a Git project,
publication requires Git 2.35 or later. If the sparse index hides the destination,
include its directory in the checkout before running setup. With no usable
absolute home path, Shield writes only the portable token. After the account
home changes, run `shield mcp setup` to review and regenerate the rules, then
restart Codex to reload them. Keep the portable spelling in shared policy.

Codex matches the executable and leading arguments across the project. Its
prefix rules express neither working-directory conditions nor an end to the
argument list. Shield still checks the full request. It requires the execution
directory for covered requests whose decision can depend on that directory.
A literal GitHub issue or pull request list with an explicit repository can
proceed on an argv-only Allow when the applicable policy and options make the
directory irrelevant. If another Shield rule allows a matching command, the
prefix can also let it run outside the Codex sandbox without prompting.

In the Acme workspace, suppose separate Shield rules allow `cargo xtask install`
from `packages/cli` and `packages/worker`. Exporting `[cargo, xtask, install]`
from the CLI rule can skip Codex approval for both installs. To give only one
installer host access, use a command whose arguments distinguish it and scope
its Shield rule to the intended working directory.

In legacy policy, set `agents.codex.trust_project_node_tests: true` on an Allow rule that exports
the `[node, --test]` prefix to trust literal Node test runs in the project.
The Node pack exposes the same choice as `host_node_tests`. Enable it only
when you trust the project's test code, its imports, and any subprocesses it
starts outside the Codex sandbox. Shield checks explicit test paths against the
project and requires a separate review when it sees a nonempty `NODE_OPTIONS`.

In legacy policy, an Allow rule can opt into `agents.codex.trust_project_node_scripts: true`
with the `project-node-scripts-v1` capability. The rule must name literal `node`
and the script path as its first argument. Export a Codex prefix starting with
those two tokens. The prefix can end at the script path while the rule validates
the rest of the arguments, including options and paths.

This covers one literal invocation from the project root with an existing
project-relative `.js`, `.cjs` or `.mjs` file. The command must match the
exporting rule's applied Allow. Symlink paths, shell chains, expansions,
redirects, preloads and reported nonempty `NODE_OPTIONS` require ordinary
review. The grant trusts the script, its imports and the processes it starts.

Explicit policy ignores both settings. Set
[`trust_execution: true`](#trust-a-bounded-command-that-executes-code) on the
rule instead, beside its Codex prefix. The rule then needs bounded arguments and
a `conditions.cwd` inside the project, and its prefix must include all of the
rule's literal arguments. `shield rule edit` updates the file's `capabilities`
for you. If you edit the file by hand, replace `project-node-scripts-v1` or
`project-node-tests-v1` with `trust-execution-v1`.

Shield refuses a proposed custom rule that sets an ignored setting, and
`shield doctor` names the custom Allow rules that already do.

Agents can include these trust settings, `agents.codex.prefixes` and
`argument_paths` in a custom rule proposal through MCP. The review identifies
the change to Codex's sandbox permissions and requires your confirmation before
publishing the prefix.

Shield's hooks still check the full request, including options, destinations,
filesystem exclusions and the winning rule. In explicit policy, Shield leaves
unrelated requests to Codex when policy has no decision. If a prefix can let
Codex skip its sandbox, Shield requires a complete Allow before handing the
request back to Codex. Otherwise Shield stops the command and explains why, and
the agent can ask you to allow it once. For example, a prefix for
`node check.mjs` needs a rule with `trust_execution: true`, because Shield
doesn't inspect the script. Shield also accounts for prefixes from earlier
publications that Codex may still have loaded. In legacy policy, a covered Ask
is refused even under `allow-asks`. Coverage uses the submitted commands. A
wrapper or `bash -c` does not inherit a prefix from its child.

Turning the rule off, changing its decision to Ask or Deny, or failing its
`when` removes its prefix from the next projection. Restart Codex after the
file changes. See
[project setup](claude-project.md) for how to refresh a missing or stale file.
`shield rule list --json` reports, for each entry that depends on settings or is
overridden, the values it used and the resolved rule, or why it is inactive.
Invalid setting references and templates report the owning entry and field,
the relevant setting names and the selected pack when available. Use that
location to correct the source or binding. These errors omit configured values;
an oversized rendered message identifies its field and settings without
printing the rendered text.
Project custom rules do not accept settings, `when` or templates.

## Share rule bodies in a pack

Packs can share one rule body across commands. Project custom rules use
independent rules.

Declare `invocations` and `command_sets` on the pack, then reference them from
a rule. They require `invocation-groups-v1` and `command-sets-v1` respectively.
This pack fragment shares an inspection body between two commands and two
leading argument forms:

```yaml
invocations:
  globals: {id_prefix: v, segments: [[[], [--plain]]]}
command_sets:
  inspection: {status: base-status, diff: base-diff}
rules:
  - id: inspection
    invocation: globals
    command_set: inspection
    conditions: {domain: argv, executable: acme, arguments: {kind: any}}
    decision: allow
```

The `acme --plain status` match has ID `v1-base-status`. Requirements inspect the
complete original argv. Groups declare finite exact vectors; they do not guess
global options or strip unknown arguments. Each command set belongs to one rule
body. `shield rule list --json` includes shared definitions alongside canonical bodies;
an exact matched `rule_ref` returns its complete argument condition. Human pack
summaries count stored bodies, invocation groups and command members separately.

## Next steps

Use the [rule reference](rule-reference.md) for field lookup,
[pack validation](pack-validation.md) to check candidate documents, and
[Project MCP](project-mcp.md#rule-suggestions) to prepare a change with an agent.
If a rule behaves unexpectedly, inspect the actual request with the
[troubleshooting guide](troubleshooting.md#the-request-was-allowed-or-blocked-unexpectedly).
