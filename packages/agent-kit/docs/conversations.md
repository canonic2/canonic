# Manage agent conversations

Choose the parts your application needs. Each API works independently.
The host decides which content can reach a model or another user. No API in
this guide grants workspace trust, runs tools or persists history by itself.

## Observe a foreground run

With `runtime`, create a `relay::Monitor::channel(capacity)`. Attach a clone
of the monitor to `Agent::monitor` or to a supervised `relay::Reader::monitor`
before starting the reader. Drain the receiver alongside your normal polls.
Each `Received` contains a timestamp and the native JSON value before filtering.
This can include replayed history, tool inputs, private thoughts, attachments,
child-session updates, approvals and provider errors. Do not log the stream
or forward it directly to a client.

The monitor skips records when the channel is full or disconnected. Check
`monitor.dropped()` for loss. Only valid records within the reader's size limit
are offered. A slow dashboard cannot prevent the turn from receiving an
approval. Use the turn's actual question API for authorization. A monitor
record never authorizes an answer.

## Keep an ACP process open

Enable `relay` and create one `acp::Client` per private connection. This is
an I/O-free ACP client. It supports concurrent sessions on a single
connection. Use your transport or the interactive
[native process](sessions.md) API. Each returned frame needs JSON encoding
and a newline for stdio. Limit incoming lines before parsing. Discard the
client and connection after a malformed frame or uncertain write.

1. Send `client.initialize(&info, capabilities)?` with a `relay::Client`
   identity. Advertise only features you implement. Pass each returned
   JSON record through `client.receive(record)?`. Keep reading even when
   waiting for a particular reply. Replies include the originating ID,
   method and requested session. A provider error is an untrusted payload.
2. Inspect the initialization result for authentication methods. The host
   handles interactive terminal sign-in. Use `authenticate` for a chosen
   agent-side method. Use `list` with the returned cursor to page through
   sessions available for import.
3. Call `open` with `Open::New`, `Load`, `Resume` or `Fork` and a
   `Session`. The host must authorize the session, absolute checkout,
   extra directories and MCP definitions. An explicit empty directory list
   can clear grants. Some agents share MCP servers across the whole process.
   Use separate processes for different trust boundaries.
4. For load, treat updates arriving before the reply as history. Use the
   returned session ID for a fork. Inspect the session's config options,
   then use `configure` for settings such as effort, model or mode.
   `set_mode` and `set_model` serve agents with dedicated methods.
5. Submit ordered blocks. `Content::Context` sets an assistant audience.
   Only use it when the agent handles audience annotations as intended.
   For commands and skills, use the exact text chosen by the caller.

```rust
use canonic_agent_kit::acp::{Client, Content};
use canonic_agent_kit::relay::Result;

fn prompt(client: &mut Client, session: &str) -> Result<serde_json::Value> {
    client.prompt(session, &[
        Content::Text("Review this file"),
        Content::Resource { uri: "file:///work/example.rs", text: "fn main() {}" },
    ])
}
```

6. Route `Event::Update` by session and kind. `data` retains the complete
   update, including diffs, command catalogs, tool progress, compaction,
   usage, retry metadata and unknown extensions. `child()` identifies
   OpenCode child metadata. The foreground relay excludes those chunks
   from the parent answer.
7. Check `Event::Request` against your pending session, authorized method,
   input schema and permissions before calling `reply` with the single-use
   key. The application implements any advertised file or terminal methods.
   Reject requests it cannot safely handle. No default grants apply.
8. Call `cancel` to interrupt a prompt. In v1 wait for its final reply.
   `close` detaches. `delete` requests permanent
   removal and requires separate application authorization.

Use `options` when the agent advertises setup options. Inspect the result,
then use `open_with` to send ordered initial settings and, independently,
`Instructions::Append` or `Instructions::Override`. An override requires
its own capability. Ordinary `open` supplies neither. The agent can still
apply workspace context and tool restrictions.

### Preview ACP v2

