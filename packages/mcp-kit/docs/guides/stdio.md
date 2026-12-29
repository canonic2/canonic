# Serve over stdio

`stdio::serve` reads frames on a reader thread, handles the protocol on the
calling thread and runs your requests on worker threads. This guide covers
the choices you make.
Tool calls must return `Outcome::Tool(ToolResult)`, including when no output
schema is declared; raw `Outcome::Method` success replies are refused.

## Protect the standard streams

A stray `println!` in your server, or a child process that inherits standard
output, would write into the protocol and break the connection. Take the
streams for the protocol before anything else runs, and serve on what
`stdio::protect` returns:

```rust,ignore
use canonic_mcp_kit::stdio;

let protocol = stdio::protect()?;
stdio::serve(server, catalog, std::io::BufReader::new(protocol.input), protocol.output, &options)?;
```

On Unix, afterwards standard input reads end of input and standard output goes
to stderr, for your code and every child it starts. Windows with `worker-process`
enabled redirects both native and CRT standard streams through Supervisor Kit and
retains non-inherited protocol handles. Without that feature Windows keeps the
standard handles in place, so code reachable from a request must never print to
standard output.

## Lanes

A lane is a group of workers with its own queue and capacity. The default is
one lane with one worker and room for eight requests, so requests run one at a
time. Give slow reads their own lane so they never wait behind mutations:

```rust,ignore
use canonic_mcp_kit::stdio::{Admission, Lane, Options, Request};

let options = Options {
    lanes: vec![Lane::new("changes", 1, 16), Lane::new("reads", 4, 4)],
    ..Options::default()
};

fn admit(&self, request: &Request) -> Admission {
    match request {
        Request::Tool(call) if call.name == "acme_logs" => Admission { lane: 1, ..Admission::default() },
        _ => Admission::default(),
    }
}
```

A full lane answers new requests with `-32000`. `ping`, `tools/list` and
resource/template listings never wait for a lane. Resource reads use the lane
chosen by `Handler::admit`; see [resources](resources.md).

The dispatcher writes and flushes frames synchronously. If the host stops
reading output, a blocked write also delays ping, cancellation and deadline
processing. Keep admission and diagnostic callbacks quick, keep result sizes
bounded, and use a separate connection when a workload needs independent
output progress.

## Keys

Requests with the same key in one lane run one at a time, in order. Use a key
for the resource a request changes, such as a service name, so changes to one
service are serialized while other services proceed:

```rust,ignore
Admission {
    key: call.arguments["service"].as_str().map(str::to_owned),
    ..Admission::default()
}
```

By default the request holds its key while a legacy confirmation or rich form
is pending. Set `Options::release_key_while_waiting` to `true` to let other
calls with that key run during the wait. The continuation reacquires the key
before it runs. Recheck current state and permissions before applying the answer.

## Deadlines

Every request has an active budget from admission: `Admission::timeout`, or
`Options::timeout`. Queue time counts by default. Set `Options::budget_start`
to `BudgetStart::Dispatch` to start each budget when a worker begins the
request instead: requests then wait their turn in order without expiring, so a
slow request cannot time out the ones queued behind it, and the lane's capacity
still bounds the queue. Human confirmation and rich-input waits
pause it without scheduling a response timer. An answered continuation gets the
remaining budget; a new round does not reset it. Cancellation or connection
loss withdraws the question and prevents a late answer from resuming work.

Once an answer is queued, time spent waiting for a worker or for a released
key counts under `BudgetStart::Admission`. If the remaining budget runs out,
the host gets `-32001` before the continuation starts. With
`BudgetStart::Dispatch`, the remaining budget starts when the worker resumes.

Use `BudgetStart::Explicit` to count queue time only for requests whose
`Admission` supplies a timeout. Requests without one have no default budget.

When the active budget runs out, the host gets `-32001` and the request's
context is cancelled. Check the context at safe points and stop when it fails:

```rust,ignore
fn call(&self, request: Request, context: &Context) -> Outcome {
    for step in steps {
        if context.check().is_err() {
            // After cancellation or the deadline the outcome is discarded; after
            // a disconnection it is still written if the output is open.
            return Outcome::Tool(stopped_result());
        }
        step.run();
    }
    // ...
}
```

The library cannot interrupt code that does not check. Once a request's
deadline reply is sent, its later outcome is discarded, so a mutation that
finishes late may have taken effect; make retries safe or tell callers to
check state first. `Handler::deadline_messages` words that reply for each
request, so it can say what happened and which call continues:

