# Integrate coding agents

Use Agent Kit when your application needs to launch a coding CLI, handle a
permission question or observe a subagent. Your application chooses the
account, workspace, allowed tools and lifetime of each process. For a model
conversation with a client-owned tool loop, see [Model sessions](sessions.md).

## Select a host

Use `hosts::get` with a registration ID such as `"copilot-cli"`. An executable
name such as `"copilot"` may differ from that ID. If you already have a
`terminal::Provider` or `events::Client`, call its `host()` method to get the
same registration details. A `skills::Adapter` exposes its ID and label
through `host()`. Use `hosts::get(adapter.id())` to look up its MCP settings.

```rust
use canonic_agent_kit::hosts::{self, NativeConnection};
use std::collections::BTreeMap;

let host = hosts::get("claude").expect("known host");
let connection = NativeConnection::Stdio {
    command: "acme",
    args: &[],
    cwd: None,
    env: &BTreeMap::new(),
};
let entry = host.entry("acme", &connection).expect("supported settings");
assert_eq!(entry["command"], "acme");
```

`host.entry` checks each requested setting against the host's capabilities.
Use `host.destination_file(root, home, agent_homes, scope)` to resolve the
path, server key and format, including existing alternate files. Neither call
writes configuration. Check terminal, relay and skill support separately.

## Prepare a terminal launch

Enable the `terminal` feature to build an argument vector. This example
starts no process.

```rust
use canonic_agent_kit::terminal::{Provider, terminal_invocation};

let provider = Provider::from_id("claude").expect("known CLI");
assert_eq!(provider.host().id, "claude");
let launch = terminal_invocation(provider.id(), None, None, 32 * 1024)
    .expect("valid invocation");
assert_eq!(launch.argv[0], "claude");
assert!(launch.pending_prompt.is_none());
```

Pass arguments individually to your process launcher. If a prompt comes back
in `pending_prompt`, deliver it only after the terminal is ready. Check
`Provider::capabilities` before offering a control. An installed executable
alone tells you little about a particular running session.

For an observed Claude Code or Codex terminal, feed the observed portion of
your retained byte buffer to `terminal::stream::Tracker::observe`. Pass its
absolute start offset and the length before the latest append. Drain transitions
with `collect` to catch short turns between polls. Pause capture during private
input, reset the tracker and exclude earlier bytes when capture resumes.
An attention screen tells you when to ask the operator for help.

## Choose optional features

| Cargo feature | What it provides |
| --- | --- |
| `terminal` | CLI invocation, workspace trust helpers and incremental terminal observations |
| `relay` | A foreground turn over Claude Code stream JSON, Codex app-server or ACP for Gemini CLI, Antigravity, Copilot CLI and OpenCode |
| `control` | Connected Codex thread control on Unix, Codex hook review and snapshots on macOS, and exact Claude transcript reads on Unix |
| `native-mcp` | Claude Code and Codex configuration conversion and editing, plus Claude Code OAuth capability and callback checks |
| `skills` | Host-specific skill paths, metadata, argument handling and companion files |
| `lint` | Discovery and diagnostics for agent instructions and skill files |
| `sessions` | Model sessions, including direct Messages endpoints and Claude Code |
| `full` | All optional integrations |

Enable the features you use on the `canonic-agent-kit` dependency. `relay` and
`control` each include `terminal`. The model session API is independent.
The facade exposes `core` without a feature flag and keeps `Scope` at the crate
root. Enabling `sessions`, `skills` or `lint` makes that component available
under its existing module name, for example `canonic_agent_kit::skills::Adapter`.

## Drive one foreground turn

1. Select a `terminal::Provider`. Use `relay::launch_arguments` to prepare its
   arguments and launch it in the authorized checkout with private pipes.
2. Pass your client name and version, an execution ID and a
   `relay::ProtocolStart` to `relay::Turn::start`. Run the returned
   `Reader::read` on the output pipe with a bounded synchronous channel.
   Send the returned initialization message after starting the reader.
3. Deliver each received frame and timestamp to `Turn::advance`. Write the
   callback's messages to the same connection. Pass `None` on timer ticks
   so optional history reads can expire.
4. Present `first_question` to the authorized user and validate their answer
   against that request. Call `settle` with its key and the validated
   response. Send a reply only when the call returns one. A repeated or
   withdrawn key produces no reply.
5. On completion, take the text and usage. Save continuation data from
   `resumable` only after the process outcome is confirmed. Bind it to the
   same provider, account and checkout. On stop or disconnect use
   `finish_on_stop` or `on_disconnect`, close the pipes and reap the child.
   Stop driving the turn on error.

## Respect workspace and MCP decisions

Start with a fresh server object. Use `permissions::project` to encode your
resolved tool policy and publish any returned rules with the matching server.
Discard the proposed entry on error. For Codex, check `codex_inherited`
before publishing project settings that could broaden user grants.

On Unix, `claude::workspace::Servers` takes reviewed and withheld aliases.
Combine profile and checkout rejections with `settings` to produce per-launch
settings. Withheld aliases stay disabled even if the checkout has a copied
approval. When review is unavailable, `isolated_arguments` excludes project
settings and project MCP servers. Record folder trust only with explicit
authority over the folder Claude Code will use.

## Follow subagents

Use `events::Event` for Claude Code and Codex command hooks. Extract only the
metadata your application needs. Raw hook payloads can include private
arguments and tool results. `events::codex_spawn` checks the sender thread and
returns the launch call, parent turn and receiver IDs. For Claude Code,
`claude::transcript::read` accepts the exact hook paths. Recheck the saved
cursor before visiting a batch and commit the new cursor only after successful
processing. An optional sidecar can identify the parent tool call.

These observations can link an existing child to its parent. Starting a new
child or approving a tool requires a separate decision by your application.
