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

## Run a coding agent

Enable `runtime` on `canonic-agent-kit`. On Unix, `Agent` starts the selected
executable directly in an absolute checkout. Choose both paths from trusted
application settings. The child starts with an empty environment. Supply
the profile, PATH and other variables it needs explicitly. The runtime
doesn't sandbox the process.

```rust
use canonic_agent_kit::runtime::{Agent, Provider, Result, RunResult};
use std::{path::Path, time::Duration};

fn review(cli: &Path, checkout: &Path, home: &Path) -> Result<RunResult> {
    let agent = Agent::new(Provider::Claude, cli, checkout)
        .env("HOME", home)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin");
    let mut run = agent.run("Review the staged changes")?;
    loop {
        if let Some(result) = run.poll(Duration::from_millis(100))? {
            return Ok(result);
        }
        if run.questions().is_some() {
            // This unattended example has no authorized approver.
            run.cancel();
            return Err(std::io::Error::other("Review needs input").into());
        }
    }
}
```

Run this blocking loop on a worker. Inspect `progress()` and `questions()`
between polls. A workflow can park this step while other steps run. Keep
polling for withdrawals, completion and disconnects. Present each request to
the authorized approver. Pass the key and their MCP elicitation response
to `answer`. It validates before consuming the key. A stale key returns
`false`. Stop on protocol failure or uncertain delivery.

For the oldest outstanding request, `run.turn().pending_input()` gives you
the key, the full typed request, its message and an `InputKind`. A native
approval is bound to the exact proposed operation. An MCP elicitation remains
a question even when the form has no fields, unless Codex supplies tool
confirmation metadata. Display the complete request before asking for
authorization. A clipped progress message can omit details.

Use `Agent::text_limit(bytes)` or `relay::Launch::text_limit(bytes)` to
choose how much of the answer to retain. The default is 64 KiB. A zero
limit keeps no answer text. Check `RunResult::text_truncated` or
`relay::Turn::text_truncated()` before treating the retained prefix as a
complete answer. Frame limits and private monitoring apply independently.

Check the result's `outcome`, text, token counts and coverage. When the
provider offers a continuation, `continuation.run("Review the fix")` starts
a follow-up with the same program, model, environment and checkout. Recheck
authorization before continuing. The application owns deadlines and retries.
Dropping or cancelling a run ends its process group and reaps the direct child.
Descendants that create a separate process group need external supervision.

Use `Agent::args` for trusted native arguments. They follow the provider's
launch arguments and carry over to a continuation. For example, pass
`["--append-system-prompt-file", "/path/to/instructions"]` for Claude Code
and keep the file available for the lifetime of the conversation. For Codex
foreground runs, `Agent::codex_base_instructions` sets thread instructions
separately from user text. An external supervisor can set
`relay::LaunchOptions::codex_base_instructions` for the same behavior.

## Run another ACP agent

For a CLI that speaks Agent Client Protocol v1, supply an `AcpConfig` in
place of a built-in provider. Choose a unique ID for continuations and a
display name you trust on approval screens.

```rust
use canonic_agent_kit::runtime::{AcpConfig, Agent};

let acme = AcpConfig {
    id: "acme",
    name: "Acme CLI",
    launch_args: &["serve", "--acp"],
    elicitation_form: true,
};
let agent = Agent::new(acme, "/opt/acme/bin/acme", "/work/project")
    .args(["--profile", "review"]);
```

Use `agent.run` for foreground turns. The same configuration works with
`relay::Launch::new` on your transport.
Custom ACP agents have no registered terminal observer or implied workspace trust.

## Keep a terminal open

For Claude Code and Codex on Unix, call `agent.start()?` to open a private
PTY. Poll regularly to drain it. `wait(duration)` returns early for an idle
screen or a prompt that needs attention. Check the returned screen even on
timeout. Only send `message(text)` when idle. A message write confirms
delivery to the terminal. Wait for the next idle screen to observe completion. `interrupt()` sends
Escape on a visibly working screen and leaves the session open. It refuses
ambiguous screens and choice prompts. Use `stop()` to end the session.
The most recent 64 KiB of untrusted output is available through `output()`.
Use foreground turns for structured approvals and results.

### Read a terminal after reconnecting

