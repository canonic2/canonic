# Understand policy decisions

Shield returns Allow, Ask, or Deny for a request. The agent host then handles
that decision using its integration and permission settings. For example,
Codex can let an Ask proceed, while its sandbox can still block an Allow.

## Packs, settings, and custom rules

A permission pack contains reusable rules for a tool or workflow. Installing
one adds policy data, not the tool itself.

The pack's author declares one decision for each rule: Allow, Ask, or Deny.
Inspect those decisions before installing a pack. A pack can declare settings,
such as the package manager a project uses, that tailor its checks to your
project, and a rule override can turn one of its rules off or change its
decision.

Custom rules express project-specific choices, such as allowing one command or
requiring an argument. They can tighten or relax pack decisions, but cannot
bypass protected administration checks.

## What the three decisions mean

| Decision | Meaning | What to check next |
| --- | --- | --- |
| Allow | Policy permits the supported request in the supplied context. | The host's sandbox and other permissions can still apply. |
| Ask | Policy requires review, or no rule decides the request. | The host's approval capability and configured Ask handling determine the next step. |
| Deny | Policy rejects the request. | Change the request or review an appropriate policy change; ordinary approval cannot override Deny. |

Invalid policy, unavailable required state, and protection failures block rather
than becoming an unmatched Ask. Unmodeled internal tools in native Claude and
Codex integrations defer to the host's permissions without a Shield decision.
The separate [read-only SDK integration](claude-read-only.md) denies tools outside
its supported reads. A broader rule cannot add tool support.

## How rules combine

Consider a custom rule allowing only `acme-check verify`, where `acme-check` is
a fictional tool you have reviewed:

| Request | What to expect from that rule |
| --- | --- |
| `acme-check verify` | It matches and contributes Allow. |
| `acme-check verify --write` | It misses because the argument list changed. |
| `acme-check publish` | It misses because the operation changed. |

A missed rule contributes no decision. If no other rule decides a supported
request, Shield returns Ask. To reject a form, match it with Deny or an unmet
requirement that returns Deny.

Shield checks protected operations first, then project custom rules, then packs.

Within custom rules and within each pack, more specific matches win. An exact
argument list ranks above an unconstrained command rule. Ties resolve Deny,
then Ask, then Allow; file order does not matter.

Across packs, Deny wins over Ask, then Allow. Pack fallback rules yield to regular
rules from other packs. Matching custom rules take precedence over packs, so a
custom allowance can override a pack denial. Protected-state checks and denials
for other operations in the same request still apply.

