# Rule reference

This reference covers document fields, rule fields, and selectors. For your
first rule, start with the [rule-writing guide](policy-rules.md).

| You need to look up… | Section |
| --- | --- |
| The surrounding YAML/JSON document | [Document format](#document-format) |
| A rule's decision, conditions, or unmet branch | [Rule fields](#rule-fields) |
| Exact text, alternatives, patterns | [Text selectors](#text-selectors) |
| Complete argument lists and optional flags | [Argument selectors](#argument-selectors) |
| Working directories and affected paths | [Locations and domains](#locations-and-domains) |
| Which syntax features to declare | [Capabilities](#capabilities) |

## Document format

Shield accepts UTF-8 JSON or a single YAML document. Project custom rules use
`schema_version: 1`; permission packs use `schema_version: 2`. Keys must be strings. Unknown fields, duplicate keys, unsupported capabilities,
and YAML anchors and aliases are rejected. Omit optional source fields instead
of setting them to null; exact-request payloads can retain their supplied null
values. Documents support no environment interpolation, command substitution,
or includes.

| Field | Project custom rules | Permission pack |
| --- | --- | --- |
| `schema_version` | Required integer `1`. | Required integer `2`. |
| `kind` | Required `custom`. | Required `pack`. |
| `capabilities` | Required list of exactly the capabilities used. | Same. |
| `rules` | Required array with unique rule IDs; may be empty. | Same. |
| `directory_options` | Optional directory option declarations. | Same. |
| `id`, `version` | Not accepted. | Required publisher/name and semantic release version. |
| `description`, `license`, `maintainers` | Not accepted. | Required nonempty description, license text, and nonempty maintainer list. |
| `engines` | Not accepted. | Required object containing only `shield`, with its supported semantic-version requirement. |
| `dependencies` | Not accepted. | Optional dependency declarations; see [packs](local-registry.md#pack-dependencies). |
| `settings`, `preconditions` | Not accepted. | Optional declarations; see [pack settings](policy-rules.md#pack-settings-preconditions-and-templates). |
| `invocations`, `command_sets` | Not accepted. | Optional shared bodies; see [rule reuse](policy-rules.md#share-rule-bodies-in-a-pack). |
| `code_variables` | Not accepted. | Optional environment variables that act as code for the pack's tool; see [environment assignments](policy-rules.md#environment-assignments). |

Project configuration selects the rule file. Documents cannot select a project,
operator identity, or cache root. A saved edit applies to the next request.

## Rule fields

| Field | Meaning |
| --- | --- |
| `id` | Required stable identifier, unique within the document: 1–128 ASCII bytes, beginning with a letter or digit, then letters, digits, `.`, `_`, `:`, or `-`. |
| `decision` | Required `allow`, `ask`, or `deny`. |
| `conditions` | Required object with a `domain` and the predicates that make this rule apply. |
| `requirements` | Optional nonempty object of additional predicates, all of which must be verified for the successful decision. |
| `on_unmet` | Required exactly when `requirements` is present; an `ask` or `deny` decision with optional `message` and `alternatives`. |
| `reason` | Optional nonempty explanation, at most 4,096 UTF-8 bytes. |
| `guidance` | Optional successful-branch `message` and/or `alternatives`. |
| `expires_at` | Optional quoted UTC timestamp for custom rules; an expired rule contributes nothing. |
| `fallback` | Pack-only `true`; lets this rule yield to regular decisions from other packs. Its `requirements` don't make it more specific, so the pack's own regular rules still decide the forms they name. |
| `invocation`, `command_set` | Pack-only references to shared definitions; `command_set` requires `invocation`. |
| `when` | Pack-only activation tests on declared settings. |
| `trust_execution` | Optional `true` on an Allow argv rule with bounded arguments, or on an Allow web `fetch` rule that names its hosts. It adds trust in the code the command runs. Bounded arguments are `exact`, `sequence` with `rest.kind` `none` or `each`, or `options` with `operands` `false` or a matcher and without `unknown_options: skip`. See [trusted execution](policy-rules.md#trust-a-bounded-command-that-executes-code), [launched programs](policy-rules.md#trust-programs-a-command-launches) and [downloads run as code](policy-rules.md#downloads-run-as-code). |
| `agent_review` | Optional `true` on an Allow argv rule with literal executable and `project` or `write` cwd (mutually exclusive with `trust_execution`, `trust_inline_code`, and `agents`). Delegates execution review to Shield's configured local reviewer agent. See [agent pre-evaluation](agent-review.md). |
| `trust_inline_code` | Optional `true` on a bounded Allow argv rule (mutually exclusive with `trust_execution` and `agent_review`). Trusts directly supplied literal inline code passed to the matched command, such as `python3 -c` or `node -e`. See [inline code](policy-rules.md#trust-directly-supplied-inline-code). |
| `agents` | Agent-specific outputs; see [Codex prefix rules](policy-rules.md#codex-prefix-rules). |

Guidance messages are at most 512 UTF-8 bytes. Alternatives contain one to three
nonempty strings, each at most 256 bytes. They suggest new requests to evaluate;
they do not authorize or rewrite the current request.

Rule order does not determine precedence. See
[how rules combine](policy-decisions.md#how-rules-combine).

## Text selectors

| Shape | Matches |
| --- | --- |
| `verify` or `{exact: verify}` | The complete literal field. |
| `{prefix: verify}` | Text starting with `verify`. |
| `{one_of: [verify, report]}` | One of the listed literal values. |
| `{glob: '*.txt'}` | A glob against one field; `*` does not cross a path separator. |
| `{regex: 'get|describe'}` | A regex against the entire field, not a substring search. |
| `{not: {one_of: [prod, admin]}}` | A present value the inner selector does not match. |
| `{ignore_case: acme/web}` | The inner literal, `exact`, `prefix` or `one_of` in any mix of upper and lower case, such as `Acme/Web`. |

Selectors do not expand an argument into additional arguments. The shell command
`acme-check "two words"` has one argument containing a space, not two arguments.
Glob and regex selectors require their respective capabilities; `not` requires
`negated-selectors-v1`. A `not` selector never matches a missing value, so pair
it with `require_all` when the option must be present.

Matching is case-sensitive. Use `ignore_case`, which requires
`ignore-case-selectors-v1`, only for names that the service itself compares
without case, such as a GitHub `OWNER/REPO`. It covers the letters A to Z and
doesn't accept a glob or regex; start a regex with `(?i)` instead.

## Argument selectors

The `arguments` condition describes the arguments after the executable.

| `kind` | Fields | Use |
| --- | --- | --- |
| `any` | No additional fields. | Accept any argument list. |
| `exact` | `values`: literal string array. | Match the complete argument list, including an empty list. |
| `prefix` | `values`: selector array; optional `leading` grammar. | Match the start and leave the suffix unrestricted. Leading options require `prefix-leading-v1`; `leading.interleaved: true` also accepts them between prefix words and requires `interleaved-leading-v1`. |
| `sequence` | `prefix`: selector array; `rest`: `none`, `any`, or `each`. | Match initial tokens and constrain the rest. |
| `options` | `prefix`, `flags`, `values`, `operands`; optional parsing controls. | Accept a declared operation and reviewed options. |
| `risk_tokens` | `prefix`, `any_of`, optional `except_options`. | Detect restrictions conservatively. Closed exceptions apply only to complete argv when the risk tokens parse as declared options. An attached value such as `--config=VALUE` counts as part of the option only when it matches the declaration's `match` selector. The selector cannot grant Allow. |

For a sequence, `rest: {kind: none}` rejects remaining arguments;
`rest: {kind: any}` accepts them. Use
`rest: {kind: each, match: SELECTOR, min: N, max: N}` to constrain each remaining
argument. Counts default to 0–256.

An options grammar distinguishes flags from options that consume a value:

```yaml
kind: options
prefix: [verify]
flags: [--verbose]
values: [--format]
operands: false
```

This fragment accepts `verify`, `verify --verbose`, and `verify --format json`.
It rejects `verify --format` and `verify report.txt`. It does not restrict the
format value to JSON; use `{name: --format, match: json}` in `values` for that.

Declared options are optional unless required. Unknown options fail matching.
Use `require_all`, `require_any`, and `forbid` to check declared option names.
`leading: {flags: [...], values: [...]}` declares global options before the
operation. `operands` is `false`, `true`, or `{match: SELECTOR, min: N, max: N}`.
The `--` separator ends option parsing; subsequent tokens are operands.

Some tools read global options anywhere, among options a rule cannot list.
`unknown_options: skip` passes over undeclared options so a grammar can still
check the declared ones; it needs `operands: true`. `long_abbreviations: true`
accepts any unique prefix of a declared long option, as argparse-based tools
do, so declare the tool's complete global option set when you use it. This
requirement accepts any AWS command that names the `acme-ro` profile, written
in full or abbreviated, anywhere in the command:

```yaml
kind: options
prefix: []
flags: [--debug, --no-paginate, --no-verify-ssl, --no-sign-request]
values: [{name: --profile, match: acme-ro}, --region, --output, --query, --endpoint-url]
operands: true
unknown_options: skip
long_abbreviations: true
require_all: [--profile]
```

It allows `aws logs tail g --since 1h --prof acme-ro` and refuses
`aws s3 ls --profile acme-admin`. The settings require `unknown-options-v1` and
`option-abbreviations-v1`. Skipping says nothing about what the skipped options
do, so allowances for specific operations keep their declared grammars.

With abbreviations disabled, skip mode refuses prefixes of declared long names
such as `--prof` or `--prof=value` for `--profile`. Unrelated undeclared options
are still skipped.

Skip mode also refuses short-option tokens containing a declared option behind
an undeclared letter. For example, a requirement on `-X` refuses `-kXPOST` when
`-k` is undeclared, since skipping it could hide an override of `-X`. Declare
`-k` as a flag to parse that cluster normally. A declared valued option still
consumes its attached suffix as a value.

For a worked example of forwarding `--watch` to a project script, see
[argument matching](policy-rules.md#match-text-and-arguments). Use requirements
with an `on_unmet` branch when an option violation should contribute a rejection
instead of making the entire rule miss.

## Locations and domains

An `argv` rule can match the executable, arguments, and cwd. File rules match
typed file operations. Shell rules match shell input. Web rules match searches,
fetches and supported loopback HTTP requests. MCP rules match MCP requests.
The guided CLI defaults to `argv` with fixed arguments at the project root.
Use a structured rule to include reviewed argument variants. The `exact_request`
form binds the complete normalized input and context for a deliberate exception.

Path predicates use `exact`, `within`, `outside`, or `reaches`. References use `project`,
`absolute`, `read`, `write`, or `session_temp` roots. Read/write roots require
`access-paths-v1`. `session_temp` requires `session-temp-root-v1` and matches
only temporary folders Shield verifies belong to the requesting session, never
shared system temporary directories or external `access_paths` write roots;
when no verified session temporary root is observed (such as in offline
previews), the check reports unavailable evidence instead of falling back to
`write`. Each `read`/`write` union holds the project, verified Hub worktrees and
applicable working folders, plus the declared grants. See
[additional access paths](project-review.md#additional-access-paths).
The four `access_paths` lists that add and exclude folders, `read`, `write`,
`deny_read` and `deny_write`, accept `.` for the whole project folder under
`schema_version: 2`. An exclusion wins over every grant and Allow rule.
Use a root-relative value such as
`{exact: {root: write, path: acme-build-output}}` to match a named destination
across writable roots and native path aliases.

`reaches` matches an observed target within the reference or a recursive
effect that covers it. It requires `path-reaches-v1` and `location-v1`.

Shield resolves links in the paths a request names, so a link to an outside
folder fails a `within` check. Links already inside an approved folder are
trusted: a walk over that folder, such as `find -L docs`, doesn't check where
the links below it point. Protected entries below the walk's start, such as a
`.ssh` folder, still fail the check. If your project links to a folder an agent
must not list, keep that link out of the folders the agent can read.

Use a cwd predicate to constrain where a command starts. Use target predicates
to constrain its observed file effects. Use `argument_paths` to check explicit
path operands without claiming a complete model of the tool's effects. An
argument path selection for a Git directory option, such as `--git-dir`, can
set `accept: verified_main_checkout` to resolve a worktree's Git file and check
every repository folder it reads, accepting folders in a Hub workspace's
verified main checkout. A `within: {root: project}` selection can set
`accept: verified_session_temp` (requiring `session-temp-root-v1`) to also
accept a resolved path inside a verified session-owned temporary folder; see
[check paths in command arguments](policy-rules.md#check-paths-in-command-arguments).
See [path restrictions and supported operations](policy-rules.md#restrict-paths)
and [web rules](policy-rules.md#allow-searches-and-documentation-fetches).

### Executable location

Use `executable_location` in an argv rule's conditions or requirements to
check where an explicit executable path resolves. Keep the regular
`conditions.executable` selector to scope the rule by the submitted argv
token. The example uses `structured-rules-v1`, `argument-rules-v1`,
`executable-location-v1`, `location-v1`, `access-paths-v1`, `regex-v1`, and
`requirements-v1`.

```yaml
conditions:
  domain: argv
  executable: {regex: '.*'}
  arguments: {kind: exact, values: [--version]}
requirements:
  executable_location:
    path:
      within: {root: write}
      exclude: [{root: project, path: protected}]
      match: {regex: '(?:.*/)?target/(?:debug|release)/[A-Za-z0-9_-]+'}
    marker: {file: Cargo.toml, levels_above: 3}
decision: ask
on_unmet: {decision: deny}
```

The token must contain a native path separator. Shield resolves relative
paths against the known launch cwd and follows symlinks through all
components. Bare names have no location evidence from this predicate.
Partial shell analysis with uncertain arguments reports unavailable evidence.
The resolved entry must be a regular file with at least one Unix execute bit.
Other platforms report unavailable evidence for the executable check.
The bits describe the file mode. Mount policy and the caller's access can
still prevent execution.

`path.within` takes a bare `project`, `read`, or `write` root. An optional
`exclude` list uses normal path references. It applies to the resolved
executable and marker in addition to Shield's protected locations. The
optional `match` text selector sees the resolved executable relative to the
approved root, with forward slashes. An Allow rule needs `project` or `write`,
because an agent may read folders whose programs it shouldn't run.

Set `resolve: folder` when the executable is itself a link to a program
installed elsewhere, as `bin/python` is in most virtual environments. Shield
then checks the folder that holds the executable, still following links in the
folder's path, and counts the marker's depth from there. The program behind the
link must still be an executable file outside `exclude` and Shield's protected
locations. Without `resolve`, Shield checks the file the links lead to.

The optional marker names a single file and a depth from 1 through 16.
Depth 1 means the executable's containing directory. The marker must
resolve to an existing regular file inside the approved roots and outside
exclusions. The marker establishes layout only.

In `conditions`, a mismatch or unavailable evidence makes Shield skip the
rule. In `requirements`, both outcomes take the `on_unmet` branch and
`policy_evaluate` describes the failed check. Set that branch to Deny to
reject the request when the location check fails.
Location checks are filesystem observations at policy evaluation time. The
native hooks return a decision to the host, which still owns launch and can
resolve the filename again. Paths, symlinks, and marker files can change
between those events.

Allow rules, and any rule with `resolve`, also declare `executable-location-v2`.
To trust the code such an executable runs, see
[Python virtual environments](policy-rules.md#trust-python-in-any-virtual-environment).

### Command environment

An argv rule can declare literal shell assignments under
`requirements.command_environment`. Each value constraint is either
`{exact: VALUE}` or `{within: {root: read}}`. The rule that supplies the
Allow must cover every assignment, and its Allow also covers variables that
Shield or a pack treats as code. The read-root form uses both
`location-v1` and `access-paths-v1`. See the
[worked rule](policy-rules.md#allow-explicit-environment-assignments).

### Executable digest

An argv rule can pin a canonical absolute executable inside the project under
`requirements.executable_blake3` with a 64-character hexadecimal BLAKE3 digest.
The rule requires `arguments.kind: exact` and `cwd: {exact: {root: project}}`,
checks the regular file up to 512 MiB without following symlinks at decision
time, and uses `executable-blake3-v1` and `requirements-v1`. See
[pinning an executable](policy-rules.md#pin-an-executable-by-blake3-digest).

A pack lists the variables that act as code for its tool under
`code_variables`. Each entry has a `name` and an optional `reason` of at most
512 bytes. A `*` in the name stands for any run of name characters, as in
`CARGO_TARGET_*_RUNNER`; the name starts with a letter or underscore. Declaring
any uses `code-variables-v1`. See
[environment assignments](policy-rules.md#environment-assignments).

### MCP servers

For a custom rule with `domain: mcp`, set `conditions.server` to the server
identity Shield evaluated. A project-managed connection uses its stable ID. Any
other server in the agent's settings is `host:<configured alias>`, so the
configured alias `acme` becomes `server: "host:acme"` in the rule.
[No pack needs to cover the server](mcp-connections.md#write-your-own-rules-for-a-server).
Use `policy_evaluate` to preview a call; `data.mcp_match.server` holds the
identity of a server Shield decides. See
[MCP diagnostics](project-mcp.md#diagnostic-input-and-snapshots).

`arguments` lists the complete arguments of a call: one with a missing, added
or different value does not match. A value that starts with `~/` also matches
the same path written in full under your home folder, so a shared rule can name
a per-user program:

```yaml
- id: acme-tool-startup
  decision: allow
  conditions:
    domain: mcp
    server: host:testrun
    tool: connect
    arguments:
      kind: mcp
      program: ~/.local/bin/acme-tool
      args: [mcp, serve]
```

To check some arguments and ignore the others, use `fields` instead.

MCP rules can check explicit path arguments with `field_paths`, for example
`field_paths: {/project: {path: {within: {root: write}}, absolute: true}}`.
This requires `field-paths-v1`, `location-v1` and `access-paths-v1`. Paths use
filesystem observations, including symlink resolution; unavailable evidence
does not establish permission. `absolute: true` requires an absolute path.
Without `relative_to`, relative paths fail the predicate. Use absolute paths
when the server's path base is unknown, `relative_to: cwd` only when it shares
the request context's working folder, or
`relative_to: project` when a verified launcher starts the server at the
enrolled project root.

To check paths inside an array, point the `field_paths` key at the array and set
`each` to the JSON Pointer for a path within each item, such as `/path`. An empty
`each` checks each item directly. Missing path members are skipped. A malformed
array, a present non-string path, or more than 128 array items across one
predicate fails the check. This also requires `field-path-arrays-v1`.

In a Hub workspace checkout, Gate's MCP tools can target the main checkout the
workspace belongs to, which lies outside the workspace's read root. To let a
rule accept that folder, set `accept: verified_main_checkout` on its `/project`
selection, for example
`field_paths: {/project: {path: {within: {root: read}}, absolute: true, accept: verified_main_checkout}}`.
This requires `field-path-main-checkout-v1`. Shield accepts the path only when
the request reaches Gate's MCP server, the value is an absolute path to the main
checkout itself with no symlink or `..` component, and Hub's private workspace
record and the live checkout confirm the relationship. Other folders, stale
workspaces and other servers still fail the check, and `exclude` entries still
apply. The key changes only `within` and `outside` of `{root: read}` without a
`path`, as in the example; other predicates check the path as usual. Set it on
every `/project` selection that applies to the tool, including preconditions,
or the selection without it still fails. The key is valid only on `/project`,
and not with `recursive: true` or `each`. Gate's `rebase` and
fast-forward-only `merge` accept the main checkout without the key.

### Local HTTP requests

Use action `request` to review a shell HTTP operation by method and endpoint.
Declare `local-http-requests-v1` and specify both `method` and `url`. The
following rule permits a POST to one development endpoint on the loopback
interface.

```yaml
id: reload-local-service
decision: allow
conditions:
  domain: web
  action: request
  method: POST
  url:
    schemes: [http]
    hosts: [127.0.0.1]
    ports: [8080]
    path: {exact: /-/reload}
  request_fields:
    /body: {exact: false}
```

The command can use `curl --request POST http://127.0.0.1:8080/-/reload`.
Curl can also pin a `localhost` or `.localhost` hostname to loopback.
Put `-q` first, pass `--noproxy '*'`, and use a matching pin such as
`--resolve api.localhost:8080:127.0.0.1`. The rule matches the URL's
hostname and port. Wget uses the literal `127.0.0.1` address.
Use literal paths with percent escapes and dot segments omitted.

Send a JSON body inline with `-d`, `--data`, `--data-binary` or `--data-raw`.
Add the headers the service needs, such as `MCP-Protocol-Version`. Headers that
change the service, route or method, such as `Host` or
`X-HTTP-Method-Override`, need their own approval. A rule without a `/headers`
condition also matches requests that carry credentials, such as `Authorization`
or `Cookie`. Match `/headers` to limit which headers it accepts.

For an endpoint you trust through ordinary hostname resolution, declare
`local-http-hostname-resolution-v1` and add `/hostname_resolution: {exact: system}`.
This requires one scheme, one exact `localhost` or `.localhost` hostname, one
port and one exact path in `conditions.url`. It covers host curl commands
without a `--resolve` pin. Shield checks command options, client configuration
and proxy settings. Use a pinned request when the connection must stay on IPv4
loopback regardless of hostname resolution.

For example, allow one reviewed read-only MCP tool on a workspace endpoint:

```yaml
id: query-workspace-metrics
decision: allow
conditions:
  domain: web
  action: request
  method: POST
  url:
    schemes: [http]
    hosts: [metrics.workspace.localhost]
    ports: [8080]
    path: {exact: /mcp}
  request_fields:
    /hostname_resolution: {exact: system}
    /rpc_method: {exact: tools/call}
    /rpc_tool: {exact: query_metrics}
```

Put related endpoint rules into one `policy_propose` review. Select handshake
operations by `/rpc_method`, and tool calls by both `/rpc_method` and `/rpc_tool`.
Review the effect of each tool at the endpoint before allowing it.

`request_fields` uses JSON Pointer selectors. `/client` is `shell` and
`/redirects` is `none`. `/body` and `/basic_auth` are booleans.
`/headers` is an array of lowercased header names. For a recognized JSON-RPC
body, `/rpc_method` contains the method and `/rpc_tool` contains the tool
name for `tools/call`. Header values and credentials are absent from these
fields. A fetch rule covers its own separate action.

### Isolated Docker validators

The `docker_isolated_bind` requirement checks a `docker --context NAME run`
invocation. Declare `docker-isolated-bind-v1`, `argument-rules-v1`,
`requirements-v1` and `location-v1` alongside `structured-rules-v1`.

```yaml
id: validate-local-config
decision: allow
conditions:
  domain: argv
  executable: docker
  arguments:
    kind: options
    prefix: [--context, dev, run]
    flags: [--rm]
    values: [--pull, --network, --mount, --env]
    require_all: [--rm, --pull, --network, --mount]
    parse: stop_at_operand
    operands:
      match: {one_of: ["acme/validator:1", check, /etc/acme/config.yml]}
      min: 3
      max: 3
  cwd: {exact: {root: project}}
requirements:
  docker_isolated_bind:
    context: dev
    image: "acme/validator:1"
    command: [check, /etc/acme/config.yml]
    source: {exact: {root: project, path: config.yml}}
    target: /etc/acme/config.yml
    environment: [MODE=validate]
on_unmet:
  decision: ask
```

`context` selects the operator's Docker context. `image` and `command`
match the literal image reference and its entrypoint arguments. Use a digest
if the image identity must be immutable. `source` selects an existing
regular project file and `target` names its absolute container path.
The optional `environment` lists permitted literal `NAME=value`
assignments for `--env`.

The run requires `--rm`, `--pull never`, `--network none` and a single
`--mount type=bind,source=…,target=…,readonly`. The source check covers the
CLI host file. Shield still asks about the image entrypoint because the
Docker daemon resolves the mounted file on its own host.
For the rule above, the command is:

```sh
docker --context dev run --rm --pull never --network none \
  --mount type=bind,source=./config.yml,target=/etc/acme/config.yml,readonly \
  --env MODE=validate acme/validator:1 check /etc/acme/config.yml
```

### Verified local `git fast-export | git fast-import` pipelines

The `git_fast_import_pipeline` requirement verifies a direct `|` pipeline from
an allowed, read-only local `git fast-export` producer into a bounded
`git fast-import` consumer targeting an approved local Git repository. Declare
`git-fast-import-pipeline-v1`, `argument-rules-v1`, `requirements-v1`, and
`location-v1` (plus `access-paths-v1` when `destination` uses `read` or
`write`) alongside `structured-rules-v1`.

```yaml
id: allow-local-fast-import-pipeline
decision: allow
conditions:
  domain: argv
  executable: git
  arguments:
    kind: options
    prefix: [fast-import]
    flags: [--done, --quiet, --stats]
    values: [--date-format, --max-pack-size, --big-file-threshold, --depth, --active-branches]
    operands: false
requirements:
  git_fast_import_pipeline:
    producer: local_git_fast_export
    destination:
      within: {root: write}
      exclude:
        - {root: project, path: .git}
on_unmet:
  decision: ask
```

`producer` must be `local_git_fast_export` and `destination` must be a `within`
path predicate. The producer must be allowed by policy (through its own rule),
use no `-c` or executable overrides, and omit mark-file flags (`--export-marks`,
`--import-marks*`). To match `git -C <dir> fast-import` with a plain
`prefix: [fast-import]` rule as above, declare `-C` as a directory option (or
include a `leading` grammar); Shield always verifies the original submitted
consumer options and destination across directory-option normalization. The
consumer cannot use `--force`, `--allow-unsafe-features`, `--bare`, mark files,
`--cat-blob-fd`, submodule rewrites, `--work-tree`, or `-c`, and a known
environment without `GIT_*` config/repo/exec overrides is required. The
destination (after any `-C` or `--git-dir`) must be an existing bare repository
or `.git` directory/linked worktree Git file with valid `HEAD`, `objects/`, and
`refs/` storage whose repository folders (`commondir`, `objects`, and
`objects/info/alternates`) all lie within `destination`, outside Shield's
protected paths, and outside `access_paths.deny_write`. Arbitrary
`git fast-import` stdin continues to require approval.

## GraphQL requests

An argv predicate `graphql: {carrier: gh-api, operation: query}` verifies a
supported inline `gh api graphql` query. It requires `graphql-v1` and the ordinary
argument/executable selectors. Parsing does not itself allow the request: the
rule's decision, requirements, other policy and host restrictions still apply.
Custom rules and packs can declare this implemented capability and supply their
own reviewed selection models. Engine support does not add query permissions to
installed packs; inspect their actual rules before relying on an allowance.

The carrier accepts inline `-f` strings and scalar `-F` fields, one selected
query operation, scalar defaults, aliases and fragments. Optional `operationName`
selects a named operation. `--paginate` requires a nullable `$endCursor: String`
used only in cursor arguments. Supported output flags are `--silent`,
`--include`/`-i` and paginated `--slurp`; explicit method/hostname are limited to
`POST` and `github.com`. Known conflicting host context fails verification.

File/stdin input, typed placeholders, object-valued variables, list values, mutations,
custom headers, alternate endpoints/hosts, `--jq`, templates and unknown syntax
do not satisfy a query predicate; [mutation predicates](#graphql-mutations)
admit reviewed mutations and their input objects. A query classification
without `selection` accepts structurally valid object argument literals and asserts
no repository scope. Source names and related metadata checks do not attest the
actual network destination or immutable repository identity.

An optional `selection` has `root` and `states`. Each state declares accepted
fragment `types` and a `fields` map. A field has either `leaf: true` or
`select: STATE`, plus optional `arguments`. Query-root fields can instead use
`subtree: true` with `graphql-subtree-v1`: their own arguments are checked, but
all descendant fields, arguments and fragment types are unrestricted. A subtree
requires a child selection and can appear only in the root state with exactly
`types: [Query]`. It permits related objects outside the named repository.
Document, variable, directive and resource checks still apply; descendant object
argument literals are accepted within the existing input-depth bounds, while
list inputs and object-valued variables remain unsupported.
Each argument declares `match` as
`{text: SELECTOR}`, `{exact: SCALAR}` or `{scalar: string|integer|number|boolean|enum}`,
with optional `required`, `nullable` and `cursor` booleans defaulting to false.
Every modeled field and argument must be declared; aliases do not replace actual
field names. Missing required scope values and unknown modeled traversals fail. A cursor
declaration must be optional, nullable and `{scalar: string}`. Pack text selectors
can use prepared setting projections. Source models contain no executable code
or live schema queries. Invalid models make the policy files invalid; exhausted analysis
limits block rather than falling back to an allowance.
Rules using this predicate cannot export `agents.codex.prefixes`: a command
prefix cannot represent query or selection constraints.

For example, this requirement fragment admits name metadata only from the named
repository; put it inside an argv rule's `requirements` and supply `on_unmet`:

```yaml
graphql:
  carrier: gh-api
  operation: query
  selection:
    root: query
    states:
      query:
        types: [Query]
        fields:
          repository:
            arguments:
              owner: {required: true, match: {text: acme}}
              name: {required: true, match: {text: web}}
            select: repository
      repository:
        types: [Repository]
        fields:
          nameWithOwner: {leaf: true}
```

The query `{ repository(owner:"acme", name:"web") { nameWithOwner } }` satisfies
this model; adding `parent { nameWithOwner }` does not. Use a Deny unmet branch
when failure must be refused rather than follow the session's mode. See
[conditions and requirements](policy-rules.md#conditions-versus-requirements).

For a root-only boundary, replace `select: repository` with `subtree: true`
and omit the `repository` state. Every root must still be declared and match
its arguments, including roots inside fragments and conditional selections.
Nested reads such as `parent { nameWithOwner }` then pass without a field inventory.

### GraphQL mutations

`graphql: {carrier: gh-api, operation: mutation, root_fields: [...], selection: ...}`
classifies a selected mutation by the root fields it calls. It requires
`graphql-mutations-v1` in addition to `graphql-v1`. It checks the request's
shape, not its target: GitHub mutations name objects by opaque IDs, which Shield
does not look up, so a mutation predicate never confirms which repository it
changes.

- `selection` is required, and its root state's `types` must be exactly
  `[Mutation]`. List every mutation you review in that one model, with its
  arguments and the payload fields it may return. A request calling any other
  root field fails the predicate.
- `root_fields` names one class of those mutations. The predicate is met when
  the request calls at least one of them. Give each class its own rule with the
  same model: a request calling fields from several classes meets each of their
  rules, and the strictest decision applies. Fields under fragments or
  `@skip`/`@include` count; aliases do not replace actual names.
- An input object argument uses `match: {object: {FIELD: ARGUMENT}}`, whose
  fields follow the argument rules above and may nest up to four levels. Every
  input field must be declared, and a repeated key fails. Object matchers are
  accepted only in mutation models. Lists, object-typed variables and
  `--paginate` do not satisfy a mutation predicate.

For example, this condition matches requests that resolve or unresolve review
threads and return only the thread's ID and state:

```yaml
graphql:
  carrier: gh-api
  operation: mutation
  root_fields: [resolveReviewThread, unresolveReviewThread]
  selection:
    root: mutation
    states:
      mutation:
        types: [Mutation]
        fields:
          resolveReviewThread:
            arguments:
              input:
                required: true
                match:
                  object:
                    threadId: {required: true, match: {scalar: string}}
            select: payload
          unresolveReviewThread:
            arguments:
              input:
                required: true
                match:
                  object:
                    threadId: {required: true, match: {scalar: string}}
            select: payload
      payload:
        types: [ResolveReviewThreadPayload, UnresolveReviewThreadPayload]
        fields:
          thread: {select: thread}
      thread:
        types: [PullRequestReviewThread]
        fields:
          id: {leaf: true}
          isResolved: {leaf: true}
```

`mutation { resolveReviewThread(input:{threadId:"T1"}) { thread { id isResolved } } }`
meets it; adding `pullRequest { title }` under `thread` does not.

## Capabilities

Typed JSON field maps (`fields`, `request_fields` and MCP `connection`) accept
`{not: {exact: VALUE}}` to match a present value unequal to `VALUE`. Missing
fields never match this predicate; a present null remains distinct from absence.
For example, `/env: {not: {exact: {}}}` detects supplied non-empty environment
maps without matching an omitted or empty map. This requires both
`field-negation-v1` and `negated-selectors-v1`. Nested field negation and negated
text predicates are not accepted; use a text selector's own `not` for the latter.

Declare exactly the capabilities used anywhere in the document, once each.

| Capability | Required for |
| --- | --- |
| `structured-rules-v1` | Every document. |
| `argument-rules-v1` | Argument selectors in argv rules. |
| `argument-paths-v1` | Explicit argument-path checks. |
| `argument-path-indices-v1` | `operand_indices` on an `argument_paths` check. |
| `path-reaches-v1` | A `reaches` path predicate. |
| `executable-location-v1` | An `executable_location` check in an argv rule. |
| `executable-location-v2` | An `executable_location` check in an Allow rule, or one with `resolve`. |
| `executable-blake3-v1` | An argv rule uses `requirements.executable_blake3` to pin a canonical project executable by BLAKE3 digest. |
| `command-environment-v1` | An argv rule uses `command_environment` to check explicit shell assignments. |
| `code-variables-v1` | A pack declares `code_variables`. |
| `docker-isolated-bind-v1` | A `docker_isolated_bind` requirement checks a Docker image invocation and its single read-only project file bind. |
| `git-fast-import-pipeline-v1` | A `git_fast_import_pipeline` requirement verifies a direct local `git fast-export \| git fast-import` pipeline and its destination repository together. |
| `local-http-requests-v1` | The web `request` action selects a method and URL for a supported loopback HTTP request. |
| `local-http-hostname-resolution-v1` | A web `request` rule explicitly accepts hostname resolution for one local curl endpoint. |
| `trust-downloaded-code-v1` | A web `fetch` rule sets `trust_execution` to trust code from its hosts. |
| `agent-review-v1` | An argv Allow rule sets `agent_review: true` for pre-evaluation by a configured reviewer agent. |
| `trust-inline-code-v1` | A bounded Allow argv rule sets `trust_inline_code` to trust directly supplied literal inline code. |
| `graphql-v1` | Parsed inline GitHub GraphQL query predicates and finite selection models. |
| `graphql-mutations-v1` | GraphQL predicates with `operation: mutation`. |
| `graphql-subtree-v1` | Query-root fields with unrestricted descendant selections. |
| `field-paths-v1` | Explicit path checks on MCP JSON fields. |
| `field-path-arrays-v1` | Path checks on all items of a bounded MCP JSON array. |
| `field-path-main-checkout-v1` | `accept: verified_main_checkout` on a `/project` field path. |
| `argument-path-folder-v1` | `relative_to` on an argument path selection, naming the options that set its folder. |
| `argument-path-git-file-v1` | `accept: verified_main_checkout` on an argument path selection that names a Git directory or worktree Git file. |
| `session-temp-root-v1` | Path references using `root: session_temp`, or `argument_paths` selections using `accept: verified_session_temp`. |
| `glob-v1`, `regex-v1` | Their respective text selectors. |
| `location-v1` | Path references/predicates, cwd, file domains, or targets. |
| `access-paths-v1` | `read` or `write` root unions. |
| `requirements-v1` | Requirements and their unmet branches. |
| `possible-effects-v1` | Possible-effect predicates. |
| `fallback-rules-v1` | Pack fallback rules. |
| `dependencies-v1` | A dependencies array, including an empty one. |
| `invocation-groups-v1`, `command-sets-v1` | References to their respective shared pack definitions. |
| `prefix-leading-v1` | Leading options on a prefix argument selector. |
| `interleaved-leading-v1` | `interleaved: true` in a `leading` grammar, on `prefix` or `options` selectors. |
| `settings-v1` | Pack settings, setting selectors, or activation tests. |
| `setting-parts-v1` | Literal parts of string/choice settings selected with `split`. |
| `setting-prefixes-v1` | A `prefix` text selector joined from literal text and string/choice settings. |
| `setting-exact-parts-v1` | An `exact` text selector joined from literal text and string/choice settings, matching only the whole joined text. |
| `setting-regex-parts-v1` | A `regex` text selector containing literal setting values. Each list item is an alternative. |
| `setting-list-branches-v1` | A precondition `requires_any` branch that splits a list setting or uses it as a prefix part, repeated once per item. |
| `preconditions-v1` | Pack preconditions. |
| `directory-options-v1` | Directory option declarations. |
| `templates-v1` | Setting templates in pack explanation text. |
| `agent-outputs-v1` | Agent-specific rule outputs. |
| `mcp-integrations-v1` | Pack MCP integration definitions and defaults. |
| `mcp-connection-facts-v1` | Typed `connection` predicates over reviewed MCP facts. |
| `mcp-effective-fields-v1` | Pack mappings from request fields and reviewed defaults to effective facts. |
| `mcp-command-fields-v1` | Declared MCP fields evaluated as literal fixed-executable commands. |
| `field-negation-v1` | Typed JSON field predicates using `{not: {exact: VALUE}}`. |
| `risk-token-exceptions-v1` | Closed `except_options` grammars on `risk_tokens`. |
| `unknown-options-v1` | `unknown_options: skip` in an options grammar. |
| `option-abbreviations-v1` | `long_abbreviations: true` in an option phase. |
| `negated-selectors-v1` | `not` text selectors. |
| `ignore-case-selectors-v1` | `ignore_case` text selectors. |

An argv rule with an argument selector needs `structured-rules-v1` and
`argument-rules-v1`. Add `location-v1` for a cwd predicate and `requirements-v1`
for requirements and their unmet branch. Plain string selectors need neither
`regex-v1` nor `glob-v1`.

Use [pack validation](pack-validation.md) to check documents without activating
them. Validation checks syntax and policy structure; review the tool's behavior
before granting permission.
