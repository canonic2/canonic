# Test with YAML workflows

Testrun runs version 1 Workflow Kit files. Put one workflow in each
`.yml` or `.yaml` file under `goals/`. Keep unrelated YAML outside
your goal paths. Run workflows with
`testrun suite run` and the `suite_run` MCP tool.

Use trusted projects and test accounts. An isolated working directory
protects test files. Commands, network requests and mobile actions can
still affect real systems. Check the [isolation available on your host](cli-targets.md#isolation)
before running a workflow.

## Run your first workflow

Save this file as `goals/packing.yml`. It uses only the built-in steps.

```yaml
version: 1
name: Pack two orders
description: |
  Cold items must travel in a separate truck.
tags: [packing]
inputs:
  orders:
    type: array
    default:
      - {item: milk, cold: true}
      - {item: tea, cold: false}
steps:
  - id: trucks
    for_each: ${{ inputs.orders }}
    as: order
    do:
      - id: choose
        if: order.cold
        then:
          - {id: chilled, set: refrigerated}
        else:
          - {id: dry, set: standard}
  - id: check
    assert: steps.trucks.result[0] == 'refrigerated' && steps.trucks.result[1] == 'standard'
```

From the project root, run the goal by tag.

```console
$ testrun suite run --tag packing
```

Expect one pass. Change the first `cold` to `false` and repeat to see
the failing assertion and its source line. You can also pass an array
with `--arg orders='[{"cold":true},{"cold":false}]'`.

## Pass data between steps

Use one version 1 document with a nonempty `steps` list. Give each step
an `id` and one action. Optional `name`, `description` and step descriptions
explain what the test covers. Give inputs a `type` and optional `default`.
The command line overrides `goals.args` in `testrun.yml`, which overrides
defaults. Supply strings directly. Supply other types as JSON.

- Whole references such as `${{ inputs.orders }}` keep arrays, objects,
  numbers, booleans and nulls. Embed a primitive in text with
  `'Pack ${{ order.item }}'`. Write `$${{` for a literal opening delimiter.
- `set` stores a value. Read an earlier result with `steps.name.result`.
  `returns` checks its type. Valid types are `string`, `integer`,
  `number`, `boolean`, `object`, `array`, `'null'` and `any`. Use `output`
  instead to check the fields and values of a result with a JSON Schema.
- Conditions accept `==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`, `||`, `!` and
  parentheses. Quote YAML starting with `!`. `assert` fails on false.
- `if` chooses `then` or `else` and returns that branch's last result.
  `for_each` collects one result per item. `parallel` takes a list of
  step lists and returns results in branch order. Only independent
  programs, scripts and agents can execute concurrently in a single goal.
  Testrun waits for pending ones before a stateful step such as a
  browser action. Start long-lived servers with a [service fixture](cli-targets.md#fixtures).
  Keep shared files and stateful sessions in ordered steps.
- Define local workflows under `workflows` with `inputs`, `steps` and
  optional `outputs`. Invoke one with `call: name` and pass its inputs
  in `with`. Its private steps stay local. The suite reports test outcomes
  and evidence. Use assertions to check the values you care about.

Use `imports` to load definitions from the project root. Keep these files
outside the goal discovery paths. Use `repeat` with `initial`, `as`, `do`
and a numeric limit for stateful loops. See the
[workflow format](../../workflow-kit/docs/format.md) for conditions, collection
functions, integer arithmetic and concurrent iteration.

## Run programs and scripts

Declare a program under the CLI project's `cli.binaries` in `testrun.yml`
or use an explicit path. This example opts into PATH lookup for two
interpreters. Set the Python path to `python` on hosts using that name.

```yaml
version: 2
projects:
  acme:
    root: .
    kind: cli
    cli:
      binaries:
        node: {path: node, path_lookup: true}
        python3: {path: python3, path_lookup: true}
```

Save this second workflow as `goals/labels.yml`.

```yaml
version: 1
permissions: [python, node]
steps:
  - id: totals
    python: |
      def main(quantities):
          return {"total": sum(quantities)}
    with: {quantities: [2, 3]}
    returns: object
  - id: label
    node: |
      async function main({ total }) {
        return "Pack " + total
      }
    with:
      total: ${{ steps.totals.result.total }}
  - id: check
    assert: steps.label.result == 'Pack 5'
```

Use `node`, `python` or `shell` with a literal body or a project-relative
file such as `python: {file: scripts/totals.py}`. The file must be UTF-8
and at most 1 MiB. Script source is literal. Pass data through `with`.
Node calls `main(input)` or `module.exports.main(input)` in CommonJS.
Python calls `main(**input)`. Both can be asynchronous and return a JSON
value. Shell reads JSON on stdin and returns stdout as text. Defaults are
`node`, `python3` and `sh`. Set `interpreter` for a different executable.

Use `run: [acme, greet, '${{ inputs.name }}']` to pass separate arguments
without a shell. Supply optional `stdin` text and `expect_exit`, default
zero. The result contains `code`, `stdout` and `stderr`. `env` adds string
values for a single launch. List [fixtures](cli-targets.md#fixtures) in
`use`. A `file` step with `contents` creates a new text file under the
working directory.

The optional `permissions` list limits the workflow. It cannot authorize
a binary or an account. Include `run` when starting a local MCP server,
opening a terminal or overriding an interpreter. Include `fixture` for
`use` and `secrets` for secret environment bindings.

## Call an MCP tool or HTTP endpoint

For a local stdio server, start the command with `mcp_start` and call
`local.tool_name`. Use `mcp_request` for a protocol method. Pass arguments
or parameters in `with`.

```yaml
version: 1
steps:
  - id: server
    mcp_start: [acme, serve]
  - id: ping
    mcp_request: ping
  - id: greeting
    mcp: local.greet
    with: {name: Ada}
  - id: check
    assert: steps.greeting.result.greeting == 'Hello Ada'
```

For a remote server, list a name such as `orders` in `connections`.
Provide a JSON binding through `TESTRUN_CONNECTION_ORDERS` in the test
process environment. Testrun uses a private in-memory store for each
workflow. It never selects a saved account. This example allows one
anonymous MCP tool.

```json
{
  "endpoint": "https://example.com/mcp",
  "authentication": "anonymous",
  "access": {"mcp": ["list_orders"]}
}
```

Use `mcp: orders.list_orders`. A tool returns its `structuredContent`
when present or its full result otherwise. For HTTP use a separate alias
with an exact resource URL and `"access": {"http": ["GET"]}`. A step
with `http: GET` and `connection: orders_api` returns `status` and `body`.
Check the status explicitly. Redirects are never followed. POST, PUT and
PATCH accept a JSON `body`. GET and DELETE take no body.

Only HTTPS and loopback HTTP are supported. Omit user information, query
and fragment from the URL. For `bearer` or `api_key` authentication,
supply `token` through your secret manager in that same binding. Omit
`token` for `anonymous`. Use a test identity and grant only the requested
methods or tools. The binding stays out of child program environments.

For a program that needs its own secret, declare `secrets: [api_key]`,
provide `TESTRUN_SECRET_API_KEY` and add `secret_env: {ACME_KEY: api_key}`
to that launch. Both kinds of environment variable use uppercase names
and replace hyphens with underscores. Testrun masks known secrets in text
evidence. Keep sensitive values out of screenshots, files and transformed
output.

For named operations set the connection's `access` to a map such as
`{"api":{"issue":{"kind":"openapi","method":"GET","path":"/issues/{id}"}}}`.
With alias `repo`, use `openapi: repo.issue` and `with: {id: 12}`. The
`graphql` and `json_rpc` steps use the same syntax with the matching
`kind` and a fixed `document` or `method` in the binding. Check `status`
and `body` on the result. Desktop steps require a host with a trusted
desktop session and are unavailable in suites.

## Share a test account by reference

Grant teammates access in the password manager. Commit a
`testrun.credentials.yml` beside `testrun.yml` with a resource link for the
workflow's `orders` connection. Choose stable IDs. Everyone can read these names.

```yaml
# testrun.credentials.yml
connections:
  orders: {kind: 1password, reference: 'op://team/orders/api_key'}
logins:
  checkout:
    origin: https://shop.example.com
    password: {kind: vault, mount: kv, path: tests/checkout, field: password}
```

On a trusted test host, set `TESTRUN_CONNECTION_ORDERS` to a JSON binding
with a matching `grant`. Use absolute paths to the checkout, a separate
vendor profile and the approved executable. The profile must already be
signed in. Give the test identity only the access this workflow needs.

```json
{
  "endpoint": "https://example.com/mcp",
  "authentication": "bearer",
  "access": {"mcp": ["list_orders"]},
  "grant": {
    "alias": "orders",
    "project": "/work/orders",
    "home": "/home/tester",
    "provider": {
      "kind": "1password-cli",
      "executable": "/usr/local/bin/op",
      "account": "work",
      "reference": "op://team/orders/api_key"
    }
  }
}
```

Use exactly one of `token` and `grant` for an authenticated connection.
For Doppler use a project, config and key in the team file, for example
`{kind: doppler, project: shop, config: test, key: API_KEY}`. The host binding
also supplies `auth`. Native token entries use the
`canonic-testrun-credentials` service. Validation checks the project, alias,
resource and permitted operations. A run reads the provider into the
workflow's in-memory account store and masks the value in text evidence.

The optional `logins` map is for a trusted Rust controller. Call
`drivers::sign_in::bind_shared` with the approved project, alias, HTTPS
origin and login binding, then delegate to the private sign-in driver.
The password and optional username and OTP must all match. A workflow
connection does not sign in a browser. Run private sign-in on a separate
controller when agents have a shell or access to the desktop. Never give
an untrusted runner the controller's account, profile or host bindings.

## Ask an agent

Use an `agent` step when a test needs judgment, such as sorting free text or
checking the tone of a message. Keep calculations and exact comparisons in
scripts and assertions.

```yaml
version: 1
permissions: [agent]
steps:
  - id: tone
    agent:
      instructions: You review customer messages for Acme.
    prompt: Is this message polite?
    with: {message: Thank you for waiting. Your order ships today.}
    output:
      type: object
      required: [polite, reason]
      properties:
        polite: {type: boolean}
        reason: {type: string, maxLength: 300}
    timeout_ms: 120000
  - id: check
    assert: steps.tone.result.polite
```

Testrun never picks an agent account for you. Install
[Claude Code](https://code.claude.com/docs/en/setup), then name the test agent
in the `TESTRUN_AGENT` environment variable:

```json
{
  "harness": "claude",
  "executable": "/usr/local/bin/claude",
  "connection": "claude",
  "model": "sonnet"
}
```

| Field | Value |
| --- | --- |
| `harness` | `claude` |
| `executable` | Absolute path to the program |
| `connection` | `claude` uses the login from `claude auth login`. `bedrock`, `vertex` and `foundry` use that provider's [environment settings](https://code.claude.com/docs/en/third-party-integrations) |
| `skills` | Optional map from skill names to approved instruction text. Only names selected in the agent definition are included |
| `model` | Optional default. An agent's own `model` comes first |

Each question uses that account and can cost money. Use a test account where
you can.

- The agent sees only its instructions, the prompt and the `with` data. It gets
  no tools, project instructions, personal settings, unselected skills, MCP servers or
  earlier conversations. Claude Code adds basic facts such as the date and
  operating system. Testrun refuses a workflow that lists `tools` or another
  harness.
- `output` checks the answer. An invalid answer gets one correction in the same
  conversation, within the step's `timeout_ms`. A second one fails the step
  and the report says what didn't match, without the answer itself.
- Agents in `parallel` branches can work at the same time, like programs. A
  file, browser or other stateful step in another branch waits for them, and
  that wait counts toward its `timeout_ms`.
- Name an agent under a top-level `agents` field to share it between steps, or keep
  instructions and prompts in project files with `agent: {file: agents/tone.md}`
  and `prompt: {file: prompts/tone.md}`.

An agent can answer differently each time. Limit answers with `enum` and check
them in a later step. Set `retry` only to ask again after the agent's service
fails.

## Drive a browser, device or terminal

Use an operation name and a `with` object. Omit `with` for an operation
without arguments. Testrun checks literal fields before starting any steps
and checks computed values when the action runs. Browser pages and mobile
apps use the same element shape. Names are literal. Use `within` for enclosing elements, nearest
first, and `nth` for a one-based position. A browser can also select a
`frame`.

```yaml
version: 1
steps:
  - id: page
    browser: open
    with: {url: 'https://example.com'}
  - id: title
    browser: expect
    with:
      element: {role: heading, name: Example Domain}
  - id: done
    browser: close
```

| Target | Common operations and parameters |
| --- | --- |
| [Browser](cli-targets.md#test-a-page-in-a-browser) | `open` with `url` and optional `engine` and `name`. Use `click` with `element`, `url` to read the address, `expect_url` with `url`, `popup` with `name`, `reload`, `dialog`, `upload` and `download` |
| [Device](cli-targets.md#test-an-app-on-a-phone) | `open` with `target`, `app` and optional `name`. Use `tap` with `element`, `swipe` with `direction`, `scroll_to` with both, and `relaunch`. Only supply `install` on a disposable target because it replaces the app |
| Both | `on` with `name`, `goto` with `url`, `read` or `expect` with `element`, `fill` with `element` and `value`, `press` with `keys`, `screenshot` with `name` and `close` |
| [Terminal](cli-targets.md#test-a-terminal-program) | `open` with `argv` and optional `cols` and `rows`, `type`, `paste` or `expect` with `text`, `press` with `keys`, `click` with `text` and optional `nth`, `resize` with `cols` and `rows`, `read`, `wait_exit` with `code` and `close` |

A device `expect` with state `gone` needs complete accessibility coverage.
On the iOS simulator, check for an element on the next screen instead.
`fill` checks replacement support before tapping. On Android, give the
field a unique identifier or label so Testrun can verify it after focus
changes. Physical iOS through XCTest cannot replace text.

Use [terminal evidence](cli-targets.md#capture-terminal-evidence) to save a
PNG and inspectable grid with a goal. A terminal screenshot takes the active
terminal's screen. Add `output: true` in `with` to render the most recently
completed command or script instead. Order those steps explicitly when
using parallel jobs.

```yaml
version: 1
permissions: [run, terminal]
steps:
  - id: start
    terminal: open
    with: {argv: [acme, ui], cols: 100, rows: 36}
  - id: ready
    terminal: expect
    with: {text: Projects}
  - id: capture
    terminal: screenshot
    with: {name: projects}
```

## Failures, reviews and evidence

Each timed action has one `timeout_ms` budget for the entire step,
including finding a control and clicking it. The default is 60,000 ms.
The goal deadline also applies, and a single browser request can take at
most 15 minutes. An approval takes no timeout or retry policy.

`wait_ms` pauses a branch. A retry policy such as
`retry: {attempts: 3, delay_ms: 250, backoff: 2}` applies only to known
transient failures before dispatch. A timeout after possible input stops
the workflow. [Suite retries](cli-targets.md#run-suites-in-ci) restart a
whole goal, so only enable them for tests that can be repeated.

Use `on_error: continue` to inspect a known failure such as an unexpected
exit code with `steps.name.ok` and `steps.name.error`. Denials, unknown
outcomes and invalid results stop the run. Use `snapshot: name` with
`value` for [snapshot comparison](cli-targets.md#snapshots). A workflow
named `labels.yml` keeps its snapshots under `snapshots/labels.yml/`.

`review` records a question and continues. `approve` records a question
and stops the goal at that point. Testrun cannot grant approval or resume
the remaining steps. Both produce a `review` outcome when the checks
succeed. Triggers never schedule work through Testrun.
