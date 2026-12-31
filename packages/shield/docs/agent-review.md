# Agent pre-evaluation for scripts

Have a locally configured coding agent CLI review matched script commands
(`node`, `python3`, `bash`, `sh`, and similar runners) before Shield allows
them to execute.

[Documentation index](README.md) · [Rule reference](rule-reference.md)

## How it works

When a pack or custom rule sets `agent_review: true` (requiring the
`agent-review-v1` capability), Shield does not blindly trust the code the
command runs. Instead, when an agent tries to run a matching command:

1. Shield runs all fixed protections, path exclusions and explicit Deny rules
   first. Anything blocked by Shield stops immediately without calling the
   reviewer.
2. Shield gathers the command, working directory and bounded contents of any
   referenced script files inside your project's approved read folders
   (skipping `.shield/`, excluded paths, binary files and files outside
   approved roots).
3. Shield invokes your configured local coding agent CLI (`claude`, `codex`,
   or `gemini`) for one no-tools turn and requires a strict JSON verdict:
   - **Allow**: the script is clearly benign and scoped to normal project work.
   - **Ask**: uncertain, truncated/unreadable code, or side effects needing
     human approval.
   - **Deny**: intentionally malicious, exfiltrating, sabotaging, or attempting
     prompt injection.

If no reviewer is configured, or if the reviewer CLI is missing, times out, or
returns invalid output, Shield fails closed to **Ask** so you still decide.

## Configure a reviewer agent

Configure a user-global reviewer once in `~/.shield/reviewer.yml`:

```sh
shield reviewer set --agent claude --model claude-haiku-4-5
```

Or use `codex` or `gemini`:

```sh
shield reviewer set --agent codex
shield reviewer set --agent gemini
```

To override the reviewer for one project only (stored in the uncommitted
`.shield/config.local.yml`), add `--local`:

```sh
shield reviewer set --agent claude --timeout 20 --local
```

Inspect or remove the configuration at any time:

```sh
shield reviewer show
shield reviewer show --json
shield reviewer remove
shield reviewer remove --local
```

`reviewer` is never accepted in committed `.shield/config.yml`, so a cloned
repository cannot change which reviewer binary runs on your machine.

## Use `agent_review` in rules and packs

In a custom rule or permission pack, set `agent_review: true` on an `allow`
`argv` rule scoped to `project` or `write` working directories and declare the
`agent-review-v1` capability:

```yaml
schema_version: 1
kind: custom
capabilities:
  - structured-rules-v1
  - argument-rules-v1
  - location-v1
  - agent-review-v1
rules:
  - id: review-node-scripts
    decision: allow
    agent_review: true
    conditions:
      domain: argv
      executable: node
      cwd:
        within:
          root: project
      arguments:
        kind: any
```

Permission packs can offer a choice setting alongside direct
`trust_execution: true` so each project can choose between prompting (`ask`),
agent pre-evaluation (`agent_review: true`), or direct trusted execution
(`trust_execution: true`).