```rust,ignore
fn deadline_messages(&self, request: &Request) -> DeadlineMessages {
    match request {
        Request::Tool(call) if call.name == "acme_deploy" => DeadlineMessages {
            running: Some("Acme stopped this deploy at its time limit; whether it started is unknown. Call acme_status before deploying again.".into()),
            ..DeadlineMessages::default()
        },
        _ => DeadlineMessages::default(),
    }
}
```

## Progress

When a call carries a progress token, `context.progress(done, Some(total),
Some("message"))` sends `notifications/progress`. Progress is best effort: it
is dropped when the buffer is full or after the reply.
Notifications exceeding `Options::max_output_bytes` are also dropped.
Progress draining is bounded per dispatcher turn so a busy producer cannot
keep the dispatcher collecting notifications indefinitely. A successful enqueue
does not guarantee delivery before the request ends.

Use `context.progress_reporter()` when an operation needs an owned callback or
passes progress across threads. It returns `None` without a token. The cloneable
reporter's `progress` method stays bound to the original RPC and its cancellation
and deadline; retaining it does not extend that RPC or send progress on another
call. It returns `false` once the handler that captured it returns, so a
continuation resumed after a confirmation or elicitation takes a new reporter
from its own context. Keep progress values increasing across all clones.

## Extension methods

List product methods in `SessionOptions::extension_methods` (requests) and
`extension_notifications`. Legacy requests and registered notifications reach
your handler after initialization. Modern custom RPCs and notifications use
per-request metadata and require no handshake. Return `Outcome::Method` for a request and
`Outcome::Done` for a notification.

Configuration rejects protocol-owned request and notification names in either
list, even for disabled capabilities. This includes `server/discover`,
`tools/call`, `resources/read`, `ping`, standard notifications and the entire
`skills/*`, `tasks/*`, `subscriptions/*`, `prompts/*`, `completion/*` and `ui/*`
namespaces. The error identifies the conflicting name. Requests cannot use
`notifications/*`; register `notifications/acme/changed` in
`extension_notifications` instead.

Enable [Prompts](prompts.md) through its catalog and
[subscriptions](subscriptions.md) through their policy. Unavailable standard
methods return `-32601` on the wire. Handshake-based clients retain `ping`. The driver
validates modern protocol error codes and required data before publication;
see [independent-runtime encoding](session.md) for the same boundary.

## Advertised extensions

When your server implements an extension itself, declare it in
`SessionOptions::extensions` so modern clients find it in `server/discover`
under `capabilities.extensions`. Each entry maps the extension's identifier
(a reverse-DNS prefix, `/` and a name, such as `com.acme/widgets`) to its
settings object:

```rust
use serde_json::json;

options.extensions.insert("com.acme/widgets".into(), json!({"version": 2}));
```

Declarations require modern protocol support, and their settings are at most
64 KiB. The library adds the Skills, Tasks and Apps identifiers itself when those
features are enabled, so declaring them is refused. A declaration only
advertises: implement what the extension requires, such as its methods in
`extension_methods`.

Optional [Tasks](tasks.md) uses `Request::Task` and `Outcome::Task`; its methods
are protocol-owned and must not be registered as product methods. Returning a
handle releases the original RPC's worker and key. Your execution service owns
the job and its resource ordering after that point.

## When the host disconnects

When stdin closes:

- queued calls to tools not annotated `readOnlyHint: true` are answered with
  `-32800` and never run;
- a pending confirmation is withdrawn and its continuation never runs, and
  work that asks for confirmation afterwards is answered with `-32800`
  without a form;
- running mutations get `Options::disconnect_grace` (250 ms by default), then
  their contexts are cancelled;
- read-only calls, queued or running, finish within their deadlines.

`serve` returns after that work settles. Annotate tools accurately: the
read-only hint decides what may still run.
Resource reads follow the same read-only lifetime; product extension requests
follow mutation rules.

Implement `Handler::disconnected` to revoke consumer-owned state tied to a
stdio connection. Stdio invokes it once on the dispatcher at EOF or an early
serving error. It can run while admitted handlers are still active, so return
quickly. HTTP consumers own state that spans multiple POSTs.

## Wrap a handler

`middleware::Stack` accepts a handler and a list of layers. Wrap the
handler before passing it to stdio or HTTP. For example, limit a local
server to 50 handler calls per minute and collect spans on a bounded channel.

```rust,ignore
use canonic_mcp_kit::middleware::{RateLimit, Stack, Telemetry};
use std::time::Duration;

let (telemetry, spans) = Telemetry::channel(256)?;
let rate = RateLimit::new(50, Duration::from_secs(60), 1, |_, _| {
    Some("local".to_owned())
})?;
let handler = Stack::start(handler, vec![Box::new(telemetry.clone()), Box::new(rate)])?;
```