Use `initialize_v2` instead of `initialize` and check `version()`. A v1
fallback uses the v1 protocol. Reconnect with a v1 handshake to advertise
v1-only client capabilities. In v2, `Open::Load` requests resume with
replay from the start. Watch for `replay_complete`. Use `configure` for
model and mode changes. Terminal authentication stays with the host.

A v2 prompt reply acknowledges insertion. Match the returned `messageId`
to the user update even if the update arrives first. Keep reading until
`state_update` reports idle. Check its stop reason before reporting success.
`foreground` tracks active work. Ordinary `prompt` returns an error while
busy. To submit during work use `insert`
with an optional idempotency key. Keep the same key for a deliberate retry.
An agent can forget keys. A background tool or terminal can survive an idle
update. Use `cancel_item` for a target currently advertising cancellation.

### Registry and Pi

Pass a trusted ACP v1 registry document to `acp::registry::Registry::discover`.
Review agent versions, licenses and launch settings. Select a package or a
binary for the intended platform. Supply downloaded bytes to `Binary::install`.
The installer callback receives them only after the digest matches. The
host must verify the registry source and safely extract and activate the
archive. A registry entry alone grants no permission to install or run it.

For Pi, use `pi::Client` with a private RPC child. With `sessions`,
`Client::spawn` appends `--mode rpc` to a configured command. Write
`pi::line` records from `input`, `command` or `answer` over an interactive
exchange. Feed each JSON reply through `receive`. Check command success
and the prompt disposition. A handled command needs no run. Continue
through `agent_end` for retries until `agent_settled`. Respond to a dialog
only after authorization. A notification requires no answer.

## Switch models or providers

With `relay`, use `dispatch::Thread<S>` where `S` is the continuation your
supervisor can safely reuse. Add drafts to `queue()`, reorder them there,
or stash them in application storage. `begin(binding, fresh)` claims one
message. The binding includes agent, account, workspace and environment.
Include policy or profile revisions in your identifiers if a change makes
the previous session unsafe. A different binding or an explicit fresh
start drops the continuation. Changing model within a binding is up to the
native provider.

Call `steer` only if your provider accepts input mid-turn. It passes the
oldest draft to your delivery callback once. Use `record` for approved
assistant output or activity and `finish` to settle the attempt. Retain
no continuation after an interrupted turn. Import only trusted, ordered
records with `Thread::import`.

Persist `snapshot()` only in approved private storage. It includes the
approved journal, checkpoint references, attempt counter and any partial
turn. `Thread::recover` returns the interrupted record separately. Reconcile
it before accepting another delivery. Reauthorize native sessions and
recreate queued drafts separately. Use `before` to page over older turns.
Use `journal::Timeline` for a separate ordered stream of approved entries.
Persist each entry before releasing its cursor to subscribers.

For a restart or fork, `handoff(budget, request_cost, cost)` reserves the
new input first. Include attachment costs in that reservation. The callback
can exclude any record with `None`. The selection prioritizes the first
record if admitted and a recent suffix. Render only approved message fields.
The host chooses how to send them. Native session IDs and attachment bodies
are never added to the transcript automatically.

Use `fork` to branch without a native session or a workspace checkpoint.
`rewind` returns detached records. A checkpoint is an opaque reference to
the host's snapshot. Restore files separately. `compact` forgets old records
or replaces them with a summary you supply. The host owns retention limits.

For selective undo, use `dispatch::workspace::Changes::between` with two
host snapshots. Use canonical paths and immutable object identities that
cover contents and modes. `restore` refuses a changed selection before
calling the host. Recheck every expected version atomically at commit.

For parallel work use `dispatch::Tasks`. Start with an authorized root
binding and set of grants. Use identifiers scoped to the actual resource,
such as a particular workspace. Authorize each child independently and
pass the approved subset to `delegate`. Use one thread per task. `stop`
marks a subtree and returns IDs for your supervisor to interrupt, children
first. Confirm shutdown before `finish` releases the task and returns the
parent to notify. Grant checks do not provide OS isolation.

