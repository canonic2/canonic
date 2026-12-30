# Host agents, plugins and workflows

Use `sandbox` independently. Enable `relay` for the ACP client, workflow
store and T3 commands. Add `sessions` to run child processes from those
commands and to load plugins. Process calls require a running Tokio runtime.

## Launch a provider

Choose the trusted executable yourself. Set an absolute working directory,
clear the environment and supply only reviewed entries. For a configured
`std::process::Command`, `acp::native::Provider::spawn` appends these arguments.

| Provider | Program | Arguments |
| --- | --- | --- |
| `GrokBuild` | `grok` | `agent stdio` |
| `Kiro` | `kiro-cli` | `acp --agent-engine v3` |
| `Muse` | `muse` | `acp` |
| `Fx` | `fx` | `acp` |
| `OpenCode` | `opencode` | `acp` |

Use `Provider::config` with an existing foreground relay. For other
arguments or a different agent, pass the full command to
`acp::native::Process::spawn`. A preset adds no instructions or tool grants.

1. Call `process.begin(limits, |client| client.initialize(&info, capabilities))`.
   Read `operation.next().await` until `Event::Reply`. Inspect its result,
   including authentication methods. Verify the provider before signing in.
2. Use the same pattern with `client.authenticate` when needed, then
   `client.open` or `client.open_with`. Keep the resulting session ID.
   Check advertised features before selecting options or resuming a session.
3. Start `client.prompt` on that session. Review every request, including
   the session, path, arguments and requested grants, before calling
   `operation.answer`. For human input, call `operation.wait_for_input`
   with the request key and a mutable reference to a pinned response future.
   Handle `Wait::Agent` events and check `operation.pending(key)` before
   waiting again. On `Wait::Input`, verify the proposal again before replying.
   Cancel the wait in your interface on withdrawal or session loss.
   Keep outer execution timers suspended while waiting for a person.
4. To interrupt, call `operation.cancel` and continue reading to the reply.
   Dropping the unfinished operation discards the process. Never resubmit
   an uncertain operation automatically.
5. Reuse the child after a reply. Use `client.close` if advertised, or drop
   the process when done.

This driver runs one ACP v1 operation at a time. Use the
[connection client](conversations.md) directly for multiplexed or preview
sessions. The provider determines which capabilities your installation,
account and version actually support.

## Choose an OS policy

For a macOS child, pass resolved absolute paths to `sandbox::Seatbelt` and
call `command` with the absolute program path. The command starts with an
empty environment. Set its directory and reviewed environment before launch.
Use `profile` with a helper that already applies Seatbelt before exec.

- Use `Writable::Tree` for a directory or `Exact` for one path. A `Prefix`
  also grants writes to matching sibling names.
- The default denies writes and leaves network access unchanged. Set
  `outbound` to `Some(Outbound::default())` to deny outgoing connections,
  then grant only the required loopback ports or Unix sockets. Select
  service denials and terminal devices explicitly.
- For Linux, use `sandbox::bubblewrap` to obtain arguments for a trusted
  bubblewrap executable. Choose whether to isolate the network. Append the
  program and arguments after the returned separator.

These policies restrict writes. Programs can still read files under the
mounted roots. Use additional isolation when running untrusted code. Stop
on failure to apply a requested policy.

## Load a reviewed local plugin

`plugin::Plugin::open` runs a reviewed Node command and imports an absolute
local ECMAScript module. The entry point and its dependencies can execute
arbitrary code at import time. Isolate the process first. The host supports
a subset of the OpenCode V2 Promise and Effect server interfaces. For example,

```js
export default {
  id: "acme",
  async setup(ctx) {
    await ctx.tool.transform(editor => {
      editor.add({
        name: "echo",
        description: "Return a supplied message",
        input: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
        async execute({ text }) { return { content: text } }
      })
    })
  }
}
```

Pass the expected ID, options, location and exchange limits to `open`.
Inspect `manifest()` for hooks and tools. Use `agents` to replay agent
transforms on a fresh list. New agents start with only an ID. Use `hook`
to run registered session, permission, shell and tool callbacks in order.
Review all resulting changes. A proposed permission decision grants nothing
on its own.

Call `execute` with the final input. Agent Kit validates it against the
registered JSON schema and calls your approval function before invoking
the tool. The returned object contains the result and collected progress.
Call `close` to run the cleanup callback. Drop cancels the child immediately.