Implement `Layer` to add an application service or policy. Setup runs
once in declaration order. If setup fails, the stack tears down the layers
that started. On normal shutdown, teardown runs in reverse order when the
last stack reference drops. Release your own references after serving.

Each layer's `handle` can inspect `next.request()` and `next.context()`.
Return a refusal or call `next.run()` once and inspect its outcome. The
driver has already checked arguments, scheduled the operation and handled
driver-owned approval. Only in-process `Handler::call` invocations pass
through the layers. Protocol-only replies, bundled reads and continuation
closures have separate paths. Install the stack in the executing worker
when delegating calls to another process.

For a shared HTTP service, return a key based on the verified grant from
`context.authorization()`. A missing, empty or over-256-byte key refuses
the call. The rate limit starts a fixed window on each scope's first call.
Set the capacity to the maximum number of live scopes. New scopes are
refused at capacity until an existing window expires. Use separate limits
at the HTTP boundary for connections and request bytes.

Drain `spans` in your application. Each interval includes the operation
category, elapsed time, status and any validated W3C trace and parent IDs.
Enable observations below to join spans with scheduling and publication.
Spans measure the handler boundary. A returned value can still fail result
validation or delivery. Slow or closed span receivers lose records, counted
by `telemetry.dropped()`. Export belongs to the application.

## Diagnostics

`Options::observer` receives every frame in both directions. Use it to record
bounded diagnostics; never write to stdout from it. It runs inline and must
return quickly.

For lifecycle timing without payload bytes, configure a bounded event channel:

```rust
use canonic_mcp_kit::stdio::{Options, observation_channel};

let (observations, records) = observation_channel(1024).expect("valid observation capacity");
let options = Options {
    observations: Some(observations.clone()),
    ..Options::default()
};
```

Drain `records` from your own diagnostic worker while `serve` runs. The library
starts no exporter and never waits for receiver capacity: full or closed
receivers drop records. `observations.dropped()` reports cumulative loss across
all producer clones; a nonzero count means the evidence is incomplete. Capacity
must be within 1–4,096 records. Drop the options and all producer clones when
your exporter needs to observe channel closure.

Records identify a connection, input, lane, worker and execution assignment.
Use `(connection, request)` to correlate work; protocol IDs can be reused while
an old cancelled worker still runs. Legacy continuations retain their input
identity and receive new assignments. Modern retries are independent inputs.
Use `Context::observation_ids()` in stdio handlers to associate application
diagnostics with those records. It returns `None` when accounting is disabled
or the handler is running on a different transport.
Protocol IDs are omitted by default. `observations.with_rpc_ids(true)` enables
bounded inbound string/integer IDs on that producer clone. Request IDs are
client-selected; confirmation and elicitation answers can echo server-issued
question IDs. Early records precede ID binding, so correlate them by internal
identity rather than protocol ID alone.

`ObservationKind::Frame::bytes` counts observed bytes without the trailing
newline. For rejected input this is a lower bound on the complete frame size:
the bounded reader stops at its limit rather than reading the rest of an
oversized frame.

`ObservationKind::Start`/`End` report inclusive intervals for decode/input
validation, callbacks, lane queues, workers, handlers, result validation,
encoding, host-input waits, output and cleanup. `Observation::parent` identifies
nested intervals. `Validation` under `Decode` covers parsed input routing and
prepared schema checks. `Validation` under `Worker` covers result checks.
Some encoders also include validation. Worker intervals include completion
collection, while `OutputQueue` also measures completion delivery and prepared
frame queueing. Intervals can overlap; do not sum them into exclusive CPU time.
Reader time includes external input waits. Host-input waits include form
publication and are not measurements of human decision time alone.

`Settled` records the protocol decision; `Released` records the last live owner
leaving. A cancelled or expired worker can exit later, with its result recorded
as `Discarded`. Frame kinds distinguish ordinary replies, forms, progress,
subscription output and form cancellation. Subscription inputs remain live
through their final result or cancellation. A failed write/flush records
`PublicationFailed`; peer receipt is unknown. `ReaderDetached` means a blocked
reader can outlive an early driver return. Disabled lifecycle accounting creates
no diagnostic records, timestamps or history map. These records do not measure
catalog construction or executable startup before `serve`.

## Errors that end the connection

An oversized or unterminated frame, a request reusing an outstanding ID and
an exceeded `SessionOptions::max_messages` end the connection after an error
reply; `serve` returns `ServeError::Protocol`. See [errors](../reference/errors.md).
