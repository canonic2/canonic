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

With `relay` and `sessions`, `codex::accounts::Process::set_monitor`
accepts the same bounded monitor. It sees inbound records before account
and thread decoding, including private login challenges, native error
messages and tool results. Give each connection a separate channel.
Pass `None` to detach. Already queued records remain private and readable.

## Review provider processes after a restart

Use `runtime::recovery::Inventory` with a supervisor that keeps private
process receipts. Hold the writer lease and verify the state directory
and process namespace first. A changed machine name says nothing about
whether the original supervisor is still running.

1. Register every owner, including one with no children. Use a `Birth`
   with a nonzero PID and an exact native start stamp for each owner and
   provider. Include the boot identity for start times relative to boot.
2. Call `inspect` with the current supervisor's birth. Compare each
   recorded birth with a fresh observation. Return `State::Unknown`
   for an identity you cannot verify. A probe error aborts the review.
3. Defer a shared stop if `blocks_shared_cleanup()` is true. Also check
   your own live work. For individual cleanup, `candidates()` lists
   surviving providers whose recorded owners have all gone. Recheck
   the exact birth and your authority before acting. Retain receipts
   until you verify that the provider has exited.

The application chooses the storage, observation and stop mechanisms.
Repeat the review if the writer lease or any ownership record changes.

## Inspect agent latency

Create a `usage::trace::Collector` for one reporting window. Set an
inclusive end-time cutoff in Unix nanoseconds, a slow duration, the number
of samples to retain and a limit for each detail list. Use `record` for
your own spans. To inspect T3 trace files, submit authorized rotations in
order with `read`. Give each one a distinct source number, the result of
opening a buffered reader, a byte limit per line and a function that maps
private operation names to safe report keys. Return `None` to omit a name.

`finish` orders operations by count, with ties in key order. Rates cover
the time between the earliest and latest admitted ends. Equal ends have
no rate. Latencies use nearest ranks. Check the counts for missing inputs,
read errors, malformed or oversized lines and samples beyond capacity.
A partial result describes the admitted samples only. Limit the inputs
to finite snapshots and choose a capacity that covers the selected window.

Keep the source mapping private. The slowest spans, latest failures and
recent warning and error events point to source lines. Authorize access
again before looking up the original records. A rotation can replace a
file, so use the same snapshot when following a location.

## Summarize tokens and estimates

Use `usage::Summary` for mixed-provider executions. Pass each agent,
raw `Tokens` and `Coverage` to `record`. Use the returned counts for a
detail view. Call `finish` with the number of omitted executions to get
the combined coverage and measured totals. Unknown rows contribute no
tokens. With no measurements, totals are absent.

For a Codex rollout, create one `usage::codex::Ledger` per authorized
session. Feed JSON Lines records in order with `observe`, including turn
contexts. Supply each event's source time in milliseconds and a small
key identifying the model, turn and reporting period. Exclude copied
history and limit the size of each source and record before decoding.

Use each returned request's own key and tokens with `Agent::CODEX`.
A delayed snapshot can confirm several requests from different turns.
Identified requests are counted once even if a context snapshot follows.
Keep the ledger through interruptions. Report partial coverage for any
error or nonzero `pending()` or `omitted()` count. On a capacity error,
rescan the same source with a larger bound before replacing the report.
Keep live app-server totals separate from rollout accounting to avoid
counting both sources for one request.

For API-equivalent estimates, use `usage::pricing::Sample` with
`Normalized` counts. These already include reasoning in output. Set the
speed, number of calls, one-hour cache writes and reported USD total
when known. Use `quote` for a single record.

- Supply your own `Card` with rates in USD per million tokens. For
  combined calls, the average prompt must exceed a threshold to use its
  tier. The selected speed can have its own rates. The premium is already
  included in the total.
- A provider total takes precedence over the ordinary card. When a
  breakdown is possible, the categories scale to the reported total.
  Supplying a custom card overrides both. Without either a reported
  amount or rates the record stays unpriced.
- Missing cache rates use input prices, with ordinary writes as the
  fallback for one-hour writes. Cache savings require a known read rate.
  Set the read rate equal to the input rate for known zero savings.

Use `usage::Report::new` for several records. Decide which sources can
be read, deduplicate overlapping records and choose a period label for
each timestamp in your reporting time zone. Apply the same choices
throughout the report. `ModelFilter` matches original model IDs before
aliases resolve. Omit the include list to consider every model. An empty
include list selects none. Exclusions always win.

Pass each permitted sample to `record` with its period, provider and model.
The pricing callback receives the resolved name. Inspect `buckets()` for
each group. Check unpriced counts before displaying a total, and use
`savings()` to distinguish known, partial and unavailable amounts. The
application chooses data retention and controls access to reports.

## Compare quota windows

Use `usage::quota` to inspect subscription limits without starting a
turn. Supply the clock in Unix milliseconds. Authorize each source
before reading or sharing its results.

1. For an external GET, limit the download in your transport. Pass the
   body, byte limit and your ISO date parser to `decode_http`. Version 1
   has an `accounts` array. Each account has an `id`, `label`, optional
   `providerInstanceId` and `windows`. A window has an `id`, `label`,
   `kind` (session, weekly, monthly or other), `usedPercent` from 0
   through 100 and optional `resetsAt`. Check instance bindings against
   the local catalog. Keep account IDs scoped to their source.
2. For native data, create a `Window` per allowance. With `relay`,
   `Window::from_codex` converts a selected slot's seconds to milliseconds.
   Give each bucket its own namespace. Preserve the backend's explicit
   access decision separately. Set any provider or model restrictions
   and check `applies_to` before using `exhausted`.
3. Keep a `Snapshot` per login and source. Call `apply` with strictly
   increasing observation times. Use `Update::Read` for full snapshots
   and `Changed` for sparse notifications. A failed probe marks older
   windows stale. Lost access and unsupported accounts clear them.
   Drop the snapshot on a login or workspace change.
4. Pass `pool` one `Member` per report for the same allowance. Use a
   local identity unless you have confirmed a shared account and
   workspace. Select each report's slot and optionally require a second
   window, such as a weekly cap. Supply comparable capacity weights or
   leave them unknown for an equal average.

Compare `measured` with `members.len()` to detect missing, expired or
stale readings. Only timed windows contribute to pace. Reset projections
describe possible availability. The application decides when to refresh,
change routes, spend credit or release a queue hold.

### Change usage access while an agent runs

Use one `usage::quota::access::Monitor` per login, provider instance and
environment. A new monitor starts unanswered. Call `set_access` with the
user's decision. When it changes, stop old probes and republish the
provider snapshot. A decision change clears the readings and retires
existing tickets. Capture a `ticket()` before an authorized read. Pass
that ticket to `apply` when the read finishes. A late result from a
previous grant cannot populate the next one. A provider response of
`Update::NoAccess` describes the login and leaves the user's choice intact.

With `relay`, use `dispatch::t3::preferences::usage_access` on the saved
provider instance. Pass that decision to `usage_limits` with a closure that
returns the current authorized limits. The closure runs only for an allowed
source. When rendering a provider's `usageLimits`, use `notice` to
distinguish a request for consent, a failed probe and empty results. An
explicit denial hides the notice even if an older access prompt is present.
Supply your own labels and messages.

### Compare quota sources across machines

Enable `t3-links` for `usage::quota::sources`. Give each authorized
source a `Target` with its environment, local ID and settings revision.
Pass the complete selection to `group`. The callback chooses which
remote HTTP endpoints may share a row. Return false to keep all sources
separate. Use canonical endpoint strings without credentials. Identical
loopback and wildcard addresses stay separate on different machines.

Read `Row::state` for a shared switch and `latest` for the newest
observation. Before applying a change, rebuild the groups and call
`row.plan(&current, Change::Remove)` or use `Change::SetEnabled(true)`.
Check permission and compare the saved revision at each destination.
If a target changed, refresh the settings and review the change again.

To group readings, call `sources::accounts::collect` with those rows and
every enabled login, including failed probes. Provide email or an opaque
fingerprint only when you trust the identity evidence. Keep credentials
out of the reports. A login without a workspace joins a single known
workspace for that driver and identity. With conflicting workspaces it
keeps its source identity.

The returned indices refer to that exact report slice. Read the limits,
plan and credit balance from their separate selections. The proposed
route prefers a gateway that advertises the next credit. Check the
current account, balance and permission before any action. The library
does not redeem credits.

## Connect to a Codex account

Enable `relay` for `codex::accounts`. Use a separate client per app-server
connection. The application chooses the binary, workspace, profile,
environment and credentials. Keep the frames, URLs and account results
private. Do not print them or send them to a model.

1. Start with `Client::new()`. Send the frame from `initialize` with your
   identity and capabilities. Feed replies and notifications to `receive`.
   Inspect `Reply::Server`, verify the expected server and profile, then
   send `initialized()`. Use `Client::attached()` if your transport has
   already completed the handshake. Route `Event::Other` to its owner.
2. Call `read(false)` to check the current account. Request a token refresh
   explicitly with `read(true)`. An empty account can be valid for a provider
   that does not require OpenAI authentication. Check the provider and your
   own authorization policy before using it.
3. For interactive sign-in, send `login(Login::Browser { hosted: None })` or
   `login(Login::Device)`. Validate the challenge destination before showing
   it. The application handles the browser and one-time code. Use `cancel()`
   to stop a pending challenge. A completion can arrive before the start
   reply. In that case, wait for `Reply::Completed` or the actual challenge.
   Ignore unmatched login IDs. An event with a null ID applies to the
   connection as a whole.
4. For a host-supplied key, send `login(Login::ApiKey(key))` over a trusted
   private transport. Codex owns any resulting credential storage. After a
   submission, completion, sign-out or account change, read fresh status.
   Call `logout()` only when the user wants to sign out of this profile.
5. Use `limits()` for usage windows and `usage()` for activity summaries.
   Merge a partial `Event::Limits` by its bucket ID within the same account.
   Discard old account data on a switch and ignore `Reply::Stale`. A reset
   timestamp alone does not establish permission to spend.

With `sessions` enabled too, pass a configured `std::process::Command` for
`codex app-server` and connection limits to `accounts::Process::spawn`
inside a Tokio runtime. Use `process.send(|c| c.read(false)).await?` after
the handshake and drain `process.next().await?` through the matching reply.
During a challenge, `wait_for_input` can listen for a user cancellation and
provider events together. Supply a timeout for the human decision if needed.
Use `shutdown` for idle connections. On transport failure or ambiguous
delivery, discard the connection and check fresh status before retrying.

### Manage Codex goals

Use `codex::threads::Call::read_goal`, `set_goal` or `clear_goal` in
a reviewed `Plan::single`. With `goals::Update`, set only the fields
you intend to change. `Budget::Keep` omits the field, `Remove` clears
it and `Tokens` sets a limit. Use `user` as the origin only for an
authorized user action. Automatic actions can use `automatic`. The
library adds no turn input or activation instructions.

Keep a copy of the call and inspect a successful native body through
`goals::Receipt::read`. A null read confirms absence. On a failed read
or an unknown status, reconcile with the provider. Pass unrelated frames
from `accounts::Event::Other` to `goals::Notice::parse`. An intervening
goal notification invalidates a pending read on that thread. A write may
already have taken effect, so treat its acknowledgment separately from
the latest state.

On a thread with a single writer, start `goals::Run` with the first
authorized turn and a turn allowance including that turn. On
`LimitReached`, pause or hand off explicitly. Feed notifications in
order and call `initial` with the result of any outstanding read.
Approve each provider-driven continuation in the
`observe` callback. When `decision()` is `Waiting`, keep the connection
under your own deadline. Do not resubmit the prompt. To stop, review
the pause call if needed and recheck the running turn ID before sending
an interrupt. An ended run can still have failed or been interrupted.

### Fork, restore and rewind Codex threads

Use `codex::threads` with an initialized account connection. Keep the
connection private and serialize changes to the selected thread, including
changes through other clients. Confirm the workspace and account before
approving a write. A rewind changes persisted conversation history. Files
and external effects stay as they are.

Choose a `Plan` for the operation you want.

- To start a fresh thread, pass `Call::new(Action::Start, params)?` to
  `Plan::single`. Select any native model, instructions, workspace,
  permissions or persistence settings in `params`. Agent Kit sends the
  reviewed object unchanged. Store the confirmed `Report::created` ID
  before using the new thread. No turn starts with this request.
- For one request, pass `Call::new(action, params)` to `Plan::single`.
  You control native list filters, turn and item pagination, model settings,
  tool permissions and other fields. Use native response cursors unchanged.
  Fork and resume by thread ID. The client rejects alternate paths and
  replacement histories.
- `Plan::fork` accepts `Boundary::Latest`, `Through(turn_id)` or
  `OmitNewest(count)`. Prefer the native turn ID. It includes that turn
  and checks the new head. Use a count only for a checkpoint without a
  native turn ID. Only the new fork can be shortened in that operation.
- `Plan::rewind` requires paginated history. `Rewind::After` keeps a
  specific turn. If it is already the newest turn, the result is unchanged.
  `Rewind::FromKnown` removes history from the oldest matching native turn
  onward. Review the proposed `beforeTurnId`, the first turn to remove.
- `Plan::resume` can offer to unarchive a thread and retry once. Forks
  and unloaded rewinds use the same recovery. Set `retry_closing(window)`
  to allow one more resume after a matching close event or the chosen wait.
- `Plan::archive_once` checks the archived index and remembers evidence
  on this connection. A missing rollout remains a failure on repeat
  requests. Call `forget_archive` after an external change.

With `sessions`, call `accounts::Process::run_thread` with the plan, a
review callback and a notification handler. The review callback sees each
call before transmission. It can decline any step. A successful transport
can still deliver a refusal. Inspect `Report::result` and keep track of any
`created` or `unarchived` thread IDs even when later work fails.

On your own transport, call `Client::begin_thread`. On `Progress::Review`,
dispatch notifications while `thread_wait()` returns a duration. Review
`next_thread_call()`, then use `send_thread()` once or `decline_thread()`.
If a notification invalidates a pending decision, decline and inspect
current state. Feed replies through `receive` and follow `Reply::Thread`
until `Progress::Finished`. An account change invalidates the plan.
After lost delivery or malformed replies, discard the client and reconcile
native state before acting again. A repeated fork can create a second child.

### Transfer history into Codex

With `relay`, use `dispatch::context::select` to limit the source messages
and approve any attached notes. Pass that selection to
`codex::history::Injection::from_selection`. Your renderer returns a
`Message::User`, a `Message::Assistant` or no message for each passage.
You choose the text and any introduction. The byte budget applies to the
encoded array, including escapes and annotations. If it does not fit,
reduce the selection with `refit` and review the new batch.

Use `Injection::native` only for trusted native items whose roles and
payloads you have already checked. Review `items()` before sending.
Authorize the destination account, directory and thread separately.

- For a foreground turn, use `codex::workspace::Controls::with_history`
  and pass the controls to `Launch::codex_workspace` or
  `Agent::codex_workspace`. The turn waits for a positive receipt.
  Read `turn.history_import()` directly or through `run.turn()`. It
  returns `None` until an explicit import is attempted. Treat
  `HistoryImport::Unconfirmed` as uncertain and inspect native history
  before retrying. Only `Confirmed` means the provider acknowledged
  the batch. Both states expose the item count without the contents.
  Stopping the prompt leaves that evidence intact. The runtime leaves
  the batch out of the continuation.
- For a loaded, idle thread, call `accounts::Client::inject_history`
  and wait for `Reply::Injected`. A lost receipt leaves the outcome
  uncertain. Inspect native history before deciding what to do next.

### Compact a Codex thread

Serialize starts on the native thread. Use `Client::compact` for a manual
request or `Client::watch_compaction` to observe an existing turn on an
initialized connection. Feed the client every notification, including
ones that arrive before the reply. Keep reading after
`Reply::CompactStarted`. Call `take_compaction` after each event to get
the outcome once. Retire the connection if a start is interrupted.

When a provider drops additional context, you can supply the reviewed
context batch to `Compacted::restoration`. Choose the retention behavior
for your installed server. `Retention::codex(major, minor)` selects the
legacy behavior before 0.171. Verify custom builds separately. The
returned batch is available only after successful compaction. Recheck
the destination and send it explicitly with `inject_history`.

### Follow a native Codex child

Keep observing child turns after the parent returns. On the same authorized
connection, pass the parent thread ID, a matching spawn item row and the
child's `turn/started` frame to `events::codex::Child::start`. A native
`subAgentActivity` start also works. Buffer whichever arrives first under
your own size and time limits.

Feed notifications to `receive`. A child task report can arrive before
the child's turn ends. Save changes in order. The child root, idle state
and parent's child node are published before `Terminal`, so it is safe
to close that subscription there. Retry the same frame on the same
instance after a write failure. Use an idempotent sink and retain the
source event until you have saved all changes.

For a newest-first `thread/items/list` page, use `events::codex::outcomes`.
Join results to verified spawn receivers. A successful spawn alone says
nothing about how the child finished.

### Keep image work open after the turn

Create `codex::threads::images::Images` for the selected thread and turn
with a positive item limit. Feed generation, turn and thread notifications
to `receive`. Publish changes in order. Keep listening after a successful
turn while `pending()` is true. A failed or interrupted turn or a closed
thread cancels unfinished images. Late results cannot reopen them.

When a new completion `needs_projection`, inspect the original event
privately. Authorize the file before reading it. Save or explicitly
discard the result in your application, then call `projected`. This keeps
the turn available while your application processes even the last
image. The tracker stores IDs and outcomes. It never reads files or
appends to the assistant's message.

### Review Codex feedback

To report a problem through the native provider, select a thread and
classification with `accounts::Feedback`. Choose whether to include logs.
Extra log files require that choice. Review the exact private parameters
in the callback to `Client::feedback` before approving. The returned frame
is ready for your transport. Keep the response ID and optional prompt hash
private. Never retry an uncertain upload automatically.

### Inspect Codex MCP servers and sign in

On a foreground Codex turn, read `Turn::mcp_startup_failures()` for servers
that still need attention. Check again before showing a warning. A new
start or a successful connection clears the previous failure for that
thread, server and environment. The sign-in hint never triggers a login.

Enable `codex-mcp` to use `codex::mcp` with your initialized
`codex::accounts::Client`. Pass the same thread and environment to a
trusted app-server that has the thread loaded. For a dedicated stdio
connection, enable `sessions` too and use `accounts::Process`.

1. Select a `Target`. Use `list_mcp` and `more_mcp` until the last page,
   or call `Process::discover_mcp`. Choose `Query::status(&target)` for
   tools and authentication, or a full query for resource discovery.
   Treat the whole catalog as private, including URLs, tools and metadata.
2. When the user requests sign-in, refresh status and call `mcp_login`.
   `Process::start_mcp_login` combines these steps. A connected registration
   skips OAuth. If discovery is unsupported, the host can explicitly use
   `Client::mcp_login_direct` with its chosen scopes and registration mode.