### Effect plugins and public events

For an Effect plugin, set `Host::effect` to the absolute path of the
reviewed Effect 4 module and pass the host to `Plugin::open_with`.
The plugin and its dependencies must share that runtime. The application
installs dependencies and supplies a compatible loader. Use the default
host for a Promise plugin.

An Effect plugin exports an ID and an `effect` function. The host runs
it in a private scope. Transforms still edit registries synchronously.
Hooks, tool and command execution, progress and host service calls can
use Effects. Effect Schema tools present JSON schemas for input review
and use the runtime codec for execution. Failed setup and cooperative
close release scoped resources. Forced termination cannot run finalizers.

Use `yield* ctx.rpc.register(definition, handlers)` to expose methods in
the plugin process. With Effect Schema contracts, handlers take decoded
values and return Effects. Use `Effect.fail(context.error(type, message,
data))` for a declared error. The host receives JSON for results, error
data and events. Local callers use `ctx.rpc(definition)` and receive
decoded values. For example, `Schema.NumberFromString` carries a string
on the wire and a number inside the plugin.

With `Host::events` enabled, consume `client.events.subscribe(name)` as
an Effect Stream. Each run listens from that moment until it stops.
Emit with `yield* registration.events.emit(name, data)`. A full local
queue rejects the emission before publication. Keep event data an object.

### Connect separate plugins

With the `opencode` feature, register `Host::rpc_method` for each ID
and method the caller may use. Give the caller a fixed directory. A
Promise or Effect plugin can now call that method via `ctx.rpc`. Keep
the destination ID separate from registrations inside the caller.

The callback receives the fixed directory and wire input. Select a peer,
check its identity and use the same directory in the peer's `Plugin::rpc`
call. Check input before execution and review the returned output or
declared error for disclosure. A denied route appears unavailable.
Set deadlines and keep the call graph acyclic. Each process handles
one request at a time.

Events travel separately. Enable `Host::events` on the recipient. Drain
`Plugin::take_events` on the source, parse each `api::events::Event`
and review its source, location, type and contents. Call the recipient's
`Plugin::rpc_event` only for approved records. This delivers the record
to RPC listeners without publishing it back to the parent.

### Deliver public events

Enable `Host::events` with a per-subscriber record limit. Validate each
event and check its location before calling `Plugin::event`. Exclude
`server.connected`. Promise code can iterate `ctx.event.subscribe` with
an abort signal. Effect plugins get a stream for scoped consumption.
Both can filter by type. `EventDelivery::Queued` counts interested
subscriptions. `Full` means no queue accepted the event. Wait for capacity
before retrying. A transport failure leaves delivery uncertain.

Authorize each service separately. Deliver events only to the plugin
that owns the location. The process exchanges one request at a time.
Use background subscriptions for local state and make host service calls
inside the active request. Limit total process memory and subscription
counts through your runtime policy.

### Interrupt a running method or tool

Construct `plugin::Interrupt` with a positive observation interval in
milliseconds. Keep a clone and pass the original by reference to
`rpc_with` or `execute_with`. Call `cancel` on the clone when the user
requests cancellation. Create a fresh signal for the next operation.

The plugin receives an abort signal. An Effect handler can also be
interrupted while waiting. A result of `Ok(None)` means the operation
was skipped or the plugin acknowledged cancellation. Previously emitted
events and earlier side effects remain possible. A normal result can win
a race with cancellation. Review the outcome before retrying.

Keep a process deadline for unresponsive handlers. Set independent
bounds on each host callback. Cancellation cannot undo a request already
sent to another process. Dropping the Rust future retires the child.

### Store plugin data

Use `plugin::storage::Store::open` with a plugin ID, byte and page
limits, initial rows and a private write callback. Keep each account
and installation in a separate namespace. Call `Host::storage` before
opening the plugin. A different ID cannot use the bound host.

Promise and Effect handlers can call `storage.get`, `storage.set`,
`storage.remove` and `storage.scan`. Missing keys return undefined.
Scans require a prefix and accept an optional limit and exclusive
`after` key. Pass the previous page's `next` value to resume. Scans
read current values, so writes between pages can change later results.

