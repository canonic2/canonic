# Your first Shield project

Call MCP `status` with `readiness_agent: "claude"` to see recorded hook status
and the enforcement setting. Live interception remains unchecked. For
OpenCode, use a Hub version that recognizes the Shield V1 adapter before
publishing new definitions. If you omit the Copilot CLI or OpenCode hooks
from the shared Hub definition, routine setup preserves that choice.

Set up a project policy, connect Claude Code or Codex, and inspect an agent
request. For an overview of the concepts, read [What is Shield?](introduction.md).

## Before you begin

Follow [Install and update Shield](installation.md) and check `shield --version`.
The steps below use Claude Code or Codex and an interactive terminal. For other
agents, see [Supported agents](introduction.md#supported-agents). A connected
agent can request setup review through its host.

Open a terminal in your project.

## 1. Initialize the project

From the project directory, run:

```sh
shield setup
```

Shield starts with no packs or access grants. It picks the project's publisher,
such as Hub, or a single detected agent. If several agents are detected, choose
with `--agent`. Repeat the flag to connect more than one.

Review the packs, agent settings, and Shield binary path, then confirm. Shield
saves the active policy and creates `.shield/` for policy files and private
runtime state in `.shield/state/`. To keep the policy files in
`.config/shield/` or another file instead, see
[where the configuration lives](policy-files.md#where-the-configuration-lives).
Cancel leaves the project unchanged.

If your agent already has Shield's MCP tools, it can prepare the same setup
review in the conversation. See [agent setup](project-mcp.md#initialize-from-an-agent-session)
for that route, including Hub-managed publication.

To include the signed Baseline pack and its Strict profile during first setup,
run `shield setup --profile strict`. This option needs access to the main
registry. Your agent host handles permissions when Shield has no applicable
rule or access grant. Declare which paths Shield should allow or exclude in
[the project policy](policy-files.md#declare-project-access).

## 2. Load the agent integration

If setup says Shield's Hub definition is ready or reports missing published
hooks, run `hub setup` in the same project without `--agent` or `--server`
filters and review the publication there. In an agent session, call Hub `setup`
with only the project path. Shield supplies the definition and Hub publishes
it. With a direct agent setup, Shield installs the registrations.
Run `shield setup` again to reuse your saved choices and repair the registration.

When only Codex's optional rules file is missing under explicit policy,
automatic setup leaves Codex's own prompts in place. Run `shield setup` in
a terminal to publish the rules. The review shows how many command prefixes
can run outside the sandbox. Choose **Inspect details** to see the patterns.

Use an explicit selection to add an agent later:

```sh
shield setup --agent claude
```

```sh
shield setup --agent codex
```

Each command installs hooks and MCP tools for that agent after review, keeping
any other selected agent registered.

Restart the agent after setup. Trust the project, enable hooks, and approve the
MCP connection as the host requires. In Codex, also review the hook definitions
through `/hooks`.

**Codex:** check [Ask handling](policy-decisions.md#what-happens-after-ask)
for the review path when a request requires approval.

Hooks check supported tool requests. MCP lets the agent inspect policy, read
guides, and propose changes. Check that both load in the restarted agent.

## 3. Inspect the result

Run these from the same project:

```sh
shield status
shield doctor
```

Check that `status` names the right project and lists your packs and agents.
`doctor` adds diagnostic checks and recovery commands. Resolve any reported
repair before continuing. This verifies registration. Use a recorded request
in the next step to check live interception.

To inspect the rules themselves, use:

```sh
shield rule list --json
```

JSON output includes full identifiers and structured details.

## 4. Inspect an agent request

In the restarted agent, ask it to read a known file in this project, such as
`README.md` if it exists. The agent's read gives you a request to look for in
Shield's history. Run this in the same project:

```sh
shield history list
```

Copy an entry ID from the list and use it in place of `ENTRY`:

```sh
shield history show ENTRY
```

Find the entry for that file and check the requested action, the decision, and
the deciding rule or mode. A new entry for the read confirms that Shield
observed the request. Check the completion separately to learn what the agent
actually reported. If the entry is missing, check whether
[history recording](project-review.md#recording-and-retention) is enabled, then
follow [integration troubleshooting](troubleshooting.md#the-agent-does-not-seem-to-use-shield).

## Next steps

<a id="where-to-go-next"></a>

Read [policy decisions](policy-decisions.md) to understand the result of a
request. Then [find a permission pack](local-registry.md#find-and-install-a-pack)
or [write a custom rule](policy-rules.md#your-first-rule) for your project's
needs. Agents can use [Shield's MCP tools](project-mcp.md) to inspect policy and
prepare changes for your review.