3. Check for early completion before presenting the active challenge.
   Review the authorization URL before opening it in a browser. When a
   browser on another machine cannot reach the agent's listener, you can
   offer private paste input and call `Challenge::deliver_callback` on
   the agent machine. This blocking call accepts a matching HTTP loopback
   redirect once. It pins localhost to IPv4. Keep URLs and codes out of logs.
4. Wait for `Event::McpLogin` or `Process::wait_for_mcp_login`, including
   when HTTP delivery is uncertain. On window expiry, continue waiting
   within the process budget or call `abandon_mcp_login`. Abandonment
   ends local tracking. Use a new connection for a legacy ID-less retry.
   Refresh status after success and before enabling tools.

Use `mcp_resource` and `mcp_tool` only after your own access checks.
Inspect the native result for tool errors even when transport succeeded.
Never repeat an ambiguous tool call automatically. After changing server
configuration, use `reload_mcp` and list again.

### Discover and select a Codex model

Use `codex::models` with the initialized account client. Call `providers()`
to read native provider settings if supported by the negotiated protocol.
Treat settings as private. For a model listing, send `models(Query::default())`
or set the configured provider, hidden-model visibility and page size
explicitly. After each `Reply::Models` with `more`, send `more_models()`.
The client follows the native cursor with the original filters.

On a dedicated idle process, `discover_models` handles every page. Its
callback receives intervening private notifications. It uses the connection's
remaining time and output budgets. Once discovery completes, choose a
model by listing ID. The launch uses that entry's native model slug.

```rust
use canonic_agent_kit::codex::models::{Options, Query};

let catalog = process.discover_models(Query::default(), observe).await?;
let selection = catalog.select(chosen_id, Options::default())?;
let launch = launch.codex_model(selection)?;
```

- Read `catalog.page(None, None)` in provider order. Pass
  `page.next.as_ref()` to continue. Page sizes default to 50 and accept
  1 through 100. A page stops at 256 KiB of encoded model data, with one
  larger entry allowed alone. Positions belong to that snapshot.
- `suggested()` reports the provider's visible default. `preferred(ids)`
  checks your visible choices in order. Neither selects a fallback.
  Check `modalities()`, `efforts()`, `service_tiers()` and the original
  metadata in `raw()`. Display provider text as untrusted data.
- `Options` can set reasoning effort and a persistent `ThreadTier`.
  `Inherit` leaves the thread setting alone and `Clear` sends an explicit
  null. Set `service_tier_for_turn` for a single turn, using `"default"`
  for standard speed. A selection from `Selection::new` can use a custom
  model without checking availability against the catalog.
- For a new delegated task you can opt into `dispatch::t3::tiers`.
  Resolve aliases first. Build a `Target` from the destination instance,
  catalog model and effective configured tier. Authenticate the caller
  yourself. Use `Caller::Child` only for a local delegation. Pass the
  user's saved default and fallback in order. With `Request::Omitted`,
  `resolve` gives the effective tier to display in capabilities. Resolve
  again with the actual request. Use `Request::Reset` for an explicitly
  emptied set of options. An agent gets Standard in place of implicit
  Fast or Ultrafast, except for a local child inheriting the same model.
  Direct users keep their configured speed. Explicit and saved choices
  still need your authorization.
  Store `resolution.option()` with the other T3 options or assign
  `resolution.native()` to `Options::service_tier` before catalog
  selection. A separate one-turn override can still change the speed.
- To choose reasoning effort from the target instance, read
  `config(None, false)` on that account connection and finish model
  discovery. Call `select_with_effort` on the client or process. Pass
  an explicit or saved choice in `Options::effort` when available.
  Otherwise a listed native model can use its exact configured effort
  when advertised. The fallback is the model's validated default or
  omission. Inspect `selection.options().effort` for display. The same
  choice goes to the thread configuration and turn. Use ordinary
  `catalog.select` to keep control of omission yourself.
- Pass a selection to `relay::Launch::codex_model`, the Unix runtime's
  `Agent::codex_model` or a Codex `Continuation::codex_model`. For raw
  transports use `thread_params()` and `turn_params()`, then `continued()`
  before reusing the selection. No setting adds prompt text.

Use one connection per account. Drop saved choices after an account switch
or `Event::ModelsChanged`. A new query retires the previous catalog. Wait
for a complete listing before selecting and recheck permissions before
launch. A model in the list does not grant access.

For providers that refresh a local catalog at startup, start a `CacheWatch`
before launch on the approved account folder. Supply a deadline and, if
needed, the cache partition used by that client. Poll on your own schedule
after the initial listing. A changed `fetched_at` stamp is a reason to
request a fresh listing. Expiration leaves the initial result alone.
The watch never uses cached rows to choose a model.

### Inspect Codex workspace settings and skills

Use the same `codex::accounts::Client` on a trusted connection. Keep raw
responses private. They can contain credentials, policy, local paths and
plugin details. Account updates invalidate pending reads. Discard earlier
results on an account switch and repeat discovery for the new account.

1. For shared settings use `config(None, false)`. For a particular project
   use `config(Some(cwd), true)` to request its layers too. Read the effective
   values through `Settings::config`. A failed read leaves the route unknown.
2. Call `requirements()` separately. A successful `Reply::Requirements`
   with no policy indicates no configured requirements. An empty allowlist
   rules out every explicit choice of that kind. A failed probe gives no
   evidence about restrictions. Filter application choices with
   `matches_access`, `matches_provider`, `matches_login` and `allows_local`.
   Check other managed constraints in `policy()` and allow the server to
   enforce its effective policy. These filters grant no access.
3. Use `installed_plugins()` if remote plugins matter. For a successful
   response with `remote_enabled()`, the first scan may precede a
   `SkillsChanged` event. On a dedicated idle `Process`, optionally call
   `wait_for_skills(window, observe)` once after startup. It reports an
   earlier announcement immediately. When the window expires, scan and
   handle later changes normally. The process deadline still applies.
4. Use `skills(cwd, false)` to list or `skills(cwd, true)` to force a
   rescan. Use the same directory spelling as the server. Inspect the
   returned entries and private diagnostics. The client rejects ambiguous
   or missing directory results. On `SkillsChanged` discard old choices,
   including those awaiting approval. Retry a superseded read if needed.
5. Build `codex::workspace::Controls::new(access)` with only the desired
   `Access` fields. Omitted sandbox, approval policy and reviewer settings
   inherit provider behavior. After verifying the listing and the selected
   plugin, path and profile, call `with_skill(&listing, index)` per skill.
   Apply the controls with `codex_workspace` on a foreground `relay::Launch`
   or Unix `runtime::Agent`. Each enabled selection becomes a separate native
   skill item after the unmodified text. A continuation retains access
   settings and starts with no skills. Use `Continuation::codex_workspace`
   to replace the controls for the next turn.

For a custom transport, `Access::thread_params` and `Skill::input` expose
the native fields independently. Untrusted metadata never authorizes a
file read, a plugin installation or a permission change.

### Share Codex conversations between account folders

Use separate homes for independent sessions. When a single trusted user
wants to continue the same conversations under another login, use
`codex::home::Overlay`. Review the shared data first. A shared thread may
contain prompts, attachments, tool results and private workspace paths.
Anyone who can read the shared folder can read those files.

Stop writers during setup. Pass resolved absolute paths under trusted
parents. Keep the account folder outside the shared folder. Ensure Codex
uses separate credentials for each account, including when an OS credential
store is configured. The layout does not manage logins or keychains.

```rust
use canonic_agent_kit::codex::home::{Overlay, Share, THREADS};

let mut entries = THREADS.to_vec();
// Include only if this account should use the existing configuration.
entries.push(Share::File("config.toml"));
let profile = Overlay::prepare(shared_root, account_root, &entries)?;
profile.configure(&mut command);
```

`THREADS` links sessions, archived sessions, shell snapshots and writer
and maintenance locks. Add other top-level entries individually. Review
shared configuration, hooks, skills and plugins as executable inputs.
Edit the original files in the shared home. Setup rejects conflicting
account files and unexpected links. Resolve them before retrying. It leaves
existing logins, local files and active locks alone.

`configure` sets `CODEX_HOME` to the account folder and `CODEX_SQLITE_HOME`
to the shared root. Check any explicit `sqlite_home` in the configuration.
Keep each database and its sidecars together. For a shared bundled plugin
catalog, append `profile.marketplace_args()?` before your own overrides.
Use `profile.shared()` when scanning the authorized history directory.
Authenticate and approve the new account before resuming a thread.

## Select a Claude Code model and effort

With `relay`, send a `claude::models::Query` frame on your initialized
stream and pass the matching control reply to `finish`. You can also
read the models array from a verified initialization with
`Catalog::read`. Keep the catalog with the account that supplied it.
Use `Catalog::select` to check a model and optional effort against
the advertised choices. A unique alias can supply the capabilities
of a saved model ID. The selection keeps the ID you asked for.

For a model your application has independently verified, use
`Selection::explicit`. Pass `arguments()` to a native command or
use `apply` on a `sessions::ClaudeOptions` value with the `sessions`
feature. Omitting effort leaves the CLI setting alone. The library
does not convert a selected level or choose a default for you.

## Measure Claude Code context

With `relay`, create a `claude::context::Query` with a fresh ID and
send its `frame()` over an initialized, private stream-JSON connection.
Pass the matching response to `finish`. The summary asks for a local
estimate. It reports the active context limit and the provider's
compaction threshold when available. Keep the original reply private.

Use one `claude::context::Tracker` per verified session and tool owner.
Use `None` for the parent and the Agent tool call ID for a child.
Pass each record to `observe`, even when the parent is idle. Supply
the window for that model and the request start time if known. Use
`Window::estimate` with your configured window and reserve when you
cannot query the provider. A smaller configured window limits the
meter. A larger setting cannot raise a known model limit.

For Claude Code settings, use `Compaction::resolve` with the wire model
ID, optional application window, effective environment lookup and
approved settings objects in descending precedence. The resolver reads
no files. A disable flag wins. Otherwise the application window then
the environment window take priority over per-model and general
settings. A per-model `auto` stops lookup. Call `estimate` with the
model limit and your reserve. A replay of a superseded assistant ID
cannot overwrite a compaction. Reconcile anonymous messages separately.

Read `latest()` when opening a child view. A child reading conveys
no permission to resume a session. These numbers describe current
context. Adding them to the parent's billed usage can double count
tokens. A compaction boundary replaces the last reading even when
the new size is unknown. Before a background SDK fork, use
`fits_sdk_fork` on an authorized transcript handle. A file of 2 GiB
or more exceeds the SDK's whole-file read limit. The application
chooses when to compact and which methods to offer.

## Find a Claude rewind point

With `relay`, pass the session ID and original message UUID to
`claude::rewind::cursor`. Open only authorized transcripts in the
selected profile. The resolver can ask for the source of a copied entry
when a fork was itself forked. Keep all inputs stable. A recent direct
match needs only the newest 2 MiB by default. A miss can require the
full transcript. Bound the operation with `rewind::Limits` and a host
deadline. A missing cursor leaves the choice of recovery with you.

To inspect memory edits on a discarded branch, call `rewind::memory`
with the open transcript, its session ID, the head and the resolved
cursor. Supply a predicate for approved memory paths. The walk excludes
the cursor and stops combining writes to a file at an intervening edit.
Use `None` for the cursor only to inspect the entire active branch.

The plan contains private data. It never opens a path from the transcript.
Before applying a candidate, authorize the exact destination again and
protect it from concurrent replacement. Pass the current file text to
`Restore::action` within that transaction. A missing or changed file
gets no action. A matching file may have a different `modified` timestamp
in its front matter. Decide whether to accept the suggested replacement
or removal before changing any files.

## Fork a Claude conversation in a private profile

With `relay`, call `claude::fork::Job::begin` with the absolute directory
holding the selected transcript, its session UUID, copy limits, start
time, and two application guards. The first guard keeps the provider
available. The second reserves checkout access. Use `()` for either
guard when the application manages it separately. Keep the project
directory private and stable. Serialize changes to the parent during
the copy.

Call `step` with the current monotonic time. Each call copies up to
256 KiB. On the single `Step::Start` offer, launch your approved worker
with that home as its own `CLAUDE_CONFIG_DIR` before loading the SDK.
Only the parent transcript is copied. The worker chooses whether to
fork at a particular message. Keep calling `step` on your timers while
it runs. `Step::Waiting` refers to the same worker.

The optional `Limits::T3` gives startup 20 minutes and releases the
checkout guard after five seconds. Choose your own limits when needed.
On timeout, cancellation or failure, stop and join your worker before
calling `cancel`. Dropping the job attempts cleanup. A stopped host
process cannot perform this cleanup.

After a successful worker exit, verify its new ID and transcript,
recheck access and call `publish`. Only that nonempty JSONL file moves
into the original project. An existing file wins a collision. Record
the returned path before dispatch. If `checkout` is absent, reacquire
access and continue with the published session. Keep the returned
provider guard alive for as long as your application requires.

## Follow up during a Claude Code turn

With `relay`, create a `claude::steering::Tracker` for one active
dispatch turn, the verified session and the UUID on your initial
message. Decide which drafts can join the turn. For each one, reserve
the draft with `Schedule::offer_steer` and call `register` with that
receipt and a fresh message UUID. Save the association with the draft
revision and queue before sending. Check permission and
`Thread::check_attempt` again under your lock before the write. The
application supplies the entire native message, including its priority.

For restart recovery, save each offer with its command UUID. You can
derive it with `steering::recovery::t3_uuid` from the unique provider
turn ID and message ID. Never reuse those IDs for another delivery.

After `Thread::recover` and `Schedule::recover`, pass the interrupted
turn ID, native session ID and original UUID-to-offer pairs to
`steering::recovery::reconcile`. Use the exact authorized root
transcript in a bounded worker. Supply a tail budget up to 16 MiB.
Persist the delivered IDs with the updated queue. Missing, partial
or unrecognized receipts leave the affected drafts on hold. If a
read fails or times out, keep the previous queue and reconcile later.

Pass ordered stream records to `observe`. A command start or a prompt
echo removes the corresponding draft. Save the delivered user entries
in that order. A refusal restores the draft in place. A command marked
completed without a start or echo leaves the reservation unresolved.

| Action | What to do |
| --- | --- |
| `Continue` | Keep reading. |
| `Hold` | Keep this result privately while a follow-up is unread. |
| `Absorb` | Discard the held ending and continue the same turn. |
| `FinishHeld` | Settle using the saved result. |
| `Finish` | Settle using the current result. |

Commit the queue, updated journal and result together. Call
`Thread::begin_stop` before sending an interrupt. When the stream
closes, `end()` distinguishes an already settled turn, a held success
and a disconnect without a definitive result. Reconcile
uncertain receipts before retrying a draft. With older providers
that omit prompt echoes and origin, use a dedicated stream so a
result can only belong to that turn.

## Track Claude Code goals

Use one `claude::goals::Tracker` per private stream. Feed each root
frame in order, including the result. Native synthetic acknowledgments
and Stop hook feedback update the objective, check count and latest
feedback. The tracker reads goal state without issuing commands.

On the result frame, pass whether outstanding work defers the goal check.
Use `claude::goals::defers_check` with the task tracker when appropriate
and include work known only to your host. A checked root reply and a
successful result can indicate completion. An overridden Stop hook,
an interruption or pending work keeps the goal open. On a lost result,
call `interrupt` and reconcile before continuing. Confirm inferred
completion separately when your workflow requires it.

## Track Claude Code tasks

With `relay`, create a `claude::tasks::Tracker` for the verified native
session ID of each process. Feed it the private stream-JSON frames in
receive order with `observe`. Start fresh when the process restarts, even
on resume. When using a runtime monitor, reconcile any dropped records
before deciding which work finished.

- On `Change::Task(id)`, look up the task with `get`. On `Snapshot`, read
  `tasks()` again. Filter by `Location::Background` for current membership.
  Track ambient activity separately. A foreground command can move into
  the background. A missing task can still have a result in flight.
- Match `tool` to the original tool call. Pass its name to `Task::kind`
  to distinguish Monitor from Bash. Choose the owner, label and whether
  to wait before registering a `Task::item` in your private roster.
  Use one roster per provider session. A run ID distinguishes successive
  runs of a task. Reconcile old work before reusing an unversioned ID.
- `Finished` carries the matching notification. Inspect its outcome,
  reason and private summary. The host decides how to deliver the result.
  A terminal patch alone leaves the task unresolved. Keep a durable record
  of delivery across restarts. The tracker remembers 128 recent closures.
- When a background command finishes during a closing turn, call
  `Report::hold_command` with the matching roster job and the destination
  of the notice. For `Delivery::Session`, persist any returned job in the
  roster until Claude handles that result. A reply to an earlier request
  can arrive after the notice. Keep waiting in that case. A stopped
  command, an already handled result or a notice for a subagent adds no
  hold. Use your own evidence to decide when to retire each job.
- For `Unmatched`, compare the original frame with your provider log.
  Use `retire` with a current task after reconciling it independently.
  A conflicting run or tool, a foreign session or more than 4096 unresolved
  tasks requires reconciliation. A malformed snapshot leaves the tracker
  unchanged.

### Move a foreground tool to the background

Use `Background::tool` with a fresh control request ID and the verified
tool use ID. The latter can be available before the task starts. Send
`frame()` and pass the matching reply to `finish`. A missing match or
an acknowledgement without a move leaves the original task unresolved.
Check the next native task events to confirm its location. Recheck the
current turn before retrying. Only `Background::all` omits the target.
The application chooses timing and whether to send any follow-up.

### Stop one native task

Recheck the caller's permissions, task type, provider, process and
thread under your dispatch lock. Use `Task::can_request_stop` to check
for a start on this stream. Clone the current observation and pass it
to `Tracker::request_stop`. Send the returned frame once, on this same
stream. Reserve request IDs beginning with `agent-kit.stop.` for the
tracker. Set a deadline for the exchange.

Keep processing system messages. Route the control response to
`Tracker::stop_reply`, or to `Report::stop_reply` if the final notification
arrived first. A rejection permits another request for a still live task.
After a timeout, keep observing and reconcile before acting. Acknowledgement
leaves the outcome open. A task may have completed before the stop took
effect. Confirm the outcome separately before reporting cancellation.
A paused task can resume. Check `Task::paused` separately from its
location. Set `perTaskStopAffordance` on a supported interactive
initialize request only when your caller actually offers individual
task stops. That option can let background work survive turn interrupts.

## Handle Claude Code questions and plans

Pass `relay::ClaudeInputs` to `relay::Launch::claude_inputs` or
`runtime::Agent::claude_inputs` for a foreground Claude Code turn.
Questions and plans are independently off by default. Choose the modes
before starting the process.

- `ClaudeQuestions::Choices` presents one to four questions as required
  fields `q1` through `q4` in order. Return a label for a single choice
  or an array of distinct labels for multiple choices. For example, send
  `{"action":"accept","content":{"q1":"CLI","q2":["UI","API"]}}`.
  `ClaudeQuestions::Text` keeps the suggestions visible and accepts a
  string for each field. Display the field titles and descriptions as
  untrusted text, including any option previews. The relay returns the
  original questions and names each answer with the exact question text.