The callback receives only the changed key and value. Treat `None` as
deletion and `Some(Value::Null)` as a JSON value. Return success after
committing, or an error if the previous state is intact. A pending write
blocks reads and competing writes across clones. If its future is dropped,
reconcile the persisted rows and replace the store. The host controls
retention and deletion of the backing data.

### Select a plugin provider

Use `Plugin::backends` to inspect callback names from `ctx.vcs`,
`ctx.worktree` and `ctx.websearch` transforms. The plugin keeps its
functions private. `items` contains the registered entries and any
selection for each domain. Honor a disabled web search default and
review explicit requests separately.

Select a registry `method` by domain, provider ID and action. Check
`Method::identity`, the definition, project, scope and exact wire input
before calling `Plugin::backend`. A registration change or reload
invalidates previous selections. A callback may have side effects before
it reports failure. Verify returned files, URLs and paths before using
them. The host supplies each repository scope and diff byte limit.

Record the strategy that created each worktree. Select that owner for
removal even if a newer registration is active. Refuse removal if it is
missing. A `ForceRequired` outcome allows the host to seek a new explicit
decision. Never retry through another strategy or add force implicitly.

## Run a durable workflow

Give `dispatch::workflow::Store` a private absolute directory per tenant.
Keep credentials out of inputs, arguments and results. Authenticate events
and decide scheduling and access in your service.

1. Supply a versioned `Definition` with uniquely named steps to `start`.
   A repeated delivery with the same workflow name, key, definition, input
   and trigger returns the saved run. Reopen an older version with `load`.
   To recover a retry across a deployment, use `start_or_resume`. It
   accepts a different version for the same key, trigger and input. Run
   the returned definition with its own handlers. A repeated key can
   still point to a running claim or a completed run.
   If your callers use a key to recover a lost reply even when their input
   changes, choose `start_keyed` on the first call and every retry. Supply
   an `Invocation` with your initial subject and either `Parent::Standalone`
   or `Parent::Wait` with the authorized parent run ID and named wait.
   Use `Run::id()` for a stable parent identity. The trigger and parent
   must match exactly. A changed definition needs a new version.
   Only the writer that created the run sees `Admission::created` set to
   true. Dispatch from `Admission::run` using its saved input, subject,
   definition and current state. A competing writer can hold the lock.
   Retry the same key after contention clears and claim ready work once.
   Use a store whose readers all support schema 2 before opting in.
   Earlier readers reject these snapshots during recovery.
2. For a ready agent, plugin or code step, use `execute` with your handler.
   For async work, call `claim`, use the returned run's `operation_id()` as
   the downstream idempotency key and call `finish` with that exact claim.
3. For approvals and named waits, call `signal` with the reviewed decision
   or data. Use `wake` when a timer expires. Use `control` to pause ready
   work, resume a pause, retry a known failure or cancel idle work.
4. On restart, enumerate `pending`. For a running claim, look up the
   downstream operation before recording its outcome. A lost reply never
   authorizes a second execution. Resolve competing updates by reloading.

To operate a T3 Code host, use `dispatch::t3::Workflow::prepare` and
`Invocation::run`. Start with a persisted deduplication key, inspect runs
and questions, send signals, withdraw a wait, broadcast, resume or cancel.
You can list hooks and read or update the workflow store. JSON travels in
command arguments visible to local process inspection. Keep it free of secrets.

### Rescan a trusted workflow file

Write `dispatch::workflow::SOURCE_MODULE` to a private `.mjs` file for a
Node 26 host. Keep a separate source per approved entry. The host decides
which files to enable and when to rescan, including after helper changes.

```js
import { definitionSource } from "./agent-kit.mjs"

const release = definitionSource({ root: approvedDirectory, entry: "release.ts" })
const result = await release.rescan({ signal })
if (result.state === "loaded") await reviewDefinition(result.value)
```

Use an absolute trusted directory and a relative entry. Export a
structured-cloneable value as the default or select a named `exportName`.
For Rust, validate the value as JSON and decode a `Definition` before
accepting new deliveries. Give a changed workflow a new version and keep
the old handlers available for saved runs.

Each scan compares the entry and its local dependencies with the bytes
used by the previous evaluation. Calls queue in order. A change during
evaluation is visible on the next scan. `unchanged` also covers an
unchanged failed import. Use `rescan({ force: true })` to try it again.
Retain the last approved deployment on `failed`, `timeout` or `cancelled`.

