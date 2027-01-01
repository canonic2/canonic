# Approve a batch for one conversation

With [explicit access policy](policy-files.md#migrate-a-legacy-project), approve
a temporary policy change for one conversation. With legacy policy, approve a
bounded batch of argv operations. Both workflows keep the project's policy
files unchanged.

## Temporary policy for an explicit-access conversation

Call `session_grant_propose` with one `change` or up to 16 `changes`, using
the same change objects as `policy_propose`. A batch can change access roots,
custom rules in any supported domain, or selected packs, their settings and
rule overrides. When the host does not identify the conversation in MCP, pass the
[reference Shield's hook reports](session-modes.md#see-and-change-a-sessions-mode)
beside the call as `session_ref`.

For example, request read-only access to a folder for a design comparison:

```js
session_grant_propose({
  change: {
    kind: "access_path_add",
    access: "read",
    path: "/opt/acme/reference/packages/ui"
  }
})
```

To run a verified local build with explicit environment variables and stop
allowing it if the binary changes, propose one temporary `rule_add` per exact
command with `requirements.executable_blake3` and
`requirements.command_environment` (and `on_unmet: { decision: "ask" }`):

```js
session_grant_propose({
  changes: [
    {
      kind: "rule_add",
      rule: {
        id: "qa-acme-suite",
        decision: "allow",
        reason: "Run the reviewed local build against the temporary QA root.",
        conditions: {
          domain: "argv",
          executable: "/workspace/acme/target/debug/acme",
          arguments: { kind: "exact", values: ["--json", "suite", "run", "--root", "/tmp/acme-project"] },
          cwd: { exact: { root: "project" } }
        },
        requirements: {
          executable_blake3: "64_HEX_CHARACTER_BLAKE3_DIGEST",
          command_environment: {
            ACME_DATA_ROOT: { exact: "/tmp/acme-qa" }
          }
        },
        on_unmet: { decision: "ask" }
      }
    }
  ]
})
```

`requirements.executable_blake3` requires a canonical absolute executable path
inside the project, exact arguments and an exact project cwd. Shield checks the
file's digest at decision time (up to 512 MiB, without following symlinks).
Replacing the binary, changing an environment assignment, adding an unlisted
assignment, or changing an argument, cwd or path makes the command ask again.
As with ordinary `command_environment`, declared variables are checked whenever
submitted and optional when omitted (for a local Shield build, the fixed
operator-CLI guard independently requires an explicit temporary `HOME`).
Both the digest and the environment assignments appear in the approval form.

Pass the returned `apply_arguments` unchanged to `session_grant_approve`.
The user reviews the conversation, time limit and the whole policy change,
including any restrictions it could relax. A pending or declined proposal
has no effect. If the host cannot show the confirmation form, the user can
review a pending proposal with `shield session grant approve PROPOSAL_ID`.

Once approved, later supported reads and searches under that root use the
temporary policy. Writes and sibling paths keep their existing policy.
Fixed Shield protections and host sandbox checks still apply.
A Codex command covered by a Shield-written prefix still needs an Allow from
project policy, because Codex would run it outside its sandbox. When project
policy asks about the command, Shield offers a one-time approval instead of
running it under the grant.

A conversation can use one approved policy batch at a time. To add a rule
while keeping an approved folder, look up the active grant with
`session_grant_show`. Pass its ID as `replaces_grant_id` to
`session_grant_propose` and include both the original folder change and the new
rule in `changes`. The confirmation shows the current and proposed batches.
The approved batch keeps running while the user reviews the proposal. Accepting
the replacement switches the whole batch at once and starts a new lifetime.
Include every change you want to keep. If the active grant changes or expires
before acceptance, prepare a fresh proposal from the current policy.

The underlying policy applies again when the conversation ends, the reviewed
policy changes, the grant expires or the user revokes it. The default lifetime
is two hours from acceptance. Use `duration_seconds` for a limit between 60
and 28,800 seconds. Use `session_grant_revoke` with the active grant ID to open
the user's confirmation for revocation. Request history includes the grant and
approval IDs.

## Legacy argv grants

Session grants let you approve repeated operations during one Claude Code or
Codex conversation. Your project's packs and policy stay unchanged. Other
conversations keep their normal Ask and Deny decisions.

For example, while reviewing dependency PRs you can approve a fixed set of
squash merges, or a constrained merge family when PR numbers will be discovered
during the task. Prefer the fixed set when the batch is already known.

### Agent workflow

Before a known batch of privileged commands, inspect `session_grant_show`.
Shield's native hook reports a `session_ref` beside that call, and after an
ordinary shell request; this reference selects a recorded conversation, and
grants no permission.
An ordinary batch grant covers eligible Ask decisions. For a Deny, follow the
recovery shown with the refusal. A temporary override of a supported policy
Deny needs its own explicit review and must identify every applied Deny rule.

Call `session_grant_propose` with that reference, an `idempotency_key`, and a
`scope` array. Every array entry is an alternative; all constraints within an
entry must match. Entries use the normal argv rule `conditions` and optional
`requirements`. Supported entries require literal executable names, a project
cwd constraint, and exact arguments or a closed options grammar. Unknown
options, opaque shell requests, and non-shell tools cannot use a grant.
Requests whose policy analysis remaps argv to another directory or a file
consumer also retain their ordinary approval route.

For a verified local build, add `executable_blake3` beside `conditions` on
each alternative. Supply the reviewed binary's 64-character hexadecimal BLAKE3
digest, its canonical absolute path inside the project, an exact project cwd
and exact arguments. List each authorized operation separately, including
cleanup, with the temporary state path and device ID wherever applicable.
When a command sets literal non-code environment assignments (through
`NAME=value COMMAND` or `env NAME=value COMMAND`), list every assignment and
value in `requirements.command_environment`; without that requirement, a command
with environment assignments continues to ask. Both the digest and the
assignments appear in the approval form.
Shield checks the file at hook decision time. A changed digest, unreadable file
or file over 512 MiB fails that alternative. The host opens the executable
after the decision. Keep the build and temporary directory under your control.

This example permits two exact commands from the project root:

```json
{
  "session_ref": "COPY_THE_NATIVE_SESSION_REF",
  "idempotency_key": "dependency-merges-1",
  "duration_seconds": 7200,
  "reason": "Merge the two dependency PRs after completing their reviews.",
  "scope": [
    {
      "conditions": {
        "domain": "argv",
        "executable": "gh",
        "arguments": {
          "kind": "exact",
          "values": ["pr", "merge", "42", "--repo", "acme/app", "--squash"]
        },
        "cwd": {"exact": {"root": "project"}}
      }
    },
    {
      "conditions": {
        "domain": "argv",
        "executable": "gh",
        "arguments": {
          "kind": "exact",
          "values": ["pr", "merge", "43", "--repo", "acme/app", "--squash"]
        },
        "cwd": {"exact": {"root": "project"}}
      }
    }
  ]
}
```

Copy the returned `apply_arguments` unchanged to `session_grant_approve`. Shield
shows its confirmation form to the person. Accepting a tool-call permission,
a chat message, or an automatic command review does not accept this form.
If forms are unavailable, the proposal stays open and the result's
`operator_route` holds the command the person can run in their terminal to
review it: `shield session grant approve PROPOSAL_ID`. When Shield knows that the
host can't show its forms, the proposal's `next_action` names that command at
once. The agent must not run the operator approval command itself.

After acceptance, submit covered native commands normally. No grant ID is added
to commands. Shield checks the recorded host conversation, current policy and
protection state, expiry, every covered operation, and the scope on each use.
It records the original policy decision separately from grant authorization.

For exact Git alternatives with an exact project cwd, preparation returns
`scope_checks` and includes the findings in the approval form. Each finding
names its alternative and reports `clear_at_preparation`,
`one_time_approval_required`, `protected_access_refused` or `context_unavailable`.
A grant cannot override a failed protected-file check. Use the native
`request_approve` route when one-time approval is available. These findings
describe preparation time; every native use checks again. Argument families
and varying cwd scopes are checked at use time.

Git checks use the worktree root reported by Git, including when commands run
through a separate repository entry directory. `stash apply` and `stash pop`
can follow ordinary policy when inspection finds no protected-file changes in
the saved worktree, index or untracked-file trees. Changed protected files,
unavailable stash objects and unsupported arguments retain separate review.
Numeric stash references require one-time review because Git interprets them as
stash indexes. Use an explicit `refs/stash@{N}` reference for inspection; the
omitted-reference default is `refs/stash@{0}`.

Repeat proposals and accepted apply calls reuse the retained result; they do
not extend its expiry. Equivalent pending, active or declined offers return the
existing record. Do not repeatedly offer declined permission or broaden the
scope to work around a refusal.

An offer waits for the person's answer however long they take. It is withdrawn
when its agent session ends (the host's `SessionEnd` hook; the end of a turn
leaves it open) or when the project already holds 64 open offers and a new one
needs room: the requesting conversation's oldest open offer goes first, then the
oldest of any conversation. A withdrawn offer cannot be approved; propose again
to get a fresh review.

## Reconsider a declined offer

If the person explicitly asks to reconsider, inspect the declined record with
`session_grant_show`. Call `session_grant_reconsider` using its `proposal_id`,
`candidate_digest` and a fresh `idempotency_key`:

```json
{
  "proposal_id": "COPY_THE_DECLINED_PROPOSAL_ID",
  "candidate_digest": "COPY_ITS_CANDIDATE_DIGEST",
  "idempotency_key": "explicit-reconsideration-1"
}
```

This prepares a new candidate with the same recorded conversation, scope,
duration, reason and Deny overrides. It preserves the original decline and grants
no permission. Copy the new candidate's `apply_arguments` to
`session_grant_approve`. The fresh form identifies the earlier decline and shows
the complete permission again. Accept issues the new grant; Decline or Cancel
leaves both decisions recorded without permission.

Do not call reconsideration automatically. Changing a normal proposal's retry
key alone keeps the decline suppressed. Repeating the same reconsideration key
returns its retained result; another key cannot duplicate a matching pending
review or renew a live grant. A fresh decline stays suppressed too. Changed
policy, protection, registration or an unavailable native context requires
inspection and a current proposal, rather than reviving the old candidate.

## What the person approves

The review identifies the project, agent and recorded conversation, the complete
scope, lifetime, and any explicitly named Deny overrides. Shared MCP servers may
have no trusted link to the current conversation; the form states this and
explicitly targets the recorded conversation shown.

The default lifetime is two hours, with a minimum of one minute and maximum of
eight hours. Matching uses are unlimited during that period. Resuming the same
conversation can reuse an unexpired grant. A new conversation cannot. Process
exit is not evidence that a conversation ended.

Revocation and changed native
registration invalidate the permission. Clock discontinuities also make it
unavailable; obtain fresh confirmation. A system restart or suspend may trigger
this conservative clock check on some platforms.

An ordinary grant covers Ask decisions. To override a policy Deny, the agent
must select each current rule through `rule_list` and include its `rule_ref`,
`branch: "met"`, and `rule_digest` in `override_denies`. Shield prominently shows
these exceptions. Failed requirements, preconditions, fixed protected state and
unresolved operations cannot be overridden this way.

Permission does not prove that review happened, remote checks passed, or a
command succeeded. Continue checking those task requirements before execution.

## Inspect and revoke

```sh
shield session grant list
shield session grant show PROPOSAL_OR_GRANT_ID
shield session grant propose candidate.json
shield session grant approve PROPOSAL_ID
shield session grant revoke PROPOSAL_OR_GRANT_ID
shield history list --authorization-kind session_grant
shield history list --grant-id GRANT_ID
```

Approval and operator revocation require the controlling terminal. JSON mode is
read-only. Agents inspect through `session_grant_show`. For explicit policy, the
host's conversation or its hook-issued `session_ref` scopes the results. An agent
can call `session_grant_revoke` for the user to confirm ending an issued policy
grant. If the host cannot show the form, the user can use the terminal command
above. History is optional and does not own live permission.

A list's `session_binding` says how Shield knows the conversation:
`host-reported`, `session_ref`, or `unavailable`. An explicit-access project lists
no grants to an agent whose conversation is `unavailable`, and `next_action` says
how to get the reference. An unknown or expired `session_ref` gets the same help.

List inspection accepts `session_ref`, `cursor` and `limit` (1–64, default 16).
Selecting a `proposal_id` or `grant_id` returns one record. Include `session_ref`
if the MCP host does not identify the conversation. ID selection excludes paging.
Restart pagination when state changes and its cursor becomes stale.
Terminal receipts remain available for up to 24 hours before reclamation.

Recording the first explicit-policy proposal or mode change upgrades the local
checkpoint and keeps a private recovery copy. Use a Shield version that
supports explicit-policy session controls when opening that checkpoint.

Existing installations retain saved MCP tool permissions. After installing a
build with these tools, rerun `shield mcp setup` for the selected agent, review
its tool permissions, and restart the agent so it loads the new catalog.
