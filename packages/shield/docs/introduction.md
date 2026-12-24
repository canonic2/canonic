# What is Shield?

Shield checks coding-agent requests against permissions you set for a project.
You can allow a test command, ask before a deployment, or deny changes to agent
settings. Its integrations check supported tool calls, and its history shows
which rules decided them.

## When would I use it?

Use Shield to share permissions across a project, add rules for your workflow,
or investigate unexpected agent permissions. Agents can suggest changes, but
you review them before they take effect.

Choose permission packs and custom rules for the operations your project needs;
the first setup needs no handwritten policy.

## How a request gets a decision

Suppose an agent submits `acme-check verify`, a fictional inspection command:

1. The integration sends Shield the request and available context.
2. Shield checks the **active policy**: the configuration, rules, and packs you
   last confirmed.
3. Shield returns **Allow**, **Ask**, or **Deny** and explains the matching rules.
4. The agent host handles the result using its permission settings.

An allowance for that exact command does not automatically allow
`acme-check verify --write`. Arguments and working directory can be part of a
rule. A request with no deciding rule returns Ask.

What Ask does depends on the agent: Claude Code can prompt you, while Codex
offers a Shield review for a matching Ask rule and otherwise uses its own
permissions. See
[what happens after Ask](policy-decisions.md#what-happens-after-ask).

## The pieces you configure

| Term | Meaning |
| --- | --- |
| Policy | The rules and settings used for a project. |
| Permission pack | A reusable collection of rules, such as Baseline. |
| Pack setting | A value a pack asks your project for, such as the package manager it uses. |
| Custom rule | A project-specific rule, such as allowing one test command. |
| Registry | A source of packs. Shield includes the `main` registry. |
| Integration | The hooks and MCP connection registered with an agent. |

A pack contains policy data; installing it does not install the tool it describes.
Pack settings tailor a pack's checks to your project and do not configure an
agent's sandbox.

## You review permission changes

Shield's terminal commands show changes before asking you to confirm. Agents
can prepare proposals through MCP, the interface they use to call Shield's
tools and read these guides. You approve a proposal in the host or terminal.

The policy is the project's `.shield/` files. A YAML edit you make by hand
applies to the next request; see [policy files and settings](policy-files.md).

## Understand the boundary

Shield checks submitted requests. It cannot observe every effect of a running
command or replace your agent's sandbox. A host that skips, disables, or times
out a hook can bypass its checks.

After setup, restart and trust the agent so it loads the hooks. Use
`shield doctor` to check registration and `shield history list` after a
supported tool call to check observed activity.

## Supported agents

The agent host controls how it handles Ask. Choose the guide for your host for
the intercepted tools, platform verification, and setup and approval steps.

| Agent | Handling of Ask |
| --- | --- |
| [Claude Code](claude-project.md#load-the-hooks) | Claude can present its own tool approval prompt. |
| [Codex](claude-project.md#codex-approval-handling) | A matching Shield Ask offers an exact request review when the Shield connection supports it; other requests follow Codex's own sandbox and approvals. Projects with legacy policy use a saved default mode instead. |
| [Gemini CLI and Antigravity CLI](google-agents.md) | Ordinary tool approval uses the host's native prompt. Policy changes use a separate confirmation flow when supported by the client. |
| [Copilot CLI](copilot-cli.md) | Prompt mode refuses Ask when it cannot show a prompt. |
| [OpenCode](opencode.md) | OpenCode 2 presents its own prompt. OpenCode 1 can't prompt, so Ask is refused by default. |

Other agents can use Shield's MCP tools, but Shield does not check their
requests. See [agents without hooks](project-review.md#agents-without-hooks).

Projects that publish integrations through Hub can use
[managed setup](claude-project.md#set-up-through-hub). Hosts that embed
Shield directly can use the [SDK adapter](claude-read-only.md),
[bounded native execution](native-run.md), or the
[Rust handoff API](enforcement-handoff.md).

## Start with one project

Follow [your first Shield project](getting-started.md) to initialize policy,
connect your agent, and inspect the result. Then learn
[how policy decisions work](policy-decisions.md), or go directly to
[finding a permission pack](local-registry.md#find-and-install-a-pack).