## Drive a local T3 Code thread

With `relay`, use `dispatch::t3::Action::prepare` to get literal arguments
for a trusted `t3` program. You can list, show, start, configure, message,
settle or reopen a thread. Start accepts an absolute project and optional
worktree base. Start and send use stdin for the prompt. Write the exact
bytes, close stdin and read the JSON result. Interpret a waited command
with `Wait::from_exit`. A request for input needs a decision from the host.
A send can answer an outstanding question, so verify the target thread and
its state first. Avoid retrying a launch after a lost response.

With `sessions`, `Invocation::run` writes stdin and captures bounded stdout
and the exit status of a trusted command. For an authenticated MCP host use
`dispatch::t3::remote::Remote::connect`. Keep the transport on one host and
session. Inspect tool definitions before `call` or `launch`. Generate one
unique request ID per launch. On a lost reply use `reconcile` on the same
connection. An empty lookup can mean work is still starting. Retire the
ID after saving the outcome. The T3 host supplies its own provider adapters.

## Make direct model requests

Enable `sessions` for `sessions::inference`. Select `Format::Messages`,
`ChatCompletions`, `Responses` or `GenerateContent`. Construct a `Request`
with a model, optional system text, user text, output limit and the functions
your application exposes. Supply schemas compatible with the chosen endpoint.
Send `request.body()` through your own HTTP client. For Gemini use
`request.model()` in the endpoint path. Authentication stays in the host.

Pass the complete JSON response to `request.receive(bytes)`. Inspect the
returned text, native stop reason, usage and `calls()`. Check the tool name,
arguments, schema and permissions before execution. To continue, pass one
pair of call index and text result per function to `step.respond`. Answers
may arrive out of order. The next request preserves native context and
function IDs. Impose your own round, spend and history limits. With
`step.dispatch`, one callback reviews the batch call by call. Execution
begins only if every review succeeds. A later execution error cannot undo
earlier calls.

Use `inference::catalog::Model::resolve` on a selected models.dev v1 snapshot
to check capability and token limits and estimate base costs from disjoint
usage counts. The host supplies tokenization and actual billing policy.
With both features, pass approved `handoff.messages()` to
`request.with_history` before sending. This includes only user and
assistant text. Summaries and activity require an explicit rendering choice.

For streaming use `let mut stream = request.stream();` and send
`stream.body()`. Use Gemini's `streamGenerateContent?alt=sse` route for
that format. Feed arbitrary byte chunks to `stream.feed`. Its observer
sees private native events. Only `stream.finish()` can return a validated
step. For a long-lived event source use `sessions::sse::Decoder` separately.
Use the last committed ID only on a source that supports cursor replay.

## Use an OpenCode server

With `opencode`, pass a trusted, version-matched OpenAPI document to
`opencode::api::Api::discover`. Use `operations()` to inspect the available
methods and their schemas. Apply an application allowlist before preparing
a request. For example, `api.prepare("session.fork", &[("sessionID", id)],
vec![], Some(body))` selects the advertised route using an opaque ID.
Check required fields and the body against your server's schema.
Send the method, origin-relative path, query pairs and body through your
own client to the approved origin. The library never uses origins or
credentials from a schema. A queued prompt still needs completion tracking.

For servers offering `session.prompt`, `experimental.session.wait` and
`session.message.list`, `Api::turn` uses the supplied HTTP transport to
submit a text request, wait for idle and retrieve the newest page. Use an
exclusive session and an application-issued message ID. Inspect the page
and execution events to identify success, interruption or failure.

Use `opencode::definitions::Catalog` to layer reviewed agent and command
files in increasing priority order. Pass Markdown paths relative to their
definition directory. Command expansion handles positional arguments and
`$ARGUMENTS` without executing shell text. For permissions, select the
target's resource type and check `decision`. Agent rules follow global
rules and the last matching rule wins. An absent decision grants nothing.
Always enforce the host's own restrictions independently.
