# Shield documentation

Shield checks coding-agent requests against your project's permission rules.
Use it to review changes to policy, authorize requests, and inspect the rules
that produced a decision.

## Get started

- [Your first Shield project](getting-started.md) walks you through setup,
  connecting an agent, and inspecting a request.
- [Install and update Shield](installation.md) covers the installer, manual
  archives, updates, and removal.
- [What is Shield?](introduction.md) explains project policy, agent enforcement,
  and what Shield checks.
- [Understand policy decisions](policy-decisions.md) explains Allow, Ask and
  Deny, pack settings, and how the host handles a decision.
- [Shield in the terminal](operator-experience.md) covers reviews, controls,
  and JSON output.

## Work with your project

- [Policy files and settings](policy-files.md) describes the `.shield/` files,
  supported settings, and when changes take effect.
- [Project policy, approvals and history](project-review.md) shows how to
  review changes, manage access paths, and inspect requests.
- [Approve a batch for one conversation](session-grants.md) explains how to
  reuse a bounded temporary approval.
- [Choose how one session handles Asks](session-modes.md) covers session modes,
  switching them and starting an agent in one.
- [Registry sources and packs](local-registry.md) covers finding, inspecting,
  installing, and updating permission packs. See
  [GitHub GraphQL reads](local-registry.md#github-graphql-reads) for pack requirements.

## Write rules

<a id="write-and-look-up-rules"></a>

- [Writing policy rules](policy-rules.md) starts with one exact command and
  covers arguments, paths, web rules, and reusable pack rules.
- [Agent pre-evaluation for scripts](agent-review.md) lets a configured local
  coding agent CLI review scripts before Shield allows them to run.
- [Validating permission packs](pack-validation.md) shows how to test expected
  decisions without running the commands.

## Connect agents

<a id="use-shield-from-an-agent"></a>

- [Connect Claude Code and Codex](claude-project.md) covers setup, request
  coverage, and native interception.
- [Connect Gemini CLI and Antigravity CLI](google-agents.md) covers setup,
  confirmation, and session access.
- [Connect Copilot CLI](copilot-cli.md) covers native hooks, prompt-mode Ask,
  timeouts, and request coverage.
- [Connect OpenCode](opencode.md) covers plugin setup, how each version handles
  Ask, and checking that the plugin loaded.
- [Configure project MCP servers](mcp-connections.md) covers connection bindings,
  pack permissions, and local stdio settings.
- [AI agents (MCP)](project-mcp.md) covers inspecting policy through Shield's
  tools, reading guides, and proposing changes for review.

## Integrate Shield

- [Claude Agent SDK read-only integration](claude-read-only.md) covers the
  text-read consumer and one-time approvals.
- [Bounded native execution](native-run.md) covers checked macOS, GNU/Linux and
  Windows launches and process cleanup.
- [Embedded enforcement handoff](enforcement-handoff.md) describes the
  transport contract for a host application.

## Reference

<a id="recovery-and-development-details"></a>

- [Rule reference](rule-reference.md) lists document fields, rule fields,
  selectors, and required capabilities.
- [Hook refusal codes](hook-refusal-codes.md) explains what each code means and
  how to recover.
- [Troubleshoot Shield](troubleshooting.md) helps diagnose unexpected decisions,
  missing integrations, invalid policy, and recovery errors.
- [Compiled policy cache](compiled-cache.md) explains where the cache lives and
  how to choose another location.

## Read the docs offline

`shield docs list` lists the pages bundled with your installed version.
Try `shield docs search "session"` to find a topic or
`shield docs read getting-started.md` to read a page. Agents can use the same
guides through Shield's [MCP tools](project-mcp.md).