Imports can use local ESM `.ts`, `.mts`, `.js`, `.mjs` and JSON with
an import attribute. Use Node's erasable TypeScript syntax. Links and
package imports are refused. List any required `node:` modules explicitly
in `builtins`. Defaults are 256 distinct files including missing paths
(`maxFiles`), 4 MiB of combined source (`maxBytes`) and 10 seconds per
worker (`timeoutMs`). Each worker gets a fresh module cache and an empty
environment. Its import rules apply during evaluation. Run only trusted
code. A worker shares process privileges. Apply any OS restrictions to
the host before loading.

### Keep a workflow request alive after disconnect

Use `dispatch::workflow::control::channel` to give each tenant a
bounded handoff to your server. Keep the receiver and workers in
the service. From an authenticated connection, use `Client::submit`
with a private run receipt and an answer, resume or cancellation.
Take the actor from the authenticated session. Report a full queue or
closed worker as a failed submission.

Process each accepted job with `Job::process`. Recheck authorization
in the first callback. The second receives the saved transition. Use
it to wake ready work or propagate a cancellation to the child runs
your service owns. A running effect still requires reconciliation.
Handle worker errors even if the client has disconnected.

The client may drop its reply receiver at any point. `Reply::Applied`
acknowledges the saved revision after both callbacks succeed.
`Reply::Reconcile` means the change was saved and the second callback
failed. Recover the follow-up by revision. For a failed or missing
acknowledgement, reload the run before deciding what to do. Admission
is in memory. Persist any additional recovery work your service needs
across server shutdown, including unfinished child cleanup.

### Schedule a workflow

Use `dispatch::workflow::schedule` with a consistent clock in milliseconds.
Choose one approach for each schedule.

- For a recurring interval, supply `first_ms` and a nonzero `period_ms`.
  Use `Interval::t3` to require at least one minute on a new T3 timer.
  For an existing task use `Interval::t3_saved` and display the resulting
  `period_ms`. Positive sub-minute values run once per minute. Call `due_after`
  with the previous due time to catch up one tick at a time. Save the
  cursor after the run is durable. Call `latest` to coalesce missed ticks
  or `next` with the current time to skip them.
- For a daily schedule, select a local hour, minute and grace period with
  `Daily::new`. `Daily::t3("09:00")` allows a ten-minute grace period.
  Use `fixed` with offset seconds east of UTC, or zero for UTC. For a
  zone with clock changes use `latest` with your calendar. Return the
  most recent `LocalDay` with a stable day number and due instant. Decide
  how to handle skipped or repeated local hours in your resolver.

Pass the resulting tick to `Tick::start` with a stable schedule name and
the same selected input on retry. A repeated local day with a different
due instant is a conflict. To pick up unfinished work after the daily
grace period, enumerate `Store::pending`.

### Offer tools to providers with a small initial catalog

Enable `relay` and add `mcp::exposure::tools()` to your MCP Kit catalog.
Set visibility and approvals there. Use a separate `Exposure` for each
catalog and trust boundary. Keep it across requests from the same
provider. Call `forget` when the session ends.

1. Authenticate each request and look up the active provider session.
   Use `Audience::default()` for an outside client. For a verified session,
   use `Audience::new(session, mode, initial)` with your own initial tool
   names. Choose `Mode::Full` for ordinary discovery or `Mode::Fixed` to
   list only the selected names.
2. Feed bounded frames to `Exposure::receive` with the current grant.
   For a legacy handshake, complete the event with
   `Audience::accept_initialize`. Follow list cursors even on empty pages.
3. With `Mode::Dynamic`, send the returned list change before the search
   reply. The provider can relist and call matches by name. With
   `Mode::Proxy`, the list stays fixed and matches can include schemas.
   The provider can use `tool_call` with an exact name and arguments.
4. Authorize the resolved `Inbound::Tool` against the live caller and
   the target's own policy, then finish it through your usual dispatcher.
   Anyone allowed to invoke a tool can still call it by name before a
   search. Never grant access based on discovery.

The proxy forwards target arguments unchanged by default. If your
provider adds a display field, use `Audience::with_metadata` to allow it
on the envelope and omit it from targets that do not declare it.