Poll the live PTY, then call `terminal.window().page(cursor, limit)` with
an optional absolute byte offset and a limit of at least four bytes.
The first call can use `None`. A live page keeps a cursor at the end.
An incomplete final character waits for more bytes or closure. Scope
the cursor to the authorized terminal and its current incarnation.

If you own the PTY, use `terminal::output::Window` with your retained
bytes or append observed bytes to `terminal::output::History`. Supply
byte and line limits or select `Retention::T3` for 5,000 lines and
8 MiB. A final partial row counts toward the line limit. `read` takes
the prior page's local cursor and reports eviction with `truncated`.
Use `close` to finish reading and `reset` to invalidate every prior
cursor on restart or after private output. Keep the history alive for
reconnects. This in-memory buffer does not survive process exit.

Raw pages can start inside an escape sequence. Treat the output as
untrusted. On Unix with `runtime`, feed observed bytes to
`terminal::display::Display` in order for plain text. Bound the rows,
columns and scrollback before constructing it. Use `screen` for the
visible grid or `text` for a tail of complete lines with a byte budget.
After a gap call `restart` and request a redraw.

### Observe and answer a choice

Keep one `ScreenWatch` per terminal. Call `observe` regularly to drain
provider reports between polls. A prompt can redraw without requiring a
second answer. If a new question replaces it, the old one resolves first. A recent interrupt
is reflected in the next observed idle transition. A raw idle screen alone
can leave the outcome unknown.

```rust
use canonic_agent_kit::{
    runtime::{Result, Terminal},
    terminal::{ScreenWatch, Transition},
};

fn next_question(terminal: &mut Terminal, watch: &mut ScreenWatch)
    -> Result<Option<(String, Vec<String>)>>
{
    for change in terminal.observe(watch)? {
        if let Transition::NeedsInput { id: Some(id), .. } = change
            && let Some(question) = terminal.question()
            && question.id() == id
        {
            let labels = question.choices()
                .map(|choice| choice.display_label().to_owned()).collect();
            return Ok(Some((id, labels)));
        }
    }
    Ok(None)
}
```

Show the question text and descriptions with the choices. After the operator
chooses, pass the saved ID and displayed label to `terminal.answer(&id, &label)`.
Claude Code single-choice dialogs support this operation. The runtime reads
the highlight after each arrow key and submits only at the chosen option.
A returned success confirms key delivery. Observe what the agent does next.
Leave permission prompts, free text and multi-select dialogs to the operator.
For a custom transport, drive `Question::answer` and `Answer::step` under
exclusive input, waiting for each move to appear before the next step.

### Resume a terminal conversation

For Claude Code, choose a fresh lowercase UUID and call
`agent.start_claude_session(Conversation::New(&id))` with
`claude::session::Conversation`. Save the ID with the profile and checkout.
Before passing `Conversation::Resume(&id)`, verify the caller can use that
session, confirm the folder with `claude::session::folders` and exclude
other writers for that conversation. Other providers can offer a continuation
through the foreground runtime.

An application that ends terminals on completion can use
`terminal::lifetime::Lifetime`. Pass verified reports for this execution and
record operator takeovers on the same clock. Call `begin_end` under exclusive
input only after the screen settles at idle. Stop the process if it returns
true. If stopping fails, call `stop_failed` and wait for a new completion.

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

To continue a Claude Code conversation later, choose its ID yourself: add
`claude::session::start(id)` to the launch, before the prompt, with a new
lowercase UUID, and `resume(id)` to the launch that continues it.
Claude Code continues a conversation only from the folder it belongs to. Call
`claude::session::folders` first: it returns the folders recorded for that
conversation in the user's profile, or none when nothing was saved.

To follow what the agent writes in that conversation, find its file with
`claude::session::file` and pass it to `claude::transcript::Messages`, on Unix
with `control` enabled. `from_start` returns every message and `from_end` only
new ones. Each `read` returns the text blocks added since the last one, with an
ID that stays the same across reads. One call reads a limited part of a long
file, so keep calling to catch up. Prompts, thinking, tool calls and
subagents are left out. Claude Code creates the file at the first prompt, so
`file` returns `None` until then.

For an observed Claude Code or Codex terminal, feed the observed portion of
your retained byte buffer to `terminal::stream::Tracker::observe`. Pass its
absolute start offset, the length before the latest append and a closure that
returns the rendered screen. Drain transitions
with `collect` to catch short turns between polls. Pause capture during private
input. When capture resumes, reset the tracker, exclude earlier bytes and start
from an empty screen.
An attention screen tells you when to ask the operator for help.