- `ClaudePlans::Capture` presents the complete plan input. Accepting with
  `{"action":"accept","content":{"feedback":"Review the tests first"}}`
  returns the feedback and denies the mode change.
  `ClaudePlans::Review` requires a `decision` of `stay` or `exit`. Only an
  explicit `exit` allows the request once. Inspect the whole proposal
  and recheck authority before allowing an exit. Feedback applies to
  `stay` only.

Use `Run::answer` in the managed runtime. When driving a relay directly,
validate with the matching `Request::answer` before `Turn::settle`.
Withdrawals retire the key. A decline denies the request. Cancellation
also asks the provider to interrupt the turn. Keep secrets out of forms.

## Handle native Codex questions and file edits

Pass `relay::CodexInputs` to `relay::Launch::codex_inputs` or to
`runtime::Agent::codex_inputs` on a foreground Codex agent. Both switches
default to false. Neither changes the model prompt or grants permissions.

- `tool_questions` enables the experimental app-server API. Display the
  form's field titles, descriptions and choices. Each required field takes
  one string. A fixed choice accepts only its exact label. A field that
  allows another answer includes suggestions in its description. Secret
  questions are refused because ordinary forms may be persisted. A cancel
  or decline sends an empty answer map. The host decides how to handle a
  suggested automatic resolution interval.
- `file_changes` offers a one-time approval by default with the proposed paths, edits,
  reason and any requested root. Present the complete request. Missing,
  oversized, unrecognized or mismatched proposals cannot be approved.

Read `Turn::pending_input` to distinguish questions from approvals. Validate
the operator's answer with the matching request before calling `settle`.
With the managed runtime, use `Run::answer` to validate and deliver it.
Process withdrawals while waiting and discard any stale key. A host with
different display, privacy or authorization requirements can drive the
native protocol itself.

### Offer an approval duration

Use `codex_approvals(&[Scope::Once, Scope::Turn, Scope::Session])` on a
`relay::Launch` or a foreground `runtime::Agent`. Import `Scope` from
`codex::approvals`. Choose the list for your application. Each request
offers only the matching choices and requires a selection.

| Native request | Possible choices |
| --- | --- |
| Command or network access | Once or session, subject to the server's available decisions |
| File edit with `file_changes` enabled | Once or session for a pending proposal |
| Additional permissions | Turn or session for the displayed profile |
| Recognized MCP app or tool approval | Once, session or always when offered |

Display the complete message and the required `scope` choice. To select
the session, send `{"action":"accept","content":{"scope":"session"}}`
for that request key. A turn grant can cover several actions. Add
`Scope::Always` only to offer persistent MCP consent. Declining an app may
save a refusal with the provider. Cancel to dismiss a request.

For your own transport, bind the request to the active account, thread,
turn and native request ID. Use `codex::approvals::Offer::parse` to inspect
the server's choices and produce a result with `grant` or `refuse`.
Check the proposal separately, including the current diff for an edit.
Treat application names, labels and tool names as untrusted. The codec
never writes settings. If your app uses `persistable_tool`, authenticate
the server and review the target configuration before saving any rule.
Ordinary MCP forms and URL requests still need their own workflow.

### Remember a built-in tool for a T3 Code project

Use `dispatch::t3::approvals` with `codex_approvals(&[Scope::Once])`.
Keep a separate settings owner for each account and environment. Implement
`Settings` with a fresh authenticated read and a confirmed update. Use
`Update::params` for a settings service, or `Update::apply` under your
own store's write lock with a fresh document and atomic replacement.

1. Verify that the active thread loaded the built-in server and that
   the provider made this request. Supply the trusted project, instance,
   server and canonical tool in `Context`. Never derive trust from
   `Turn::codex_tool()` or the message. Use `Origin::HostRequest` for
   your own prompts and `Origin::Other` for any uncertain source.
2. For each request, call `Context::review` and try `Decision::IfRemembered`
   through `Review::settle` or `Review::deliver` on a managed run. An
   absent or unreadable grant leaves the question pending. Recheck the
   current request, show the full proposal and keep its review with it.
3. Only after explicit project approval, pass that review and the current
   binding with `Decision::Remember`. Send a frame returned by `settle`
   once. The managed run handles delivery itself. On `Outcome::NotSaved`
   tell the operator persistence was unconfirmed. Use the regular answer
   path to approve once, decline or cancel.

Both a saved decision and a match send one-time consent to Codex.
Use `Grant::read` to list the owner's approvals and `Update::revoke`
with the exact reviewed entries to remove them. The next lookup in
an open thread sees the change. A revocation cannot recall a sent reply.

### Respond while Codex keeps working

Check `Turn::async_questions()` after advancing the relay, or use
`run.turn().async_questions()` between polls. These messages contain
titles and optional choices. They leave the agent running, stay separate
from the final answer and require no elicitation response. Treat their
contents as untrusted. Use the local key on the relevant turn and choose
the answer text yourself.

- Call `dismiss_question` to discard a pending message locally.
- During a run, `Run::steer_question` writes a message to the current turn.
  A true result reports a write. Only `Delivery::Steered` confirms that the
  expected turn acknowledged it. With a custom transport, send the frame
  from `Turn::steer_question` once and pass replies back through `advance`.
  An attempted answer is no longer pending. Inspect the native session
  before acting on an unconfirmed send.
- After a successful run, inspect `Continuation::async_questions`.
  If the turn finished before steering, the pending message remains here.
  `Continuation::answer_question` consumes the continuation and starts a
  new turn with the supplied text. Other pending messages carry over.
  With a custom transport, use the completed turn's resume data and keep
  your own record of which messages you have answered.

## Use a native Copilot session

With the `relay` feature, load `copilot::SDK_MODULE` as a trusted
Node ES module. Supply an initialized `@microsoft/copilot-sdk`
client. Choose the runtime, account and SDK mode in your application.
The SDK applies its own defaults for that mode. Review tool access,
workspace trust and permission callbacks before opening a session.
Keep these session IDs separate from your ACP sessions.

```js
const host = await bridge.open(client, {
  mode: "create", sessionId,
  options: {
    model, workingDirectory, tools, permissions, mcp, systemMessage,
    events: { streaming: true, onEvent }
  }
})
try {
  const messageId = await host.send({ prompt, mode: "enqueue" })
  await trackUntilSettled(messageId)
} finally {
  await host.close()
}
```

Set `mode: "resume"` and supply the saved `sessionId` to reattach.
An unsuccessful resume never creates a replacement. Pass native send
options, including `mode: "immediate"` for a steer. The returned ID
acknowledges submission. Track completion and background activity
through the event callback. Keep that callback active from startup.
Use `host.session` for direct SDK operations such as model changes,
MCP login and reading raw history. Direct calls bypass helper checks.

To follow background agents, create one `bridge.childRuns({ maxEvents })`
per session. Inside `onEvent`, call the returned function with the SDK
event and your current `{ run, lane, node }` parent IDs. Process the
returned updates in order. A new assignment publishes its running status
before its prompt, retaining the child ID and rebinding to the later run.
A reply arriving during a later parent turn still belongs to its original
assignment. Use the native event on prompt and reply updates to select
which fields to store. Keep your original event handler for other data.
Forward session events too. A resumed child may finish with a final reply
and `session.idle`. An idle parent alone can still have active children.
The projection stores bounded IDs and status, leaving transcript storage
to the host. Replay ordered events with their original parent IDs to
rebuild it. At capacity it rejects new events without evicting history.

To recover unanswered requests after attachment, read
`await host.pending(kind, { maxRequests, maxBytes })`. Choose one of
`permission`, `user_input`, `exit_plan_mode` or `elicitation`. Both
limits apply to the selected list in the decoded SDK response. The
byte limit uses UTF-8 JSON. Configure transport limits separately.
Choose one responder per request. For example, a live permission
callback can return `{ kind: "no-result" }` to leave a decision pending.

Review the full entry, including any policy or MCP source. Call
`entry.reply(answer, decisionContext)` with the SDK's permission
decision, user response, plan response or elicitation result. The
context is optional. Supply human attribution only for an actual
human response. The helper checks the current prompt again and
submits at most once for an unchanged entry. A new listing marks
spent entries. A false `success` means the answer did not take
effect. After a transport failure, reconcile the runtime state
before deciding how to recover. Interruption, withdrawal or closing
invalidates outstanding handles.

`host.interrupt()` aborts the active request. To stop a background
task, obtain `const view = await host.tasks()`, review `view.tasks`
and call `await view.cancel(id)`. Each cancellation verifies the
selected task again. Inspect the native cancellation result.

`host.fork({ toEventId, name })` creates a separate session. Omit
`toEventId` for the entire conversation. `host.compact(options)`
passes native compaction options, including custom instructions.
To rewind, call `host.review(eventId, mode)` with `"conversation"`
or `"conversation-and-files"`. Review the returned point and the file
preview when applicable. Under exclusive access, call `commit()`
once on that review. New events and changed previews invalidate it.
The preview shows paths and change counts. Verify actual file contents
separately if needed. Restoration and history truncation can fail
independently. Inspect the returned `outcome`, restored and skipped
files before deciding how to recover. Reconcile any lost reply with
the runtime before taking further action.

Close a handle after pending operations return. After detaching all
sessions, stop the client in your application. Keep event data,
history, file paths, callbacks and native results private.

## Use the Cursor SDK with a local store

With the `relay` feature, load `cursor::SDK_MODULE` from a trusted
location as a Node ES module. Supply your own imported `@cursor/sdk`
and `LocalAgentStore`. Keep credentials and state separate for each
provider instance. The SDK can use saved logins, environment variables
and project settings. Review the SDK options and environment before
opening a session. Agent Kit adds no instructions or tool policy.

```js
const session = await bridge.open(sdk, {
  mode: "create", store, storeCwd: cwd,
  options: { model, apiKey, tools, mcpServers, local: { cwd, settingSources } }
})
try {
  const turn = await session.start({ kind: "send", message, options: { signal } })
  for await (const event of turn.stream()) await onEvent(event)
  await onResult(await turn.wait())
} finally {
  await session.close()
}
```

Save `session.agent.agentId` and the original `storeCwd`. To reattach,
pass `mode: "resume"` and `agentId` with the same store. Supply
all reviewed settings again, including any system prompt. The local
execution directory can change. A missing or archived session fails
to open. For a summary, start with `{ kind: "summarize" }`.

Only one turn can start at a time. Read `turn.stream()` once and call
`turn.wait()` for the terminal result. `turn.steer(text)` returns an
outcome of `delivered`, `queued`, `declined` or `unsupported`. A queued
reply may include its own native run. Never resend a queued or delivered
message. Use `await turn.cancel()` and check settlement with `turn.wait()`.
After a failed start or wait, close and reconcile with the SDK before
opening again. A transport error can leave the outcome unknown.

Keep `session.platform`, `session.agent`, `turn.run`, events and
results private. Direct SDK operations bypass the helper's checks.
Close sessions before disposing of their store.

### Observe native child tasks

Load `cursor::TASKS_MODULE` as a separate ES module. Create one
`tasks({ maxTasks, maxBytes })` observer per send before calling
`session.start`. Wire `options.onDelta` to pass its argument to
`observer.observe`. Consume the returned events in order. After
`turn.wait()`, consume `observer.finish(result.status)` once.
These events can include private prompts, reasoning and tool output.
The host determines what to show and retain.

Use the parent turn and task call ID together for identity. A tool ID
belongs only to its task. A successful parent may leave children idle
or in the background. A child report grants no new control over an
agent. The task count and cumulative UTF-8 JSON byte limits apply to
this run's task updates. Retire the observer after an error. Observation
does not cancel the parent.

### Inspect and rewind a saved conversation

Use `bridge.history(store, { cwd: storeCwd, agentId })` with the
explicit store used at creation. The SDK's default backend can manage
checkpoints differently. The helper reads 50 runs per page and refuses
an incomplete inventory above 4096 runs. Set `pageSize` and `maxRuns`
to change those bounds. Use `view.events(runId, afterOffset)` for a
single event page. Supply the last consumed event's offset to continue.

`view.evidence(runId)` reports whether a run saved a new checkpoint and
whether its latest checkpoint matches the head. Under exclusive access,
`session.start({ kind: "resume", runId })` can continue the last cancelled
or failed turn if it saved the current head. A request cancelled before
its first save requires a separate host decision about replay.

For a reviewed rewind, stop writers, close the agent and select the
first run to discard. Call `view.rewindBefore(runId, withExclusive)`.
Supply a function taking `({ cwd, agentId }, write)` that calls and
awaits `write()` once under your cross-process writer lock. The helper
verifies the starting blob and checks the inventory again before moving
the head. A run with no starting checkpoint cannot be a target.
Reopen the agent after success. Later run records and workspace files
remain intact. Reinspect after an uncertain write.

## Connect to Muse over MSP

With the `relay` feature, load `muse::SDK_MODULE` as an ES module from
a trusted location. Supply your imported `@muse-code/sdk` namespace
and a private SDK duplex transport. Your host owns the `muse serve`
command, profile, output bounds, authentication and termination.

Call `connect(sdk, transport, initialization, options)` with your own
`clientInfo` and requested capabilities. Pass `options.fingerprint`
to require a specific schema or `options.review` to inspect the
initialize result before acknowledging it. A review must return true.
Pass SDK connection options under `options.connection`.

For an SDK-owned child in Node, call
`spawn(sdk, launch, initialization, options)`. Supply the absolute command
and working directory, arguments and private environment as `command`,
`cwd`, `args` and `env`. Set `options.timeoutMs` for startup. You may
pass a startup `signal` and set `launch.shutdownTimeoutMs` for draining.
The SDK acknowledges initialization itself. The helper checks schema
version 1 and any host review before returning control. Use `connect`
when review must precede the acknowledgement. Monitor `host.exited`
and await `host.close()` even after a failed operation.

Two helpers are optional. `environment(inherited, overrides)` omits
inherited Meta API keys and disables automatic updates before applying
explicit instance overrides. `preset("readOnly")` disables shell and
write tools. To retain session logging, pass `{ logging: true }`.
Only after granting workspace trust, pass `{ trust: true }` with
`supervised`, `auto` or `full`. Full access disables the Muse sandbox
and selects unrestricted tools. Review the returned arguments,
capabilities and permission fields before using them.

For checked session setup use `session(host, operation, params, options)`
with `start` or `resume`. Supply your session ID, permission profile and
any approved session MCP configuration in `params`. Set `options.mode`
to choose an approval mode. Keep the returned command IDs before awaiting
`reply`. Resume checks the session identity and history before setting
the approval mode. After any error, reconcile both commands before
dispatch. No new session is opened as a fallback.

Use `host.command(method, params)` for operations such as
`session/start`, `session/resume`, `turn/start` and `turn/steer`.
Keep its `commandId` before awaiting `reply`. Use the optional third
argument only for an explicitly reconciled command ID. The helper
makes one attempt. A failure can leave the outcome unknown.

Provide `options.events.notification(frame, proposal)` to inspect
notifications. For a proposal, review `proposal.request` including
the subject, arguments, choice scopes and current requirement.
Call `host.decide(proposal.ticket, { choiceId, scope, decision })`
only for a reviewed choice. A requirement update, resolution or
closed session retires the earlier ticket. The default pending limit
is 128. Change it with `options.pendingLimit`. On malformed or
excess pending input the helper clears all tickets and calls
`events.invalidApproval` if provided. Reconcile with the provider
before proceeding. Use `host.forget(sessionId)` on local detach.

Treat `host.info`, the raw `host.connection`, notifications, and
optional `serverRequest`, `protocolError`, `startupError` and
`commandError` callbacks as private. Direct SDK calls bypass the
helper's checks. Close the connection with `await host.close()`.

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

When loading a long v1 history, you can set a maximum idle interval.
With `sessions`, call `acp::native::Process::begin_with` with your
`Limits`, `acp::native::Deadline::LoadIdle` and a closure that calls
`client.open(Open::Load(id), &options)`. Set `Limits::timeout` to the
longest acceptable gap. Each decoded session update for that load renews
the interval. Other sessions and unrelated notifications do not extend
it. The byte limits cover the whole exchange. Keep reading until the
correlated response. A timeout retires the child.

`begin` keeps one budget for the request. Choose it for a fixed deadline.
With your own transport, pass each newly received event to
`client.is_load_progress(request_id, &event)` on that client to decide
whether to renew a timer. Decide separately whether a failed load
justifies offering a fresh session.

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
   key. The application selects which file and terminal methods to offer.
   Reject requests it cannot safely handle. No default grants apply.
8. Call `cancel` to interrupt a prompt. In v1 wait for its final reply.
   `close` detaches. `delete` requests permanent
   removal and requires separate application authorization.

Use `options` when the agent advertises setup options. Inspect the result,
then use `open_with` to send ordered initial settings and, independently,
`Instructions::Append` or `Instructions::Override`. An override requires
its own capability. Ordinary `open` supplies neither. The agent can still
apply workspace context and tool restrictions.

Use `Update::text_blocks()` for the original text and embedded text
resources in one update. Check the session, child identity and kind
before forwarding any content. Keep thoughts separate from answers.

### Configure a foreground ACP session

With `relay::Launch` or `runtime::Agent`, pass `acp_setup` a reviewed
`acp::Setup`. Start with `Setup::default()`. Add explicit native
`servers`, absolute `additional_directories` and ordered `settings`
as needed. To supply system text, call `setup.instructions` with
`Some(Instructions::Append(text))` or `Some(Instructions::Override(text))`.
No system text is added by default. The user message stays separate.

The foreground handshake uses ACP v1. The provider must support each
requested transport and session capability. A failed setup stops before
the user turn. The managed runtime carries the selection into a follow-up.
Use `Continuation::acp_setup` to replace it before loading the session.
Clearing a selection cannot erase settings a provider has already saved.

If an agent rejects session MCP configuration, check whether it accepts
client-supplied servers. If the server fails to start, check that server's
configuration. The raw client's `Event::mcp_failure` distinguishes known
cases without exposing private details. Keep the underlying error private.
Agent Kit never retries with the server list removed.

### Ask for several values on one ACP request

On `elicitation/create`, verify the sending agent and session. Use
`Client::form(key, Some(session))` to inspect a supported live form.
Pass `None` only for a request without a session ID. An unsupported
schema or a URL still has its original request event.

Pass the validated request to `acp::form::questions` for a step-by-step
view. This also works with the request in a relayed form. Render each
question as untrusted text. Put its context below it, if present. A
missing heading lets you supply a localized step number. The field
schema includes the original values, labels and constraints. Use
`Question::selection_bounds()` to get the inclusive range of distinct
choices for an array. Check `required` separately before omitting a field.

Use `Companions::Separate` for independent inputs. `Companions::Group`
can combine an optional single choice and its optional free-text
field. When the user supplies custom text, send it under the companion
key in `other`. Keep the choice key for a listed value. Required and
multi-select fields stay separate.

Send one answer with `answer_form` on the client, operation or continuous
connection. Invalid content leaves the form open. An accepted answer or
a withdrawal consumes the key. Check for withdrawal while waiting.