For a compound shell request, an allowance for one command does not authorize
every other command or operation in it. See
[wrappers and shell commands](policy-rules.md#understand-wrappers-and-shell-commands)
for the analysis boundary.

## Conditions and requirements

Conditions decide whether a rule applies. Requirements decide which result an
applicable rule contributes.

Suppose you want to allow a database command only in read-only mode. Where you
put `--read-only` changes what the rule contributes:

| Rule design | Flag present | Flag missing |
| --- | --- | --- |
| Match `--read-only` in `conditions` | The rule contributes Allow. | The rule is skipped. Another rule or the unmatched Ask decides the request. |
| Match the command in `conditions`, put `--read-only` in `requirements`, and set `on_unmet` to Deny | The rule contributes Allow. | The rule contributes Deny and can explain how to correct the request. |

This distinction matters when writing restrictions. Start with the
[rule-writing guide](policy-rules.md), which shows both matching and requirement
examples.

## What happens after Ask

Claude's supported native requests use its permission prompt or connected SDK
permission callback. In Claude Code auto mode, Shield returns a policy Ask to
Claude Code and auto mode decides it. To have Shield decide these Asks instead,
set [`claude_auto_mode_review: true`](policy-files.md#settings). Shield then
blocks pending Asks in auto mode and offers its own approval flow. Credential
reads of agent settings and Git that may replace the policy files get that
flow in auto mode whatever the setting. Accept an
exact one-time request in Shield's confirmation form to let the agent retry
once, or review a rule for future matching requests. WebSearch follows the
normal project policy.

Codex PreToolUse cannot show a Shield approval prompt. In explicit access
policy, a matching Ask rule offers an exact request review when the Shield
connection supports it. When Shield has no applicable requirement, the host
handles permissions. Shield records the available evidence for the request.
Projects with [legacy policy](policy-files.md#migrate-a-legacy-project) keep
their reviewed settings while preparing migration.

Shield evaluates file edits and shell invocations separately. A shell command
can match an Allow rule and still reach Ask if it runs code Shield cannot
inspect, such as a direct Node script. In this case Shield identifies shell
analysis as the reason for Ask. Use a shell preview to see that decision when
checking a command an agent would submit to its shell tool.

Ordinary repository diffs can show tracked agent settings. Git comparisons
that read filesystem operands directly use the usual file-read protections.
Raw directory comparisons require narrowing to specific files because they
can descend into ignored state.

Protection failures, invalid mapped requests and forms that require a rewrite
can be refused. Unmodeled Codex internal tools retain host permissions. See
[native interception](claude-project.md) for the exact boundaries.

The `shield request approve` CLI grants an exact stored request for supported SDK
reads or checked native execution. Native-hook retries use the separate
in-session `request_approve` tool. See [action approvals](project-review.md#action-approvals).

## Approving a request versus changing policy

| Your intent | Use | Effect |
| --- | --- | --- |
| Let a native agent request proceed after Ask | The host's permission flow, where supported | Handles that request under the host's approval rules. |
| Let a Claude Code auto-mode request that Shield refused proceed once | The agent's Shield confirmation form | Authorizes one identical retry in the session. |
| Approve a stored SDK read or bounded native-run request | `shield request list`, then `shield request approve REQUEST` | Grants an exact retry under that workflow's limits. |
| Change how future matching requests are decided | A reviewed pack or custom-rule change | Publishes a new active policy. |

A policy proposal can change future permissions beyond the command that prompted
it. Review its matching scope before accepting. See
[proposal review](project-mcp.md#proposals-and-operator-review).

## Inspect a decision

Use `shield history list`, then `shield history show ENTRY` with an ID from the list,
to see a recorded request and the rule that decided it. Use `shield rule list --json`
to inspect active rules and their owners.

An agent can use `policy_evaluate` through [Project MCP](project-mcp.md#diagnostic-input-and-snapshots)
to evaluate a diagnostic request. Diagnostics do not execute commands, approve
them, or establish live enforcement. Native hooks evaluate the submitted command
and available context; they do not attest to every effect of execution.

For unexpected results, follow [troubleshooting](troubleshooting.md#the-request-was-allowed-or-blocked-unexpectedly).

### Inspect a Docker environment

In a shell request, Shield checks the inner program of `docker exec` and
`docker compose exec` as well as the outer Docker invocation. The more
restrictive decision applies to the combined request.

For `docker run` and `docker create`, positional words after the image can be the
program or arguments to the image's entrypoint. Shield keeps an applicable Deny
on the possible program and requests review when the entrypoint is unresolved.
An explicitly empty `--entrypoint` resets the image default, so Shield checks
the positional program directly.

With the Docker pack's `docker_trusted_exec_contexts` opt-in, an allowed direct
`docker exec` on an explicitly selected trusted context can proceed when only
fallback review remains, including Baseline's refusal of
a program that no rule classifies. Explicit Ask and Deny decisions
still apply to the program and to descendants Shield can analyze, such as commands
in a literal `sh -c` script or a supported `env` or `sudo` launch. The outer
Docker invocation and host-side shell operations keep their own decisions. The
setting covers the selected daemon's
containers without verifying individual container identities or mounts.

Use a full container ID to preview the running container and its mount table.
On a Unix host, start with the socket for your local Docker Engine. The default
socket is `/var/run/docker.sock`. Pass `--socket` for a different local socket.

```sh
shield docker inspect CONTAINER_ID --path /work/config.yml
shield --project . --json docker inspect CONTAINER_ID --path /work/config.yml
```

Repeat `--path` to look up several absolute container paths. An explicit
`--project` adds the project's read and write policy decisions for each candidate
host path. The preview uses the deepest reported mount and reports its write
mode separately from host policy. The path mapping is lexical. Container symlinks and
submounts can affect what a process actually opens. Inspection is read-only and
supplies diagnostic evidence for review.