For T3 Code, the optional `dispatch::t3::tools::exposure` adapter provides
`Audience::provider`. Pass the verified session key and values of
`t3-tool-exposure` and `t3-direct-tools` to use its discovery presets.

When consuming a remote server, deliver list changes through
`Wire::take_changes`. After `Client::refresh(Catalog::Tools)`, call
`Client::search_tools` to search and refresh on a list change. For a
fixed catalog, `Client::call_proxy` asks your callback to authorize the
exact target and then the envelope. Refusing either prevents transmission.

For T3 Code, `Remote` handles list changes after search. Launch through
`Remote::launch` to keep the receipt for reconciliation. Linked routes
require an advertised target with environment support.

### Show a draft or collect a structured result

With `relay`, use `dispatch::t3::tools::turn` on authenticated thread
sessions. The host supplies each description, any instructions for
the agent, and the acknowledgement for a published draft. These tools
work in plan mode and require no filesystem writes by the provider.

- Use `message_tool` to declare `send_to_user`. At dispatch, verify
  the thread and current provider. Pass the input to `Caller::message`
  and publish its reply in the thread's ordered tool stream. Use
  `DynamicTool::sent_message` on a completed item to render the Markdown
  in place. Treat it as untrusted content. A tool label cannot authenticate
  a caller.
- With `workflow-sqlite`, use `turn::output::register` to attach a JSON
  Schema to a run's `Request`. Register it in the same transaction that
  creates the run. Bare provider commands cannot take output contracts.
  Offer `turn::output::tool` only on sessions permitted to answer.
- Handle `t3_submit_output` with `Submission::submit`. Keep the caller,
  run and conversation snapshot stable under the dispatch lock. Resolve
  the accepted owner's external run ID inside the transaction. Retry
  invalid data while the request remains open. Read the committed value
  through `Request::wait`, including after restart.

### Manage queued messages and user questions

Enable `t3-inbox` and select the allowed tools from
`dispatch::t3::inbox::tools()`. Resolve the visible thread and
authenticate each caller first. Hold the thread lock while obtaining
the current scope, building `Context` and handling the call. A linked
sender label can identify the responder but cannot select a local
thread implicitly.

- For `t3_queue`, pass the current queued messages to `queue`. Keep
  delivery reservations marked as held. Use `delivery_order` for the
  dispatcher too. Supply an active run only if it can accept steering.
  Persist each accepted `Change` before returning its sequence. For a
  steer, transfer the message and attachment references into the same
  durable transaction as its removal from the queue.
- For `t3_pending_request`, pass current requests to `pending`. Map
  only user-input items to `Kind::UserInput`. Keep permission requests
  separate. Supply `minSelections` and `maxSelections` for bounded
  multi-select questions. The tool checks the size of nonempty selections
  after repairing quoted keys. Validate `Reply::answers` against the provider and
  save `Reply::command` with a new command ID. The tool preserves
  ambiguous keys so the provider can reject them without losing data.

An admission error leaves the supplied state unchanged. Reconcile
uncertain deliveries against saved commands before retrying.

### Accept files on a private thread

Enable `t3-attachments` and register only the approved tools from
`dispatch::t3::attachments::tools()`. Use one private `Shared` store
per environment. The application authenticates the caller, supplies the
trusted namespace and sender thread, and resolves the current scope.

1. Pass the prepare call to `prepare` with a reviewed public origin
   or omit the origin for a relative URL. Keep the resulting ten-minute
   URL private. The URL itself authorizes a POST. Exclude it from logs.
2. Serve `ROUTE` on the application's HTTP server. Enforce timeouts and
   rate limits, then pass the exact relative path and bounded body reader
   to `receive`. Budget memory for a complete upload per active reader.
   Agent uploads allow 10 MiB per image and 50 MiB per file.
3. Recheck the active caller, thread visibility and current modes under
   the dispatch lock. Pass a trusted `Target` to `send`. Its callback
   writes the run and queue entry in the supplied transaction. Return the
   accepted run ID and status. Start external work only after commit.
4. Read saved bytes by thread and attachment ID. Treat names and MIME
   types as untrusted labels. Keep rendering and document extraction
   under your own policy. Use `discard` to remove a pending copy and
   `sweep` to clear expired uploads. Use `release` when the last
   reference to a sent attachment leaves its thread.

