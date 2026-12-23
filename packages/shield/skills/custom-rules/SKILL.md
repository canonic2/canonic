---
name: custom-rules
description: Write a project custom rule when Shield keeps asking or denying work that will come up again, or when the user wants something allowed, blocked or always asked about; propose it, let the user approve it in the form, and check the result.
---

# Write a custom rule

Use when a request was asked or denied and the same kind of request will come
up again in this task or in later sessions, or when the user asks to allow,
block or always ask about something. Review recurring suggestions at the task
checkpoint. Start immediately when the user explicitly asks to set recurring
permission. The proposal takes effect after their confirmation.

Use something else for narrower needs:

- One refused request, once: `request_approve`.
- A batch of commands for this task only: `session_grant_propose`.
- A tool an available pack covers: `pack_search`, `pack_info`, then `pack_add`.
  To change how an installed pack decides, use `pack_configure`.

## 1. Check the current decision

Call `policy_evaluate` with the exact request as it was submitted, and
`rule_list` to find an existing custom rule to edit instead of adding another.
Read what the command runs (scripts, Make targets, package scripts and the
hooks they trigger) before allowing it. An allowance also covers later edits
to those scripts.

## 2. Choose the decision

| Decision | Use for |
| --- | --- |
| `allow` | Everyday work whose effects you checked. |
| `ask` | Work that is fine only sometimes. |
| `deny` | Work that must not happen in this project. Give a `guidance` message with the alternative. |

Custom rules decide before packs, so a custom `allow` can override a pack's
`deny`. Say so in `agent_reason` when that is the intent. Within custom rules,
the more specific match wins; on a tie, `deny` beats `ask` beats `allow`.

## 3. Write the rule

Every rule needs a stable descriptive `id`, a `decision` and `conditions`
with a `domain`; add a short `reason` the user will read in the form. Shield
works out the document's capabilities itself.

- `argv`: an executable and its arguments. Use it for commands.
- `file`: reads and writes the agent makes with its own file tools.
- `web`: searches and fetches, including plain `curl` and `wget` downloads.
- `mcp`: calls to another MCP server's tools.

For an MCP rule, copy `data.mcp_match.server` from `policy_evaluate` to
`conditions.server`. It is present when Shield automatically matches the server
to a pack, as `host:<configured alias>`. Without it, use the server name you
passed; a project-managed connection uses its stable ID.

Keep the scope as small as the need:

- For recurring command permission, cover the modeled operation and its
  reviewed variants in one bounded `options` rule. Extend an existing rule
  or use a matching pack when possible. Use `exact` arguments only for a
  deliberately fixed operation. Never use `prefix` for a script runner
  (`make`, `npm run`, `cargo`, `pnpm`): a prefix allows any extra arguments.
- Limit the working folder with `cwd`: `{"within":{"root":"project"}}` for
  the project and its subfolders, `{"exact":{"root":"project"}}` for the root.
- Use `project`, `read` or `write` roots for rules intended to travel across
  checkouts. Use a literal absolute path when the rule should match that
  specific location.
- Write the command the way agents run it. A rule for `make -C packages/api
  test` matches those exact arguments from the project root.
- Add `expires_at` with a quoted UTC time, such as `2026-12-31T00:00:00Z`,
  for a temporary need.
- Pass `"layer":"local"` for a personal preference that should not be shared.

When Shield returns a fetch for domain review, open `policy_apply` confirmation
before retrying; do not wait for recurrence or preliminary chat approval. Inspect
the project's instructions, service routing and existing web allowances; edit
an existing allowance when appropriate. Use the site's domain and subdomains
across paths, query strings and ports. Shield's draft uses the Public Suffix
List and groups localhost service names. Keep its redirect boundary. Never add
one rule per endpoint, command spelling or temporary hostname. A draft grants
nothing until confirmed. If the user declined the unchanged saved allowance,
do not offer it again; request exact one-time approval only for work still needed.
Include the hook's `review_ids` unchanged when preparing its domain proposal.
Shield tracks pending and offered reviews durably. Reuse a pending proposal;
do not create another automatic save offer for a site already reviewed in this session.