Claude Code redraws only what changed, so run its output through a terminal
emulator and build a `terminal::Rendered` screen from the emulator's cells with
`Rendered::from_rows`. `TerminalScreen::shown` judges that screen together with
the latest output, and `TerminalScreen::layout` returns the open dialog or the
input box that ends it. Without a rendered screen, only the latest output
counts, and the end of a turn can stay unrecognized.

`TerminalScreen::question` reads a Claude Code question, its options and the
highlighted one from the text of that screen. Check the highlighted
option again after each arrow key and before you submit. It returns `None` for
permission prompts and other agents. `Provider::interrupt_key`
gives the key that ends a running turn, for the agents whose screen can confirm it.

## Choose optional features

| Cargo feature | What it provides |
| --- | --- |
| `terminal` | CLI invocation, workspace trust helpers and incremental terminal observations |
| `runtime` | Shared foreground driver and terminal readiness, plus Unix process and PTY ownership |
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

## Use your own supervisor

The `runtime` feature includes `relay` and `terminal`. Prepare a foreground
turn with `relay::Launch` when your application owns the child. This uses
the same model and provider for the command and the protocol handshake.

1. Call `relay::Launch::new(provider, prompt, options)` with a
   `terminal::Provider` or `relay::AcpConfig`. Start with
   `relay::LaunchOptions::default()` for a new turn. For a follow-up, check
   the owner, account and checkout before passing `Turn::resumable()` in
   `options.resume`. Agent Kit checks the provider and session ID.
2. Add `launch.arguments()` to your trusted command and start it with
   private pipes. Keep your own settings, environment and permission policy.
3. Call `launch.start(&client, execution, checkout)` with the admitted
   execution ID and checkout to obtain the turn, reader and initialization
   message. Send the message only after the reader is running.

Implement `runtime::Transport` for your connection. Start `runtime::Frames` on
the private output, use `runtime::send` for initialization and responses,
and call `runtime::drive` for each poll. Close the stream before joining
the reader. Use `runtime::Input` over a terminal tracker to share the
same screen and input checks. Render the terminal's output and pass the screen
that `Rendered::from_rows` builds as `rendered`: Claude Code redraws only what
changed, so without it an idle terminal can stay unrecognized. `Input::shown`
reads a screen that is still changing. After you type into the terminal
yourself, call `Tracker::input_sent`, so an open dialog has to settle again.

For lower-level control, the `relay` feature alone exposes the protocol.
You can also supply arguments and protocol inputs independently.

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
Use `permissions::codex_decision_change` to explain the first difference
and `codex_permission_change` to flag approvals or exposure changes for review.
For Claude Code, `claude_tool_pattern` selects a rule for one server and
`claude_tool_matches` checks its tool pattern. Your application resolves
precedence and decides which changes require confirmation.

On Unix, `claude::workspace::Servers` takes reviewed and withheld aliases.
Pass the profile rejections, a checkout reader and the review to
`claude::workspace::launch_settings`. Apply the overlay with
`Agent::claude_settings` using the reviewed profile and checkout. Withheld
aliases stay disabled even if the checkout has a copied
approval. When review is unavailable, `isolated_arguments` excludes project
settings and project MCP servers. Record folder trust only with explicit
authority over the folder Claude Code will use.

## Follow subagents

Use `events::Event` for Claude Code and Codex command hooks. Call
`activity()` for session, turn, model, tool and subagent transitions. A child
can run again after a stop callback. Configure and authenticate the hook
source in your own application. Extract only the
metadata your application needs. Raw hook payloads can include private
arguments and tool results. Keep child IDs scoped to their native session.
Use `Event::codex_history` to select thread reads at lifecycle boundaries.
`events::codex_spawn` checks the sender thread and
returns the launch call, parent turn and receiver IDs. For Claude Code,
use `Event::claude_transcript` to distinguish main and child paths, then
pass those paths to `claude::transcript::read` on Unix with `control` enabled. Recheck the saved
cursor before visiting a batch and commit the new cursor only after successful
processing. An optional sidecar can identify the parent tool call.

These observations can link an existing child to its parent. Starting a new
child or approving a tool requires a separate decision by your application.
