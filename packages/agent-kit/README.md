# Agent Kit

Register MCP servers, launch coding agents and handle their tool requests.

`canonic-agent-kit` gives Rust applications a shared setup flow: choose agents,
review configuration changes, and install, repair or remove the entries your
application owns. It preserves unrelated settings and keeps ownership records
for later repair and removal.
Products can include a prompt-context hook for Claude Code, Codex, Gemini CLI
and GitHub Copilot CLI in the same reviewed setup, directly or through a Hub
server definition.

## Add the library

Consumers require Rust 1.102 or newer. Add the crates.io dependency with
`cargo add canonic-agent-kit`.

## Set up your server

Start with the [quick start](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/getting-started.md) to
print a proposed Codex registration without changing configuration. For an
existing server, connect its launch arguments and tool defaults to the setup flow:

1. Construct a `Context` with your product name, project root and server arguments.
2. Supply the tools the setup screen should offer for approval.
3. Use `run` for guided agent selection and confirmation, or `prepare` to obtain
   a reviewable plan for your own interface.

The result is a reviewed native configuration entry for the selected agents.
Project scope is the default; user scope is explicit. When your CLI exposes the
shared options, `--agent codex --dry-run --json` returns a review without writes
or prompts. Applying requires confirmation or an explicit `--yes` under the
consumer's setup policy.

Guided install and repair preflight your trusted executable with the configured
catalog-check arguments. Your executable must support that check without
starting a long-lived server. Agent trust and reload steps still apply after
configuration is written; publication alone does not establish a live connection.

## Choose the integration level

- **Guided setup:** reuse TUI Kit's selection, review and confirmation flow.
- **Your own interface:** prepare a plan, present its review and apply it through
  your application's authorization flow.
- **Configuration primitives:** use the document codecs and storage APIs when
  your application owns the complete workflow.

## Work with a coding agent

[Integrate coding agents](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/coding-agents.md) covers terminal launches,
foreground turns, workspace trust, MCP approvals and subagent observations.
Enable `runtime` to run a coding CLI on Unix or drive one through your own
supervisor. You can enable relay, connected control, native MCP editing, skill rendering
and linting independently. Enable `full` for every integration or select only
the components you use, for example `sessions`, `skills` and `lint`.
Each is available through the same `canonic_agent_kit` import.

[Host agents, plugins and workflows](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/hosting.md)
describes reusable ACP processes, OS write guards, reviewed Node plugins,
durable workflow steps and T3 Code workflow commands. Supply your own
prompts, tool catalog, approvals and event sources. Use the same APIs
for an interactive chat, an automation service or a supervisor that
delegates work to other agents.

## Connect to a model

The optional `sessions` feature supports Claude Code turns and direct Messages
API destinations for Anthropic, Kimi Code and Kimi Platform. See
[Model sessions](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/sessions.md) for choosing an account, receiving output
and handling client tools. Use `sessions` for provider discovery, private CLI
profiles and Messages codecs. Enable `opencode` to render client providers
and stage a command identity on Unix. Registration alone requires no model credentials.
Use `opencode-ai` for the optional [native provider SDK](docs/opencode.md#native-provider-requests)
with your own transport, credentials and request builder.
Enable `opencode-web` for [text retrieval](docs/opencode.md#read-text-from-a-url)
or `opencode-execute` for [JavaScript tool calls](docs/opencode.md#combine-tools-in-javascript).
Both use application-owned I/O and authorization.
Enable `opencode-search` for [private transcript search](docs/opencode.md#search-approved-transcripts).
Enable `opencode-projects` for [Git origins and workspace resolution](docs/opencode.md#match-a-git-project).
Use `opencode` for [local compaction](docs/opencode.md#compact-a-local-conversation)
and [prompt attachments](docs/opencode.md#admit-prompt-attachments).
Add `opencode-images` to validate and resize images locally.

Pass your own instructions, launch options and stdin to Claude Code or
use a native process directly for a private JSON protocol. Applications
can supply an ACP agent or a Messages endpoint outside the built-in catalogs.

[Manage agent conversations](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/conversations.md)
covers multi-session ACP, observing native frames, delegation, portable
handoffs, direct model tool calls and OpenCode server operations.

[Connect models, client tools and MCP servers](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/gateway.md)
shows how to translate Messages requests and streaming responses, review
MCP tools across servers and register a host of your own.

## Documentation

- [Quick start](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/getting-started.md) prints a proposed registration.
- [Set up your server](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/server-setup.md) covers guided setup, tool
  approvals, prompt hooks, and the supported agents and scopes.
- [Read and write agent files](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/agent-files.md) covers encoders, formatting
  behavior, and storage for your own workflow.

The [full guide index](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/docs/README.md) groups all the guides.

## Development

Development uses Cargo from `packages/agent-kit/`.
[Development and checks](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/DEVELOPMENT.md) lists the commands and explains
focused verification and temporary configuration fixtures.

## License

Agent Kit is subject to the [Canonic Proprietary License](https://github.com/canonic2/canonic/blob/main/packages/agent-kit/LICENSE).
Third-party components retain their own licenses and notices.