On the client, use `Remote::prepare_upload`, `Upload::post` and
`Remote::send_attachments`. Supply a POST transport that refuses
redirects and checks the response. Preserve the client request ID and
the entire message through an uncertain reply. A successful retry
returns the original acceptance receipt. Poll the run separately for
its latest state. Use `Remote::discard_upload` for cleanup.

### Edit a scheduled T3 task

Use `dispatch::t3::schedule::Draft::open` with a complete task, the
authorized environment and a host sequence that increases across
reconnects. Supply a new sequence to `observe` even when only the run
status changes. Ignore repeated observations. Call `Status::reported`
on the task for the latest status. A successful enqueue may still be
queued or running.

Use `set` to edit fields. `value` reflects local changes and accepts
unrelated remote changes. Resolve each field in `conflicts` by calling
`discard` to accept the remote value or `set` with a reviewed replacement.
Model, workspace and schedule objects each change as a unit.

For a one-time task, capture the original ISO timestamp with
`OnceTime::capture` when displaying the local date. Pass the edited text to
`schedule`. Only a changed value calls your resolver. Validate offsets
and handle ambiguous or skipped hours in your calendar. Keep the captured
pair through a device zone change. Recapture it when you accept another
timestamp from the server.

Review the effective `delivery` and call `upsert` with the reviewed
revision. The proposed body requires an existing task and omits unchanged
thread bindings, gate commands, webhook endpoints and run metadata.
Set `Field::Thread` to JSON null to clear a binding. Verify the current
server state and validate the full request, including commands and webhook
settings, before authorizing the write. The revision check is local.

### Retry an interrupted Git read

Wrap an explicitly repeatable remote read in `worktree::fetch::retry_once`.
Return the value on success or a pair of the failure category and your
error. Use `Failure::git` on bounded English stderr if you lack a typed
transport error. Keep the diagnostic private. A dropped transfer or lost
ref update can trigger one more call. Check your remaining deadline and
any ref ownership again. Use `Failure::Other` to stop immediately.

For a first attempt with a stall limit, apply `Attempt::t3_http()` as
per-command Git settings. It supplies 1,000 bytes per second for 30 seconds
on the first call and no overrides on retry. The host chooses its own
timeout. A refused connection or unknown host can qualify for a later
scheduled retry without repeating the command now.

### Retry workspace preparation for a one-time task

Use `schedule::Once` when a one-time run needs a fresh remote fetch.
Put the gate before a named `Kind::Code` step that can safely repeat
the fetch. Keep the prompt in the run input and the agent step after
preparation. Set `prepare` to the code step's name. Supply your own
`Backoff` or choose `Backoff::T3` to double the delay from one minute
to one hour. That preset schedules retries for failures in the first
day after `Once::start`, even if the last retry falls outside that day.

1. Use `Store::claim` before the first fetch. On success call `finish`.
   For a confirmed failure call `fail_fetch` with a typed `FetchFailure`.
   `FetchFailure::git` recognizes common English network diagnostics
   from a failed Git fetch. Reconcile an unknown outcome separately.
2. Read `Run::preparation_retry_ms` on the failed run, including when
   rebuilding timers from `Store::pending`. When due, pass the exact
   saved run to `claim_preparation_retry`. Only a successful claim lets
   the worker fetch again. Finish or record failure on that claim.
3. Call `clear_preparation_retry` on edit, pause or supersession. For
   manual retry, use `control` to return the failed step to `Ready`.
   Cancel it on deletion. If another worker claimed the slot first,
   reload the run and reconcile the outstanding claim.

### Watch a host-defined event source

Call `dispatch::workflow::watch::Watch::register` with the store,
workflow, source name, scope and activation time. Choose distinct
names for independent event streams such as a calendar and an inbox.
Use a separate scope for each account and filter. Keep credentials
outside the scope. The resulting `Trigger::Event` identifies the source.

Poll with your authorized client. Pass a stable item ID, the opening
time and your selected input to `deliver`. Only items opened after
`since_ms()` qualify. A later page may contain an earlier opening.
Each ID is independent. Reopening the same watch keeps the original
activation time. A different selected input for an existing ID conflicts,
so use stable fields and fetch current details in an authorized step.

### Admit a webhook

