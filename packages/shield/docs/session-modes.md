# Choose how one session handles Asks

A session mode decides what happens when policy asks about, or denies, a
request in one agent conversation. Use it to keep an unattended agent from
waiting at prompts, or to let a session you are watching run without them.
Shield evaluates the policy first, then applies the conversation's mode.

In an [explicit-access project](policy-files.md#migrate-a-legacy-project),
use `session_mode_show` to inspect the conversation's mode and
`session_mode_set` to request `default`, `deny-asks`, `allow-asks`, or `allow-all`.
Pass the [reference Shield's hook reports](#see-and-change-a-sessions-mode) as
`session_ref` when the host cannot identify the conversation. Tightening takes
effect immediately. Loosening,
including returning to `default` from `deny-asks`, asks the user to confirm
the conversation and the decisions it would permit.

`allow-asks` lets a modeled policy Ask proceed without a Shield prompt.
`allow-all` also lets a modeled policy Deny proceed. Unclassified requests keep
following host permissions. Unmet requirements, fixed protections, existing
host approval prompts and the host sandbox still apply.
Use a [temporary policy grant](session-grants.md) to review a specific policy
change for the conversation.

## Terms

- A **decision** is what policy says about a request: `allow`, `ask` or `deny`.
  When Shield stops a request, its message says the request was *refused*.
- **Enforcement** is whether Shield decides requests in a checkout at all:
  `enabled` or `disabled`, changed with `shield enable` and `shield disable`.
- A **mode** is what one session does with `ask` and `deny`.
- A **default mode** is the mode a host that cannot prompt, such as Codex,
  starts each session in: `default_mode.<agent>` in the
  [policy files](policy-files.md#settings).

## Modes

| Mode | Allow | Ask | Deny | Switching into it |
| --- | --- | --- | --- | --- |
| `default` | runs | follows the integration's approval flow | refused | immediate, except from `deny-asks` |
| `deny-asks` | runs | refused with guidance | refused | immediate |
| `allow-asks` | runs | runs | refused | your confirmation |
| `allow-all` | runs | runs | runs | your confirmation |

- **`default`** is what every session starts in. Claude Code shows its own
  prompt, and in auto mode decides a policy Ask the way auto mode decides its
  own prompts. With
  [`claude_auto_mode_review: true`](policy-files.md#settings), Shield instead
  blocks pending Asks in auto mode and offers
  [in-session approval](project-review.md#allowing-one-blocked-request) when
  eligible. Shield's own protections are blocked in auto mode either way.
  With legacy policy, Codex follows `default_mode.codex`, `deny-asks` or `allow-asks`.
- **`deny-asks`** holds an agent to policy. An Ask is refused with Shield's
  guidance, so the agent revises the request or reports what it needed. Nobody
  is there to answer a form, so the refusal starts "Shield: refused; this
  session's Shield mode is deny-asks" and offers no route that opens one: no
  policy apply, pack setup, session grant or one-time approval. For a recurring
  need the agent can still draft a rule with `policy_propose` and report it for
  you to review later. Reads that require a sensitive-read approval and Git
  commands that may replace Shield's policy files are refused the same way.
- **`allow-asks`** runs what policy asks about without a prompt. Policy Denies
  are still refused.
- **`allow-all`** also runs what policy denies.

Switching to `deny-asks` keeps active session grants that you approved and
pending requests and grant reviews you can still answer. Use
`session_grant_revoke` to remove an active session grant.

No mode opens Shield's own protections. `allow-all` keeps exactly what
`shield disable` keeps: `shield` commands that change settings or policy,
shell syntax Shield cannot read, removals of protected paths, writes to
Shield's state, history, cache, the per-user mode store or the policy files,
and reads of them outside your approved folders stay refused. Reads inside
the project and the folders you approved follow your read permission. Git
commands that may replace the policy files keep their decision. Project read
exclusions still refuse, and reads that require a sensitive-read approval still
ask in the allow modes. A Codex command covered by a Shield-written
prefix rule keeps its Ask refused, because Codex would run it outside its
sandbox.

## When enforcement is disabled

While `shield disable` is in effect, Shield decides nothing in that checkout,
so modes have no effect there; only the protections above still apply.
`shield status`, `doctor` and `session_mode_show` still show the session's
mode, marked `active: false` with the reason. A session keeps its mode, and it
applies again after `shield enable`. `shield session token create` requires
an enabled legacy checkout.

## See and change a session's mode

Most hosts, Claude Code and Codex among them, don't tell Shield's MCP server
which conversation a call comes from. Shield's hook does know, so it reports a
reference to the agent beside each call to a tool that accepts `session_ref`:

```text
Shield conversation reference: session-3f….
```

The agent passes that value as `session_ref`. A call without it can return
`session_unavailable`; the reference reported beside that same call works for
the retry, so `session_mode_set` can be an unattended agent's first request. If
no reference is reported, run `doctor` to check the hooks and whether
enforcement is enabled. Antigravity CLI identifies the conversation itself.
Gemini CLI and OpenCode pass hook feedback to their agents only for refused
requests; in an explicit-access project, a policy refusal carries the reference.

The agent uses the reference with these MCP tools:

- `session_mode_show` returns the session's mode and what it does.
- `session_mode_set` with `mode` changes it. A switch to a stricter mode
  applies at once. A looser one opens Shield's confirmation form in the
  session. Returning to `default` from `deny-asks` reopens approval routes and
  requires confirmation. Declining the form, or a host that cannot show it, leaves the
  mode unchanged. An agent can never approve its own switch.

From a terminal, pass the same reference:

```sh
shield session mode show --session-ref session-3f…
shield session mode set allow-asks --session-ref session-3f…
```

The CLI asks you to confirm the same looser switches in the terminal, as
`shield enable` and `shield disable` do. It has no `--yes`, and it refuses with
`--json` or without a terminal. Claude Code's Task sub-agents report their
parent's session, so they follow its mode. A mode set in one session never
affects another session, in this checkout or any other.

## Start a new legacy session in a mode

`shield session token create` issues a launch token for an agent's next
session:

```sh
shield session token create --agent claude --mode deny-asks
```

Put the printed `SHIELD_LAUNCH_TOKEN=…` in the new agent's environment. The
first session that presents the token claims its mode. It has 24 hours to do
so. An `allow-asks` or `allow-all` token works once. A claimed `deny-asks` or
`default` token can apply the same mode to new sessions of the same agent for
30 days after its first claim. This includes starting a new Claude Code
conversation with `/clear` in the same launch. A spent allowing token, expired
token or invalid token leaves a new session in `default` with a notice.

`default` and `deny-asks` tokens are issued right away, with or without
`--json`. `allow-asks` and `allow-all` tokens ask for your confirmation in the
terminal first. Standard output then holds only the `SHIELD_LAUNCH_TOKEN=…`
line, so you can start the agent in one step:

```sh
env $(shield session token create --agent codex --mode allow-asks) codex
```

With `--json`, or without a terminal, an `allow-asks` or `allow-all` token is
refused with `approval-required`.

For a Hub-started agent in a legacy checkout, use `shield session mode set`
with its session reference after the agent starts.

## Where modes are kept

Explicit-policy modes live in the project's protected checkpoint. They end
when the conversation ends or its Shield session reference expires after
24 hours. Copies of the checkpoint include its retained mode records.

Legacy modes and launch tokens live in a private per-user file
(`~/.shield/session-modes.json`, or under `%LOCALAPPDATA%\.shield` on Windows).
In a legacy session, `deny-asks` lasts until the session ends or you confirm a
looser mode. Other modes also expire after 30 days and can be reclaimed first
when storage is full. When Shield cannot check the ledger or record a launch
claim, it holds Asks in `deny-asks` and reports the problem.

## History and status

Every [history](project-review.md) entry records the `mode` its decision was
made under, beside the policy decision and the outcome the mode produced. For a
legacy Codex session in `default`, that is its default mode. A reviewed
explicit-policy override records `mode_reason` as `session-allow-asks` or
`session-allow-all`. When a Codex prefix rule keeps a legacy mode from running
an Ask, history records `mode_reason: codex-prefix-rules`. `shield status` and `doctor` report the mode
a new session starts in, whether modes are active in the checkout and, for an
MCP connection whose host identifies its session, that session's mode. With
`--json`, status reports these under `session_mode`, whose `active` and
`reason` fields say whether modes apply in the checkout and why not.

Shield ignores an `ask_fallback.claude` key in the policy files, and `status`
lists it under `settings_notices` until you remove it. Use `deny-asks` for the
sessions that should refuse Asks.