### Review an ACP tool request

For a standard `session/request_permission`, inspect the full request
and fetch `client.permission(key, session)` from the original connection.
For a v1 operation use `op.permission(key)`. Handle vendor questions with
the provider's codec. Unsupported requests remain available as raw events.

- Use `option` to inspect the ID for an exact `acp::permission::Scope`.
  `preferred_allow` selects a one-time option first. Include
  `Scope::AllowAlways` only when you intend to allow persistence beyond
  the session. Never infer a duration from an option label.
- Pass the reviewed scope and ID to `decide_permission`, or pass `None`
  to cancel. The client returns a frame for your transport. A native
  `Connection` or `Operation` writes it for you. A stale or mismatched
  answer sends nothing. Discard the connection after an uncertain write.
- The foreground relay accepts only an unambiguous one-time approval.
  It includes the subject, raw input, locations and content in the
  proposal. A review too large for the relay is refused.

For the optional T3 registry policy, track `acp::permission::Call`
values from `Call::from_update` per connection, turn, session and tool ID.
Use `include` for later updates and the pending request's `call()`.
Discard the evidence on completion. After a gap, conflicting update
or unknown tool, require fresh review.

Choose `dispatch::t3::policy::acp::Policy` with the effective mode,
approval and sandbox settings, working directory and additional trusted
roots. Pass the combined call and independently verified operation to
`assess`. Use `command` for terminal creation. Reserve `hosted_mcp_tool`
for an authenticated tool confirmation under your own endpoint's access
controls. Always route questions to the user.

These are suggestions. The application still authorizes every action.
Folder checks use the local filesystem and reject ambiguous paths,
parent traversal and incomplete changes. Recheck at execution and use
OS isolation to enforce boundaries when files can change concurrently.

### Run a command for an ACP agent

Offer `{"terminal": true}` in the client capabilities of a v1
`initialize` only when you can supervise commands. Keep one
`acp::terminal::Host` per authorized session. Pass the connected client,
session ID, maximum number of unreleased terminals and per-terminal
output byte limit to `Host::new`. For private stdio connections use
`Connection::client()`. On Unix with `runtime`, choose
`Host::<runtime::CommandTask>` for local, noninteractive commands. To
use another supervisor, implement `acp::terminal::Job`.

1. Inspect `client.terminal_request(key)` and verify the session and
   action. For creation, review the command, ordered arguments, every
   environment entry and the resolved working directory against your
   approved roots and rules. Check the key again after a human wait.
2. Call `host.handle(client, key, launch)` with a callback that accepts
   only the reviewed launch. Return `Ok(None)` from the callback to deny.
   For an approved local launch choose an absolute executable and
   directory, use `env_clear` and set the allowed variables on a
   `std::process::Command`. Apply your sandbox before calling
   `CommandTask::spawn(command).map(Some)`. The task merges stdout
   and stderr, closes input and creates its own process group.
3. Send a returned value once with `client.reply(key, Ok(value))` or
   `connection.answer(key, Ok(value)).await`. A pending exit wait returns
   `Ok(None)` from `handle`. Keep reading other requests. Drive `host.poll()`
   between reads, including quiet intervals, then retry the wait while
   the key is pending. Reject invalid requests with a safe JSON-RPC error.
4. A kill keeps the command available for output and exit status. Release
   invalidates the ID and drops the job. Treat output as private, untrusted
   terminal data, including control sequences. Use `host.observed(id)` for
   a terminal embedded in a tool call before release. Drop the host on
   shutdown, failed delivery or loss of trust.

For tool updates that arrive after release, opt into `Host::with_limits`.
Set separate counts for running jobs, unreleased IDs and released
snapshots. Set the default output size, maximum per job and shared byte
limit. `acp::terminal::Limits::T3` offers 16 running jobs, 64 unreleased
IDs, 32 snapshots, a 4 MiB default, an 8 MiB maximum per job and 16 MiB
total per host. Under pressure, the host discards the oldest released
bytes first, then the oldest unreleased bytes, in command creation order.

Use `host.snapshot(session, id)` for private output. Release takes a final
nonblocking sample before dropping the job when snapshots are enabled.
A running job can have incomplete output and no exit status. To render a
tool update from this connection, call `host.project(client, update, render)`.
The callback receives each ID and optional snapshot. Return sanitized
text to replace a terminal in the display copy, or `None` to leave the
reference. The original update stays intact. `Host::new` retains no
snapshots after release.

### Handle a follow-up as a turn ends