Use `dispatch::workflow::hooks` when your service accepts inbound
deliveries. Bound the body as you read it, validate managed policy and
choose a stable hook name and delivery ID. Never put a secret path or
credential into a name, ID or stored input.

1. Set `Hook { body_bytes, per_minute }` or select `Hook::T3` for 1 MiB
   and 60 starts per rolling minute per workflow and hook. Zero starts
   disables a hook.
2. Call `receive` with your store, definition, delivery, clock and an
   authorization callback. Authenticate the sender, scope and body on
   every delivery. Return only the JSON you want to retain. Returning
   `None` declines before any state change.
3. Handle `TooLarge`, `Declined` and `Limited` in your transport. Use
   `retry_at_ms` to calculate a retry delay. An `Accepted` receipt can
   refer to an existing run, even after a new deployment. Inspect it
   before claiming work.

Keep the same ID and selected input for retries. A start that fails
after reserving capacity can occupy a place for up to one minute. A
retry with the same ID can reuse the place. A published run retains its
delivery identity as long as you keep the run in the store.

### Ask a question or set a deadline

Use `Kind::Question` with a title, distinct choices, an optional grouping
label and an optional timeout in milliseconds. A `Choice::Detailed` can
include a description and require a nonblank reason. Put private display
data in the step arguments. Treat links as untrusted and review them in
the application before opening one.

Authenticate the reviewer. Pass `Signal::Answer` to `signal` with their
actor ID, an exact choice and any reason. The result contains `choice` and,
when supplied, `reason`. Use `Signal::Withdraw` to close the question with a
null result and continue. Inspect `decision(step_name)` for the actor and
time, including the reason for a withdrawal. A timeout leaves no decision.
Use `Kind::Approval` when rejection should cancel the run.

Use `Kind::TimedSignal(ms)` for direct data or `Kind::TimedInbox(ms)` for
a registered inbox with `workflow-sqlite`. Both produce `{"value": ...}`
on delivery, even when the value is JSON null. An expired wait or question
produces JSON null on its own.

The clock starts when the run enters the step. Check `wait_until_ms()`
when scheduling work or rebuilding timers. At or after that time call
`Store::expire` for a direct signal or question. A reply that wins the
race with this check still counts. Reload after a conflict.

For a timed inbox call `listen` first. Pass the reviewed reservation as
`Some(&value)` to `Shared::settle`, or pass `None` at the deadline to
expire an empty subscription. A message assigned since the last read
prevents expiry. Read again to review it. An expiry removes the listener
before saving the run. If saving fails, reload and register the current
wait again. After a successful delivery call `retire_listener`.

### Follow a T3 workflow

Use one `dispatch::t3::runs::Feed` per authenticated, ordered
`workflows.subscribe` stream. Request `{"changes":true}` for incremental
lists. Supply limits for each frame and the number of visible runs and
questions. Pass each complete JSON payload to `receive`. Older servers
can send a replacement list on every update.

Use `view` for the latest registrations, definition state, newest runs
and oldest outstanding questions. A run can have an open question even
when it falls outside the list. Check `unlisted` before concluding that
nothing is waiting. List results can be abbreviated. Request the run's
detail on the same connection before relying on its output.

Select a question with `review(run_id, name)`. Pass the receipt to
`answer` with a choice, an optional reason and a function that checks the
current question and exact outgoing body. When the request has a
`choices` array, the feed verifies its values and required reasons before
calling your function. Confirm the destination, any linked thread,
custom request constraints and the user's decision. Send that
body once through your private `workflows.answer` transport. A prepared
answer stays pending until the server changes the question's identity
or removes it. A local submission does not close it.

On a gap, disconnect or invalid frame, stop using the old view and
reconnect for a fresh snapshot. Check pending deliveries on the server
before trying again. The application owns recovery across subscriptions.

### Share state across runs

Enable `workflow-sqlite` and call `store.shared()?` to open a connection
under the same private root. Use `transaction` for short groups of reads
and writes. Returning an error rolls back the group. For example, to
advance a counter and record a cursor together, use

```rust,ignore
shared.transaction(|state| {
    let count = state.get::<u64>("processed")?.unwrap_or(0);
    let next = count.checked_add(1).ok_or_else(|| Error::invalid("counter full"))?;
    state.set("processed", &json!(next))?;
    state.set("cursor", &json!(cursor))
})?;
```

