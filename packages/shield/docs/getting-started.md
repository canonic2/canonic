# Your first Shield project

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

Shield starts with no packs or access grants, and keeps agents from changing
its policy files and their own [settings files](project-review.md#protected-files).
It picks the project's publisher,
such as Hub, or a single detected agent. If the choice is unclear, select
agents in the terminal. You can also repeat `--agent` to connect several.

Review the packs, agent settings, and Shield binary path, then confirm. Shield
saves the active policy and creates `.shield/` for policy files and private
runtime state in `.shield/state/`. To keep the policy files in
`.config/shield/` or another file instead, see
[where the configuration lives](policy-files.md#where-the-configuration-lives).
Cancel leaves the project unchanged.

If your agent already has Shield's MCP tools, it can prepare the same setup
review in the conversation. See [agent setup](project-mcp.md#initialize-from-an-agent-session)
for that route, including Hub-managed publication.

To include the signed Baseline pack during first setup, run
`shield setup --baseline`. This option needs access to the main
registry. Your agent host handles permissions when Shield has no applicable
rule or access grant. Declare which paths Shield should allow or exclude in
[the project policy](policy-files.md#declare-project-access).

## 2. Load the agent integration

With Hub, choose **Review in Hub** to finish in the same terminal. Hub reviews
publication for your selected agents. If Hub is unavailable, install it on
your PATH and run `hub setup` in the project. For direct connections Shield
installs the registrations itself.

Repeat `shield setup` after a move or an interrupted installation. Shield
reuses saved choices. An unchanged configuration needs no confirmation or
reload. Shield can restore its exact private Hub launcher. Replacing edited
settings or restoring a deleted shared definition needs your review.

If the interrupted setup no longer matches your project, choose **Cancel and
restart setup**. Review what Shield can restore before confirming. Shield then
uses the current policy and saved or detected agents for a fresh setup. For
a removal or a specific agent selection, choose **Cancel interrupted setup**
and rerun the original command. **Leave unchanged** keeps the interrupted
setup for later.

On macOS and Linux, a new Hub workspace can reuse the main project's published
[Codex command prefixes](policy-rules.md#codex-prefix-rules). Both checkouts
need the same policy and working Codex hook configuration. Shield verifies
the workspace and creates only missing, Git-ignored files whose contents
match the main project exactly. It checks the current files, so a matching
file installed by hand or by an older Shield version also qualifies.
Codex still controls project trust and hook approval.

If the optional rules remain unpublished under explicit policy, Codex keeps
its own prompts. Run `shield setup` in a terminal to publish the rules.
The review shows how many command prefixes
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

Check the agents in `status`. Use `shield status --json` for the project,
packs and detailed evidence.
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
