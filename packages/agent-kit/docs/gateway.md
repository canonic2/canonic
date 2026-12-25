# Connect models, client tools and MCP servers

You can embed the Messages gateway with `sessions`, drive an MCP connection
with `relay`, or enable both for server-side model tools. Registration and
catalog checks work with the default features. Each operation takes its
inputs from your application. None starts a listener, chooses an account or
adds instructions to the conversation.

## Translate a Messages request

Authenticate the client and select a route, endpoint, account and limits
before reading model content. Here a public model name maps to an OpenAI
Responses request. You supply the transport.

```rust
use canonic_agent_kit::sessions::{Error, inference::Format, proxy::{Delivery, Route}};

fn route(body: &[u8]) -> Result<Delivery, Error> {
    Route {
        alias: "acme",
        model: "example-model",
        format: Format::Responses,
        max_output: 4096,
    }.decode(body, &[])
}
```

`delivery.streaming` is the client's preference. `delivery.request.body()`
contains a non-streaming upstream request. To add approved options like
`{"store": false}`, call `request.with_options(options)?`. Use only trusted
options. The method refuses to overwrite existing fields. Select the path for
Gemini from `request.model()`. See [direct inference](conversations.md)
for transport and context management.

- For JSON, call `request.receive(&bytes)?`, then
  `proxy::Output::json(step, "acme")?`. Send only `output.bytes`.
- To translate upstream SSE, call `proxy::Stream::new(request, "acme")?`,
  send its `body()` to the provider, and forward the bytes returned by each
  `feed(chunk)?`. Append `finish()?.bytes` once. Text arrives incrementally.
  Only the verified final reply can contain a tool call. On failure discard
  the stream. For a client already receiving SSE, use `messages::SAFE_ERROR`
  and close the response.
- Save `output.continuation` privately when a client needs to run tools.
  Bind it to this client, turn, account and policy. Pass one pair of public
  tool ID and text result per call to `resume`. The returned request restores
  the original provider IDs, reasoning items and signatures. Expire abandoned
  continuations. A missing usage count remains unknown.

The input accepts the [Messages subset](sessions.md). Upstreams can use
Messages, Chat Completions, Responses or Gemini generateContent. Text,
supported inline media, function definitions, tool choice and previous
results are mapped explicitly. Cross-format translation rejects controls
without an implemented equivalent, including cache hints and thinking
settings. Responses rejects stop sequences. Gemini rejects parallel tool
controls. A schema or option can still be unsupported by your target model.
Provider envelopes are filtered. Text, arguments, tool results and other
model content can still contain sensitive information.

## Choose MCP tools for a turn

Start with one `mcp::Client` per authenticated connection. Implement
`mcp::Transport` for an initialized session or implement `mcp::Wire` for
single-request JSON-RPC exchanges and call `mcp::Connection::open`. Choose
`Protocol::Initialize` for the initialization handshake or
`Protocol::Discover` for per-request metadata. Inspect `server()` before
calling optional methods. Keep the same principal on that channel. Your
transport owns authentication, deadlines, cancellation, interleaved requests
and delivery of notifications.

1. Call `client.refresh(mcp::Catalog::Tools)?`. Review the complete catalog.
   A failed refresh invalidates its previous snapshot. Forward list changes
   to `notify` and review the replacement snapshot.
2. Create `mcp::Tools::default()`. For each approved connection use
   `tools.bind("docs", &mut client, &[("find_doc", "search")])?`. Aliases
   must be unique. Descriptions and schemas are untrusted model input.
3. Use `tools.declarations()?` with `Request::new` or as the second argument
   to `Route::decode`. A client definition cannot shadow a hosted tool.
4. For a hosted tool loop, use `Request::receive` or the native
   `Request::stream` and `finish` to obtain a complete step privately.
   Check `step.calls()` and `step.host_tool(&call.name)`. Pass a hosted
   batch to `tools.dispatch(step, review, render)?`. Review sees the actual
   server, native name, alias, definition and arguments. Render selects what
   the model may see from the MCP result, including any tool error.
5. Send the returned request to continue. Bound the rounds and total cost.
   A denied call stops the batch before any execution. A later execution
   failure can leave earlier actions complete. Reconcile uncertain outcomes
   before any retry.

Return only client calls or a final answer through the gateway. A mixed
batch requires your own routing and authorization using `Step::respond`.
The two convenience paths each refuse calls owned by the other side.

Refresh `Prompts`, `Resources`, `Templates` or `Skills` separately.
Use `prompt`, `read`, `read_template`, `complete` and `skill` on reviewed
entries. Your resolver checks the expanded URI. Verify skill files against
the reviewed manifest and authorize their use. Server instructions,
prompts and resources remain available to the application without entering
a model request automatically.

## Register another host

Use `registration::Catalog::new` with a profile revision and your
`registration::Host` descriptors. Each scope selects an absolute file,
a format and literal map keys, or gives a refusal reason. Nested keys work
in JSON and JSONC. TOML and YAML support a single map key. YAML edits
normalize formatting to JSON-compatible YAML. For a T3 Code environment
use `Host::t3(settings_path)` and `entries::t3(name, &connection)`.
Select that environment's user settings file explicitly. Use
`Host::t3_project(settings_path, project_id)?` to target one project's
server overrides with `Scope::Project` in the same file.
`entries::T3Settings::resolve` computes the enabled servers and hidden skills
for one project without resolving variables or running commands. A new
connection replaces the entire environment entry. Supply environment
references for sensitive values. Keep OAuth setup in the host.

Use `discover` for executable presence. Call `prepare` with the desired
entry, or `None` for removal. Review the action and private documents.
After approval call `plan.apply(&catalog, &state_root)`. Use the same
absolute lock root across writers. Store the returned receipt privately under
your application identity for the next operation. A matching existing entry
without a receipt stays shared. A changed destination, profile or reviewed
file invalidates a plan. If you need recovery across a crash, journal the
proposed receipt and document comparison before applying.

To run an independent catalog check, pass a trusted command with an absolute
program and working directory to `Probe::execute`. Select its environment
and arguments explicitly. Call `output.validate` with your JSON predicate.
Only successful exits with parseable JSON reach it. The default deadline is
30 seconds and stdout is limited to 16 MiB. Raw stderr capture defaults to
zero. Request a bounded prefix only if you can protect and redact it. This
runner owns the direct child. Use your own sandbox for additional isolation.
