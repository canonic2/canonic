# Write a workflow

Save one UTF-8 YAML document with `version: 1` and a nonempty `steps` list.
The file may describe a test, a recurring task or a one-time operation.
The program that starts a run chooses its environment and permissions.

```yaml
version: 1
name: Prepare shipments
description: |
  Combine the orders before asking a dispatcher to review the truck list.
inputs:
  orders: {type: array, default: []}
steps:
  - id: loads
    for_each: ${{ inputs.orders }}
    as: order
    do:
      - id: truck
        if: order.cold
        then:
          - {id: chilled, set: refrigerated}
        else:
          - {id: ordinary, set: standard}
      - id: label
        set:
          order: ${{ order.id }}
          truck: ${{ steps.truck.result }}
outputs:
  loads: ${{ steps.loads.result }}
```

## Document fields

| Field | Meaning |
| --- | --- |
| `version` | Integer `1` |
| `name`, `description` | Optional text. Use `\|` for paragraphs, including Markdown |
| `tags` | Strings a host can use for selection |
| `inputs` | Named objects with `type` and optional `default` and `description` |
| `permissions` | Optional upper bound on the capabilities the plan may use. The host still grants them |
| `connections`, `secrets` | Lists of distinct names supplied by the host. Keep the actual credentials out of YAML |
| `agents` | Named [agent definitions](#agents) that steps can share |
| `use` | List of fixture names the host prepares before running steps |
| `triggers` | List of objects with one string field each, `schedule`, `event` or `webhook`. The host decides whether and how to register them |
| `imports` | Names mapped to project-relative files. Each file holds one definition with `inputs`, `steps` and optional `outputs` |
| `workflows` | Named local definitions with `inputs`, `steps` and optional `outputs` |
| `steps` | Ordered steps. Each needs a distinct `id` in its scope and exactly one operator |
| `outputs` | A value or template. Defaults to the last step result. Explicit `null` is a value |

Names start with a letter or underscore and use up to 80 ASCII letters,
digits, underscores and hyphens. `local` is reserved for a started MCP server.
Use `string`, `integer`, `number`, `boolean`, `object`, `array`, `'null'` or
`any` for types. Quote the name `'null'` so YAML keeps it a string.
An input is required unless it has a default. Steps can include `description`
and one [result check](#check-results), `returns` or `output`.

## Values and expressions

Whole references such as `${{ inputs.orders }}` preserve JSON types.
Text such as `Order ${{ order.id }}` accepts strings, booleans and numbers.
Write `$${{` for a literal opening delimiter. Quote expressions inside YAML
flow collections such as `['${{ inputs.name }}']`. Script text is always literal.

- Read `inputs.name`, `steps.id.result`, `steps.id.ok` or `steps.id.error`.
  A `set` step creates a named immutable result. Refer only to earlier steps.
- Use a dot for a field, `[0]` for the first array entry and `["postal code"]`
  for a key with spaces. Missing values fail. A present `null` stays null.
- Use `!`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`, `||` and parentheses.
  Logical operators require booleans and short circuit. Order numbers with
  numbers and strings with strings. Use quotes around string literals.
- Use checked signed 64-bit integer arithmetic with `+`, `-`, `*`, `/` and
  `%`. Division truncates toward zero. Put spaces around subtraction because
  names can contain hyphens. Overflow and division by zero fail the step.
- `length(value)` counts characters, array items or object keys.
  `contains(value, item)` checks a substring, array member or object key.
  `starts_with` and `ends_with` compare strings. `get(value, key)` returns
  an object field or array entry, or null if absent.
- `if` and `assert` accept booleans or expressions with or without
  `${{ … }}`. Quote YAML values starting with `!`. There is no script
  evaluation in an expression and no access to ambient environment variables.

## Control flow

| Operator | Other fields | Result |
| --- | --- | --- |
| `set` | Any JSON-compatible value or template | That value |
| `assert` | Boolean expression | `true`, or the run fails |
| `if` | `then` and optional `else` lists | Last result of the chosen block or `null` |
| `for_each` | `as` names each item, `do` holds its steps | Array of the iterations' last results in input order |
| `repeat` | A limit of 1 to 10,000 iterations. `as` names the current value, starting at `initial` (default null). `do` produces the next value | Final value |
| `parallel` | Two to 32 lists of steps | Array of last results in branch order, even when replies arrive out of order |
| `call` | Name of a local workflow and optional `with` object | That definition's output |
| `wait_ms` | Integer from 0 to 86,400,000 | `null` once host time reaches the deadline |

With `for_each`, `continue_if` skips an item and `break_if` stops admitting
items before the first match. Set `concurrency` to 1 through 32 (default 1).
Admitted iterations finish in any order. Only their results appear in the array.

Use `repeat` to carry a cursor or accumulator. Test `while` before each
iteration and `until` after it. If a condition still requires more work at
the limit, the step fails. Without conditions it runs exactly that many times.

```yaml
version: 1
steps:
  - id: double
    repeat: 8
    as: n
    initial: 1
    until: n >= 32
    do:
      - {id: next, set: '${{ n * 2 }}'}
```

Declare `imports: {label: tasks/label.yml}` to call a file as `call: label`.
Hosts use `Workflow::parse_with` to supply the contents. Imports share the
document's declarations and permissions. Each file contains a single definition.
Only the root document can import files.

A child block sees outer results. Its names stay local and cannot replace
visible names. Each branch sees the same initial values. Shared files or
sessions still require coordination by the host. Local calls receive just
their declared inputs. Recursive calls fail before execution.

```yaml
version: 1
workflows:
  label:
    inputs:
      item: {type: string}
    steps:
      - id: line
        set: 'Ship ${{ inputs.item }}'
steps:
  - id: pair
    parallel:
      - [{id: first, call: label, with: {item: tea}}]
      - [{id: second, call: label, with: {item: milk}}]
```

## Actions

Hosts receive the following requests. A host should document its supported
drivers, binary names, fixture names, connections and response fields.

| Operator | Data the host receives |
| --- | --- |
| `run` | Array starting with the executable. Each remaining string is one argument. Optional text `stdin` and integer `expect_exit`, default 0 |
| `node`, `python`, `shell` | Literal source or `{file: relative/path}`. Optional `with` object and literal `interpreter`, default `node`, `python3` or `sh` |
| `mcp_start` | An executable and arguments for a local server |
| `mcp` | Literal `alias.tool` or `local.tool` with optional `with` object |
| `mcp_request` | A local server method with optional `with` parameters |
| `http` | `GET`, `DELETE`, `POST`, `PUT` or `PATCH` with a declared `connection`. The last three also accept a JSON `body` |
| `openapi`, `graphql`, `json_rpc` | Literal `alias.operation` and optional `with` object. Requires `http` and a named operation on the connection |
| `browser`, `device`, `desktop`, `terminal` | A literal operation name and optional `with` object |
| `agent` | An agent's name or definition, a `prompt` and optional `with` object. See [Agents](#agents) |
| `file` | A relative path and text `contents` |
| `snapshot` | Literal snapshot name and `value` |
| `review` | A question to record for later judgment |
| `approve` | A question requiring a separate approval receipt before continuing |

For example, `openapi: repo.pull` with `with: {number: 42}` passes a path
parameter to the host's approved operation. GraphQL accepts variables and
JSON-RPC accepts named parameters. The host pins the document or method.
All three return `status` and `body`. Check both for application errors.

A desktop session is bound by the host. Use `desktop: read`, `press`,
`set_value`, `select`, `increment`, `decrement` or `show_menu` with an
`element` selector. Provide `value` for `set_value`. A `screenshot` needs
an exact window `title` and returns the host's artifact identifier.

`run`, script actions and `mcp_start` accept `env` for string values and
`secret_env` to map an environment variable to a declared secret name. Each
binding lasts for one launch. There is no global `secrets` expression.

```yaml
version: 1
permissions: [run, secrets]
secrets: [inventory_token]
steps:
  - id: stock
    run: [acme, stock, --format, json]
    secret_env: {ACME_TOKEN: inventory_token}
    timeout_ms: 5000
    retry: {attempts: 3, delay_ms: 200, backoff: 2}
```

An `approve` step waits for the host's answer. It accepts neither
`timeout_ms` nor `retry`. A cancelled question can never grant permission.
Other actions take `timeout_ms` per attempt, from 1 to 86,400,000, default
60,000. `retry.attempts` includes the first attempt, from 1 to 10. The
starting `delay_ms` defaults to 0. The multiplier `backoff` defaults to 1
and can reach 10. Each delay is capped at one hour. Only an explicit
transient response from the host permits retry. An unknown outcome, denial,
timeout, cancellation or invalid result stops the run.

`on_error: continue` records a known failure as `ok: false`, `result: null`
and a host-supplied error message. It never bypasses an approval, a review
or a snapshot mismatch. The default is `fail`.

## Agents

Use an `agent` step for work that needs judgment, such as sorting, summarizing
or reviewing. Keep arithmetic, lookups and checks in scripts, which give the
same answer every time.

```yaml
version: 1
permissions: [agent]
inputs:
  messages: {type: array}
agents:
  support:
    instructions: |
      You sort customer messages for Acme.
      Use "other" when you aren't sure.
steps:
  - id: sort
    agent: support
    prompt: Choose one topic for every message.
    with:
      messages: ${{ inputs.messages }}
    output:
      type: array
      items:
        type: object
        required: [id, topic]
        properties:
          id: {type: string}
          topic: {enum: [billing, delivery, other]}
    timeout_ms: 300000
```

- `instructions` say who the agent is and how it works. `prompt` is the task
  for this step. `with` holds the data. Instructions and prompts are literal
  text, so a `${{ … }}` in them is an error. Pass values through `with`.
- Every step starts a new conversation. Without tools, an agent works only from
  its definition, the prompt and the step's `with` data.
- Without `returns` or `output`, the result is the answer's text. With one,
  the host tells the agent what to return and checks the answer. An invalid
  answer gets one correction in the same conversation and within the same
  `timeout_ms`. A second invalid answer fails the step.
- A `retry` starts the whole step again in a new conversation, and only after
  a failure the host reports as transient. An invalid answer is never retried.

| Agent field | Meaning |
| --- | --- |
| `description` | Optional text for people |
| `harness` | The agent program, such as `claude`. The host chooses one when omitted |
| `model` | A model name that harness accepts. The host chooses one when omitted |
| `skills` | Distinct names of instruction bundles supplied by the host. Each must be approved separately |
| `tools` | Tools the agent may use. Omitted or empty means none |
| `instructions` | Optional standing instructions |

Leave out `harness` and `model` to let a workflow run on any machine with a
suitable host. A host refuses a workflow before its first step when it can't
supply the harness or enforce the tool list.

For a single use, write the definition in the step:

```yaml
version: 1
inputs:
  findings: {type: array}
steps:
  - id: summarize
    agent: {}
    prompt: Summarize these findings in three sentences.
    with: {findings: '${{ inputs.findings }}'}
    returns: string
```

Long instructions and prompts can live in files. Paths are relative to the
folder the host allows.

```yaml
version: 1
agents:
  reviewer: {file: agents/reviewer.md}
steps:
  - id: review
    agent: reviewer
    prompt: {file: prompts/review.md}
```

An agent file is Markdown. Optional frontmatter takes the same fields plus
`name`, and the body holds the instructions:

```markdown
---
name: reviewer
description: Reviews release notes
tools: []
---

You review release notes for clear, accurate wording.
```

An `output` schema checks the shape of an answer, not whether it is right.
Check what matters in a later step. [Categorize
spending](../crates/workflow-kit/examples/spending.yml) makes sure each
transaction has exactly one category before adding up decimal amounts.

## Check results

`returns` names the type a step's result must have. Use `output` to describe
the result in more detail. Both work on every step and fail it when the result
doesn't match. A step takes one or the other.

`output` is a [JSON Schema](https://json-schema.org/) that uses these keywords.
Any other keyword is an error.

| Applies to | Keywords |
| --- | --- |
| Any value | `type` (a name or a list of names), `enum`, `const`, `anyOf`, `title`, `description` |
| Objects | `properties`, `required`, `additionalProperties` |
| Arrays | `items`, `minItems`, `maxItems` |
| Text | `minLength`, `maxLength` |
| Numbers | `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum` |

List every `required` name in `properties`. Extra properties are accepted
unless `additionalProperties` is `false`. The schema is literal, so compare
with a computed value in a later step. Quote `'null'` when it is a type. A
schema holds up to 2,000 nested schemas and `enum` entries, and number limits
go up to 9007199254740991.

## Validation

The [schema](../crates/workflow-kit-engine/src/workflow.schema.json) describes the document shape.
Run the [compiler](host.md) as well to check scopes, permissions, resource
names, path traversal and call cycles. Keep the file within 1 MiB. Use a
single document without duplicate keys, anchors or aliases. Each block
holds 1 to 1,024 steps and allows up to 12 levels of child blocks.
