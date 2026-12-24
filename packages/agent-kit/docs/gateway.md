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

### Share a project availability check

For example, when listing pull request tools, several agent threads
may need to know whether a project has a supported remote. Use
`mcp::discovery::project::Checks` to share only an overlapping check.
Pass your own `Limits` or choose `Limits::T3` for a one-second wait,
one minute per thread and up to 1,000 retained threads.

1. Call `begin` with the current monotonic time and a callback that
   verifies this caller and its capabilities. Return a `Request` with
   your trusted principal, thread and registration scope. Do this even
   for a second request on the same connection.
2. Release the registry lock. If you received a `Probe`, run the check
   independently of the caller. Call `finish` with its completion time
   and result. Use `None` for an inconclusive check.
3. Use `Observation::poll` or block a separate worker with `wait`.
   The next request on the same thread shares the original wait deadline.
   A late answer can inform a later request. New threads get a fresh
   lookup after completion or after the sharing window closes.
4. Choose how to handle an unknown answer. Filter the list and authorize
   each invocation independently. On a policy change, invalidate the
   affected scope and change its revision.

### Delay command server startup

Use `mcp::discovery::Cache` to preview a reviewed single-page tool
list across sessions. Give each environment, project and registration
its own `Scope`. Change the revision on any change to the command,
credentials, user, environment or permission policy. Drop the old
cache, stop affected connections and create a fresh cache for the
new scope. Choose your refresh interval and maximum lifetime.

Call `begin` before listing tools on an authorized client. After
`refresh(Catalog::Tools)` succeeds, use `publish` with that receipt,
client and observation time. A newer refresh takes precedence.
Empty or paginated lists require live discovery for each session.

Inspect `offer` before startup. With no offer, start the server to get
the current list. Filter any preview before showing it. When
`refresh_due` is true, the host can refresh in the background. On
first use, call `activate` with the same scope, offer, time of use and a
closure that opens an authorized connection. It checks the new list
before returning the session's own client. Bind and review tools on
that client. Call `invalidate` on a list change. Never replay a tool
call after losing its reply.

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

To include thread switches, use
`entries::t3_tools::Tools::resolve(&settings, project, thread)`. It
accepts compact settings and server API records with a nested
`transport`. The borrowed view includes disabled servers, the source
of each definition, its state before and after thread switches and
whether a command requests eager startup. A thread can switch only
existing servers. Use `skill_disabled(name)` for case-insensitive skill
lookup. The borrowed view skips stale project switches. The owned
`T3Settings` view rejects them to flag stale configuration.
Use `disabled_native_servers(&settings)` to inspect the separate list
for provider-local servers. It excludes names managed in the environment
or any project, even if those servers are currently disabled.

Review the selected server's private `definition()` and `variables()?`
before connecting. A redacted placeholder has no value. A literal
empty string is still present. A previous storage name may help the
host review a rename. It grants no right to retrieve or move a value.
The host checks the destination, authorizes every binding and resolves
references. Keep even unmarked headers private.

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
runner owns the direct child. Select an [OS guard](hosting.md#choose-an-os-policy)
when the application requires one.