Capture `client.steer_watch(session, primary_id)` or
`operation.steer_watch()` at the start of a steerable Antigravity, Kiro,
[OpenCode](opencode.md#steer-an-active-acp-turn) or fx prompt.
Keep it with that attempt. Check `watch.end()` again
before claiming a queued message for delivery.

- `Finished` means the original prompt ended normally. Leave **unsent**
  input in the queue until you record completion. You can then start
  a separate turn with the same input.
- `Stopped` includes a local stop, even when a normal reply arrives
  later. Respect the stop. For `Other`, inspect the provider reply.
- `None` gives no evidence of completion. Check the provider's readiness
  rules before steering. Reconcile any interrupted connection.

Never use this signal to resend input already written. Correlate every
steer's own receipt. The kit does not queue or resend messages for you.

On a continuous v1 connection, `client.pending_prompts()` lists the
request ID and session of every outstanding prompt. When a provider
supports concurrent sessions, a host can rewind its own history and
open a fresh session for the edit. Keep servicing the old session's
commands and reading its replies until they settle. Keep the two
sessions' permissions and output separate. A v2 prompt receipt can
precede the end of foreground work.

### Use Antigravity extensions

Choose `acp::native::Provider::Antigravity` with a host-configured
command to append only `acp`. After a v1 handshake, inspect
`Client::agent_info`, `auth_methods` and `antigravity_capabilities`.
If `antigravity_login` returns `Login::OfferGoogle`, review Google's
offered sign-in method before calling `authenticate`. Agent Kit never
changes accounts on its own.

Pass an `acp::antigravity::Setup` to `open_antigravity`. The default
adds no system text. Set `append` only if the agent advertises support.
Use `antigravity::mcp::profile` with reviewed documents to identify
enabled servers. Pass the names to `profile_servers` to avoid registering
them twice. On 1.5.26 or newer, `eager` selects servers from the remaining
client list. If a runtime omits MCP capabilities, enable
`allow_unadvertised_http` only after independently verifying support.
This setting applies to one session request. Pass a fresh native state
snapshot to `mcp::observe` to distinguish pending, ready, failed and
administratively disabled servers. Choose your own timeout and failure
handling before sending a prompt.

Parse `configOptions` with `antigravity::model::Options::parse`.
Use `Selector::bind` to send a saved model even when the server
lists it as current. A legacy combined ID can still be sent with an
explicit allowance for an unlisted model. `family` looks up the
closest listed name for display. Refresh the thinking choices after
the server confirms the model.

To apply a catalog thinking level, call `DefaultLevel::remember` with
an empty slot during discovery. Keep one slot per instance and model in
private storage. Restoring the serialized slot preserves that choice
when a later session opens at a different level. Use `Options::bind_level`
with the refreshed menu after the model change. Pass a picked level or
`None` to return to the stored default. Send a returned request and
wait for its reply before starting the turn, including for a title.
A combined legacy ID or a missing catalog choice needs no default write.

For a steerable turn on 1.5.0 or newer, use `prompt_antigravity`.
Keep its request ID. Wait for `can_steer_antigravity` to confirm
activity before using `steer_antigravity` with that ID. For the native
process, use `Operation::steer_antigravity`. Follow-ups have their own
response IDs. Continue reading after each reply until `complete()`
returns true. Stop disables steering even if late events arrive.
Ordinary `prompt` requests remain exclusive.

For incoming `session/request_permission` params, call
`antigravity::permission::Request::parse` with the bound session.
Use `answer` for a question. Exact IDs take precedence over unique
labels. For an approval, inspect the native scopes and warnings. Use
`decide` only with an approved ID and matching scope. Send the result
on the original request key while it remains pending.

On the built-in foreground integration, enable
`Launch::antigravity_questions` to receive single-choice forms.
Without this option, the relay refuses these questions. Tool approvals
remain one-time decisions. Discard answers after withdrawal.

### Prepare attachments for Antigravity

Use a fresh `acp::antigravity::attachments::Batch` for each turn.
Pass the initialized client or `Process::client()` and your decoded
byte limits. The optional defaults allow 10 MiB per image, 20 MiB per
audio file and 1 MiB per text file. Images and audio share 30 MiB.
The total allowance of 50 MiB also counts text and linked PDFs.

Resolve each approved file in the selected environment. Supply its
name, size, MIME type, kind and URI to `Batch::admit`. The callback
returns a bounded snapshot of the same file. Check identity and size
before returning bytes. The reader is skipped for a PDF link, a
folded paste or unsupported content. Pass each `Decision::Block` to
`Content::Block` in your chosen order. For `Decision::Skipped`,
decide whether to share a path, omit the file or stop. Nothing is
added to the user text.

The default wire limit is 1 MiB including the newline. For larger
prompts, set `Client::set_prompt_limit(Some(bytes))` before preparing
the request. Allow room for JSON and base64. The setting persists on
that connection until changed. Pass `None` to reset it. Incoming
messages, answers to the agent and other commands retain their limits.

### Use Kiro V3 controls

Choose `Provider::Kiro` for the V3 ACP process. For exact control over
the authentication arguments, pass your full command to `Process::spawn`.
To run approved native hooks, merge `acp::kiro::hooks()` into the client
capabilities' `_meta` before initialization. No hooks are enabled by default.

Call `Client::prompt_kiro` to allow a text follow-up with `steer_kiro`.
The native process also offers `Operation::steer_kiro`. Keep the request
ID and read every reply. Check `kiro::Queued::from_reply` for acceptance
and `Queued::injected` for delivery. An acknowledgement alone does not
show that the model saw the follow-up. Decide separately how to handle
attachments. Use `kiro::Activity` from session setup onward. During a
prompt, it distinguishes startup work from output that indicates the
turn has started. Kiro may miss an early cancellation. Bound your wait
for activity before cancelling.

Save `kiro::Boundary::assigned` with the source session and request.
Call `fork_kiro` to copy through the corresponding reply. A peer that
only supports a full copy cannot honor this request. For compaction
use `compact_kiro`, then check `kiro::compacted` against the request ID.

Pass a native permission request to `kiro::review::Review::parse`.
Review the original proposal, file list, capability and resource.
`once` returns no answer if only persistent approval is available.
Check the scope of a persistent choice with the operator before
returning its ID through `decide`. It can affect other sessions.

### Use fx with ACP v1

Give each active session its own `Provider::Fx` connection.
`Client::open_fx` accepts an explicit choice about loading profile MCP
servers, separate from the reviewed server list. Append instructions
only on creation with a supporting peer. fx keeps those instructions
when loading a session.

Use `acp::fx::settings::Catalog::parse` on the returned `configOptions`.
Save `current()` if you might restore the selection. Set only the
`Target` fields you want to change. `split` recognizes a provider
prefix only if it appears in the provider choices. Resolve any project
default in the application. Use `Model::Custom` only when you approve an
unlisted ID. `Speed::Ultrafast` requests a potentially higher-priced
tier. Check the provider response to confirm which tier served the turn.

Call `Catalog::next` once and send the resulting frame if present.
Wait for the reply and rebuild the catalog with fresh options before
each subsequent change. Changing providers can replace the model list.
Stop if a write fails or makes no progress. Restoring the previous
selection is a separate, explicit operation.

Pass the current session's `modes` object and a reviewed mode to
`Client::mode_fx`. This writes the choice even when fx already
reports the requested mode. It can change the default in the user's
profile. Automatic review accepts either advertised ID, preferring
`auto` over the earlier `code`. No mode implies consent to a tool
request in Agent Kit.

Start with `Client::prompt_fx`. Use `Client::steer_fx` or
`Operation::steer_fx` only on that prompt. Check `fx::receipt` with
the follow-up request ID. Absorption, a dropped message, refusal
and unknown delivery need separate decisions. Drain every reply
even on cancellation. When a stop should also end child work,
close the session and supervise the process. Between turns use
`usage_fx` for advertised allowance data or `command_fx` with the
session's current command list for a reviewed compact or rename.

`fx::children::Child::begin` takes a subagent tool call. Feed updates
through `observe` and call `settle` after the parent prompt finishes.
A sent message can still be waiting for a report. Output may be a
clipped prefix and is always untrusted. The call ID identifies a
task in the parent session. It provides no child session authority.

### Preview ACP v2

With `sessions`, use `acp::native::Process::spawn(command)?` followed by
`into_connection(limits)?` for a continuous ACP v1 or v2 stream. Pass
one builder per request, for example
`let id = connection.request(|c| c.initialize_v2(&info, capabilities)).await?;`.
Read `connection.next().await?` through the matching reply and keep
processing updates and host requests. Match replies by ID across sessions.
Use `next_within` for a short observation window. A quiet window preserves
the pipe. Cancelling a read or write retires it.

Use `pending`, `wait_for_input` and `answer` with a live request key.
Waiting for a person suspends the connection's execution timer. The
output budget still applies to the entire connection. Use separate
connections for independent deadlines. After `cancel(session)`, keep
reading until the provider reports the outcome. Settle outstanding
work and close sessions before `shutdown`.

If a short-lived client can disconnect during cleanup, use
`Connection::retire` on a dedicated adapter. Record the intent and
check ownership in your supervisor first. Pass `Some(session_id)` to
request `session/close` before shutdown, or `None` to close the process
only. Supply a finite timeout and an async callback to save the result.
Separate the provider's close receipt from the process exit. A refused
or unconfirmed close may need reconciliation even when the process exits.

Admission takes the idle connection immediately. Dropping the returned
waiter leaves cleanup and the callback running on the current Tokio
runtime. Keep the supervisor and its runtime alive until the callback
finishes. Recheck the session generation before changing stored state.
Use `wait().await` to observe a failed write, or report it from the
callback when the client may leave early. Use ordinary requests for
closing individual sessions on a shared, continuing connection.

Use `initialize_v2` instead of `initialize` and check `version()`. A v1
fallback uses the v1 protocol. Reconnect with a v1 handshake to advertise
v1-only client capabilities. In v2, `Open::Load` requests resume with
replay from the start. Watch for `replay_complete`. Use `configure` for
model and mode changes. Terminal authentication stays with the host.

The negotiated identity and login methods are available from `agent_info`
and `auth_methods`. Use `probe(Probe::Session(id))` for advertised session
status and `Probe::Auth`, `Probe::Providers` or `Probe::Quota` for the
corresponding v2 capabilities. Keep these raw results private. Handle
subsequent notifications separately. A probe does not settle work.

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

## Choose a Pi model and thinking level

Use `pi::models::Controls` with an idle `pi::Client`. Keep the same
private connection throughout discovery and selection.

1. Call `Controls::open` with the expected session ID, or `None` to
   discover it. Send the returned request with `pi::line`.
2. Pass each record to the controls' `receive`. Write each
   `Progress::Send` on the same pipe. Handle `Other` events, including
   authorized dialog responses through `answer`. Keep the raw frames
   private. Model definitions can contain endpoint credentials.
3. At `Ready`, review `menu()`. Check the native session ID and current
   model. Use both provider and model ID to choose an advertised model
   with `select`. Send the returned state check and repeat step 2.
4. Review the refreshed levels for that model. To set one, call `think`
   and drive its requests through `Ready` again. The controls read back
   the effective level and reject an unexpected substitution.

Drop the controls after the last reply to use the client for a prompt.
After a refusal or unexpected state, reconcile the actual settings
before trying again. A change may have taken effect before an error.
Discard the connection after a protocol error or uncertain delivery.

## Set a Pi service tier

Inspect `Model::tiers` with `pi::tiers::Preset::Advertised`. For the
Anthropic Messages API, `Preset::AnthropicFast` also offers Fast on
Claude Fable 5.2, Mythos 5.2 and Opus 5.5 when the provider has no tier
list. Check account support and cost before choosing a tier.

Use `Model::tier` with the chosen preset and ID. Standard returns
`None` and leaves the endpoint default in effect. For a direct request,
merge the selected `patch()` into that model's payload. Fast on the
Messages API sets `speed`. Other tiers set `service_tier`.

For a Pi child, opt into `pi::tiers::Extension` before launch. Create
it with `new` in an approved absolute temporary directory and call
`attach` on the command or load its `path` as a Pi extension. Keep one
handle per child. Between turns call `set(selection.as_ref())` to apply
a selection or `set(None)` to clear it. A failed update leaves the
previous choice active. The hook checks the provider, model ID, API
and any model named in the request. It leaves a different target alone.
Clear the choice when changing accounts or sessions. Drop the handle
after stopping the child to remove the private files.

## Refresh a Pi conversation

With `relay`, create a `pi::history::Log` for one authorized client and
native session. Supply `dispatch::history::Limits`. Each `refresh` starts
with an idle session check. Write the first request and drive the
returned refresh through `receive`, writing each `pi::Progress::Send`
and handling `Other` events on the same connection.

At `Ready`, use `transcript` for a reviewable view of the selected
branch. A branch with no visible user message returns `Error::Empty`.
Refresh after a branch change even when no messages were added. Pi
can select an earlier branch while the append cursor stays at the end
of the log. Record and byte limits apply across refreshes. RPC byte
limits count compact JSON entries. The message limit applies to the
visible transcript.

The log keeps the previous branch on a failed refresh. If history was
rewritten, the process restarted or the session changed, verify the
source and start a fresh log. Review the transcript before importing
portable records. No continuation or fork is created by a read.

## Match a Pi turn to a branch

After a successful log refresh, call `Log::branch` with a function that
parses the provider's timestamps into Unix milliseconds. Return `None`
when parsing fails or when you only want to use native entry IDs.

Use `pi::history::checkpoints` to describe the complete set of turns on
one thread. Mark a turn `Absent` only when it created no entry. Mark a
missing capture `Uncaptured`. Supply the session file when known.

- `Branch::select` takes `Keep::All`, `Keep::Through(ordinal)` or
  `Keep::Inherited { created }`. It finds the first discarded user
  entry in the selected session. For an uncaptured turn it searches
  the active branch by time. Use that fallback only for shared clocks.
- `Branch::retained` starts with a known user entry and includes later
  messages steered into the same turn before it completed.

Inspect the retained head and the first excluded ID with `Cut::head`
and `before`. Use `choice` on the reviewed native fork menu. A missing
required choice stops selection. After reopening the destination, call
`matches` on its refreshed branch to compare all non-label entry IDs
and user boundaries in order. Pi can reissue labels. Verify account, file, workspace and
content separately. The comparison alone grants no authority to resume.

### Rewind an attached Pi conversation

To edit a previous prompt, pass a cut that excludes it, a reviewed
fork menu and history limits to `pi::sessions::Rollback::begin`. Use
the same private client that loaded the persisted branch. Review the
native directory and extension policy before allowing the fork.

Drive `receive` with every frame in order. Write each returned command
once and process notifications and dialogs before reading further.
The operation rechecks the source branch, session and fork text, then
reads the selected branch and identity back from Pi. A cancelled fork
must still name the original branch.

At `Ready`, drain any earlier events in your host. Call `finish` under
your thread lock and check that this request still owns the turn, no
stop was requested and both files are authorized. Commit the resulting
identity and log together. Keep any fork draft for review. Refresh model
and tool settings for the new session. After an error with `uncertain()`
set, close the connection and reconcile native files before retrying.

## Change the active Pi session

Use `pi::sessions` on an idle private client. Read the current
`Identity` from the data of a successful `get_state` reply. Review the
operation and authorize any destination in that account and workspace.
A session file can name a different working directory. Pi may run
extensions when it opens the session.

- `Action::Fork` takes a user message selected from `choices` using
  the data of a `get_fork_messages` reply. Confirm the branch, native
  entry ID and text. The new conversation starts before that message.
- `Action::Clone` includes the selected entry. Supply the current
  `pi::history::Log::leaf` after refreshing the conversation.
- `Action::Resume` needs a verified session ID and approved absolute
  session file. `Action::Fresh` requests a new conversation.

Call `Transition::begin` with the reviewed source identity and action.
Write the returned check and drive `receive` on the same process. Write
each `Progress::Send` once. Handle interleaved events through `Other`.
At `Ready`, call `finish`. A confirmed cancellation keeps the original
session. On a change, bind a new log to the returned identity. Review any
fork draft separately before sending. After an error, check `uncertain`
and reconcile possible changes before retrying. The native commands
cannot lock a selection against concurrent extension activity.

## Fork a Pi conversation into another workspace

With `relay` and `sessions`, use `pi::sessions::copy::create` to keep
the source session open. Authorize the source file and keep writers
idle during the copy. Supply a trusted command with the destination
working directory, credentials and environment. Use absolute physical
paths and a new, empty private directory for the copied session files.
Pass a positive timeout and byte limits.

Choose `copy::Preset::Minimal` to turn off tools and extensions for
the copy or `Configured` to keep your own options. The separate child
receives the RPC mode, session directory and source file. Any interactive
question interrupts the operation without a reply.

Pass `None` for a full copy. To branch before a user message, pass its
reviewed `Choice`. The child makes the full copy first, then verifies the
message and forks on that copy. Only adopt a confirmed `Outcome::Changed`.
Keep the parent file for the branch and decide separately whether to send
the draft. Pi may defer saving an empty branch. A missing file, a changed
source or an unexpected session, parent or working directory fails the
operation. After any error or cancellation, inspect the private directory
before cleanup or retry. Agent Kit never deletes these session files.

## Import native conversations

With `relay`, use `dispatch::history` to review Claude Code, Codex or Pi
JSON Lines. Use synthetic or explicitly authorized input. Treat recorded
paths, titles, session IDs and text as private, untrusted data. A recorded
working directory gives no permission to read files there.

1. Call `scan::discover` on an absolute transcript directory inside a
   trusted profile. Use the Claude Code `projects` directory or the Codex
   or Pi `sessions` directory. Assign a distinct instance ID per account,
   host and profile. Inspect `skipped` and `truncated` before offering a
   selection. A catalog contains private metadata and no message bodies.
2. Use `Catalog::select` with a file count, total byte budget and a predicate
   covering the project, time range and keys you already imported. It reserves
   bytes on disk before reading. Keep keys after successful imports and track skipped
   files separately so a bad file cannot keep taking the next slot.
3. Call `Candidate::read` only for approved files. Revisit discovery on
   `Error::Changed`. The file checks rely on a private directory protected
   from untrusted writers. They do not authenticate the recorded content.
4. A Codex `missing_base` means you have a suffix. To reconstruct a fork
   or rewind, look for approved earlier candidates in `superseded` or
   discover a separate archive under the same profile. Call
   `read_with_bases` with those candidates in oldest-first order. Budget
   the inherited bytes separately when planning a pass. Each read checks
   the complete chain against the supplied limits.
5. Review `messages` and `omitted`. The reader keeps the first user request
   and recent text, including any inline context recorded as text. Tool
   blocks, image payloads and private reasoning blocks are excluded.
   Use `Thread::import(transcript.into_records())` for approved messages.
   This starts a portable thread with one record per message. Reauthorize
   any native session separately.

For Claude Code, inspect `Transcript::context` before converting to
portable records. It contains the latest usable reply size or the last
compaction boundary, even if that reply contains only a tool call.
Use `imported_usage` for a repeat scan of the same session and model.
Supply a verified cache expiry when available. Once the host has run
that thread, keep its own measurements. A compaction without a resulting
size clears the old count. Check for known usage before offering
compaction on return.

For a stream you already own, call `history::read` with a buffered reader.
The optional fallback ID is for Claude Code and Pi. Codex needs a session
ID from its metadata. Limit resources separately for any decoder you supply.

The default reader accepts 4 GiB of input, 100,000 records, 32 MiB per
record and 32 MiB of retained text and metadata. It returns up to 200
messages. Choose smaller `Limits` for constrained hosts. No history is
saved, attached to prompts or sent to providers by the importer.

### Codex archives and project moves

Codex can record setup context as a user message before the first
request. Use `history::codex_request_text` on user text for a preview
after recognized leading context. It borrows the remaining text,
including any markup inside the request. A setup-only block gives
`None`. The transcript retains its original messages. Review them before
sharing, since users can also type or quote provider markup.

Enable `history-zstd` for Codex `.jsonl.zst` files. Discovery reports
unsupported archives as `Error::Encoding`. Full reads verify the compressed
stream, including any checksums. The decoder accepts concatenated frames
and limits its window to 32 MiB. Rewind offsets count decoded bytes. A
prefix read only checks the requested history and can leave later frames
unread.

Use one `scan::Budget { stored, decoded }` across a batch. Call its
`read(candidate, limits)` or `read_with_bases(candidate, ancestors, limits)`
for each selection. The remaining counters include buffered reads and
failed attempts. Per-conversation `Limits::bytes` also caps each counter
across the whole chain. Stop on exhaustion and start another pass later.

Create `scan::CodexIndex::new(home, instance)` with an absolute path to
an authorized private Codex home and the same instance ID as discovery.
Choose each metadata source separately. A failed refresh clears that
source. Titles, roots and project suggestions are untrusted.

- Use `read_titles(1_048_576)` to read recent renames from
  `session_index.jsonl`. Look up `title(candidate.key())` before falling
  back to the transcript title.
- With `history-sqlite`, call `read_projects(100_000, 33_554_432)` to
  bound rows and total ID and path bytes from `state_5.sqlite`.
- For scratch conversations without a project, `read_desktop(33_554_432)`
  reads local assignments from `.codex-global-state.sqlite` with the same
  feature. Only when that file is absent can it use
  `.codex-global-state.json`, which also works with `relay` alone.
  The byte limit covers both settings together or the entire JSON file.
- Inspect `roots(candidate.key())` in order or call
  `project(candidate, is_movable_scratch)`. Supply your own predicate to
  exclude application-owned paths. A suggestion leaves the recorded
  directory unchanged and grants no access to any project.

Both optional features enable `relay` and are included in `full`. Each
builds a native library and needs a C toolchain.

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

### Refresh an offline page after leaving a thread

Enable `workflow-sqlite` for `dispatch::journal::offline`. Open a `Cache`
with the private tenant's `Shared` store, the authorized binding, thread ID
and a byte limit. Reserve `agent-kit/resume/v1/` in shared state. Keep one
handle for the thread on this client and recheck access before every read
and write. Persist only an approved projection and its pagination metadata.

1. Set `View::Reading` before attaching a reader. When the last reader
   leaves, set `View::Saving` and call `save` with its bounded page.
   A successful save enters `Closed`. If the application retains earlier
   pages in memory, set `Expanded` to avoid replacing them.
2. When a turn finishes in the background, pass the server's pagination
   capability to `background`. Skip active readers and unpaged servers.
   On `WaitForSave`, call again after the closing save. Only `Fetch`
   calls for a bounded snapshot read. Do not subscribe to the thread.
3. Enforce the size limit in your transport. Bind the reply to the exact
   request and pass the permit and page to `finish`. Drop the permit on
   failure or cancellation. Keep the event log ID and sequence together
   when resuming. Another client may have saved a newer page first.

`retained` offers only a committed page and returns none while the host
retains expanded history. A failed write cannot advance the cursor. Call
`delete` to invalidate the stored generation, then discard all handles on
deletion or revocation. Reopen only after confirming access again.

### Recover after an event stream fails

Keep the last committed active record from `snapshot().interrupted`.
If event ingestion fails, lock the thread and verify the original
provider turn. Call `Thread::stream_failed` with that record and its
binding in `journal::stream::Root`. For each write attempt load a
fresh bounded `Projection` of saved steps, nodes and assistant message
flags. Keep any buffered text out of the read.

Give the read result to `Failure::commit` to save the failed run, journal and
step changes in one transaction. Match the original revisions, item
and node IDs and any linked message before updating existing rows.
The changes interrupt open replies, reasoning and compaction in that
provider turn. A separate compaction node needs both its node and native
IDs to match. Shared nodes stay untouched. Stop streaming the linked
messages without editing their text. The journal retains the saved prefix.

The diagnostic callback runs once if the read fails. The write then
receives `None` for the changes. Settle the run and flag its timeline
for reconciliation. Retry a rejected write on the same ticket.
Reconcile an uncertain commit first. Stop or retire the provider
separately and never reuse a continuation from this attempt.

### Select context

For a restart or fork, `handoff(budget, request_cost, cost)` reserves the
new input first. Include attachment costs in that reservation. The callback
can exclude any record with `None`. The selection prioritizes the first
record if admitted and a recent suffix. Render only approved message fields.
The host chooses how to send them. Native session IDs and attachment bodies
are never added to the transcript automatically.

For T3 sizing, use `dispatch::t3::handoff::budget`. Bind `Occupancy`
to the current native session. Call `after_compaction` with the latest
completed user run in that session and the ID of the run that supplied
the reading. A bare `/compact` with no attachments clears an older count
for budgeting while keeping the window limits. Use `select` when switching
models or sessions. Pass the resulting observation and your fallback
estimate to `Request::history_bytes` for the history allowance after
the new message, attachments and working space. Count only authorized
inputs. The application still chooses the history and its rendering.

Use `dispatch::context::select` for a handoff with comments or captured text.
Pass a retained window from `before`, an optional interrupted record, a
`Budget`, an approval callback for each entry and a lookup for each selected
user message. Bind the lookup to the source thread and revision. Supply
only reviewed text from linked comments, annotations, picked elements or
terminal excerpts. Keep raw tool state, attachment bodies and credentials
out of the lookup.

Reserve the entire new prompt and attachments in `request`. Set `available`
to the usable UTF-8 payload capacity after allowing for model, framing and
tool overhead. The selector keeps the first admitted conversational message
and recent messages first. It adds comments before excerpts, then fits
activity. Each passage reports missing comments or shortened captures.
The application renders these fields and chooses the destination roles.
Use `refit` when the destination has less room. A later increase in allowance
cannot recover text excluded from the selection.

For conversations with scheduled or agent-generated prompts, opt into
`dispatch::context::select_instructions`. Return `None` to exclude a
message. For approved user-role messages, classify typed instructions as
`Instruction::User`, automated briefs as `Automated` and other input such
as a usage-limit resume as `History`. Use trusted sender and scheduling
records for this choice. Other roles keep their own priority.

The latest direct instruction gets first choice. If a newer automated
prompt competes for space, the original direct instruction also takes
priority over that prompt. An automation-only conversation can retain
both its original brief and its latest instruction. The selector keeps
the messages chronological and reapplies the same preferences on
`refit`. Supply a bounded source window.

For omitted items, use `Thread::read_message` with a returned location,
a byte offset starting at zero and a byte limit. Recheck thread revision
and access on every read. Continue with `next_offset` until it is absent.
Resolve references into an interrupted record separately in your host.

Use `fork` to branch without a native session or a workspace checkpoint.
`rewind` returns detached records. A checkpoint is an opaque reference to
the host's snapshot. Restore files separately. `compact` forgets old records
or replaces them with a summary you supply. The host owns retention limits.

For selective undo, use `dispatch::workspace::Changes::between` with two
host snapshots. Use canonical paths and immutable object identities that
cover contents and modes. `restore` refuses a changed selection before
calling the host. Recheck every expected version atomically at commit.

### Prepare the first input after a provider switch

Use `dispatch::context::input::Prepared` when sending authorized history
and fresh input together. Supply all framing yourself, including the
separator after the history. Keep attachment bodies separate.

- Use `render` for mixed content. The skill lookup or rewrite callback
  receives only `Part::Typed` spans. Use `Part::Literal` for excerpts
  and quoted replies. For providers that scan quotes for dollar-prefixed
  skills, you can explicitly call `quote_skills` on the quoted display
  text. This inserts a word joiner after the dollar sign for names you
  recognize. Keep original IDs and stored text intact.
- Use `draft` for a new message. To allow a standalone command, supply
  an approved menu and a live list for the same provider and workspace.
  Read `Commands::acp` from a matching session update, `Commands::pi`
  from successful `get_commands` data, or `Commands::new` from your own
  source. Discard stale lists. Pass `None` for joined or automatic input.
  A grouped command such as `/git/hello WORLD` requires both lists and
  no new attachments. Otherwise the prepared text includes the history.
- When `deferred()` is true, send only the command. Keep history and
  its files for the next ordinary prompt. Record delivery only after
  confirmed acceptance. A pending handoff with only files uses `Some("")`.

For Pi extensions that implement a one-shot history boundary, opt into
`pi::Client::inline_prompt` on a trusted idle session. Supply the live
command list and your extension command name. A nonempty prefix requires
one unambiguous extension registration. Send the returned records together
in order. Verify the command was handled and reconcile both replies by ID.
The extension must consume the prefix and total UTF-16 lengths on the
next input only. Discard the client on uncertain delivery. Other Pi
sessions can use `Client::input` with the application-rendered text.

### Attach files to answers

Use `dispatch::answers::Form` with `relay` for one live request. Supply
the authenticated binding, thread and a unique request identity. Describe
each question using the exact option values and whether it allows custom
input. On multi-select questions, set `minimum` and `maximum` to optional
positive choice counts. Exceeding the maximum leaves the previous draft
intact. Attachments do not count as choices.

Use `Limits::t3(false)` for ordinary uploads or select the larger
direct limit only after verifying transport support. Set the count to
zero for a peer without attachment support.

1. Use `set` for text or choices. Call `begin` before each upload, keep
   the ticket, then `finish` with a private storage handle. Use `uploads`
   to show the files for that question and `remove` to cancel one. Pending
   uploads share the count and image budgets. Enforce actual limits at
   the server too.
2. Call `submit` with a fresh owner lookup and a file inspector. Verify
   each destination, identity, kind, size and any extracted text under
   the same lock as the handoff. A failed review leaves the draft open.
   Use `withdraw` for a closed or revoked request.
3. `Submission::answers` preserves the original values. Render your own
   references using `files`, or call `t3()` to append quoted provider
   paths. Send the result through the original provider request after
   its own schema and permission checks. An uncertain write needs
   reconciliation before another attempt.
4. Retain the storage handles with submitted history. Release them on
   deletion or when rewinding past the answer. The host owns durable
   storage, extraction, upload transport and cleanup after a crash.

### Request a private value

Use `dispatch::secrets` with `relay`. Keep one `Request` in host memory
per authorized turn item. Create it with the project, thread, item and
current run. Show the user the fields, purpose and delivery mode before
accepting an answer. Provide a fresh owner snapshot for each operation.

- Use `Delivery::Private` for a host-only operation. Call `consume` once
  and pass the values directly to that operation. Only send the status
  back to the thread.
- Offer `Delivery::Files` only when the user agrees that the agent can
  read each value. Supply a private absolute directory to `files` and
  retain the returned handle. Verify `paths` at handoff. A missing
  optional field gets no file. For a separately approved paste,
  `Files::pasted` accepts up to 4096 UTF-16 units.
- Set the question and answer deadlines on one host clock. Sweep with
  `status`, call `cancel` when the run ends, and use `restart` to pass
  outstanding decisions to restart admission. Release file handles
  when access ends. The host owns durable storage and cleanup after
  process loss. Never serialize the answer into a transcript.

An application can implement `provider::Driver` for any store. Create
one `Cache` per authorization scope. Change the revision when access or
configuration changes. For a confirmed single-value answer, give
`answer_reference` a callback that reads the current owner and time.
It checks the run before and after the provider read.
Use `Mode::Probe` for a health check and `invalidate` to discard an
earlier result. Keep references private too.

For 1Password, `onepassword::read` prepares private batch templates
and direct arguments for the host's runner. Authorize each reference.
Use a trusted executable, a scoped environment and the shared deadline
for every call. Bound stdout and keep arguments, output and errors out
of logs. A timeout stops retries.

### Give a local agent a private context file

With `relay`, use `dispatch::context::files::Bundle` for a local investigation
or another task that needs a document. Choose an existing private folder
outside the workspace and give the reader access only to the approved
files. Use an absolute path without links. On Windows, set a private ACL
on the parent. Exclude other writers during preparation and handoff.

1. Assemble the facts the reader may see. For an investigation, you might
   include the client version, the last confirmed service state and the
   revision of an approved source checkout. Remove credentials and unrelated
   logs. Agent Kit does not inspect the machine or collect these facts.
2. Pass the parent, a combined byte limit and your text to `Bundle::prepare`.
   The callback receives the path of `context.md`. Return `Ok(None)` for
   context alone or `Ok(Some(text))` for a separate `prompt.md`. Both files
   preserve the supplied text. The combined limit is at most 16 MiB.
3. Use `verify()` immediately before handing the reader a path. It checks
   both documents, including their contents. The application decides how
   to present the link, what to send and whether to launch anything.
   Recheck any approval before sharing results externally.
4. Keep the bundle alive until the reader finishes. Dropping it tries to
   remove the original unchanged files and the empty directory. If a path
   changed, review it privately. For manual use, `keep()` verifies the
   bundle and transfers cleanup to you.

### Stop a turn that starts late

Keep the stop intent with the original launch. For example, a pending
archive still identifies its interrupted attempt in `archive_status().turn`.
Keep listening to that launch even when an application marks it stopped.

1. Create one `dispatch::interrupt::Watch` per attempt on the original
   connection. Use `Policy::default()` for one try or configure retries.
   `Policy::t3()` allows two further tries, each 15 seconds after refusal.
2. Call `prompt` with the definitive send outcome and `observe` with the
   first root turn's identity. Either may arrive first. Route child events
   elsewhere. A refused prompt never authorizes an interrupt.
3. Under the same lock as the stop and turn update, call `claim`. Recheck
   ownership, the current binding and the exact turn in the callback.
   Return `None` for a live owner or stale target. For a revoked launch
   use `Reason::Superseded` or a recorded `Reason::Stop`. Request a
   runtime restart only when stopping all users of that runtime is safe.
4. Send the claimed interrupt immediately. Retain its request and call
   `resolve` with the observed outcome. Retry only a definite refusal,
   rechecking ownership when `Status::RetryAt` comes due. Reconcile
   uncertain delivery separately. An acknowledgement alone leaves the
   original turn open. Wait for its terminal event and any cleanup before
   confirming an archive.

For Codex, use `codex::threads::interrupt::started` with the original
`turn/start` frame and its successful response. Pass buffered and new
notifications to `completed` before claiming. Use `Pending::new` with the
claim and a fresh request ID, send its `frame()` once and use `receive` for
the response. A terminal event retires the claim even if the reply comes
later. Discard the watch on connection loss and reconcile native state
before resuming work.

### Review guest messages

Use `dispatch::guest` with one `Thread`. The application authenticates the
browser, issues any external link, controls access and drives expiry.
Keep all Rust handles on the server. Serialize decisions under the same
lock you use for dispatch. Use the current monotonic time at each step.

1. Call `invite_guest` with your limits. `Limits::t3` accepts your text
   and pending message limits and starts with 24 hours, four files,
   10 MiB per message and 20 MiB across pending files. Change any field
   before creating the invitation.
2. Call `claim_guest` once and bind the resulting `Browser` to the
   authenticated browser across reconnects. Use `guest_entries` for
   messages and activity starting at a selected turn. Review and redact
   text before delivery. Keep other operations private, including files,
   diffs, provider settings and approval controls.
3. Bound uploads as they arrive. Pass the remaining bytes to `File::read`
   outside the lock. Treat filenames, media types and bytes as untrusted.
   Submit the finished `Message` with `submit_guest`. The thread checks
   actual sizes again and keeps the request separate from the draft queue.
   For T3 uploads use `Limits::t3(12_000, 3)`, `File::read_t3` and
   `Message::t3`. They clean display names, reject empty uploads, check
   PNG, JPEG, GIF and WebP headers and limit trimmed text to 4,000 UTF-16
   units. Validate image contents separately before rendering.
4. Show `guest_requests` to the owner. On approval, supply one reviewed
   attachment per file to `approve_guest` in the same order. It queues
   the original text once. Dispatch with current permissions. Release
   any host-staged files if approval fails. Use `dismiss_guest` to discard
   a request.
5. Use `pause_guest` while sharing is disabled. Check `guest_status` on
   the expiry timer even for idle threads. Call `revoke_guest` on unlink.
   Expiry, replacement, revocation and archive drop outstanding requests.
   Recovery and forks start without guest access.

### Archive a conversation

Use `dispatch::archive` when closing a local conversation. Inspect the
affected threads and authorize each one. Include a side chat only when
it should follow its parent. Give those threads the same new `Group`.

1. Under the host lock, choose `Request::Idle` to withdraw queued drafts
   on an idle thread or `Request::Stop(id)` for an exact starting or
   running turn. For an agent requesting its own archive, check for
   delegated work, pending results and background activity first.
   `Request::After(id)` also requires the latest settled attempt and
   empty queues, including guest requests. Check `guest_status` first
   to discard expired requests.
2. Call `Thread::begin_archive` with the group, request and optional
   schedule. Save the thread, schedule, withdrawn work and cleanup
   ticket together. Recheck `Thread::check_attempt` under that same lock
   immediately before any provider launch, restart or reply.
3. Revoke pending interactions and stop native work as needed. Inspect
   its outcome before `confirm_archive(ticket)`. Recover an outstanding
   ticket through `archive_status()` after a crash. A lost reply needs
   reconciliation. No step sends a native archive request.
4. Call `restore_archive` with the original group and matching schedule
   to reopen a confirmed thread. Start a fresh turn explicitly. Previously
   withdrawn messages remain with the host.

Save archives with a reader supporting version 2 of the journal and
schedule. Ordinary open threads and queues use version 1. Pending
steer offers, compaction and automation messages can require newer
schedule readers.

### Check files before rewinding a provider

If a rewind should also restore files, keep the original and final
checkpoint refs and commit IDs for each worktree. Authorize each
checkout and acquire the workspace locks. Use
`worktree::checkpoint::Plan::prepare` with the ordered targets, a
total path byte limit, a current exclusivity check and a bounded Git
reader per target. The reader runs at the repository root with lazy
fetching, external helpers and untrusted settings disabled. For a
conversation-only rewind, pass no targets.

Review `selections()` and current file versions before calling the
provider. The NUL-delimited paths are the differences between the
two saved trees. Reject unintended changes. Give Git only literal,
approved paths and skip empty selections. A changed ref, shared
checkout or index lock blocks the file-restoring operation.

Use `restores(Scope::Changed)` to prepare one worktree-only command
per nonempty selection. Run Git at the approved repository root for
that position with the returned arguments and exact stdin bytes.
Use `Scope::AllTracked` only after separately approving the entire
tracked tree, including local edits outside the selection. Both modes
disable submodule recursion for the command and leave the index alone.
Authorize each populated submodule separately with its own checkpoint.
These operations neither initialize missing checkouts nor clean
untracked files.

Call `validate` under the same locks just before rollback and again
before writing files. Compare current file versions at commit time.
Git or another editor can change the workspace between checks. If
the provider already rewound, persist that outcome and reconcile the
files before settling the queue.

### Pause queued work during a rewind

Use `dispatch::queue::Schedule` when drafts need to survive a restart
or wait behind a usage limit. Keep the raw thread queue empty. Choose
numeric routes for provider quota pools. Store each draft privately
under the ID returned by `enqueue(route)`. Save the queue
snapshot, draft changes and thread journal in one host transaction.
On restart recover the thread first, then use `Schedule::recover` with
the matching snapshot. Check ownership and reconcile interrupted work.

1. After settling a usage-limited turn, call `limited(&thread, turn, route)`.
   Automatic delivery waits. A confirmed reset can clear that gate with
   `reset_limit`. Inspect `limit()` and each item's `held()` separately.
2. Call `request_rewind(&thread, through)` before changing a checkpoint.
   Save its ID and the schedule before starting work. This pauses ready
   items if the rewind discards the limited turn. A newer request takes
   over the holds. Serialize native changes and reconcile any older
   operation before applying the latest one.
3. On success call `complete_rewind` with the matching request ID. This
   rewinds the thread and keeps the affected drafts paused. On confirmed
   failure call `fail_rewind`. This releases only that request's holds.
   An explicit `pause()` survives either result. Use `pending()` to
   reconcile uncertain outcomes after restart.
4. Use `submit` for new input ahead of paused follow-ups, `send_now`
   to prioritize an existing draft and release the queue, or `resume`
   to release it in place. To prioritize and release just one draft
   while preserving other holds and usage limits, use `send_one`.
   Use `move_before` for reordering without releasing any holds.
   During a limit rewind, new input and a switch to another route
   release the holds. Resume and priority sends to the limited route
   must wait.
5. Call `Schedule::begin` to authorize the selected route and resolve
   the private draft. It returns `None` during a rewind, usage limit
   or unresolved steer offer.
   Persist the claim before launching. Settle through `Thread::finish`.

### Keep drafts across native compaction

Use `dispatch::queue::compact` for a provider's own maintenance operation.
This does not change portable history or send any text. Choose the native
command and authorize the provider in your application.

1. With the thread idle, call `Schedule::request_compaction` with the
   trigger. Save the schedule, journal, native binding and returned
   attempt ID together before dispatch. Save new input with `enqueue`
   or `submit`. Both append during compaction.
2. Recover the matching thread and schedule together. Check
   `compaction()` against the native operation. If its outcome is unknown,
   leave it pending. After confirmed interruption, recheck permission to
   continue before calling `retry_compaction`. Persist the new attempt ID
   before sending. The original ID and trigger survive another restart.
   `Retry::SkipColdTimer` drops an expired or unconfirmed cache timer
   when no draft depends on it.
3. Call `pause()` on Stop and interrupt the provider separately. Once
   the operation ends, use `settle_compaction` with the current ID.
   Release requires `Outcome::Compacted`. For Codex, match the session
   and turn first and use `Outcome::codex` with the terminal receipt.
   On failure or cancellation, drafts wait for explicit release.
   A prior pause survives success.

For a client offering to compact before sending, call `compact_on_return`
before enqueuing its message. Use the latest settled turn's usage.
Pass `None` for a failed compaction or missing usage. Active or queued
work, a warm cache or token use below the selected threshold skips the
request. Continue with the original message. `Policy::t3()` selects
200,000 tokens and a two-minute lead for `window`. To schedule an idle
timer, check thread visibility, model and session, pending work and the
last completed user turn before scheduling and again before launching.
Only use a known cache expiry for the timer.

### Route a queued follow-up

To use the optional `dispatch::queue::routing` rules, pass your thread,
current phase and provider capabilities to `Schedule::route_for`. Use
`Schedule::route` for a preview based only on the supplied state. Classify
the message in your application. A native command waits for its own
turn. A goal change may require a restart. Unattended work only joins
a running turn when the selection matches and the input can arrive
without interrupting tools. Pass `Intent::Queue` to leave it queued.

When stopping, record the stop intent and call `Thread::begin_stop`
under the same lock before sending the native interrupt. A delayed
running status cannot reopen that attempt for replies. Queue new answers
with `enqueue`. Resolve earlier offers using their own receipts. After
the terminal event call `finish`, then deliver ready drafts on a new
turn. To also hold earlier drafts for explicit review, call `pause`
before appending new answers. Archive withdraws queued input for the host.

On `Route::Steer`, recheck the current attempt and permissions and call
`claim_steer` under your host lock. Save the claim before sending.
Use `Thread::record` only after confirming delivery. Do not resend an
unconfirmed write on restart. Call `pause` when recovering a queue
that needs explicit user approval before continuing.

If a refusal should return the message to its original position, use
`offer_steer` instead of `claim_steer`. Commit the schedule, receipt and
exact private draft revision together before delivery. Hide items with
`item.offer().is_some()` while preserving their positions. You can
reorder other drafts and offer more than one in the same turn.

For an explicit request to send a paused draft now, call `promote_steer`
with the current attempt and live phase. Check separately whether the
provider can start another turn. Choose `Fallback::Release` to prioritize
this one draft if the steer misses, or `Fallback::Preserve` to keep its
previous hold and position. When the provider has finished and the
attempt is still open, `Phase::Finishing` applies the fallback without
issuing a receipt. A later pause still wins.

Call `settle_steer` with the matching receipt and `Outcome::Delivered`
after confirming delivery. Use `Outcome::Declined` only for confirmed
non-delivery, including a turn that finished **before** the write.
After a lost reply or restart, resolve each outstanding receipt with
the provider. A new turn and rewind wait until reconciliation. Archive
returns outstanding offers with withdrawn drafts for cleanup.

Upgrade readers before enabling reservations. Queues with unresolved
offers require version 3, native compaction requires version 4 and
queued automation messages require version 5. The highest applicable
version wins. Ordinary and archived schedules use versions 1 and 2.

### Withdraw an obsolete automation message

With `relay`, use `dispatch::queue::wake` when an event or delegated
question can become obsolete before its turn starts.

1. Use `enqueue_wake` with `Source::Automation` or `Source::DelegatedQuestion`.
   Store the returned ticket with the private draft, trigger identities
   and queue snapshot.
2. Recheck each trigger under the host lock before dispatch. On restart
   match `Item::wake()` against the saved ticket.
3. When all triggers expire or the question closes, call
   `withdraw_wake` with the ticket, finished turns in creation order
   and the current time. Resolve any pending steer first. Commit the
   returned cancellation with the updated queue and private draft state.

Classify completed runs as `End::Executed` or `End::Silent` for invisible
maintenance. The cancellation shares the last visible execution's end
time, falling back to the supplied clock if none exists. `wake::latest`
keeps the executed result on a tie. For a draft the user cancels,
call `remove` and record `End::CancelledBeforeStart` with the actual time.

### Delegate work

For parallel work use `dispatch::Tasks`. Start with an authorized root
binding and set of grants. Use identifiers scoped to the actual resource,
such as a particular workspace. Authorize each child independently and
pass the approved subset to `delegate`. Use one thread per task. `stop`
marks a subtree and returns IDs for your supervisor to interrupt, children
first. Confirm shutdown before `finish` releases the task and returns the
parent to notify. Grant checks do not provide OS isolation.

Use `stop_with` when permissions may have changed. Check each task's
current authority in the callback, including children that send no
notifications. One refusal leaves all tasks unchanged. Recheck authority
under the relevant lock before each external interrupt.

Stopping a thread can leave drafts available for resume. To cancel a
delegation, use `Runs::cancellable(task)` on a fresh authorized snapshot.
Resolve each queued or held run to its own schedule and draft ID. Use
`Schedule::remove_many` per schedule within your transaction. If a draft
has an outstanding steer, reconcile it first. Avoid cancelling by session
ID alone. Another task can share that session. Check detached background
jobs separately.

To track a child without notifying its parent, use `delegate_with` and
`ParentUpdates::ObserveOnly`. The child remains in the parent's
`children()` and still receives a subtree stop. Use `recipient()` to
decide whether to forward a question or promise an automatic update.
Use `parent()` for ownership. Only call `request_updates(parent, child)`
after explicit authorization to start sending updates for that task.

For a message to a finished delegated child, authorize a new task with
its own grants. The optional `dispatch::t3::Followup::parent_updates`
maps authenticated user and parent messages to notifications. Other
local threads and linked senders get observation only. Classify linked
senders before comparing local IDs. A stopped group cannot be reopened
by admitting a child.

Call `Runs::settle` with the terminal run and a callback that prepares
reviewed output. It skips the callback for an observe-only child. Store
the returned `Settlement` in your task history after the update succeeds.
Its `queued` flag tells you whether to check the parent's inbox. Direct
`report` and `finish_with_result` calls refuse an observe-only child.

To retain a result until its parent can accept it, use `finish_with_result`
with text approved for that parent. It returns the parent ID. An inbox
holds up to 100 results and 256 KiB of text. If it fills, the child stays
attached. Drain a batch before trying to finish that child again.

1. Call `claim_results(parent, now)` with a host clock value. Check the
   destination, render the batch and retain its receipt.
2. Call `acknowledge` with `Accepted` only after confirming delivery. If
   the provider refused it, choose `RetryAt` in the same clock units or
   `Blocked` to wait for a readiness event. On an uncertain outcome, keep
   the receipt and reconcile the attempt before acknowledging it.
3. Call `parent_ready` with the held receipt when the parent starts a turn,
   background work finishes or a fresh probe finds the provider ready.
   A sibling completing with a result releases a hold automatically.
4. A live parent cannot finish until its results have been delivered.
   Stopping it invalidates outstanding receipts. Releasing a stopped parent
   discards its inbox.

Some providers acknowledge a steer while the parent is still busy.
When a provider distinguishes queue acceptance from reading, track the
parent with `begin_turn` and persist the offered batch before sending.
On confirmed queue acceptance, commit `wait_for_read(parent, turn, receipt)`
and keep the provider correlation key in your delivery log. An uncertain
write stays offered.

After a restart, reconcile each batch in `unread_results()` with that
log and the original provider. Use `confirm_read` with the same parent,
turn and receipt. Choose `Consumption::Read` only when the whole batch
was consumed. Choose `Consumption::Dropped` only when it was unread
and cannot still arrive. A dropped batch requires a fresh claim before
another send. While the outcome is unknown, the parent cannot end or
retry this turn. A disconnect alone leaves the batch unresolved.

If a parent requests a result through a separate status channel, first
authorize the read. Keep the child ID with the pending reply. Leave the
result queued after a cancelled, failed or uncertain delivery. Only after
the parent receives the successful answer, commit
`acknowledge_queued(parent, child)`. Use the parent's `queued_results()`
to refresh the queued notification or cancel it when empty. This preserves
an unresolved offer, which still needs its own receipt.

### Retry a rejected parent notification

If the provider confirms the prompt never arrived, call
`failed_delivery(parent, receipt, evidence, now, delays)` instead of
`acknowledge`. Use the same clock units for `now` and the retry delays.
Pass `PromptStart::FailedBeforeDelivery` for startup failure or
`DroppedOnInterrupt` for a confirmed dropped prompt. A timeout alone
leaves delivery uncertain. Keep the original offer for reconciliation.

Each result has its own count. For example, with delays of `[5, 30]`
seconds, a second failure of the first child and the first failure of a
new sibling share a 30-second delay. On the next transient failure only
the sibling can retry. Usage, permission and validation failures suspend
the affected results immediately. Background contention can wait for a
readiness signal even after exhausting the delays.

Check `delivery_failures()` before refreshing the notification. Suspended
items remain queued and count against the inbox limit. A normal claim
skips them. After correcting the cause and renewing authorization, call
`resume_delivery(parent, child)` to reset that result and release the
hold. A result read separately can still use `acknowledge_queued`.

For a continuation launch, `PromptStart::continuation_delay` takes the
number of immediately preceding failed starts in that chain and a
separate schedule. Only a confirmed pre-delivery failure can return a
delay. Check task eligibility and authorization again before relaunching.

## Choose a branch for an agent worktree

For a paged picker, create `worktree::branch::Pages` with a fresh search
identity. Include the environment, checkout, query and a request generation.
Pass that identity and the cursor used for the request to `push`. Start with
`None`, then follow `cursor()` until `finished()`. Bound the requests and
response sizes in your host. Supply each short name, its `Origin` and the
branch metadata you want to show. A remote with the same name cannot erase
a local branch's default status or the path where it's checked out.

Check again before checkout. Validate the chosen name with Git and read a
complete, successful `git for-each-ref --format=%(refname) refs/heads/`.
Pass the requested short name and untrimmed output lines to
`worktree::branch::local`. For example, a local `feature` blocks
`feature/login` and vice versa. Report the blocking name before fetching.
Repeat the check under your worktree lock. For an existing branch verify
its tip and occupancy separately. Git has the final say on creation.

## Collect Git context for an agent

Use `worktree::review::Review::pin` with the requested target and an
optional remote name. An explicit ref stays exact. For a branch, the
reader tries the selected remote-tracking branch, the local branch
and finally the short name. This keeps a tag from shadowing a branch.
Use `target()` for the resolved ref and `commits()` for the base and tip.

Supply a `ReadGit` callback bound to the same trusted repository for all
reads. Run the argument vector directly with a trusted Git executable.
Disable lazy fetching and object replacement, restrict helpers and
configuration, and enforce time and output limits in the reader. Report
absence only on exit 1 from the quiet revision lookup.

Pass `context` a byte allowance and up to 32 repository-relative template
paths in preference order. It reads the first existing regular template
from the pinned base, lists the commits and paths, and produces a patch
relative to the merge base. Treat all contents as untrusted. Your
application decides what to send to a writer and supplies the prompt.
Call `current` before acting on a response. Refresh the context if either
commit changed.

### Group changed files

Use `context.files()` to iterate the original path bytes. Keep the bytes
intact, even for a name with a leading tab or a trailing space. For
line counts without generating a patch, call `review.statistics` with
the same reader and a byte limit. Each entry in `statistics.files()`
has a path and either a pair of added and deleted line counts or
`None` for a binary file. Both views treat a rename as a deletion
and an addition.

Pass your own category function to `statistics.group`. Grouping preserves
the original evidence. Review which files are safe to share before sending
any content to an agent.

## Inspect a Git worktree before cleanup

Pass the verified administrative directory of the agent's worktree to
`worktree::operation`. For a linked checkout, use the result of
`git rev-parse --absolute-git-dir` in that checkout. Keep its identity
with the workspace record. Sibling checkouts have separate state.

A clean status can hide a paused rebase with local edits in an autostash.
If the probe finds an operation or fails, keep the worktree and check
Git before continuing. A missing checkout can still have a registration
with saved work. Recheck the registration before cleanup. The probe
doesn't lock Git, inspect file changes or authorize removal.

## Recover delegated work

For durable supervision, use `dispatch::TaskStore::create` with an absolute
file path under a private, trusted directory and a unique group name.
The file contains bindings, grants, reviewed result text and private
receipts. Use opaque identifiers. Keep credentials, prompts and native
continuations in their own stores. Scope access and retention to the group.

Use `store.update` for a change to the tree. The callback works on a
private copy. Perform external effects only after the update succeeds.
For example, claim results inside the update, return the receipt, then read
`store.tasks().get(parent)` and its `offered()` batch to render and send.
Use the receipt's `key()` to correlate the send with your delivery log.
An update replaces the entire snapshot, up to 16 MiB. Bound the group size
and reserve room for receipts and results. After a storage error, reopen
and reconcile before acting. Another supervisor may have committed first.

On restart, call `TaskStore::open` with the same path and group. Reauthorize
every live task's binding, parent and grants. Check worker state separately.
Use `offered()` to identify an uncertain send and `held()` to restore a
retry timer or readiness subscription. Use a clock that survives restart.
Opening the file never retries a delivery or launches a worker.

Task snapshots use schema 4 while a live child is observe-only. Otherwise
they use schema 3 for pending read receipts, schema 2 for retained start
failures and schema 1 when none of these are present. Coordinate upgrades
across supervisors before enabling a new feature. Older readers reject
newer schemas.

To track an interruptible turn, commit `begin_turn` before launching.
Record its `key()` with the provider operation. A task with a tracked
turn stays attached to its parent. After confirming an interruption, use
the task's current `turn()` to choose a recovery action.

- For eligible work, commit `recover_turn` with `Recovery::Continue { limit }`.
  Check `waiting()` on the returned attempt before launching. At the limit
  the task waits for input.
- For pending human decisions, use `Recovery::Wait`. Resume with
  `Recovery::Input` only after receiving authorized input. This resets
  the retry count. Each transition invalidates the previous attempt.
- For completion or confirmed cancellation, call `end_turn` with the exact
  attempt. If the task is done, use `finish` or `finish_with_result` in the
  same update. For an explicitly stopped subtree, confirm shutdown and use
  `finish` from leaves to root.

## Follow multiple runs on a shared session

Give each follow-up that owes a separate answer its own delegated task ID.
Use `dispatch::runs::Runs::observe` with the host's current run list and
background roster. Assign increasing run ordinals within the group.
Identify the original task with `Source::Task`. A nested completion wake
references its triggering run. A continuation references the interrupted
run it replaces. Include all referenced runs, even if the input is unordered.

Use `Work::Awaited` when a task needs a command's result and
`Work::Detached` when the session alone must stay alive. After losing an
awaited command, use `Work::Lost` with the original run ordinal.
`decision(task)` distinguishes a pending run, an interruption to reconcile
and a final result. Held drafts and cancelled starts cannot displace a
completed answer. Call `report` with the selected ordinal and approved
text in the settlement transaction. End any tracked turn in that update.

Keep observing background work after delivery. While `in_use(session)`
is true, retain the session even if its delegate has finished. The host
owns the roster, its persistence and any other users of the session.
Rebuild this view before each decision.

### Keep a structured result pending through a question

Enable `workflow-sqlite`. Use `dispatch::runs::output::Request` with a
private workflow store per supervised group. Reserve the shared entry
prefix `agent-kit/output/`. Keep the original binding, task, session
and run ordinal for all lookups. Reauthorize access on each operation.

1. Call `register` with the reviewed output schema in the transaction
   that creates the task run. The application chooses the schema dialect.
2. When a restart interrupts the run, call `interrupt` with its
   `Phase::Interrupted` observation and the IDs of newly recovered open
   questions. Keep permission requests, secrets and question contents
   out of this list. Use distinct request IDs across the whole chain.
3. For an actual restart continuation call `resume`. For a user reply,
   call `answer` with the question ID and an available run ordinal. Both
   operations return the destination. On `Answer::Continue`, create that
   turn with `Source::Continuation(previous)` and the returned schema.
   On `Answer::Join`, keep the reply addressed to the existing run.
   Use `route` with the current schedule to choose queueing or steering.
   Save the authorized delivery and run changes in the same transaction.
   Return an error from the transaction if the delivery cannot be queued.
   Send only after committing. Recheck the owner before delivery.
4. Call `submit` with the owner ordinal, result and a local schema
   validator. Call `stop` on explicit cancellation or permanent failure.
   Late replies cannot reopen a submitted or stopped request.

When a wake can answer a prior turn, use `submit_from` in place of
`submit`. Build `dispatch::runs::context::Context` from one complete,
authorized session view in the same transaction. Map a successful turn
that still owes its result to `Contract::Pending`. Use `Closed` for
satisfied or abandoned requests. Only the latest active or waiting caller
can answer. A new request takes precedence over a prior result.

Supply the original user message metadata for the requested fresh runs
and their current message IDs. Use a stable in-session identity for each
message. Return an error if the read was incomplete. The first prompt for a
run identifies scheduled side conversations even after a steering restart.
Only use the current message as a fallback when no prompt names that run.
A manually started fresh context prevents a later wake from answering
an older request. Use `boundary` to find the same cutoff for history.

Recreate the original handle and call `wait` on each relevant event.
An open question keeps the result pending. An interruption without a
question can require reconciliation. Check actual run completion with
`Runs::observe` before reporting the submitted value. After recipients
have recorded the outcome, call `retire` and leave the original identity
unused.

### Decide whether to restart

For a task that needs reconciliation, `dispatch::runs::restart::Review`
can check the provider evidence before you issue another attempt.

1. Confirm the old worker has stopped and obtain a consistent log for
   the authorized binding and provider session. Call `Turns::observe`
   once for the thread. Map each native turn to its recorded
   `TaskTurn::key()`, with a unique turn ID and an ordinal within that
   attempt. Represent an unresolved send as `Status::Uncertain`.
   An empty log means you confirmed that no provider turn exists.
2. Pass the original run, attempt key, completion time, thread state,
   outstanding requests and secret prompt metadata to `Review`. Call
   `hold(now)` to inspect the reason without writing. Use one clock.
   A snooze expires at its deadline. A pending decision has no deadline.
   Keep cancelled or expired requests that required a reply on the
   original turn as `Request::Lost`. Exclude answered requests.
3. After reviewing eligibility and authority, call `resume` inside
   `TaskStore::update` with the current run view, task, time and retry
   limit. Launch only after committing `Admission::Claimed`. A hold
   preserves the existing attempt unless you reached the retry limit.
   At the limit the task enters a durable wait for new input.

The last turn of the selected attempt determines whether an interrupted
run already ended at the provider. A completed run with lost awaited work
can still need a continuation. Record only the owning run and relevant
times for secret prompts. Keep secret values out of recovery data.

### Retain background work across a restart

Use `dispatch::runs::roster::Roster` for one authorized binding and
provider thread. Give each item a unique, stable ID and a reviewed
display label. For a native child, keep its resume identity across turn
item replacements. Include the remote environment in the identity when
two hosts can issue the same ID. Keep prompts and credentials out of labels.

1. Register a command, monitor, task or child with `track`. Set `awaited`
   when its result holds the task open. Pass `work(&runs)` to
   `Runs::observe`. A detached command still keeps its session in use.
2. Commit `snapshot()` in private storage together with the run history and
   delivery evidence. On restart, call `Roster::recover` with the expected
   binding, session and an authorization check for every entry.
3. Reconcile each process. For confirmed losses, call `lost` with the run
   where you discovered the loss and its cause. An awaited loss still
   belongs to the run that started it.
4. For each ordinary run, `Turns::notice` accepts the keys of attempts
   offered the same set of notices. A completed offer settles the set
   even if steering replaced that attempt. A missing receipt for an
   offer leaves delivery uncertain. Mark compactions separately.
5. Call `pending` with the current run ordinal and its history. Render any
   notices in your application. A continuation can carry losses from its
   own chain. A regular turn can carry pending losses on its provider thread.
   Compaction never delivers notices.
6. Record `Prompt::Delivered` only after a completed provider turn proves
   delivery of the full applicable set, including any earlier attempt of
   a steered turn. Use `Uncertain` after a lost response and reconcile
   before sending again. Rebuild the view after a rollback. Retire records
   only once they are no longer needed for reconciliation.

### Wait on an Antigravity command across turns

Keep `roster::antigravity::Commands` for one live connection. Supply
the current `release::Loaded` and mutable roster to `edit`. Register the
task number and tool call ID from the same authorized native session
step. Use the original run and a monotonic clock. The index reserves
up to 4,096 distinct steps, including finished steps, for this connection.

1. Pass the exact `task-2` or `conversation/task-2` to `wait` and verify
   the original command is still running. Use `false` to drop the hold.
   The command keeps running. A later `true` restores its original owner.
2. Call `observe` on ACP updates even during other turns. Store results
   before processing terminal statuses. Use `finished` when the host
   confirms the exit directly.
3. Call `expire` with elapsed time. `T3_SILENCE` offers a 30-minute
   interval since the last activity or renewed wait. A released or
   expired command leaves the pending roster. Track its actual process
   independently. Discard the index when the session is replaced.

### Reconcile a provider exit

Collect completion evidence before calling `Roster::provider_closed`.
For each live job, return `OnClose::Finished` only when you confirmed
completion and saved any result. Use `Lost(run)` for a confirmed loss
and `Retain` for a survivor or an uncertain outcome. A callback error
leaves every job in place. Previously recorded losses remain available
for notice delivery.

If turn history also records pending work, call `Roster::reconcile`
with `Cause::Restart` or `Cause::ProviderExit`. Supply a `TurnItem`
for each authorized pending item. Match persistent dynamic tools as
monitors. Supply the native ID when the provider recorded one. Use the
original owning run even when a different run records the loss.
The callback sees each live job once. A wait in either source keeps the
job awaited. Commit confirmed losses with the run state before offering
notices to the next turn.

With `workflow-sqlite`, use `dispatch::runs::roster::directory::Directory`
for a private group of provider sessions. Use the same group name across
restarts. Reserve the directory's keys for Agent Kit. Keep titles, run
history and delivery records under your own keys.

1. Call `insert` with the initial roster in a shared workflow transaction.
2. During a wait, use `sessions` with `Selection::Pending` for live jobs
   and awaited losses. Read `Task::children` and `Task::pending_results`
   from the same logical view. A claimed result can still need delivery.
   For session release and notices, use `Selection::All` and recheck
   active turns and other users of the session.
3. Call `observe` with the expected binding, session ID and job check.
   Read `Observed::roster` and gather process evidence outside storage
   transactions. Start a new transaction, check authority and any
   host-owned revisions, then call `Observed::update` with a pure edit.
   Commit run and delivery changes in the same transaction. Propagate
   errors so a conflict rolls back every write. Reopen and reconcile
   before retrying.
4. After release, call `Observed::remove` on a fresh observation of the
   empty roster. Never infer release from absence in a pending list.

### Release a delegated session

If you want to hide completed child conversations from a provider's
ordinary history, call `Roster::release` on the host running the session.
Hold your session lock and compare the scheduled `release::Loaded` with
the current binding, session, native thread and connection generation.
Supply the group's complete run history, current owner and external use.
Increment the generation even when a reconnect keeps the thread ID.

For a provider with an idle timeout, call `release::Idle::usage`
before each idle release. Pass elapsed time since the last activity,
external use and the same run history. Supply a `Parent` for a live,
unarchived thread with app-owned delegations that can wake it. Include
only open completion dispositions. Use its returned usage for `release`.
`Idle::ANTIGRAVITY` gives a 30-minute timeout and keeps an eligible
parent for up to four hours of inactivity. Set the intervals explicitly
for another provider. The cap applies only to the delegation hold.

- Use `Owner::Linked` for a remote sender whose result comes from the
  receiving host's records. Only the receiver archives the idle child.
- Use `Owner::Local` with the latest child's verified `Runs::settle`
  receipt, its task group and your delivery state. A pending delivery or
  an unread result keeps the session available.
- Use `Owner::Conversation` for ordinary sessions. Idle cleanup can unload
  these. `Mode::ArchiveOnly` skips them.

For Codex, `Release::codex` prepares a plan only for unload or archive.
Check access, identity and use again before each native call, including
after the archive probe. Reconcile an uncertain write before retrying.
The host chooses when to retry a wait and when to remove the roster.

### Share a fresh read among delegated waits

Use one `dispatch::runs::reads::Reads<T>` per thread, authorization scope
and query. Keep release checks separate from pending-work checks.

1. After a change, call `request` for each interested waiter. Drop its
   handle on timeout or revocation.
2. Call `begin` before opening a fresh read transaction. If it returns
   a reader, read the authorized snapshot once and pass it to `finish`.
   Use a result type to share a storage error. Dropping an unfinished
   reader cancels only that group.
3. Notify waiters and inspect each handle's `status`. Recheck authority.
   Each waiter evaluates its own run and deadline. Only confirmed
   delivery can acknowledge a result.
4. Call `begin` again for requests queued during the read. They require
   a new transaction. Drop the queue on shutdown to cancel unfinished
   checks. Completed results live only as long as their handles.

## Exchange T3 Code thread references

Enable `t3-links`. Use `dispatch::t3::links::thread::Listing::new` with
a `dispatch::t3::links::thread::Thread` and a
plain title. Serialize the result into the approved MCP row. It keeps
`title` separate from the bare `link`. Pass an HTTPS origin for hosted
clients. With `None`, it chooses a scoped `t3-thread://v2/` reference
when the ID is safe in prose. Use `markdown()` to label it yourself.
The app can tell an agent to link titles and preserve existing links.
Agent Kit adds no such instruction.

Read a single destination with `thread::read`, or use `thread::mentions`
to find the byte ranges in Markdown. Resolve against the message's
environment and the authorized thread list. Legacy v1 references can
use a unique match elsewhere. Explicit environments cannot. Treat IDs
as opaque, including any slash or percent sign. Use `thread::rewrite`
to refresh visible labels or show a local unavailable message. Returning
`None` from the callback keeps the original text.

## Refresh workspace skills and commands

With `relay`, keep a `dispatch::workspace::catalog::Catalog<T>` for each
approved provider instance, account, environment, workspace and exact
directory. Use an opaque instance ID in `Binding::agent`. Keep the catalog
in the host and drop it on an identity or access change.

1. Ask `due(now)` for a scan. Send the request on the connection selected
   by `scan.binding()`. For Codex use `client.skills(scan.cwd(), scan.fresh())`.
   Retain the scan with the native request ID.
2. Check the reply directory before passing the complete listing, including
   a valid empty list, to `finish` as `Reply::Complete`. Report pending work,
   fallback to another directory and failures separately. End a timed-out
   request with `Reply::Failed`. Only the latest request can update the list.
3. Offer selections from `current(now)` while authorized. Schedule the next
   check with `next_check(now)`. A missing delay means a request is in
   flight. Use `scanning()` to show progress during an active or pending scan.

Call `invalidate()` when the provider drops the snapshot. To bypass a cached
listing, call `refresh(now)`. For T3 command handling, pass accepted text to
`after_send` only once the connected provider confirms the send. A standalone
`/reload-skills` or `/reload-plugins` requests fresh discovery even during a
retry delay. This helper sends no text and starts no timers.

Choose your own timing or use `Policy::T3`. It allows three attempts with
ten seconds between retries. After the last attempt, discovery waits until
five minutes from that request. A complete list has the same five-minute
lifetime measured from its request.

### Offer skills alongside slash commands

Pass native command names and `menu::Skill` entries in their original
order to `dispatch::workspace::menu::items`. For a Codex listing, use
`listing.entries().iter().map(menu::Skill::from)`. Resolve the returned
`Item::Skill(index)` against that same listing. Check access and freshness
again before sending a command or using `Controls::with_skill`.

The menu keeps the first exact command and first enabled, user-invocable
skill per name. Skill comparisons ignore outer whitespace and use lowercase
then Unicode NFC. Original spellings and indices survive filtering.

- Use `Collision::Mirror` when a command is another way to invoke the skill.
- Use `Collision::Native` when a same-named native command runs first.
- Hiding skills also hides commands matching an invocable skill.

Use `source` for display labels and `is_uri` to recognize provider-managed
references. Only read files the host approves. `instructions` previews the
body of a complete Markdown read without the leading metadata.

To label old messages during rediscovery, call `retain_mentions` on the
catalog with a function that extracts display names. `retained_mentions`
exposes those names only while the current listing is unavailable. A
complete replacement clears them. Never use a retained name for execution.

## Search an approved workspace

With `relay`, open a `dispatch::workspace::search::Index` on a verified
absolute directory. Set limits on entries, name bytes, individual file
size, total bytes read and results. Supply only authorized, relative,
regular file names in search order. Your application chooses ignore
rules and holds access and workspace locks during a search.

Use `Query::Paths` for literal UTF-8 substrings or `Query::Contents` for a
single-line literal. You can request ASCII case folding and whole words.
Whole words count Unicode letters, marks, numbers and underscores. A
punctuation mark at either end of the query supplies that boundary.
The index reads current UTF-8 text, skips binary data and returns one-based
lines and zero-based UTF-16 columns. A limited page may be incomplete.
Links and failed reads refuse the search without returning earlier hits.

For a composer, pass the text following your trigger to `Query::Mention`.
It ignores leading `./`, `../` and `/` when matching names, including after
a space in a name. These prefixes never change the directory or file list.
For line previews, `Query::Preview` accepts a pattern and a nonzero UTF-16
width. It keeps hits starting in the preview or the first later hit if
the preview has none. Use `Contents` for all occurrences up to the limit.

On Unix the index keeps separate name lists for these searches. Call
`invalidate` when files change names, appear or disappear. Call `expire`
to release idle lists. A change in the root's device or inode retires
the index. Verify the replacement before opening another one. Other
platforms enumerate on every query and require a host guarantee that
the root is stable. Open a new index whenever access changes.

Keep one `search::Results` per view and audience when dispatching queries
asynchronously. Send the ticket from `begin` to your worker. Call `finish`
with that ticket and the reply. Only the current ticket can publish.
Starting a request keeps a previous success visible while you type.
Call `clear` on input removal or access changes, before any debounce.
Cancel workers separately when appropriate.

## Find a saved message

Call `Thread::search_messages` with a `workspace::search::Match` and a
function that returns the visible text for each entry. Return `None` for
hidden messages. Read pages of 1 to 100 matches from the cursor. Stop
on a short page. Each result points to the first match in a message and
includes a turn, entry index, line, UTF-16 columns and UTF-8 byte offset.

For original text, return `Some(Cow::Borrowed(entry.text.as_str()))`.
Use the location and offset with `Thread::read_message` after rechecking
the revision and access. If you provide rendered text, use these offsets
only in the rendered view. The message location still identifies the
saved entry. Discard the cursor when the audience or view changes.

## Validate a T3 Code launch folder

Use `dispatch::t3::project::folder::check` before accepting a typed or
picked folder. Select the destination machine's path style. On POSIX,
typing `demo /` names a directory ending in a space. Ask for a correction
if T3 cannot represent it. Never silently select its sibling `demo`.

## Drive a local T3 Code thread

With `relay`, use `dispatch::t3::Action::prepare` to get literal arguments
for a trusted `t3` program. You can list, show, start, configure, message,
settle or reopen a thread. Start accepts an absolute project and optional
worktree base. Use `Action::prepare_start` with `local` set to true to
force the project folder. Leave the worktree base unset in that case.
Select `Title::Default`, `Title::Set` or `Title::Generate` separately.
Start and send use stdin for the prompt. Write the exact
bytes, close stdin and read the JSON result. Interpret a waited command
with `Wait::from_exit`. A request for input needs a decision from the host.
A send can answer an outstanding question, so verify the target thread and
its state first. Avoid retrying a launch after a lost response.

With `sessions`, `Invocation::run` writes stdin and captures bounded stdout
and the exit status of a trusted command. For an authenticated MCP host use
`dispatch::t3::remote::Remote::connect`. Keep the transport on one host and
session. Inspect tool definitions before `call` or `launch`. Generate one
unique request ID per launch. Supply a `title` and put the first prompt
in `message`. Omit the message and attachments to start an idle thread.
Pass `None` for the project to select Scratch. The launch tool must
advertise `scratch` and the host must omit `workspaceStrategy`.
For linked work, supply the reviewed
`environmentId` in the launch arguments. Both launch and list must
advertise it in their input schema properties. On a lost reply use
`reconcile` on the same connection. The lookup keeps the environment and
project, or searches all projects for a Scratch launch. An empty lookup
can mean work is still starting. Retire the
ID after saving the outcome. The T3 host supplies its own provider adapters.

### Serve thread lists and history

With `t3-links`, `dispatch::t3::remote::threads` prepares list and read
responses for an authorized caller. Choose `Audience::External` for
full CLI and linked-client fields, or `Agent` for a shorter response to
a thread's own agent. Choose `Links::Labeled`, `Bare` or `Hosted` to match
the client. Supply the provider's current status and snooze state.

Pass `Client::list` one environment's visible entries in index order.
Supply approved wire data only. Additional fields can leave the process.
Filter by project or an authorized cross-project view. A missing detail
row still advances the index unless a status or snooze filter needs it.
Request the next page using the returned cursor. A single oversized row
can exceed the soft byte budget, so apply your transport limit separately.

Use `threads::read` with the requested window and an approved page.
For an agent catching up to a running thread, a final forward page
retains the thread details. Intermediate pages can omit them. The
application still owns visibility, routing, retrieval and navigation.

### Limit outside callers

Use `dispatch::t3::remote::access` on an authenticated connection. Bind
one `Grant` to the principal, the approved access, the verified link ID
if any, and your session deadline. Call `revoke` when sign-in ends.
Your application owns authentication, tool and project permissions,
and stopping any open streams.

Wrap an initialized transport in `Guard::new` before `Remote::connect`.
The guard asks your callback about every discovery page and tool call.
Check `Grant::scope` with the current time and managed policy each time.
Only allow the operations you have reviewed for that caller and target.
Refuse internal tools such as delegation and preview for outside clients.
Recheck under the dispatch lock on the receiving server after any wait.

- Use `Scope::modes` for a write. Use `Modes::child` with the requested
  runtime and interaction modes and the selected provider's supported
  modes. Inherited modes may step down. If none fit, the result requires
  approval. Verify that the provider can enforce that before launch.
- Check each provider option with `Scope::option`, including mode roles
  across all of that provider's models. Stamp new work with the trusted
  `Scope::link`. Check the current origin, modes and native child status
  with `control` before sending or stopping.
- Use `workflow` for operations that choose their own mode within the
  managed ceiling. Use `full` where only unrestricted access suffices.
  Check any separate workflow or linked-operation restrictions too.

With `t3-links`, pass all original request headers to `access::headers::read`
for a narrowed scope and optional peer attribution. Use `write` to encode
approved modes and hints for a selected peer. A label or sender header
never establishes identity. Keep question cursors private.

### Resume MCP events

Use `mcp::events` with the `relay` feature. Keep one `Replay` per
authenticated principal, approved event definition and exact arguments.
Replace it when that scope changes. Choose a byte budget and a record
limit with `Replay::new`, or use `Replay::t3` for the latest 1,000
milestones within your byte budget. Append approved data in order with
a stable event ID, timestamp and matching monotonic time. A restart
discards the buffer.

After discovery, refresh `Catalog::Events`. Review the listed definition
and inputs before every `Client::event_poll` or `Client::event_stream`.
Omit the cursor to start now. For replay, supply a saved cursor and
optionally set `Request::max_age_ms`. Keep cursors private to the scope.

- For polling, authorize each request before calling `Replay::poll`.
  Accept the entire batch before saving its cursor. Poll immediately
  when `has_more` is set. Otherwise use `next_poll` as a suggested delay.
- For push, authorize the opening request and send the first notification
  from `Replay::stream`. Drive `Stream::advance` on writes and timers,
  checking permission each time. Pass false to terminate a revoked
  stream. Drop it if a write fails. Route notifications to `Feed::receive`
  by request ID. The host owns cancellation and the final response.

If a poll or active notification says `truncated`, read the current state
again before relying on further changes. Save the new position after
reconciliation. An open stream can report another gap on the same
request. Deduplicate event IDs on your side before triggering work.

### Deliver events to a webhook

Enable `mcp-webhooks` for `mcp::events::webhook`. The application
authenticates the caller, approves an exact HTTPS callback and handles
HTTP. The kit never opens a socket.

1. On the client, generate a unique `Secret` per subscription. Share
   it with the receiver over a private channel. Use `event_subscribe`
   on the negotiated MCP client. Store the returned `Receipt`, check
   its expiry and renew before that deadline. Requesting no expiry can
   still result in a finite lease. Keep the same callback, name and
   arguments on renewal. Use `event_unsubscribe` to cancel early.
2. On the server, bind `Subscriptions` to a verified principal and its
   `Replay`. Choose `Settings` for your resource limits and retry policy.
   `Settings::t3` caps each lease at one hour. Bound the number of
   subscriptions and pending messages to fit your memory budget. Call
   `subscribe` only with explicit callback consent, such as an exact
   allowlist. Pass the authenticated identity to `unsubscribe` too.
3. Call `pump` for an issued ID after an append and when a retry is due.
   Check authorization under the dispatch lock on every attempt. Send
   the supplied body unchanged in a JSON POST with `webhook-id`,
   `webhook-timestamp`, `webhook-signature` and `X-MCP-Subscription-Id`.
   Resolve and check the destination before every POST. Connect to the
   approved address with the original TLS hostname. Disable redirects,
   bound time and bytes, and return only the response status or failure
   category. Pass false for revoked access to retire the lease with one
   signed termination attempt. Call `expire` on an idle timer.
4. On the receiver, reject duplicate headers and call `Receipt::receive`
   on the original bytes with your trusted time and allowed skew in
   seconds. Deduplicate message and event IDs within the subscription.
   Persist the delivery before responding with a success status. A
   gap calls for reconciliation. Stop on termination.

Retries keep their message ID. Newer events can arrive first. Only
save the returned cursor, which may lag the event being delivered.
Statuses 410 and 413 abandon that message. Refresh the lease to read
delivery health and the latest settled cursor. Keep keys, bodies, URLs
and subscription frames out of logs.

### Recover a launch notification

Enable `workflow-sqlite` for `dispatch::t3::notices`. Use one private
workflow store per tenant. Reserve the shared entry
`agent-kit/t3/launch-notices` for up to 1,024 pending notices.
Use this when the application owns completion delivery. Avoid also
requesting a notification from the server for that launch.

1. Call `watch` in the transaction that records a successful launch.
   Include the original caller binding and first run. Keep the same
   binding when the caller launches work on a linked machine. Handle a
   failed write by reconciling the launch before registering it again.
2. On startup and on your polling schedule call `due` in a short
   transaction. Reauthorize each caller, account and target. For a
   removed caller or permanent refusal record `Observation::Discard`.
3. If `completion()` is empty, use `Remote::wait_for_launch` outside
   the transaction. Record the structured reply with `Ticket::observe`
   and `Observation::Wait`. Use `Unavailable` only for a transient
   linked orchestration error. Linked retries back off from two seconds
   to five minutes. A timed-out wait allows another poll after one second.
   The first poll after the 24-hour deadline is the last one.
4. For a completed ticket, use the returned run and status to prepare
   your own notification after the caller's active work. Key the inbox
   entry by `Launch::key()`. Commit that entry and `Delivered` in the same
   transaction where possible. For external delivery, deduplicate on
   that key across restarts and acknowledge only after confirmation.

## Move a conversation to a T3 Code project

With `relay`, use `dispatch::t3::handoff`. Pause new work on the source
and pin one revision for review. Resolve any active turn first.

1. Use `Conversation::from_thread` for an Agent Kit branch. Supply a
   validated ISO timestamp for each completed message you want to share.
   Return `None` for partial replies, private messages and notifications.
   The branch keeps the history it inherited when it forked.
2. For a T3 timeline, use `Conversation::from_pages` instead. Read the
   messages view with up to 2,000 items per page in ascending position
   order. Start at the end, then pass the requested exclusive position
   as `beforePosition`. Bound the incoming bytes, check the revision and
   validate the source timestamps. Approve each visible item separately.
   Plans and streaming replies do not count against the message limit.
3. Supply `Reports::default()` to omit reports or pass approved sections
   in priority order, highest first. Reports reserve room before history
   selection and appear before the latest exchange. Review `messages()`
   and `limited()`. The window includes up to 2,000 messages within
   4 MiB of encoded message data. Long messages stop at 200,000 UTF-16
   units or just before a split character.
4. Choose a unique `Source` for this move. Call `Import::project` with
   the authenticated destination, project, conversation and approved
   options. Include `title` and `modelSelection`. Supply `continuationPrompt`
   only to request a new turn. Check mode limits and any checkout or
   upload references with the receiver.
5. Save the pending intent, principal and versioned `snapshot()` privately
   before sending. Use `arguments()` with your own forwarding transport and
   `confirm` on the result, or `Remote::import` on a direct session that
   advertises the tool and every supplied field. Use the verified identity
   of that connection. A user-supplied route is insufficient.

On a lost reply, keep the source paused. Reauthorize the same link
and check the destination using `Import::thread`. If the peer supports
idempotent import, `Import::restore` reopens the exact saved arguments
for another attempt. An existing import returns `created == false`.
Record the outcome before releasing the source. The library leaves
checkout transfer, access control and source cleanup to the application.

## Recover a T3 Code tool display

For a Claude block your host classifies as a dynamic tool, pass the
turn item's metadata and the native `tool_use` block to
`dispatch::t3::tools::DynamicTool::claude_start`. Supply at least
`threadId` and the item `id`. Keep the returned native ID for correlation.
The running item uses an empty object when the block omits `input`.

Deserialize each cached `dynamic_tool` item as `DynamicTool` to recover
that same default. Call `update` with the next ordered item from the same
environment to replace the running display with the final input and
output. Use `item()` for the private presentation data. Keep authorization
and execution separate from this view.

## Observe a T3 Code terminal

With `relay`, use `dispatch::t3::terminal::Feed` on an authenticated
T3 WebSocket connection. Bind it to one server, principal, thread and
terminal. Set a byte limit for incoming frames and a smaller history
budget. Enforce the frame limit in your transport before parsing.

1. Use `observe(false)` to watch an existing terminal without launching
   a job. Use `attach` only after authorizing the directory, worktree,
   provider, environment and possible launch. Send the method and
   parameters from `Subscription::rpc` and keep the subscription.
2. Pass each event's JSON bytes to `feed.receive(&subscription, bytes)`.
   For `Change::Replace`, reset your renderer before processing the
   supplied text. For `Change::Append`, keep the existing parser state.
   Render through a terminal emulator that cannot silently act on escape
   sequences. Treat metadata, output and remote errors as private.
3. Call `disconnect` when the stream ends. Use `observe(true)` for the
   same retained display. A matching generation and sequence permit a
   delta. Always honor a replacement. After a gap, unsupported parser
   state or lost screen, request a full snapshot with `observe(false)`.
4. For input, authorize the live target and exact data. `feed.write`
   requires advertised conditional writes and a running PID. Select
   `Input::Text`, `Paste`, `Binary` or a reviewed renderer `Reply`.
   `Paste` adds bracket markers. `Write::prepare` returns one fragment.
   Send `fragment.params()` with `terminal.write` once. On success call
   `write.delivered(&mut feed, &fragment)`. A false return means more
   data remains. Between confirmed chunks you can send the fragment
   from `write.abort(&feed)` to end the transfer. Disconnect and
   reconcile uncertain delivery before sending more input.

The host sends the payloads from `open`, `resize`, `clear` and `close`
to their corresponding terminal RPCs. Obtain a new observation after
opening or clearing. Choose whether closing should also delete history.

### Redraw without repeating terminal replies

Call `feed.enable_playback(SnapshotReplies::Discard)` before observing. Continue receiving events
while the view is hidden. Use `feed.present(redraw, draw)` as your only
renderer input. Set `redraw` when reopening a view or replacing its
emulator. Reset the emulator on `Draw::Rebuild`, then process the
supplied history. Pass `Draw::Fresh` through the same emulator without
resetting it. Return all generated replies from the callback and
disable any direct path from the emulator to the process.

Playback discards replies from local redraws. With `Discard`, only
live output can produce a `Reply`. Choose `SnapshotReplies::Unanswered`
only when your server removes answered queries from its snapshots.
This lets the renderer answer missed queries on reconnect. Review each
reply's `text()` and authorize the target before calling `reply.write(&mut feed)`.
Complete the transfer with the same fragment protocol as other writes.
An admitted reply can only be used once. A reconnect or screen clear
invalidates pending replies, even if the new process has the same PID.

The cache keeps up to the feed's history budget. If unpresented output
exceeds the frame budget, the next draw rebuilds the retained tail
silently. Check `truncated` before relying on the restored display.

## Respect a managed T3 environment

With `relay`, give `dispatch::t3::policy::Summary::read` the effective
managed-policy summary from your authenticated server. This accepts the
client summary only. Treat decoding failure as an unsupported policy.
Keep local authorization and the server's checks in place.

- Check the client, driver and requested mode before dispatch. Use the
  resolved driver ID, separate from the instance name. If the mode is
  blocked, `suggest` returns a supported option for review when possible.
  The application decides whether to change the thread.
- Check `permits_text_generators` for a separate API generator. A driver
  allowlist also excludes these generators.
- Before editing settings, call `locked` with the server path. For an
  instance field, call `instance_locked` with the driver, instance and
  relative field such as `config.binaryPath`. Replacing the parent of
  a locked field is also restricted.
- Combine `permits(Capability::LinkedEnvironments)` with your own
  authorization and pass that decision to `Remote::set_linked_access`.
  Update it before operations and on revocation. Disabled access blocks
  requests carrying `environmentId`, including reconciliation, without
  forgetting pending launches. Each such request needs a matching
  advertised property. The host still checks each destination, implicit
  routes and tools that can act on more than one environment.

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
sees private native events. When a Messages tool start omits `input`,
the assembler starts with an empty object and accepts later argument
fragments. It leaves the observed frame intact. Explicit null arguments
are invalid. Only `stream.finish()` can return a validated step.
For a long-lived event source use `sessions::sse::Decoder` separately.
Use the last committed ID only on a source that supports cursor replay.

### Route a short generation job

Use `sessions::inference::generation::run` for unattended work such as a
title, a source control summary or a transcript cleanup. Supply a slice
of `Choice` values in the order your application permits. Include the
instance, model, runner and model-specific options for each choice.
Set `Requirement::ReadOnlyCheckout` for a job that needs to inspect
files. Only label a runner `ReadOnlyAgent` when the host can enforce
that access. The library does not open the checkout.

In the admission callback, check project policy, provider status,
model support and available quota. Return `Ok(None)` to try the next
choice, an error to stop or `Ok(Some(permit))` to proceed. A permit
can carry the account handle and an update guard. A pending probe can
still be eligible if your policy allows it. The dispatch callback
runs once for the admitted choice. Keep the permit through completion.
An optional absolute Tokio deadline covers both callbacks. Use
cancellation-safe transports and retain responsibility for child cleanup.
Use a separate interaction lifecycle for work that can ask a person.

For T3 settings, enable `relay` and `sessions`. Read the full settings
of one environment with `dispatch::t3::preferences::TextGeneration::read`.
Keep configured generators in `textGenerators` even when filtering
unavailable runners from your approved choices. Use `choice` to find the
exact instance, model and runner type. A missing match leaves fallback
to you. Before disabling an agent, use `reset_on_disable` with the agent's
prior enabled state and your permission to edit the saved selection.
Recheck the revision and applicable locks before saving. An unrelated
agent change preserves the selected generator and its options.

For `Runner::Api(format)`, `choice.request(system, prompt, max_output)`
prepares a direct request without tools. Pass a completed step to
`generation::Output::Json.decode_step::<T>(&step)` to require strict JSON
in the application's result type. The original step retains usage.
For an agent's completed text, use `decode::<T>(text)`. Choose
`Output::FirstObject` to accept surrounding prose. It looks for the
first opening brace and rejects a malformed first object. Validate
the resulting fields before using them in a command or publishing them.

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

### Track OpenCode goals

On OpenCode 2.2.5 or later, resolve the session and its location on
the same authorized server. Call `Session::goals(&location, version)`.
Use `Tracker::read` for a bare goal query. Send its RPC request and
return the token and transport result to `finish`. Feed native events
to `observe` in stream order even while a request is in flight. A newer
update supersedes the read. Refresh after malformed updates. Invalidate
the location on disconnect and bind a new tracker on reconnect.

Use `holds_turn` alongside the application's pending work. When the
provider goes idle with an active goal, read it once more before
waiting. Another process may have paused it. Drop the token on timeout.
A failed read releases the hold and leaves the state unknown.

With `relay`, use `opencode::api::session::goals::Command` to set, pause,
resume or clear a goal. Hold exclusive access to the session. Pass the
command and a read transport to `Tracker::prepare`. Save the preceding
message ID and cursor for recovery. After review, call `Prepared::submit`
and send the returned request once. Keep handling questions and
approvals until execution settles. A successful `Receipt::finish`
confirms only the command response. False means there was no goal to
pause or clear. Refresh after a change. If the reply is lost, check
history and goal state before deciding how to proceed.