Use `entries::<T>(prefix, max_rows, max_bytes)` to read matching keys
in order. A type mismatch or exceeded limit fails the whole read.
Use `delete` when a key is no longer needed. Keep credentials out of
state. Keep external calls and human decisions outside transactions.
The database and run receipts commit independently. Reconcile a
lost result before deciding whether to perform another action.

### Limit concurrent work

Use the same `Shared` connection to reserve capacity for whole workflows
or selected steps. Pick a stable pool name across versions. Choose a
unique operation key and persist it before submitting a request.

1. Pass the key and up to 64 distinct `Pool` values to `enqueue`. Request
   every pool needed by the operation together. Avoid nested reservations
   and dependencies on child work that needs the same pool.
2. Call `acquire` with the queued ticket. `None` leaves it in line without
   holding any places. Retry after a release or with backoff. Requests
   take turns in arrival order. A limit of one requires exclusive access.
   Different limits respect the smallest limit among holders and the
   applicant. A successful acquisition returns the new held ticket.
3. Claim the run separately before executing. Keep its operation key
   and the reservation key together. After a restart use `ticket` to
   look up the reservation and reconcile any outstanding work. Finding
   an existing holder does not authorize a second worker to start.
4. Once work has stopped, `pause` gives back every place. Use `resume`
   to requeue ahead of ordinary requests, then `acquire` again. Each
   transition requires the latest ticket.
5. After cancellation or completion use `release` to remove the whole
   request. Release a pending reservation if admission to the run fails.
   No time limit automatically releases an active holder.

### Deliver data to a waiting step

Use `Shared` for data signals. Approval steps always require their own
decision. Authenticate senders and check the message schema before posting.

1. Register a `Kind::Signal` or `Kind::TimedInbox` wait with `listen`. Give it a
   channel name to accept channel messages as well as direct ones.
   Repeating the call with the same receipt and channel returns the
   same reserved value, including after a restart.
2. To reach one recipient, call `post` with a unique delivery ID,
   `Address::Wait` or `Address::Channel`, JSON, an absolute expiration
   and the current time in milliseconds. Assignment reserves a message
   for one registered listener. If none is available, the post waits
   for a matching subscription until expiration. Keep the ID, address,
   encoding and expiration stable on a retry.
3. To reach all unfilled listeners on a channel, use `broadcast`.
   Select one workflow or all workflows in the tenant. Late subscribers
   receive nothing from that broadcast. A batch is limited to 4,096
   listeners and 16 MiB of total encoded messages.
4. Read with `listen` and check the result against the current run and
   application policy. Supply the exact receipt to `Store::signal` for
   a plain signal or `Shared::settle` for a timed inbox to advance the
   step. Serialize cancellation and delivery in
   your scheduler. Call `retire_listener` with the updated run after
   advancing or cancelling. Reconcile these subscriptions on restart.
   A registration remains eligible for assignment until retired.
5. Call `prune_posts` with a time and batch size to reclaim expired
   buffers and delivery IDs. Expiration does not retract an assigned
   message or time out a human decision.

### Review buffered signals before accepting one

Use `Shared::mailbox` for a wait that shares a channel with other message
schemas. Give it the current run and an optional channel. Choose this
mode before registering a listener. It reads buffered posts only.
Broadcasts and automatic assignment require `listen`.

Call `poll(now_ms)` with a nondecreasing clock. Limit each pass to the
amount of work your scheduler allows.

- `Mail::Review` offers the oldest eligible direct or channel post. Inspect
  its ID, destination and JSON value. Dropping the candidate skips it for
  this scan and keeps it available to other waits. Starting a new scan
  reconsiders skipped messages.
- For an acceptable post call `reserve` with the current time. No database
  lock is held while you review. A false result means the post expired,
  another worker took it or the wait already has a reservation. Poll again.
- `Mail::Reserved` returns the saved value, including after a restart.
  Recover with the original run and channel. End the scan, check the value
  and advance with `Store::signal` or `Shared::settle` as above.
- `Mail::Empty` leaves the wait open. Poll after another post or call
  `expire` on a timed mailbox once its deadline passes. Expiry checks
  again for arrivals and refuses to discard a reserved value.

Use separate connections for independent workers. Serialize application
decisions for each run. Keep sender information needed after recovery
in the approved payload.