A recurring command with reviewed optional flags and values. For a complete
`policy_propose` example with checked variants, use the schema's first example
or call `docs_read` for “Draft reusable rules” in `project-mcp.md`.

```json
{"rule":{"id":"acme-check-verify","decision":"allow",
  "reason":"Run acme-check verify with its reporting options.",
  "conditions":{"domain":"argv","executable":"acme-check",
    "arguments":{"kind":"options","prefix":["verify"],
      "flags":["--verbose"],"values":[{"name":"--format","match":{"one_of":["text","json"]}}],
      "operands":false},
    "cwd":{"within":{"root":"project"}}}}}
```

A deliberately fixed task-runner target:

```json
{"rule":{"id":"api-make-test","decision":"allow",
  "reason":"Run the API package tests.",
  "conditions":{"domain":"argv","executable":"make",
    "arguments":{"kind":"exact","values":["-C","packages/api","test"]},
    "cwd":{"exact":{"root":"project"}}}}}
```

A required option. Requirements decide the result once the conditions match;
without the flag, this rule denies and says how to fix the request:

```json
{"rule":{"id":"acme-db-read-only","decision":"allow",
  "reason":"Allow read-only database sessions.",
  "conditions":{"domain":"argv","executable":"acme-db"},
  "requirements":{"arguments":{"kind":"options","prefix":[],
    "flags":["--read-only"],"values":["--user"],"operands":false,
    "require_all":["--read-only"]}},
  "on_unmet":{"decision":"deny",
    "message":"Add --read-only and submit a revised request."}}}
```

A command that must never run:

```json
{"rule":{"id":"no-acme-deploy","decision":"deny",
  "reason":"Deploys run from CI only.",
  "conditions":{"domain":"argv","executable":"acme-deploy",
    "arguments":{"kind":"any"}},
  "guidance":{"message":"Deploys run from CI; push a branch instead."}}}
```

Reading one project file with the agent's file tools:

```json
{"rule":{"id":"read-release-notes","decision":"allow",
  "reason":"Read the release notes.",
  "conditions":{"domain":"file","action":"read",
    "sources":{"all":{"exact":{"root":"project","path":"NOTES.md"}}}}}}
```

Fetching pages from one documentation host. List each subdomain:

```json
{"rule":{"id":"fetch-docs-example","decision":"allow",
  "reason":"Fetch pages from docs.example.com.",
  "conditions":{"domain":"web","action":"fetch",
    "url":{"schemes":["https"],"hosts":["docs.example.com"]}}}}
```

## 4. Propose and apply

1. For recurring command permission, call `policy_propose` with `command_checks`
   for the triggering invocation, a different valid argv, and a nearby Ask or
   Deny boundary. Each check takes the same `input` and `context` as an argv
   `policy_evaluate` call plus an `expected` decision. Use the observed variants
   and `review_ids` from `suggestion_list` when available. Include two observed
   Allow variants for each linked family with multiple variants. For a fixed
   command with `exact` arguments, use the invocation and two boundaries. A
   proposal supports 3–33 checks within 16 KiB.
2. Preview any full shell requests and additional contexts with `policy_evaluate`
   and the proposal's `after_candidate_id`. If the scope is wrong, withdraw the
   proposal before preparing a correction.
3. Call `policy_review` with the `proposal_id`. For hosts with native tool
   approval, use the unchanged `apply_arguments` with `policy_apply`.
4. Retry the original request once it is allowed.

## 5. Outcomes

- Validation error: correct the rule as the message says and propose again.
- Declined: continue without the rule. Do not propose it again or a broader
  one unless the user asks.
- `stale_revision`: the policy changed; check it again and submit the change
  again, with a new `idempotency_key` if the first call set one.
- Abandoned proposal: close it with `policy_withdraw`.

## More detail

These bundled guides cover cases the examples above do not; read them with
`docs_read` when you need them:

- `policy-rules.md`: matching styles, paths and files, wrappers and shell
  commands, web rules and directory options.
- `rule-reference.md`: every rule field, text and argument selector, and
  location predicate.
- `policy-decisions.md`: how custom rules, packs and protection combine.
