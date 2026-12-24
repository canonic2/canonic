# Integrate an OpenCode project

Enable `opencode` to resolve a configuration, select a role, prepare a command,
inspect skills or map HTTP operations. Add `relay` for the MCP skill client.
Use [Hosting](hosting.md) for the optional child process and plugin interfaces.

## Prepare a native CLI operation

Use `opencode::cli` to build arguments for a selected OpenCode binary.
The [native commands](https://opencode.ai/docs/cli/commands/) are
independent of ACP and the generated network client.

```rust
use canonic_agent_kit::opencode::cli::{Connection, Format, Run};

let run = Run {
    connection: Connection::Standalone,
    format: Format::Json,
    ..Run::default()
};
let args = run.arguments()?;
args.apply(&mut command);
```

The host supplies the command, working directory, private environment,
input and supervision. This plan runs `opencode run --standalone --format json`.
The default `Run` adds only `run`. Select a previous conversation, files,
model, agent and archive behavior explicitly. `Permissions::Auto` requests
automatic approval and must be an application decision. Review `extra`
as trusted native arguments. Use `into_vec` for other process runners.

Use `Run::arguments_with` and `RunOptions` for a title, reasoning
display, a fork of a selected conversation or a fresh Git worktree.
Choose `Worktree::Automatic` or `Worktree::Named` only for a new run.
`Terminal` plans the full interface. For the minimal interface pass
`MiniOptions` to `Mini::arguments_with` to select a connection, agent,
fork or history replay options. The application supplies the terminal.

With `sessions`, call `args.capture(command, input, limits).await` instead
of applying the arguments yourself to capture a bounded one-shot reply.
Inspect the exit status. For JSON output, pass chunks to `Records::push`
and call `finish` at EOF. Review each decoded value before logging or
forwarding it. Previously delivered records remain valid after a later
decoding error.

If you need diagnostics, `args.capture_with_tail` accepts the same
command, input and limits plus a positive stderr byte budget. Check
`status`, `input_written` and `truncated` separately. The tail can
start inside a character. Treat both output streams as private.

Command arguments can appear in process listings. Prefer stdin for
private prompts. Keep account login and `Mini` on a reviewed terminal.
`Session` supports listing, exporting, importing and deleting sessions.
Call `arguments_with` to select a connection for one operation, such as
`Connection::Standalone` or `Connection::Server(url)`. Use the same
profile and endpoint for operations on an existing session. Check the
selected CLI version's command help for supported flags.
Deletion can include child sessions. Review import URLs and local files.
Select sanitized exports explicitly. `Tool` prepares model, statistics,
plugin, MCP, path, reload and service commands. Inspect the target profile,
any command after the MCP separator and the effects of each operation.

Use `Account::arguments_with` or `Tool::arguments_with` for a private
or remote server. Local configuration edits and background service
management reject server overrides. `Plugin::targeted` selects one
package to check or update. Use `Inspection` for agents or redacted
config, and `Statistics` to select the reporting period, project,
details and row limit. Treat these results as private.

Use `Call` to pass a reviewed, nonsecret operation ID and parameters
or a method and server-relative path to `opencode api`. Select a trusted
server. It resolves operation IDs using its own schema. Use the HTTP
client directly for private bodies, headers or parameters. For a
persistent server, `Machine` plans listing, issuing an invitation,
removal or a worker update. Keep the join string private. Approve key
replacement, updates to all online machines and forced stops separately.

Use `Transfer::ImportStdin` with a private pipe for an approved account
transfer. `ImportFile` accepts a trusted file. Select the source profile
and an exact integration ID for `ExportIntegration`. `ExportAll` includes
every saved account. Exported JSON contains secrets. Keep it out of logs,
terminal history and untrusted destinations. The CLI skips duplicate
credential IDs during import and preserves existing selections.

Use `Account::login_with_answers` only for public form fields.
`Mcp::register` accepts nonsecret header pairs for HTTP or environment
pairs for stdio. These values are visible in process arguments and MCP
settings. Review the command, scope and configuration file before
launch. `Pairing` issues one-time client invitations. Remote pairing
can expose the server to the internet. Use `RemoteConfirmed` only
after obtaining approval for that exposure.

For a [foreground server](https://opencode.ai/docs/cli/web/), give
`Listener` the bind address and approved CORS origins. Start the plan
under your process supervisor. Keep its output private and pass complete
lines to `notice`. Check the listening address and verify server identity
before sending requests. The process can print a generated password.
`Password::apply` supplies a credential through the command environment
and `authorization` returns a private Basic header for an approved origin.
Do not forward it across redirects. Select a reachable client address
separately when binding to every interface.

For incremental output, use `cli::Startup`. Supply a maximum line size
and total byte budget. Pass the configured password after applying it to
the command, or pass `None` to wait for the generated password. Feed
`Pipe::Stdout` and `Pipe::Stderr` separately. Keep draining both pipes
privately while the process runs.

When `can_probe()` returns true, call `confirm` with the child PID.
Check socket ownership and the exact destination in the approval
callback before sending credentials. Fetch `server.info` from that
origin and review the version and capabilities. Ignore other advertised
URLs. Keep the returned `Running` private and discard it on process exit.
The supervisor owns startup deadlines, cancellation and child cleanup.

To reuse an existing local service, call `cli::Registration::discover`.
Read a private, trusted registration file of at most 64 KiB selected by
the host. Check the generation, process and actual loopback listener
before authorizing the probe. If the registration has no password,
decide whether to permit unauthenticated use. Disable redirects and
probe only this endpoint. Check the resulting server information and
its compatibility with the application. The record must remain unchanged
through the probe. An absent file returns `None`. The host decides
whether to wait, start a new service or arrange an upgrade.

## Register a Claude Agent model catalog

Enable `opencode,relay` and use `opencode::claude` when your application
wants Claude Code's model picker and context limits. This adapter does
not read login files, select an account, start a CLI or set a prompt.

1. Create a `Registration` for a `Scope` and an optional private snapshot.
   Give each principal, profile directory, endpoint and connection
   generation a distinct storage key. Recreate the registration and
   reload on a switch. Discard reports from the previous connection.
2. Check `needs_refresh` with the installed CLI's stamp. You can supply
   your own revision or use `installation_stamp` on an approved executable.
   Include the package manifest bytes when a launcher can outlive an upgrade.
   Capture the stamp before starting discovery.
3. Pass the verified initialization result to `Probe::read`. Indicate
   whether your connection or environment sets a custom base URL.
   For a dedicated probe, use `measure` to select each model on that
   session and return its raw token limit. Stop on your deadline and
   close the process. A failed measurement leaves that model unmeasured.
   With `sessions`, you can instead use `discovery::ARGUMENTS` on a
   private command, spawn a dedicated `NativeProcess` and pass it to
   `discovery::discover` with explicit limits. `Mode::Initialize` stops
   after initialization. `Mode::Measure` also checks context windows
   when supported. If `interrupted` is set, use only confirmed measurements
   and schedule a full probe before updating the stamp.
4. Call `ready` with `Source::Discovery` after a full probe or `Source::Chat`
   for chat initialization. Call `context` for later measurements on the
   same model generation. The result tells you when to persist a snapshot,
   reload the picker or schedule discovery. When several projects share
   storage, call `reconcile` on a clone with the latest snapshot and your
   update. Commit under the same storage revision before replacing local state.
5. Build `inventory` with your price and model metadata lookup. Pass the
   result to `opencode::models::Selection::resolve` with the current policy.
   A deprecated ID preserves old conversations. Decide which models to
   offer for new work. A projected one-million-token fallback is an
   estimate. Only a measured limit appears in the saved record.

### Relay Claude tool results and stream parts

Build a `claude::tools::Registry` for the tools the current connection
may see. Review `definitions` or the optional `opencode_definitions`
before publishing through your MCP server. Install `aliases` only on
the matching Claude session. Names that need shortening include a
digest. A collision rejects the set.

Give each response its own `claude::stream::Turn`. Pass top-level SDK
events to `push` with your current Unix clock in milliseconds. Use
the returned stream parts to display content, record usage and propose
tool calls. Keep session IDs, rate information and tool data private.
On failure discard the turn. The error can carry an HTTP status or a
quota retry delay. Your application chooses whether to retry.

Use `claude::tools::Calls` to match an assistant's native tool ID
and full wire name with `expect`. Call `before` from the pre-tool hook,
then `begin` with the MCP server's short name. Check arguments, grants
and the session again before executing any tool. Deliver the result
of `Reply::convert` with `resolve`. Whichever of `begin` and `resolve`
finishes second supplies the MCP reply. Return `after` to the post-tool
hook to restore document blocks in order. On a correlation failure
cancel the turn and retire its child.

To resume with multiple tool results, `Batch::collect` accepts a
starting message index and returns the first unread position. Set
`Options::media_marker` to recognize a separate file message attached
to the last call. Approve files and image URLs before conversion. The
adapter makes no requests and adds no denial or placeholder text by
default.

### Prepare a private Claude connection

Pass reviewed provider settings to `claude::connection::Connection::read`
with the working directory and home folder. Examine the candidate
profile paths and select one. Check the final location and every
credential destination before applying the environment. Use
`overrides` with the `sessions` feature for an editable launch.
An explicit parent setting can change which profile would be active
when an override is omitted.

Use `claude::instructions::from_system` only with OpenCode system
fragments. It skips the first provider identity and leaves date and
environment sections to Claude when the source metadata identifies
them. Review the remaining blocks. Choose your own role text and
separator for `append`, or send the system messages from `utility`
to a separate request. None of these operations launches a process.

### Resume a Claude conversation

Keep a private `claude::sync::Record` per application session, account
and profile. Pass the SDK messages to `Prompt` and set a media marker
only if your host emits a separate tool attachment message. Use
`Record::capture` after a confirmed start. Pass native user, tool and
assistant IDs in `Capture`. On interruption, save the input without a
partial reply. Store `snapshot` with your own concurrency controls.

On the next request, verify ownership and native session availability.
Use `Prompt::decide` with the restored record.

- For `Fresh`, start with the full request.
- For `Continue`, send only messages from `start`.
- For `CatchUp`, use `split(start)` to separate missed history from
  the latest user request. Choose how to render both.
- For `Changed`, ask `boundary` for a safe fork point. After an
  approved native fork, call `remap` with the new session ID and
  its message mapping. Use the returned `resume_at` and `start`.
  If the source no longer exists or a fork is unavailable, the
  application can start from the complete request.

### Reuse a private Claude process

Enable `sessions` and create one `claude::pool::Pool` per host scope.
Pass a monotonic time such as elapsed time from a common origin. Choose
idle and handover intervals and a capacity. The optional
`Policy::opencode` uses five minutes idle and ten seconds for handover.
Call `expire` on a timer. Each host owner pairs its attachment with
`detach`. Creation counts as the first attachment.

1. Acquire a lease for a session, an approved absolute directory and
   a launch generation. Rotate the generation if a prompt, tool grant,
   directory identity or connection changes. Serialize requests for
   the same session. A missing directory stops checkout before launch.
2. If the lease is waiting for tools, call `resume` with the approved
   batch. Deliver the returned replies in order, interrupt on an aborted
   call, or start over if a required reply is missing.
3. Use `take` to retrieve the child. Check liveness and start a private
   process if needed. Race the lease's revocation signal with I/O. To
   change a model or effort on an idle child, use `discovery::change`
   with the new setting and a fresh request ID.
4. With a matching installed alias table, call `Registry::expand_aliases`
   before recording a frame. Feed frames to `recorder::Recorder` alongside
   the stream translator. Use a new recorder for each step. Check for
   `Stop::Tools` before parking. A proposed tool without a current name
   must be refused. Capture checkpoints only after the host verifies
   that the native session was persisted.
5. Use `put` and `release` after confirming a reusable boundary. Include
   the waiting IDs for a parked child. Call `idle` when the application
   stops waiting and `remove` to retire a session. Dropping a lease
   discards any child still in it. Drop a checked-out child yourself
   on an error or revocation.

For an OpenCode-compatible private store, `sync::Keys` produces the
default entry, a profile entry and a scan prefix. These strings are
opaque storage keys. Check `contains` on each removal candidate. Keep
the storage namespace private to the current principal and endpoint.

## Connect an ACP client

Enable `relay` for `acp::Client` and the `opencode::acp` extensions.
With `sessions`, `acp::native::Provider::OpenCode` adds the `acp` argument
to a trusted command. A single process can hold multiple sessions. The
native driver handles one operation at a time. For concurrent sessions
use the I/O-free client and your own transport.

1. Choose `Login` and include its `capabilities` in the initialization
   request. Offer forms and compaction reporting only if supported.
   Check the response with `negotiate`. Agent authentication uses ACP.
   For terminal login, obtain interactive consent, append `terminal_args`
   to your trusted binary and reconnect on success. Never pass the terminal
   method to `authenticate`.
   For child activity, pass your capabilities through
   `acp::opencode::child_updates` before initialization and check
   `client.supports_opencode_children()` on the connected peer.
   Inspect `agent_metadata()` for top-level handshake extensions.
2. Use `sessions::Pages` to discover saved sessions. Check each returned
   directory, parent and grant against your current workspace policy.
   Loading replays history. Resuming attaches to saved state. Forking
   creates another session. Explicit additional directories can persist
   beyond the current connection. Review them before every open. MCP
   overrides can affect other sessions in the same directory. A filtered
   page must match the exact requested working directory. With
   `Listing::reopen`, choose `Attach::Load`, `Resume` or `Fork` and
   provide the complete replacement list. The review callback sees
   those roots and the proposed MCP servers. A supported peer receives
   an explicit empty list when you clear the roots. Never infer filesystem
   access from a listing.
   With `sessions`, call `Pages::next_native` on the same idle
   process until it returns `None`. A short or empty page can still
   carry another cursor. Pass a per-page limit, an
   event handler and a callback that selects what to keep. Read
   `title()` and `updated_at()` for display. Treat them as untrusted.
   For concurrent requests use `request` and `accept` on one client.
3. Build `options::Menu` from the open reply. Read `options()` for
   group labels, descriptions and display order. Use `select` for an
   advertised model, effort or mode and apply the response with `refresh`.
   For overlapping choices, use `reviewed` with an approval callback and
   pass each reply to `confirm`. Only the latest request can replace the
   menu. A false result means the server selected a different value.
   Apply independent updates with `refresh`. They supersede pending
   confirmations. Open a fresh menu after changing connections.
   To support peers using both menu formats, use `Menu::modes` for the
   legacy view. A `current_mode_update` only selects an existing mode
   in the parent session.
   Use the shared client's `configure` for extensions. Pass prompt blocks
   in the intended order. `Content::Context` marks assistant-only text.
   Parse each parent command update with `commands::Commands::parse`
   and replace the menu for that session. Its `route` method recognizes
   advertised names. Send the original blocks to the agent.
4. Use `view::Turn` with an outgoing prompt frame. Route updates to the
   same session. Keep child output separate. `compaction::Timeline` folds
   streamed summaries and replayed replacements at their original positions.
   Save other messages separately. Use `finish` on the matched reply even
   on failure. Its usage covers the current prompt. Read
   `Turn::session_usage` for the latest parent context window and optional
   cumulative cost, including child sessions. Each update replaces the
   previous values. For replay or a child report, use
   `Observation::session_usage` and check the child identity. A missing
   report or cost is distinct from a reported zero.
5. For permission requests, inspect `interaction::Permission::tool` and the
   exact scope and options. `Permission::explanation` returns leading
   display text when present. Treat it as untrusted. Show questions as editable non-sensitive forms
   with submit, decline and cancel actions. Keep the original request key
   for `Client::reply` or `Operation::answer`. Check that it is still live
   after waiting for input. The kit never decides on the user's behalf.
6. To stop a v1 prompt, write every frame from `Client::cancel_frames` or
   call `Operation::cancel_with_replies`. On a shared connection, use
   `Connection::cancel_with_replies(session)`. This also answers the
   session's pending permission requests and forms. Keep serving other
   sessions while you wait for the matching prompt reply. Close detaches
   a saved session. Separately authorize deletion.
   Call `Process::shutdown` with a deadline to close stdin and wait for exit.

### Follow OpenCode child sessions

Use `opencode::acp::children::Notice::read` on notifications after
negotiating child updates. Route by connection and root session. The
notice carries either a status or a projected ACP update. Check
`Payload::Status` for creation, execution, completion, interruption
and failure. Keep its optional provider error private. For
`Payload::Update`, pass the update to `view::Observation::parse`
to read usage or compaction details. Tool IDs already include the
child prefix. Keep them separate from the parent transcript.

For ancestry checks use `children::Family::new(root, limit)` per
attachment. Pass events to `observe`. After reconnecting, seed it
with `restore` on reviewed child listings in parent-first order.
Reconcile missing ancestors before accepting descendants. Use
`status` to read the last report. A completed child can run again.
Drop the family when the attachment ends or authority changes.

To follow activity between prompts, switch an idle native process
to `into_connection` and continue reading with `Connection::next`
after the prompt reply. Without dedicated notifications, check
`Observation::child` on ordinary updates. A child status never
approves an action or settles a pending permission request.

### Host an ACP endpoint

When hosting a v1 endpoint, feed ordered OpenCode text and reasoning
events to one `parts::Parts` per source session and turn. Set limits for
the part count and total text bytes. Forward only approved updates to
the recipient. An ending snapshot emits just the missing suffix. A
rewritten prefix needs replay to correct previously delivered text.
Use `parts::replay` on each stored assistant message for matching text
and thought IDs. Handle tools separately. Keep reasoning private unless
the recipient may receive it.

Use `interaction::permission_content` to place a hook's explanation
before the original tool previews. Command arguments retain indentation
after the first newline separating them from the name.

`prompt::Part::admit` separates the visible
message from assistant context and excludes user-only input and audio.
It checks embedded bytes by content. Treat the original MIME type as a
hint. An embedded resource with text returns its source and text separately.
For a file or a Zed link, the callback must authorize the actual file,
enforce the supplied byte limit while reading and return a snapshot.
Return an error to deny access. Return `Ok(None)` only when an unavailable
file's URI may be shared. Other links remain data. Escape names and URLs
for the destination and never load remote content implicitly.

### Steer an active ACP turn

Check `client.supports_opencode_steering()` and start the primary
request with `Client::prompt_opencode`. Keep the request ID. Use
`Client::steer_opencode` with that ID, the same session and your new
content blocks, or call `Operation::steer_opencode` on the running
process operation. The ordinary prompt method keeps steering disabled.

Keep reading until every reply arrives. Use
`acp::opencode::Delivery::read` with the session and the **follow-up**
request ID. An `Injected` receipt means OpenCode accepted the input.
It can still be queued if the primary ended during submission.
`PromptRequired` means the peer saw no running turn. Reconcile the
original result before deciding whether to submit a new prompt.
Keep `steer_watch()` for the primary outcome. Never replay a written
follow-up solely because of a lost receipt.

### Offer model and effort choices

For a new ACP session, pass reviewed `agent.list` and `model.list`
rows from the same location to `acp::options::Catalog::new`. Pass the
server's `model.default` reference when available. The first visible
primary agent's enabled model and variant take precedence. Refresh
the snapshot when the server names a default that has yet to load.

Use `menu` with your provider and effort labels to produce the ACP
options and the legacy modes view. Authorize each requested change
against current policy before calling `select`. It changes local state
only. Exact model IDs take priority over a trailing effort name.
Inspect `reference()` for the actual model reference, including an
agent's pinned variant even when the menu displays a fallback.
Revalidate it before dispatch. For an existing remote session, use
`Menu::opened` with the server's reply.

### Manage session MCP servers

To open an ACP v1 session from an approved OpenCode configuration,
call `opencode::acp::mcp::declaration(name, &config)` for each server
and pass the returned values to `Session::servers`. A local command
uses the untagged stdio form. Remote HTTP requires explicit
`oauth: false`. Review the complete URL and headers for that peer.
Disabled servers and settings the wire format cannot carry are refused.
Never log the resulting declarations.

For a session that already has a registration ledger, use
`Registrations::declarations` with its current attachment. The callback
reviews the directory, owner and proposed list together before export.
This reads only that owner's desired servers. Confirm availability
separately, including after a header change or reconnect.

When hosting ACP, create one `acp::mcp::Registrations` per canonical
directory, account and SDK host. Reserve the managed server names for
that owner. Do not reuse a ledger across credentials or locations.

1. Call `attach` for each admitted session. Use `configuration` to
   translate an ACP stdio or HTTP proposal and `bind` to approve it
   for that attachment. Identical registrations can be shared. Review
   the exact environment, headers, directory and destination first.
2. For each name in `changes()`, call `begin` to recheck permission.
   Send the returned method and input once through the same SDK host.
   Keep the operation until `settle` confirms the outcome. Recompute
   changes, then check server readiness separately.
3. Use `unbind` to withdraw a name or `close` after a failed load,
   detach or deletion. Process any cleanup through the same loop.
   Removal waits until the last owner releases a name.
4. A lost reply blocks later writes. Verify the actual server state
   before settling. After a confirmed location shutdown, call
   `shutdown` and reauthorize surviving bindings before the next prompt.

### Prepare image links

For an outbound image with a URI and no bytes, first review whether the
peer may read that URI and disclose it in a fallback link. OpenCode 2.6.7
rejects the URI-only image on the ACP wire. Use `prompt::image_link`
with a display name to prepare a resource link before sending the prompt.
This preserves audience annotations. Pass it as `Content::Block`.
Never replay a failed prompt automatically.

Use `commands::Selection::resolve` only on the visible text you intend to
interpret. It recognizes `/compact`, then looks up a command before a
skill. Unknown input retains the leading slash. The host still approves
each template, attachment and tool invocation.

To present a local `tools::question::Form` to a peer with form support,
first review the peer, title and associated tool call. Use
`interaction::Elicitation::review` to select `Exposure::Choices` or
`Exposure::Text` for each field. `Withhold` suppresses the entire request.
Use `Text` only for non-sensitive answers. With no listed options it
permits one typed answer. Send `params()` as `elicitation/create`.
Keep the request on that connection and pass its matching reply to
`finish` with the original session and form IDs. Typed text replaces a
single selection or joins the selected values. Drop the pending request
when the operation stops or the connection closes.

On macOS, `sandbox::Seatbelt::command_hiding` adds denied read trees to a
write guard. Choose each literal exception, such as a resolved executable,
explicitly. Review network access, services, inherited descriptors,
environment and working directory independently.

## Review configuration

Use `opencode::config::candidates` to plan a search between an absolute
working directory and a chosen ancestor. Choose the files to read, check
their ownership and retain the raw texts for editing. Assign each input its
`policy::Source` based on its origin. Only trusted administrator settings
should be marked managed.

1. Parse each document with `config::Layer::parse`. Call `expand` only
   for documents you authorize to resolve references. The callback gets a
   variable name or a file reference. Resolve files relative to the selected
   document and check the final location. Missing references can return
   `Ok(None)` for empty substitution. Refuse unauthorized requests.
2. Use `Settings::resolve` for application-defined roles or opt into a
   role preset below. Neither preset adds instructions to prompts.
3. Inspect `values()`, `catalog()` and `policies()` separately. The first
   contains merged private settings and may contain secrets. Policy statements
   are removed from that view and evaluated independently. Keep any old
   snapshot for diagnostics only. Rebuild on account or workspace changes.
4. To change a field, use `document::edit_path` with `Format::Jsonc` on the
   original text. Review and compare the original bytes before publishing.
   Never write resolved secrets back into a configuration file.

Use `Layer::expand_opencode` to allow explicit environment references in
file paths. For `{file:{env:ROOT}/rules.md}`, the callback resolves `ROOT`
and then authorizes the complete path. Returned file text is trimmed.
Replacement text stays literal. Both expansion methods operate on
decoded values and leave keys and the original document alone.

For Markdown definitions, use `definitions::markdown::Document::parse`
to try OpenCode's frontmatter repairs. Review `fields` and `source`
before passing the source to `Layer::markdown`. This step can quote
unquoted text such as `[Tag] description`. The body stays unchanged.

Use `commands::parse_arguments` for positional arguments to custom
commands. Whole quoted phrases and numbered image placeholders count
as single arguments. Apostrophes inside words are literal. To prepare a
command with shell blocks, review all expanded blocks in `Plan::render`.
Only the template can introduce a block. The application decides
whether its contents, including substituted arguments, may run.

Nearby project files override ordinary settings in parent directories. Hidden
project files follow all direct project files. Workspace, system and managed
layers follow. Policy authority runs from hidden to direct, global, workspace,
system and managed. Outer ancestors outrank descendants for policies. Reject
invalid statements before publishing a snapshot. An administrative allow
can lift a policy denial. Tool permission checks still apply.

### Choose role defaults

Both presets start with broad access. Review them before dispatch.
Project and role rules can narrow the baseline.

* `Settings::with_builtin_roles` denies nested delegation by General
  and omits Explore's Code Mode permission. Tied fallback roles use
  lexical order.
* `Settings::with_opencode_roles(layers, channel, overrides)` leaves
  delegation by General to the permission rules. Explore can use
  `execute` when `full_codemode` is enabled. Supply the release channel
  and the approved flag override string, such as `"stable"` and
  `"-full_codemode"`. This preset uses registration order after the
  preferred agent and Build. Reintroduced roles register at the end.
  This method selects the 2.6.7 registry. For the 2.7.0 policy use
  `Settings::with_opencode_roles_for(Release::V2_7_0, layers, channel, overrides)`.
  Import `Release` from `opencode::config`. Explore then receives
  `execute` independently of full Code Mode and Plan denies
  `opencode_api`. Review later project and role overrides.

Inspect `settings.catalog().ordered(settings.primary())` to list the
primary role first. Filter hidden and child-only roles before offering
choices. `rules_for(id)` returns the permission sequence from lowest to
highest precedence, including global and role-specific rules. Evaluate
resources against the target host's home and apply your own policy.

With the native preset, `rules_for` includes the browser plugin's final
denials for browser tools and the browser skill. Use `configured_rules_for`
to inspect rules before that visibility change. After authenticating a
browser attachment, `definitions::browser::reconcile` computes a session
rule update. Persist it before offering tools and revoke it on disconnect.
An identical allow rule is treated as an attachment grant, even when
written manually. For each requested browser operation, check
`catalog.browser_denied` with the acting role, current session rules
and target platform. Stop on a denial, stale attachment or host refusal.

### Receive a structured worker result

With `relay`, compile an approved JSON Schema using
`workers::Output::new`. Object results use the original schema. Other
types use a required `value` property, with definitions at the document
root. The offline validator can reject schemas or patterns that a
provider accepts. It never downloads references.

With `sessions`, add `output.tool(description)` to the worker's
`inference::Request`. Choose the prompt, tools, deadlines and retry
policy yourself. Reserve each model step from the role allowance, then
pass that step and the decoded response to `workers::review`. A direct
result can finish the last step. A mixed batch, a downstream tool or
an ordinary call on the last step is blocked. Review every ordinary
call before dispatch. A response with no calls has no structured value.
The general `execution::Generation` loop omits all tools at its limit.

Use `workers::marker` for a child that you have authorized. Supply the
current script's ID in `Kind::Agent { run }` or `Kind::Worker { run }`
to associate a child with its invocation. Use `None` to omit the ID.
Refresh the marker when a worker joins a new run. At closure,
replace the field using `workers::closed` for a one-shot child or
`workers::closed_worker` for a reusable handle. Cancel ongoing work and stop
accepting prompts. To recover a result, verify the child belongs to
the parent, wait for its work to settle and pass the complete oldest-first
history to `output.recorded`. Use `MessagePages::accept_bound` on each
matching SDK response to bind rows without a session field to the
requested child. When reusing a worker, supply the previous
turn's last assistant ID so a missing answer cannot reuse an older one.

### Watch configuration and refresh MCP access

Create one `config::watch::Live` per account and project. Start with
`begin`. Resolve trusted layers together, including managed policy.
After loading overlays, pass all file references to `Inputs::plan`,
including the configuration files themselves if they can be links.
Supply a reviewed canonical path for each target and retain the link
path. Select `Match::Folded` for OpenCode comparisons or `Match::Exact`
for case-sensitive inputs. Use absolute paths without parent components.

1. Mark roots that can be replaced. Include the direct config files,
   instruction files and explicit overrides you selected. Review each
   requested directory and parent entry before subscribing. Restrict
   subscriptions to permitted locations even for resolved links.
2. Use `Reload::settle` to install subscriptions and rescan after they
   are ready. Keep previous subscriptions until `publish` accepts the
   new inputs and settings. On failure, discard partial work and retry.
   A superseded scan cannot replace a newer one.
3. Feed `change` both sides of a rename. On a matching event, use the
   returned reload token. After losing events, call `begin` again.
   Serialize publication and dispatch. Cancel existing I/O and release
   retired leases, processes and subscriptions in the application.
4. Use `mcp::Plan::visible` to filter names by current policy and
   `Plan::from_live` before setup. Plans expire when reload begins or
   the monitor drops. A revoked operation may already have taken effect.
   Reconcile it before retrying. Store credentials separately, bind them
   to the reviewed principal and endpoint, and check the revision before
   persisting any result. Raw `Plan::parse` leaves lifetime and policy
   enforcement entirely to the host.

### Review a legacy configuration import

To apply the conversion rules from a particular OpenCode installation,
use `config::normalize` before expanding or merging a layer. This step
is optional. The selected runtime and dependencies run code, so keep
them separate from untrusted project files.

1. Parse the original document as a `Layer`. Keep the source text and a
   copy of the layer if a failed conversion must leave it available.
2. With `sessions`, place the `RUNNER` module beside your reviewed
   `@opencode/core` installation. Pass `run` the layer, a confined Node
   or Bun command naming that module and your process limits. The adapter
   uses private stdin and stdout. It installs no packages.
   With a custom transport, call the installation's
   `@opencode/core/config/normalize` function on the layer document
   and pass its JSON result and that same layer to `Review::parse`.
3. Compare `original()` with `candidate()`. Inspect diagnostics for
   invalid values, unsupported settings, removed keys and conflicts.
   Treat all three as private. Unknown fields can disappear without
   a diagnostic. Check every omission, especially restrictions,
   credential references and disabled integrations.
4. Use `into_original()` to keep the input. Use `accept` with a review
   callback for an approved conversion. A rejected document cannot be
   adopted. The result preserves the original source and workspace
   identity. Validate it before resolving effective settings. Publication
   remains a separate application decision.

V2 keeps `lsp` entries as configuration data. Importing a document
does not start language servers or install plugins.

### Resolve experimental flags

Call `settings.flags().resolve(channel, overrides)` with the channel
and the exact `OPENCODE_FLAGS` value you selected. An empty string omits
overrides. For a remote host, build `config::flags::Flags::from_entries`
from the ordered `config.get` array. Use the host's actual channel and
overrides or read its published flag values directly.

For 2.6.7 the last experimental block supplies individual values. For
2.7.0 use `Flags::from_entries_for(Release::V2_7_0, entries)` to take the
last explicit value of each registered key. Inspect `release.names()`
for the available flags, including `tool_updates` and `side_threads`.
For the development registry after 2.7.0 use `Release::Development`.
It follows model capabilities for tool changes. Use
`Flags::tool_updates(channel, overrides)` to check the selected
registry before reviewing the model, changes and transport.
The last explicit `all_flags` controls the wildcard independently.
An environment override such as `all,-mcp_apps` has priority. The
`todo` and `model_speeds` flags require named opt-ins. In 2.6.7 only
`dev` and `local` allow the `opencode_api` flag. In 2.7.0 local API
access uses a permission. Each flag records its origin. Inspect
the full settings document separately for non-flag configuration.

### Read managed settings

Use `config::managed` for trusted administration sources. Pass the macOS
or Linux system directory constant to `candidates`. On Windows, give
`windows_system` a verified machine data directory. Assign only files
from these roots to `Source::System`.

On macOS, call `preferences` with `MACOS_PREFERENCES`, a verified short
user name and `managed::plist`. The reader runs the system converter
against a private copy. A user profile replaces the entire machine
profile. On Windows, supply `registry` with a callback that reads the
requested machine policy as a `REG_SZ` value and returns its UTF-16 units.
Reject other types. Return `None` only for absence. Keep the last valid
snapshot if discovery, conversion or admission fails.

### Check a layer against a pinned schema

With `relay`, pass trusted JSON texts from the [configuration schema](https://opencode.ai/config.json)
and [model schema](https://models.dev/model-schema.json) to
`config::schema::Schema::parse`. Choose and verify the versions in your
application. A document's own schema URL never triggers a download.
Call `validate(&layer)` after authorized substitution and before merging.
Check the original layer because resolution extracts policy and normalizes
legacy fields. Host-defined settings outside the selected schema can still
use `Settings::resolve` independently.

The model list applies only at explicit schema references. A current
`model` value can name a custom provider. Schema validation grants no
permission to use a model or to launch a command. A refusal can indicate
a schema mismatch or an offline validation limit. Inspect failures locally
without logging the private document.

### Import connected settings

Use `Layer::workspace` with the verified integration ID and optional
account ID for each connected Console workspace. Only system and managed
policy may withhold its settings and MCP entries. Its restrictions
remain active while connected. Use the bare integration ID in policy
for an environment variable or an anonymous model. For an authenticated
organization with a different local credential ID, call
`Catalog::select_as` or `Selection::resolve_as` with that verified
organization ID. The credential still has to match the selected binding.

For a well-known configuration endpoint, use `config::origin`.

1. Choose an HTTPS origin. Use `Endpoint::manifest_url` with a bounded
   transport and pass its response to `manifest`. Store the original
   `Manifest::source` privately, keyed by verified origin and account.
2. Review the program, arguments, variable name and remote request
   through `Manifest::login`. Run the approved program directly with
   closed input, an isolated environment and no terminal. Enforce
   `LOGIN_LIMIT` and output limits in the process runner. Pass exit
   success, elapsed time and private stdout to `credential`. Keep the
   credential in the application's store. Never log expanded settings.
3. Create `Connected` for that login. Fetch a fresh manifest on the
   host's schedule, for example every `REFRESH`. Call `refresh` with
   the new manifest or `None` when unavailable. Verify the destination,
   redirects and header disclosure in the request callback before
   sending. The default methods accept a fixed HTTPS destination and
   expand only the login variable in headers and configuration. An absent
   or null inline `config` can accompany remote settings. Accept either a
   direct document or a response wrapped under `config`.
4. Inspect each proposed `Layer::document` and approve the complete
   update. Failed refreshes retain the previous layers. Include
   `Connected::layers` in a fresh settings resolution. Remote values
   override inline origin defaults. User and project settings override
   both, while origin restrictions outrank local policies.
5. On logout drop the connection, discard snapshots containing expanded
   credentials and resolve settings again without those layers. A new
   login command or variable name requires a fresh review.

When a remote URL includes `{env:TEAM}`, use `manifest_with` to supply
the approved value before URL parsing. Use `refresh_with` for additional
environment references in headers and settings. Neither callback reads
the process environment. Refuse unknown names with `Err(Invalid)`. The
login variable takes precedence in headers and settings. Keep secrets
out of URLs. Review the expanded destination and any redirects.
File references are refused.

## Resolve directory references

Use `Settings::references` with an optional home and a resolver for each
declaring configuration directory. Inspect errors per alias so one broken
reference need not block the others. A later declaration replaces the
entire entry. Local shorthand starts with `.`, `/` or `~`. Git references
support owner and repository shorthand, host paths, SCP syntax and Git,
SSH or HTTP(S) URLs. Review each remote, branch and resolved destination
before accessing it. No path grants read, edit or external directory access.

Pass a canonical, authorized directory to `Reference::record`. Use
`hidden` to filter interactive lists. A hidden entry can still have a
description for agent guidance. Pick what to disclose. For attachments,
`attach` accepts a host-filtered nonrecursive listing of immediate names.

For background acquisition, create a `references::cache::Cache` under
a dedicated private absolute root per credential and trust boundary.
Schedule `begin` on configuration load and admitted user input. It
returns a lease for an eligible remote and records the attempt before
work starts. Pass seconds and your own minimum interval, or use `DAILY`.
Read `current` without waiting. Absence means no generation is ready.

Run the approved Git transport separately into `Attempt::destination`.
Verify the repository, branch and exact revision in `publish`. Dropping
an unfinished attempt leaves the last published checkout available.
Each published generation has a distinct path, so readers can finish
on an older tree. Retire old and unreferenced generations only after
reconciling failed writes and releasing all readers. Never put developer
checkouts under the cache root.

## Select plugins before loading code

Use `Settings::plugins` to inspect entries from each admitted source in
order. Resolve relative packages from the declaring configuration file.
Use `Entry::control_only` to skip acquisition for wildcard and removal
entries. A bare name can refer to an existing ID. For implicit discovery,
pass reviewed files and directories to `plugins::discovered`. For a local
package without exports, `Parts::local` selects root-level server and RPC
entries from the file inventory you provide.
For a named package with exports, use `Parts::exported` with the reviewed
manifest and an ordered list of runtime conditions. Resolve and verify
dependencies separately.

Supply the reviewed contents of both `plugin/` and `plugins/` to
`plugins::watch::ordered`. It sorts each directory's results and applies
nested Git checkout shadowing before explicit additions. Pass resolved
configuration roots and checkout paths. Filter out packages without a
server entry and verify link destinations first. Direct scripts
are discovery candidates. Explicit local additions refer to directories.

To watch for replacements, keep the configuration subscriptions and attach
the extra subscriptions from `plugins::watch::Plan`. Apply your ignore
rules before calling `contains`. For matching events, call `Reload::notify`
with elapsed time and your quiet period (`DEBOUNCE` is 100 milliseconds).
Pause new dispatch until a scan is accepted and published. At the deadline,
call `scan`, resolve and review the new inventory and check `accept` under
the publication lock. Discard a stale scan and retry at the new deadline.
Serialize publication with activation and queue changes during that step.
Rebuild the plan when a missing target appears. For lost events, notify
unconditionally. Use `Parts::modified` for the server timestamp hint.
Compare contents and effective grants separately.

Check administrative policy before acquiring a package. After resolving
its identity, pass the configured spelling, canonical source, verified ID
and kind to `Plugins::selected`. This applies ordered controls such as
`*`, `-team.*` and `team.review` and checks for denials on the original
and resolved names. Reserve `Kind::Builtin` for trusted built-ins.
Only the built-in configuration policy and Console provider ignore local
removal controls. Verify access, integrity and isolation separately before
loading any module. Keep a working plugin active until an approved
replacement has passed your checks.

### Manage installed packages

Use `plugins::package::Target::parse` to separate npm selectors, Git
repositories, revisions and package subdirectories. The host resolves
ranges, tags and branches. Authorize the transport and check both the
specified and resolved identities before accessing any repository.
Use `Target::named_git` for a named dependency such as
`notes@git+https://example.com/team/notes.git`. Check the installation
name against the resolved manifest as well as reviewing the repository.

Keep one `plugins::manager::Packages` snapshot under an exclusive lease
for each trusted installation. At startup, load approved cached releases
and check `lookup` for each enabled target. Install missing packages in
the background. Skip updates for exact versions and full commit IDs.
For movable targets, compare the resolver's proposed release with
`consider`. An update check leaves the active version unchanged.

To follow the OpenCode schedule, call `Target::updates`. Supply the
repository's classification for a named Git branch or tag. Bare package
names, bare repositories, Git tags and distribution tags such as `next`
wait for a manual update. The `latest` tag, npm ranges, Git branches and
Git `semver:` selectors follow updates. Use `Updates::due(None)` at
startup and pass the elapsed duration for the daily check. The host
decides whether to run the check and whether to apply its result.

Use `package::Range::latest` to pick from verified versions or Git tags.
It supports partial versions, wildcards, comparators, caret and tilde
ranges, hyphen intervals and alternatives. For Git ranges, verify the
tag's commit before calling `consider_tag`. Keep the package subdirectory
attached to the target throughout acquisition and review.

Acquire in a fresh directory, verify the bytes and review the resolved
entry points. Run health checks in isolation. Use `publish` with a private
atomic save before routing calls to the replacement. Dropping a proposal
keeps the current selection. Retain the prior files for `rollback` and
for calls already running. Replan competing proposals after publication.
Local changes can trigger another discovery and review through the host's
configuration watcher.

For a running server plugin, record `Plugin::generation` before staging.
Open and check the replacement in a separate process. Pass the earlier
generation, candidate and publication callback to `Plugin::reload`.
Publish the lock inside the callback and return true only after it
succeeds. Check `Reload::Retained` or `Reload::Replaced` to identify the
active process. The enclosed result reports cleanup of the discarded
process. Use `Plugin::current` before dispatching previously reviewed work.

For a list of interdependent plugins, use a separate
`plugins::activation::Activation` per principal and location. Supply
the reviewed order and change each revision when code, options or grants
change. `reconcile` retains the unchanged prefix, retires the rest in
reverse and loads the new suffix in order. Its callbacks own registration,
cleanup and any permission to restore an earlier revision. Pass an empty
list for shutdown. Complete each update before starting another.

Capture an instance for an admitted call. Remove its registrations on
retirement and let existing calls finish if policy permits. Check
`current` and the running revision before accepting new work. A restored
instance has a fresh identity and can differ from the failed selection.
`disable` withdraws only that exact instance and returns it for cleanup.
Reconcile with a different revision to retry a disabled transform.

## Admit prompt attachments

For a slash command, put the native `name`, argument `text` and any
inline inputs in `attachments::command::Draft::body`. Add
`PathAttachment` entries to `paths`, with UTF-16 mention offsets in
that argument text. `command(directory)` produces a file URI per
mention or one entry for a path with no mentions. The directory belongs
to the server. Check every resulting URI before sending. The helper
performs no reads. MIME hints may be discarded by the server.

Keep the draft in an `Option`. Use `Pending::take` with a binding for
this account, server, directory and session. Review the body before
the draft leaves the editor. Pass a copy of `pending.body()` to
`api::session::Action::Command`. To also wait for settlement and read
recent messages, use `Session::command_turn` instead. A command may
finish without producing a message. Hold a session lease and check
the returned snapshot before attributing a reply. On definite refusal, use `restore`
with the same binding and an empty slot. Park the returned draft if
the slot has changed. Reconcile uncertain delivery before resubmission.

Use `opencode::attachments::Attachment::admit` for each file in a prompt
or command before recording the message. Set a decoded limit per item
with `MAX_BYTES` (20 MiB) or a product budget. Limit the encoded request
and total selection separately. Inline data is decoded locally.

The callback receives a local path or the complete stored media reference.
Authorize each request in the selected session. Read bounded snapshots
from regular files or list approved immediate directory entries. Check
links, network mounts and allowed roots at open time. Verify stored media
before returning bytes. A client-supplied source describes provenance
and never authorizes access. Use positive inclusive `start` and `end`
query parameters for text line ranges.

Attachment admission inspects file signatures, including audio, video,
AVIF and HEIC. To inspect an approved snapshot independently, use
`opencode::media::detect` or pass a Base64 payload without its data URL
header to `media::base64_prefix`. Both are bounded format hints. Validate
the entire object before decoding or forwarding it. For a display hint,
`media::file` falls back to `from_name` when no signature matches.
Use `extension` for a suggested suffix. A name alone cannot admit media.

Enable `opencode-images` to load `attachments::images::Policy` from
settings. Use `Attachment::normalize` for a prompt and `Policy::process`
for image bytes returned by `tools::read`. The preset accepts up to
2,000 pixels on each side and 5 MiB of Base64 data. It preserves valid
images within budget. Conversion produces a still PNG or JPEG. Supply
a decoded memory budget and isolate the decoder when processing
untrusted input. Without processing, original media bytes are available
and the host must enforce its own limits.

Use `visible` with the selected model's allowed media types. Text,
including SVG, and directory listings need no image support. The app
chooses any wording for unsupported images and PDFs. Omit other binary
types. Store `record` privately and avoid logging its bytes or source.

## Compact a local conversation

Use `opencode::compaction::Engine` for conversations your application
owns. Use the session API for conversations managed by a remote server.

1. Give each session its own private scope and bind each deployment to
   its provider and model. Record complete exchanges, grouping each tool
   call with its result. Supply optional smaller versions for long outputs
   and media. Keep queued input separate.
2. Start with `Policy::configured` or customize the preset. Pass provider
   and model settings to `Strategy::select`. Resolve the model's limits
   and count tokens in the selected context, instructions, tools and
   pending work. Include nonreplaceable tokens in `Usage::fixed`.
   The preset reserves 15 percent of the smaller positive input and
   context limits. A minimum reserve of 16,000 applies from 32,000
   tokens up. Explicit percentages round to the nearest token. If a
   reserve fills the entire window, the preset applies.
3. Admit manual requests through `request` after checking the session's
   message IDs. Call `advance` after a response and before sending input.
   Signal an expired cache with `Boundary::Cold`. An overflow rejection
   can reserve one retry through `rejected` with a stable input ID.
4. On `Prepare`, authorize the request and its cost. Use `Job::target`
   to resolve the configured summary model. The app supplies any summary
   instructions and calls the model. For native jobs use the provider's
   compaction endpoint. If that call exceeds the input limit, `shorten`
   offers one smaller request with the same strategy.
   For progressive reduction, use `retry_budget` with the first rejected
   size and a zero-based attempt. It offers 85, 70, 50 and 35 percent.
   Pass the budget and fixed costs to `fit`. Supply approved text for
   each complete exchange and count the tokens including separators.
   The engine asks for clipped outputs, omitted outputs and user-only
   text in that order. It drops older exchanges only when necessary.
   Check the returned omission count and final size before dispatch.
   Keep the checkpoint and newest exchange. Stop on `NoRoom`.
5. Background work can overlap the next turn. Hold foreground input
   until the job finishes. Call `complete` or `fail`, then recheck the
   decision. On `Cancel`, reconcile the obsolete job before continuing.
   On `Applied`, refresh instructions, persist the checkpoint and recount
   the active context before resuming.

Save snapshots under exclusive ownership. They contain the full history
and may include private media and opaque provider data. Persist external
request status separately. Reconcile pending calls before restoring.
Speculative results expire on restart.

When a session is interrupted, call `cancel_background`. If it returns
true, cancel the outstanding provider request. Its ticket is retired
and late completions are refused. A finished summary stays available.
Check `Job::retired` before retrying an external operation.

Use `Policy::summary_input` as the measured input when choosing
the summary output limit. Fit the actual request separately.
`Window::summary_room` reserves up to 16,000 tokens for output.

For trigger compaction, start `compaction::inputs::Cursor` at the
latest completed local summary sequence. Keep one consistent session
snapshot. Answer each query newest first for its source and range.
`page` returns a chronological slice and an optional earlier cursor.
`retain` reads backward to the token budget, dropping skill declarations.
Supply a renderer that bounds media, checks disclosure and returns
measured fragments. Defer attachment reads until this step.

If you need checkpoint markup, pass unwrapped text to
`compaction::checkpoint::Sections` and call `render` with your own
guidance or `None`. It escapes closing section tags in all bodies.
Treat each field as historical data and review it before sending.

## Review project instructions

Instruction discovery is optional. Nothing is sent to a model by default.
To follow the native order, pass resolved project and workspace directories
to `instructions::Roots`. Supply the home and global configuration
directories only when your application admits those sources. Use
`Roots::plan` with the active settings and a trusted `Reader`.

The global file comes first. Inside the home directory, the upward search
includes the home directory. Otherwise it stops at the project root.
Each directory prefers `AGENTS.md` and falls back to `CLAUDE.md`. The
global fallback is `~/.claude/CLAUDE.md`. Entries from all configured
`instructions` lists follow, including local paths, globs and HTTP(S)
references. Relative entries search from the workspace up to the project
root. The host authorizes every glob, resolved file, URL and redirect,
enforces the five-second remote deadline and limits the bytes read.

Call `State::refresh` with `Refresh::Configuration` when loading or
replacing a plan. Use `BeforeTurn` with that same plan before delivering
pending input. This rechecks files and keeps remote content until a reload.
Rebuild the plan to discover new glob matches. Use `Read::Unavailable`
for temporary failures, `Read::Missing` for absent sources and an error
for denied access. Review changes, including removal of all guidance.
Call `Update::commit` after recording delivery. Keep snapshots private.
Use `State::restore` followed by a configuration refresh after a restart.
Keep the state during an authorized move within the same trust boundary.
Call `revert` after committing a session revert.

Use `Roots::plan_with` to select project, global and Claude discovery
independently. `Discovery::opencode()` enables all three. With project
discovery disabled, relative settings resolve from the enabled global
directory. Explicit URLs, home-relative and absolute paths still need
the application's review. To disable instruction access completely,
omit discovery and reads.

For event-driven refresh, create an `instructions::watch::Watch` for
one approved location with the same settings and reader policy.
Choose a quiet period or pass `watch::DEBOUNCE` for 100 milliseconds.
Call `scan` immediately and again at `deadline()`. Use elapsed time
from a single monotonic clock. Inspect `scan.plan().paths()` even
when `scan.update().changed()` is false. Install subscriptions for
those paths, admit the documents and call `commit()`. A dropped or
failed scan remains due. Queue events during the scan and publication,
then pass them to `notify` with their original timestamps. Keep watch
paths and contents private.

For one subscription per parent directory, collect the approved paths
as a vector of owned paths. Pass it as the direct files argument to
`config::watch::Inputs::plan`, with empty roots and references and
`Match::Exact`. Each `Watch::Entries` groups the sorted, distinct names
under that directory. Forward just the matching absolute paths to `notify`.

Local events rediscover glob matches while retaining remote bodies.
Use `configure` to refresh all sources after changing settings.
Use a fresh instance on a change of trust domain. OS watches, scheduling
and decisions about retries and prompt delivery stay with the host.

`Sections::ordered` yields your selected text in native order without
adding separators. Decide how to format and deliver each section. After
an authorized file read or directory listing, use `Roots::nested` with the
directory and the instruction sources still visible to the model. Rebuild
that set from history after compaction so dropped guidance can load again.

Use `Roots::after_read` with a `Target` and ordered filenames to include
fallback files. It skips a directly read primary guide and stops at a
visible higher-priority name in each directory. Keep the actual read
and publication serialized within the session. Bound file reads to
512 KiB plus a byte to detect oversized files.

For a local workspace with symlinks, use `Roots::nearby` with the
original absolute paths, including the working directory. Implement
`instructions::Local` on the reader to resolve identities. The walk
starts below the most specific matching root. A link inside that tree
keeps its display path. Two aliases to one guide yield one document.
Provide only visible file paths in the same local environment and
recheck access at each resolution and read.

### Rewind an instruction history

Use `instructions::history::History` for a private log of named JSON
sources. This is independent of discovery and prompt rendering.

1. Start with an empty history per session. Pass reviewed observations
   to `prepare` before a turn, in the order your renderer should use.
   Use `files` to encode approved documents for `core/instructions`.
   Use `api/<key>` for session entries. A client entry key begins with
   a lowercase ASCII letter or digit and can also contain periods,
   underscores and hyphens. Its JSON value may occupy up to 256 KiB.
2. Report removals explicitly. A JSON null is a value. Unavailable
   sources block initialization and retain their last value on later
   turns. On a policy denial stop before preparing the turn.
3. Review `changes` and render only approved guidance. When `sequence`
   is present, save the delta, additions and delivery record together
   under the current session identity. Include the empty first revision.
   Call `commit` only after durable acceptance. Drop a failed proposal.
4. On restart, verify journal ownership and continuity and call `replay`
   from the first retained revision. Resolve each digest from the private
   value store. A digest identifies content and grants no access.
   Restore into a fresh history and publish only after complete replay.
5. Use `at` to inspect a sequence. Use `rewind` to prepare the history
   strictly before a boundary or `compact` to start a new epoch with
   the current values. Save the replacement's `revisions` and `values`
   with the corresponding session change before discarding the old log.

The in-memory journal has a 16 MiB accounting budget per epoch. Keep
all keys, digests, changes and contents out of public events and logs.

## Run a local turn

Enable `opencode` and `sessions`. Start `execution::Generation` with the
resolved role and a `sessions::inference::Request` you constructed or
translated. Select the endpoint, authentication, prompt and tools before
admission. Set a finite role limit or enforce a deadline in your transport.
The final allowed request removes tool definitions and choice controls.
It retains previous calls, their results and your instructions.

For a synchronous turn, pass four callbacks to `Generation::run`.

1. Send the reviewed request and return the complete response bytes.
   Retry a transport failure inside this callback only when safe.
2. Observe each validated step, including usage. Return an error to stop.
3. Check the schema, resource and permissions for each call. Return an
   owned permit with the approved arguments. Returning an error here stops
   the entire batch before execution.
4. Execute each permit once and record its effect before returning the
   model-visible text. Use `Error::Unconfirmed` for an uncertain effect.

Inspect `Stop::Provider` for the native finish reason, including truncation.
`Stop::Client` returns the entire batch when any call belongs to a proxy
client. Handle that batch at the gateway. No local call in it has run.

For interactive or parallel work, use `receive` or `stream` followed by
`finish`. Hold `Next::Review` while waiting for decisions. Call
`Batch::review` to bind single-use tickets to permits. Feed confirmed
results to `Pending::accept` in any order. When `outstanding` is empty,
`resume` builds the next generation in provider order. Dropping the batch
stops further admission. Cancel running jobs separately and reconcile
their receipts before retrying any work.

To use a compaction engine, start with `execution::Input::new` and call
`plan` before sending. On `Admission::Hold`, handle the engine action,
refresh usage and plan again. The builder receives the applied context
only when delivery can proceed. On a confirmed initial context rejection
call `Generation::rejected` and plan the returned input again. This retains
the step allowance. Keep the input ID stable and unique in the engine's
scope. Record only complete exchanges and use that same scope throughout.

### Require evidence before accepting an answer

For a host-managed persistent turn, call `Generation::run_verified`.
Supply the transport, observation, tool review and execution callbacks
and a verifier. The verifier inspects a provider response with no tool
calls. Return `Verdict::Verified(evidence)` to record your own proof of
completion, `Verdict::Stop` to stop without it, or `Verdict::Continue`
with a boxed, fully approved request. A continuation consumes another
step of the same turn. Include only the history and feedback you want
the provider to see. Client-owned tool calls return to the proxy.

Use `Schedule::until` with an absolute deadline and a list of times
remaining. Each threshold appears once in the transport's `Timing`,
including when several passed between calls. Supply your own reminder
text if needed. The driver checks time between callbacks. Enforce the
deadline inside long requests and tools as well. `Schedule::default()`
adds no deadline. No model, variant or prompt is selected automatically.

For manual verification, call `receive_for_review` or
`Streaming::finish_for_review`. A `Checkpoint::Candidate` retains the
step allowance. Consume it with `resume` or take the result with
`into_step`. Use the same schedule to check time before each dispatch.

## Decide whether to run tools

Give each project its own `approval::Queue`. Restore only trusted `Grants`
from that project's private store. Choose an explicit `Context` with the
current settings, home and fallback effect. Give `review` a `Request` with
every resource involved, including all subcommands and external directories.
The application supplies shell analysis and resolves filesystem identities.
`Target::file` builds checks for a canonical file. Recheck its identity
when opening it.

- A denial blocks the whole operation. A pending ticket exposes its request
  for review. A ticket belongs to one queue.
- Pass the current context to `reply`. A new denial takes precedence.
  `Once` settles a single request. `Always` requires matching, reviewed
  patterns and a callback to atomically publish the new grant record against
  the previous one. A failed publication grants nothing.
- Rejection settles all pending requests in that session. Notify every
  affected waiter. Withdraw cancelled tickets. To revoke grants, edit a
  trusted snapshot, publish it and replace the queue after cancelling waiters.

To include private rejection feedback, call `reject(&ticket, feedback)`.
Notify the waiters in `settlement.settled`. Consult `feedback(ticket)`
for each waiter. Only the selected request receives the text. The host
decides whether to show it, store it or share it with a model.

For managed tools, inspect `Context::controls` on the full request.
A denial of `experimental.tool.auto` requires fresh approval each time.
A denial of `experimental.permission.save` on the target or proposed
pattern disables remembered approvals. An action already allowed by
the agent can still run. A `tool.use` denial blocks execution.

For an event bus, use `approval::broker::Broker` with a trusted grant
snapshot. Supply the source message ID and any mandatory review flag
to `review`. Use one broker per authenticated principal and project.

1. Call `claim` before announcing a reply. Keep its handle until you
   know whether the announcement succeeded. Release your own lock when
   waiting for the bus. Call `failed` on definite publication failure.
   Cancellation and shutdown prevent a failed reply from reopening.
2. Call `published` after confirmation, with current settings and an
   atomic grant writer. Select `SaveFailure::Deny` to fail closed or
   `AllowOnce` to honor a published approval if persistence fails.
   Reconcile uncertain storage before further approvals. Notify the
   waiter even on failure and run a tool only on a confirmed allow.
3. Review `Outcome::follow` separately. For rejection, claim rejections
   for the remaining calls from that session and message. Share feedback
   only within the reviewed group. For a saved grant, use `claim_covered`
   with each candidate's own context. Skip candidates that return `None`.
   Publish and confirm each acquired claim. A competing reply can win.
4. Withdraw requests whose tools stop waiting. On shutdown use `close`
   to cancel all remaining waiters, including those awaiting publication.

For local processes that share approvals, use
`approval::Durable::open(&private_root, project_id)`. Select an absolute
private directory outside the checkout for each principal. Protect its
ancestors and set the Windows ACL in the host. Review and reply through
this queue. It reloads saved grants under a project lock before each
decision. No lock is held while asking the user. Use `grants` to inspect
saved patterns and `revoke` to remove one. A busy or damaged store blocks
approval. Rejection and withdrawal still work. After a write error,
inspect the stored grants before deciding whether to resume.

Use `policies().provider_blocked` to check a provider and its integration
account. For a plugin use `policies().plugin` with both the original spelling
and the verified installation identity. Explicitly identify remote sources.

## Use individual file tools

Select each `tools::files::Tool` explicitly. For instance, offer `Patch`
to a patch-capable model and `Edit` and `Write` to another. Send the
selected names, descriptions you supply and `schema()` values. Bind only
those names on return. The kit adds no prompt text.

For OpenCode's model filter, call `Tool::visible_for` with the selected
alias, provider model ID and full Code Mode flag. Use the result only
within the set you approve. It never enables a tool on its own.

1. Supply a directory, optional worktree and resource limits in `Scope`.
   Call `prepare` with decoded arguments and a resolver for existing
   and prospective paths. Normalize aliases, case and links before
   returning an absolute path. Present all `checks()` together, including
   any outside directory, to your approval queue. Recheck identities at use.
2. For `Read`, use an authorized snapshot and call `page`. The optional
   `local::Snapshot::open` accepts a file byte limit and a directory
   entry limit. A page reports shortened lines and the next offset.
   Media detection selects an attachment type. Validate and process
   its bytes before sending it to the chosen model.
   For native file paging, offer `files::NativeRead::schema` and bind the
   arguments with `NativeRead::prepare`. Authorize its `checks` before
   opening the snapshot. After media detection use `range().text` for
   file bytes or `range().directory` with your name comparator for a
   listing. Negative offsets count from the end of a file. A position
   past the end shows up to 100 final lines. Render line numbers, omitted
   content, oversized excerpts and continuation offsets in the host.
   The text cap applies before adding your presentation.
3. For `Search`, authorize the root and pattern. Supply a trusted absolute
   ripgrep path. Use `command` with your launcher and `decode` on bounded
   output. With `sessions`, `run` takes an admission callback and handles
   private pipes, timeout and cleanup. Apply your filesystem restrictions
   to the whole child. Filtering hits cannot protect inaccessible files.
4. For `Edit`, call `preview` with a bounded reader such as `local::text`.
   Use `preview_with(edit::Matching::Native, reader)` to opt into
   normalized line endings, typographic punctuation and whole-line
   matching that ignores trailing whitespace. Exact matches take
   precedence. Inspect both sides of the diff before publishing a
   normalized match. A mixed-ending edit can require extra comparison
   space to align unchanged lines.
   Native mode keeps a UTF-8 byte order mark on edits, overwrites and
   moves. Leading marks are excluded from matching and collapse to one
   in the output. The original bytes still determine conflicts and size
   limits. Use `preview` to keep literal replacement semantics.
   For native diagnostics, inspect `Proposal::issue` before planning
   and use `Plan::preview_reporting`. A missing or ambiguous replacement
   reports its path and count against the same snapshot. To show excerpts,
   call `conflict.hint` with a callback that authorizes every
   `target.checks("read")` and alias for this viewer. Keep hints out of
   logs. The closest lines may be unrelated. A replacement that already
   appears in a file can be a coincidence. Verify any proposed retry.
   Budget exhaustion while computing a hint leaves the edit rejected.
   Review the exact changes, including every new parent, move and deletion.
   Apply them to an in-memory workspace, commit them in your storage
   transaction or call `publish` in a trusted local checkout. Optionally
   [format the changed files](#format-changed-files) under your own policy.

Keep a writer lock during local publication. The adapter stages replacements
and backups, checks all input contents again and attempts to restore files
on error. Other readers can see intermediate changes. Empty parent directories
can remain. Reconcile affected paths after interruption or `Error::Partial`.
Use OS confinement for untrusted concurrent filesystem activity.

### Format changed files

Call `tools::formatter::Formatters::resolve` with the selected settings.
Without `formatter`, or with `false`, the list is empty. With `true`,
use the 26 built-ins. A settings object can disable or override a
built-in and append named commands in declaration order. Match only the
last extension with its original case. For example, `guide.part.md`
matches `.md`. Use a leading dot in extension lists.

1. Use `matching` on the published path. Supply trusted project facts
   to `Project` and check each entry's `requirement` with `supports`.
   Inspect `entries()` for the full command order. Pass reviewed
   `(basename, text)` pairs to `Project::from_ancestors`, starting in
   the project directory and ending at the worktree boundary. Supply
   empty text for presence markers like `.clang-format`. Each Python
   filename contributes its nearest copy. Node and Composer dependencies
   accumulate across directories. Alternatively use `Project::observe`
   for one file at a time, selecting the nearest copy yourself for Python.
   Rebuild these facts on project changes. The
   broader `manifest` helper also collects peer and optional dependencies.
   For Air and uv, review the arguments from `Requirement::probe`, run
   the approved check under your execution policy and pass the exit
   result and bounded output to `record_probe`.
   For presets resolved through npm, `Requirement::npm_package` gives
   the package name, including `@biomejs/biome` for Biome. An explicit
   command uses the executable specified by the override. Verify the
   selected package installation and executable independently.
   Treat project commands, formatter configuration and plugins as code.
2. Resolve the requested program to an approved absolute executable.
   Call `Entry::command` with that path, the project directory, the
   file and an explicit base environment. Configured variables override
   the base. The JavaScript presets for Oxfmt, Prettier and Biome
   set `BUN_BE_BUN=1` unless explicitly overridden. The process inherits
   no other environment. The first `$FILE` in each argument expands
   to the absolute path without shell evaluation.
   Review the result and apply your sandbox before execution.
3. With `sessions`, use `after` for each published change under the
   writer lock. Supply your process limits and command builder. Skip
   unavailable tools with `Ok(None)`. Return an error for denial.
   A nonzero exit with unchanged contents allows the next formatter.
   The first successful command ends the sequence. Use the report's
   refreshed contents for the next file snapshot. Reconcile on error
   or cancellation, including any files a formatter might have created.
   Use `after_native` to restore the published file's byte order mark
   after a successful command. This opts into a checked file replacement
   if the command added, removed or duplicated the mark. Both methods
   report the final file contents, including any mark.

## Generate images and videos

Expose only the enabled modalities with eligible connected models.
`tools::media::Kind::schema` describes the arguments. With `relay`, pass
parsed input, current policies and `api::catalog::media::Options` to
`Catalog::media`. Supply an ordered list of approved account and model
selections. The configured default has priority when compatible. An
explicit model must match an eligible selection exactly. Include the
variant after `#`. The configured video duration applies only to that
default model when the user omits a duration.

Resolve paths on the service host. Review the actual model, prompt,
reference reads, destination write and any external directories with
`Plan::record` and `Plan::checks`. Use a private workflow store for one
authenticated server and tenant. The generation endpoints use the
server's global binding. Verify it matches the selected connection in
the transport before attaching credentials or disclosing data.

Use `Plan::enqueue` with a stable tool call key. Return the receipt to
the caller and run `Plan::advance` in a worker. Submit, publish and notify
each have their own durable claim. Poll videos at host-selected intervals.
Apply byte limits in the transport. The host verifies media and stores
image bytes privately. Only the reference, digest and metadata enter the
result log. Check the content again before saving it at the reviewed
destination. A provider filename cannot select that path.

To recover, reload the original input and model selection from the
private job record and rebuild the plan against a fresh catalog. A changed
record cannot advance the job. Reconcile a running claim using its
operation ID before settling it. Cancel idle jobs with `Store::control`.
Local cancellation cannot cancel remote video generation. The host owns
retention, including cleanup of abandoned staged images.

## Search the web

Resolve `tools::websearch::Mode::from_config(settings.values())` before
advertising the tool. Hide it when disabled. With no configured provider,
have the user select one. Only the application can enable random selection.
The model supplies a query. Each recipient can have separate credentials,
billing and disclosure rules.

Keep one `websearch::Pool` per workspace and server instance. Pass it the
connected, permitted provider IDs, a chooser, a monotonic clock, a reviewer
and the search transport. With `relay`, use `Location::search_providers`
then `Search::execute` for discovery, provider policy and random selection.
Review the query and recipient together on every attempt. Treat links,
titles and page excerpts as untrusted results. Fetching a link needs its
own approval.

For SDK search, use `api::services::Providers::from_data` with the result
of `websearch.providers` unwrapped by a current `Directory`. Pass the
approved provider ID, query and policies to `prepare`. Send `input()` once
to `websearch.query` in the same directory. Pass the unwrapped result to
`confirm` to check the provider and result fields. Refresh the inventory
after a change of directory, account or backend.

Random mode remembers a successful provider for the session. Call
`Pool::forget` on move or close. Classify an explicit rate limit with
the parsed retry delay when available. The default is 60 seconds.
Explicit quota and service failures exclude a provider for 15 minutes.
These timers affect other random searches in the workspace. Return
`Failure::Uncertain` on lost delivery. Cancellation, uncertain delivery
and malformed results stop the search. A fixed selection never switches
to a different provider.

## Ask an interactive question

Advertise `tools::question::Form::schema` when the client can present
questions. Supply a session ID, fresh form ID and title to `Form::new`.
For a local client, display `body()` after reviewing `check()`, then
validate the reply with `answers()`. A single choice uses a string.
Multiple choices use an array of strings. Both accept free text.

For a connected client, keep the original batch and identifiers with the
suspended tool call. Use `Session::ask` to review and publish the form.
Send `Session::answer` with the user's selections or `None` on dismissal.
After an event or reconnect, use `Session::question` to reconcile the
same form. Wait while pending, cancel the tool on dismissal and deliver
an answered result once in the original question order. Serialize
writers and record delivery before replay. Keep private answers out of
diagnostics and separate from permission decisions.

## Review a shell invocation

Bind a model input with `tools::shell::Input::parse`, then call `prepare`
with the selected dialect, location, worktree, home and a path resolver.
Use the resolver on the execution host to check the actual directory
of each path, including symlink destinations and planned writes.
Check the original directory again at launch.

The built-in scanner splits literal command lists and pipelines. It
handles common quoting and directory changes. Directory inference is
best effort and cannot predict aliases, subprocesses or interpreter
behavior. Use a narrow allowlist and a sandbox. Keep the original
`Plan::checks` in the approval request. A whole-command review for
unanalyzed syntax requires a one-time decision. A shell or external directory deny rule blocks
such an invocation. Inspect suggested prefixes before saving an approval.

Use `Plan::configure` to append the approved source to a host-owned command
with the interpreter, flags and environment already set. Enforce the
timeout when running that command. The optional preset uses two minutes
for foreground work and no deadline for background work by default.
Apply `with_timeout` to change either. With `relay`, use `Plan::start` on
the same server location and interpreter. Save the returned shell ID to
reopen, read output and handle cancellation or background completion.

## Read text from a URL

Enable `opencode-web` for `opencode::tools::web`. Provide `Fetch::schema` as
the input schema and parse an approved preset with `Fetch::opencode`.
It selects Markdown when the model omits the format and accepts a timeout
of 1 to 120 seconds. Use `Fetch::new` to supply the format and deadline
directly. Set separate limits for redirects, decoded response bytes,
converted text and the visible prefix.

Use `Fetch::check` for the initial permission review. In `Fetch::run`,
check the canonical URL of each hop, including the first one. Review
the exact scheme, host and port before saving a site approval. Give the
transport a GET client without ambient credentials, cookies or automatic
redirects. Check the resolved address and peer identity at connection
time. Enforce the remaining deadline and decompression limits on every
read. Return redirects separately from content.

HTML can be returned as supplied or converted into plain text or Markdown.
The converter handles common structure, links and preformatted code. It
does not run scripts or load linked resources. Keep returned text private
and treat it as untrusted data. Escape raw HTML before display. When a
document exceeds the preview budget, the application stores the full
converted text and supplies an opaque reference. The preview ends at a
UTF-8 character boundary.

## Manage MCP connections across directories

Enable `opencode` and `relay`. Use `opencode::mcp::Plan::parse` with
the expanded V2 `mcp` object, the server name and a resolver for the
actual local working directory. Review the command and effective
environment or the endpoint, headers, account and OAuth configuration.
Keep the plan private. The application owns authentication and I/O.

The optional V2 settings use a 30-second startup and catalog timeout
and 12 hours for execution. Global `timeout` values are milliseconds.
Per-server overrides replace individual fields. For model preparation,
poll `Plan::wait` with the original setup start. It returns at most the
time left in a two-second window and skips the wait for cached servers,
disabled servers and background retries.

1. Create a `Pool` for one client identity and capability set. Provide a
   `Scope` per caller. Change the revision whenever the effective login,
   inherited environment, sandbox or transport changes.
2. Call `acquire` with separate review and open callbacks. Approve reuse
   as well as each new channel. Have the transport enforce the startup
   timeout during connection and each `Delivery` timeout during exchange.
   Implement cleanup when the channel drops. Forward input requests to
   the invoking directory.
3. Use `Lease::with_client` for discovery, list changes and approved calls.
   A peer supports one exchange at a time. Queue work outside the lease
   on `Busy`. For a lost exchange, reconcile effects before deciding how
   to continue. Drop the lease on disconnect or directory shutdown. Use
   `revoke` for a lost peer or credentials and `revoke_all` on host shutdown.

Auto mode probes with `server/discover`. Unsupported methods or revisions,
a remote HTTP 5xx response or a local discovery timeout can trigger a
fresh classic connection. Choose `Mode::Legacy` to skip discovery or
`Mode::Discover` to require the modern protocol.

For slow local servers, opt into `Pool::with_stdio_recovery(probe)`.
The automatic probe uses the shorter of that interval and the startup
timeout. On timeout or an empty end of stream during the automatic
probe the pool asks to start a fresh private process for
classic initialization. If the server rejects the version and explicitly
advertises discovery, the pool offers one fresh modern attempt. A pinned
modern server gets one private retry on timeout, using discovery both
times. Each replacement gets its own startup timeout. Enforce an overall
deadline in the host and refuse launches past that deadline.

Only modern connections can share a catalog. Remote servers default to
pooling. Local servers require explicit pooling, the same effective launch
directory and a host outside a remote workspace. Shared peers omit roots.
Different endpoint settings, scopes, timeout or protocol choices create
separate peers. Signed-in remote servers must also have the same name.
The last lease releases the connection.

Use `Managed::start(Trigger::Connect, now)` for explicit reconnection.
The setup worker refreshes a reused peer before reporting a connection.
Check `Lease::refreshes` for each holder of that peer. When it changes,
review the shared tool list and previously loaded prompts and skills
again. Reload resources and templates on demand. A failed list request
can leave the prior list available on a healthy peer. An explicit
invalidation retires it. For a standalone client, choose `relist` for
this behavior or `refresh` to discard the previous snapshot first.

Use `Setup::connect_when` to wait behind a running exchange. The callback
should wait outside the client lock, check cancellation and return false
on timeout. Only lock acquisition is retried. On an HTTP 401, all
directories sharing that peer need sign-in. Replace the manager and
advance the account revision when credentials change.

### Publish a v2 MCP entry

With `opencode` and `relay`, use `opencode::mcp::publication` for
`mcp.servers` in JSON or JSONC. Choose the target version before
publication. The generic `hosts::entry("opencode", ...)` uses the
older layout.

- Use `Entry::encode` with a native stdio or HTTP connection and
  `Options` for protocol, pool, Code Mode, timeouts and disabled state.
  Unset options stay absent. A native OAuth callback URL becomes
  `redirect_uri` alongside `client_id` and `callback_port`.
- Use `Entry::parse` for a complete unexpanded definition, including
  `identity`, explicit `oauth: false`, scope, metadata URLs or secret
  references. Treat the entry and edited text as private. Validate
  effective endpoints and paths after expanding the approved configuration.
- Use `Entry::from_legacy` for a single server directly under `mcp`.
  It preserves protocol pins, maps `enabled` to `disabled`, expands a
  numeric timeout across all three phases and converts OAuth field names.
  It refuses ambiguous or unsupported fields. Review the replacement
  before publishing it.
- Pass the source, format, server name and `Edit` to `edit`. Use
  `Create` for a new name. For `Replace` and `Remove`, supply your last
  published value from the ownership record. To move a v1 registration,
  use `Migrate` with both the owned v1 value and the reviewed v2 replacement.

The function returns text for review. Check that the file still matches
the source before writing. Retain the new private entry value only after
successful publication.

### Manage a server in a directory

Create an `opencode::mcp::Managed` for one plan and scope. Replace it
when settings, permissions, account, environment or workspace change.
The product owns the clock, setup worker, retry policy and user interface.

1. Use `start(Trigger::Startup, now)` for initial setup. It respects
   `disabled`. Use `Trigger::Connect` for an explicit user request.
2. Move the returned job to a worker. Call `connect` with the pool,
   approval callback and channel factory, or `needs_auth` if the account
   requires sign-in. Return the outcome to the initiating manager.
3. While waiting, use `wait(now)` for the remaining model wait and
   `preview()` for private descriptions from the previous connection.
   Recheck permissions before disclosing any description. A preview
   cannot authorize an operation.
4. Call `publish` once. Obtain the active lease with `lease()` and use
   its actual catalog to select and review tools. A late result from an
   earlier setup cannot replace this lease.
5. Use `server()` to display the current status. The host can schedule
   `Trigger::Retry` after failure. Reconcile any uncertain tool effects
   independently. Use `disconnect()` to release this directory and cancel
   in-flight I/O separately through your worker.

### Follow remote changes between requests

With `relay`, use `mcp::subscription::Filter` to select lists and exact
resource URIs. Review URI disclosure independently. On a modern
`Client<Connection<_>>`, `subscribe` reserves a request ID and returns
the receiver and request. Send the request on the same connection.
Route each complete notification or terminal reply by
`subscription::id` and call `receive` on its receiver. On stdio,
send the frame from `cancel` to unsubscribe.

For a managed stdio connection with `opencode` and `sessions`, call
`lease.listen(filter, timeout)`. Use `watch.queued()` to take an event
collected during another operation. Call `watch.receive(timeout)` while
the child is idle to wait for an event. Other watches keep their own
events. A read timeout may interrupt a partial frame and retires the
child. Use `watch.cancel(timeout)` to send cancellation immediately.
Dropping a watch schedules cancellation on the next exchange.

For a managed HTTP connection with `opencode` and `sessions`, call
`lease.listen(filter, lifetime)`. Keep the returned watch and use
`receive` from a blocking worker. The HTTP host must allow other
requests during the response stream. Drop the watch to cancel.

Check `Event::Acknowledged` for the subset actually supported. Refresh
those lists before relying on them. A list change invalidates the original
connection's catalog, including outstanding tool reviews. A resource
update reports the URI and grants no read permission. On closure or
interruption, recheck policy, establish a new stream and refresh again.

### Connect over Streamable HTTP

With `opencode`, `relay` and `sessions`, implement
`opencode::mcp::http::Host`. In the pool's open callback, return
`Http::new(attempt.plan, host)`. Use a separate host for each attempt.

To run Code Mode locally, you can pass `plan.with_direct_tools()`
to the pool. The returned plan asks compatible HTTP servers for
individual tools with `codemode=false`. Leave signed URLs on the
original plan. Local processes, loopback hosts, known strict hosts,
explicit query settings and plans with Code Mode off keep their
configured address.

Review `attempt.plan.transport_url()` on every attempt. The optional
query affects transport only. Keep the original `endpoint()` for OAuth
and account identity. If the server rejects the modified address at
startup with HTTP 400 or 404, the pool can offer a fresh attempt at the
original URL. Both attempts share the startup budget. Refuse the new
attempt to stop. No tool call is retried.

1. Approve the expanded URL, headers, login and permitted tool argument
   disclosure before connecting. Keep redirects and automatic retries
   off. Provide TLS verification, authentication, proxy and network
   policy in the host.
2. In `post`, use the supplied URL, headers and JSON bytes. Enforce the
   deadline through the last body read. Bound response headers and decoded
   bytes, keep duplicate fields intact and close the stream on drop.
   Return the original status so discovery can distinguish a protocol
   mismatch from an authentication or delivery failure.
3. Inspect notifications in `notification`. For legacy input, allow a
   second POST while the original event stream remains open. On an expired
   session, acquire a new lease and review the outcome of the last call.
   A 404 with a matching JSON-RPC method-not-found reply leaves the
   session open for other operations. An expired session produces no
   release request.
4. Implement `release` to queue a legacy session DELETE if desired.
   Use the supplied URL and headers with the same account. The default
   callback does nothing.

For transient failures, implement `Host::retry` to review an individual
retry of discovery, initialization, a listing or a resource read. The
default declines. Review the server, directory and private parameters,
including the URI for a read. Some generated resources have side effects.
Handle absent routing information during shared discovery. The host
must check authorization again when sending.

Return `retry.opencode_delay()` to follow the installed client's
discovery rules. Under automatic negotiation a refused discovery
probe can lead to a separately reviewed legacy connection. A pinned
probe stops on HTTP 408 or 429. A catalog request on an established
connection can retry both statuses. Use `Some(retry.suggested)` for
delays of 250 ms and one second across all eligible methods, or
choose your own interval. Waiting and both additional attempts share
the original deadline. Eligible failures are HTTP 408, 429 and 5xx
except 501. Use `Failure::NotSent` for a temporary connection failure
only when no bytes left the client. Report uncertain delivery as
`Unavailable`. A retry gets a fresh request ID. Tool calls, prompt
requests, input answers, stream opens and response decoding errors
never use this callback.

The adapter supports JSON replies and request-scoped event streams.
It mirrors modern method, name and annotated tool parameters into
headers. Inspect `x-mcp-header` in the tool's input schema before offering
that tool. Header fields can be visible to intermediaries. Exclude them
from diagnostics. Invalid annotations exclude the affected tool.

If a modern server rejects a call because a mirrored header changed,
`Client::call` returns `mcp_header_mismatch` and forgets the tool list.
Use `Client::call_with_refresh` only with a server you trust to check
headers before running the tool. Its callback receives the attempt,
definition and arguments. Review both `ToolAttempt::Initial` and
`ToolAttempt::Refreshed`. A fresh review can disclose different fields.
The client checks the new input and output schemas and allows at most
one new call. Delivery failures and refusals after input never trigger it.

For bound tools, `opencode::tools::mcp::Catalog::invoke_detailed`
preserves the client error code. Drop the old catalog and its approvals,
refresh, bind again and review before dispatch. Keep error details private.

### Subscribe to a named MCP event

Enable `io.modelcontextprotocol/events` in the client's `extensions`
only when your application handles push events. Use a modern connection
with a server that advertises the same extension.

1. Refresh `mcp::Catalog::Events` on that connection. Inspect the
   delivery modes, argument and payload schemas and any `x-mcp-header`
   disclosures. The list omits malformed entries. Only a push event
   can open a stream. If the server advertises `listChanged`, use
   `subscription::Filter::events_list_changed` and refresh after changes.
2. Create `mcp::events::Request::new(name, &arguments)`. For replay,
   `resume(cursor)` sets an hour limit unless you set `max_age_ms`.
   Bind saved cursors to the account, server, session and exact arguments.
   Choose heartbeat limits or pass `Timing::opencode()` for an initial
   90 seconds followed by three missed heartbeats.
3. Call `lease.watch_event(request, timing, timeout, approve)` and review
   the supplied definition and request. For HTTP the timeout bounds the
   watch lifetime. Implement `Host::event_deadline` to bound blocking
   reads. Call `receive()` and drop the watch to close its body.
   For stdio the timeout bounds the opening write. Pump the child with
   `receive(timeout)`, poll `queued()` for interleaved events and
   call `cancel(timeout)` to flush cancellation.
4. Inspect the active notice for truncation. Reconcile any gap before
   processing deliveries. A dropped message carries no usable payload.
   Persist the cursor only after handling the event. A termination or
   silence requires an explicit decision to reopen. A header mismatch
   before activation invalidates the list and needs fresh review.

With your own transport, `Client::event_stream` returns a feed and a
request frame. Send it on the same connection and route notifications
and final responses by ID. Use `Feed::remaining` to limit reads and pass
the monotonic time to `Feed::receive`. The app decides whether to use
any received data.

### Poll for MCP events

Inspect the optional event `title` for display. Keep using its `name`
for requests. `mcp::events::Delivery::opencode` prefers push when both
modes are present. To poll, construct `Polling::opencode(request, cap)`.
The cap limits returned events locally. For explicit server page limits
use the separate one-shot `Client::event_poll`.

1. Use `lease.with_client` to call `position.read(client, approve)` on
   the same authenticated connection. Review the event definition,
   input and HTTP header disclosures. For a trusted peer that rejects
   a header mismatch before delivery, `client.poll_with_refresh` can
   request one new catalog and approval. A push-only change returns
   `None`. Reassess the definition before starting a stream.
2. Check `page.activation()` on initial delivery and after truncation.
   Reconcile any gap. Iterate `page.events()` for records and cursor
   positions. Deduplicate by event ID, as earlier events share the old
   cursor. After handling all events, commit `page.heartbeat()` along
   with the identity and arguments.
3. Schedule the next read of `page.accept()` after `page.delay()`.
   The next batch can follow immediately if more data is available
   and this page made progress. Otherwise the server delay has a
   three-second minimum. Set a different minimum with `with_floor`.
   Resume a persisted cursor with `Request::resume`. The age limit
   applies only to the first poll.

### Resume a publisher after restart

With `relay`, use `mcp::events::Replay` for one authorized publisher,
principal, definition and argument set. Append in occurrence order.
After each batch, call `checkpoint(scope, now, wall)` before exposing
new cursors. Supply a monotonic instant and a simultaneous wall-clock
duration from a stable epoch. Bind the private scope to the source,
principal and authorization revision.

Atomically store the returned bytes in private, authenticated storage.
They contain the arguments, schema, positions and event data. Check
the stored generation before use. After restart authorize the source
again, create an empty log with `Replay::new` and call
`restore(scope, now, wall, bytes)`. Use the current readings. Time
offline counts against the subscriber's replay window.

Open new subscriptions with fresh approval. Polling and push can resume
from the recipient's committed cursor. Handle a truncated activation
before processing more events. If the checkpoint is stale, too large
or invalid, keep delivery stopped until the application reconciles
the gap. The checkpoint size limit is `storage::LIMIT`.

### Run an approved local MCP server

With `opencode`, `relay` and `sessions`, return a
`opencode::mcp::stdio::Stdio` from the pool's open callback. Build a
`std::process::Command` from the reviewed local plan. Choose an absolute
executable and working directory, clear inherited variables, set the
allowed environment and apply your sandbox. The adapter starts the child
on its first exchange. A fallback attempt needs a fresh command.

Use a blocking worker. Supply a closure such as
`|transfer: Transfer<'_>| runtime.block_on(transfer)` with a long-lived
Tokio runtime, or implement `stdio::Host` for input and notifications.
The host can cancel by dropping the transfer. Keep the runtime alive
until the last lease closes. The adapter applies the shorter of the
operation timeout and the supplied process limit.

The adapter answers pings and collects notifications while reading a
reply. The host receives them at the next response boundary. It does
not listen while idle. Use your own `Channel` for continuous delivery.
Return observed changes from `take_changes` on custom transports. If a
list changes during refresh, fetch it again before binding. If a tool
list changes during dispatch, the result of that call remains available.
Discard pending approvals, refresh and select again before the next call.

Call `mcp::Client::take_change` when attaching a listener and after
each exchange. It consumes one flag per catalog, including changes
received during discovery. A resource change also raises independent
flags for templates and skills. Repeated notifications coalesce until
consumed. The host decides when to refresh.

### Handle a server's input requests

Enable input only when the app can review and display the supported
questions. Advertise the implemented `elicitation` modes in the client
capabilities, set a positive `Channel::input_limit` and implement
`Channel::answer`. A host using a direct `mcp::Wire` can opt in with
the corresponding two methods. The default limit is zero.

Route each question to the invoking directory. Treat the message and
destination as untrusted. Show the destination before requesting URL
consent. The app owns browser launch and any separate completion signal.
Accepting a URL records consent only. Return an explicit cancel action
when a user dismisses a form.

- For `Questions::Legacy`, return one answer. The next exchange sends the
  answer on the same channel and waits for the next server frame.
- For `Questions::Modern`, return one answer per key. The continuation
  keeps the original arguments and metadata and uses a new request ID.
  The library carries forward the server's opaque state.

The routed channel shares one execution timeout across the questions and
the final reply. Respect the remaining time while waiting for a user.
An invalid answer, exhausted budget or uncertain delivery stops the
connection. Never restart the operation automatically.

### Sign in to a remote MCP server

The optional `opencode::mcp::oauth` helpers prepare private requests.
The application owns discovery, the browser, the callback listener, HTTP
delivery and confidential storage. Never log a URL, form, registration
or token response from this flow.

1. Review the MCP endpoint. Check `Plan::metadata_override` when choosing
   metadata sources. Resolve and authenticate the issuer and review the
   authorization, token and registration endpoints before use. Call
   `provider` with a stable account key, trusted issuer, discovery JSON
   and the scope from this resource's challenge. A configured scope takes
   precedence. The provider must advertise S256.
   Alternatively call `Plan::discover_oauth` with the Bearer challenge
   parsed by your HTTP stack. Use `Challenge::default()` when no hint
   was received. Review each destination before fetching JSON without
   credentials or redirects. Return `Ok(None)` only when the document
   is absent and you approve fallback. A configured override wins over
   a challenge URL. Otherwise discovery tries the resource path and
   then the origin. Select an issuer index after reviewing the endpoint,
   resource and candidate list. Returning `None` declines the flow.
   Check `Discovery::metadata` and use `Discovery::provider` to bind
   it to a principal. The resource indicator on forms may identify
   the origin. Only present the token to the exact configured endpoint.
2. Ask for `preferred_port` with any private dynamic registration. Bind
   the configured loopback address and path, or use the IPv4 loopback
   address and `/callback`. If an old dynamic port is busy and no port is
   fixed, choose another free port. Pass the actual port to `client`.
   A configured ID has priority. The app can supply its own reviewed
   client metadata document when supported and using the default redirect.
   Otherwise review dynamic registration or reuse a matching saved one.
   Keep the result of `registration()` in the account store.
   Check the proposed scope as part of reviewing the registration.
3. Call `begin` or use `begin_with` to provide fresh state and a PKCE
   verifier from a host library such as Connection Kit. The host opens
   the private URL, sets an expiry and accepts only the expected callback.
   A user on another machine can paste the full loopback URL. Pass it to
   `complete` once. The library checks the target, state and issuer.
4. Review the token destination. Send `Post::form` once as
   `application/x-www-form-urlencoded` with redirects disabled. A configured
   secret uses the `client_secret_post` method. Return the bounded response
   to the caller. Inspect the granted scope and store the grant privately.
5. Check permissions and expiry before using `access` for this exact
   account, server and resource. Serialize refreshes per account. Consume
   the prior grant with `refresh`, save the replacement atomically and
   revoke connections using the old credential revision. Sign in again
   after an uncertain exchange. Do not retry a rotating credential.

For a connection that handles renewal, create an `oauth::Account` with
the reviewed client. Keep it under the same exclusive account lease
as its private storage. Call `install` with a new or trusted saved grant.
Check expiry and scope before every `present`. Save its `Presentation`
with that request and pass it to `unauthorized` only on a 401 from
the selected resource. A late response returns `Superseded` if another
exchange already replaced the grant.

Use `refresh` to renew early. On `CurrentOnly`, keep using the access
token only until it expires or the server refuses it. On `NeedsAuth`,
sign in again as the same principal. Save `saved()` atomically after
each exchange, including errors. An absent grant means clear the stored
credential and keep the selected account. On shutdown, call `close`
before transport cleanup. It permits one last use of a current token
already presented to this resource and prevents further refreshes.

For a dynamic client, call `discard_rejected_registration(&mut cached)`
under the same account lease. Save the cache and grant together. A
token endpoint that explicitly rejects the client clears the matching
registration. Rejection of the grant alone keeps it for the next login.
You can defer the decision on `CurrentOnly` until `NeedsAuth` while
keeping the account in memory. Pass the resulting cache to
`Provider::client` on the next sign-in.

Choose `ScopeRetry::Never` for a single request. Choose `AllowOriginal`
only if the application still authorizes the original grant. An explicit
`invalid_scope` response to a scoped refresh then allows one request
without scope. Check the returned grant before use.

## Offer MCP tools to a model

Enable `opencode` and `relay`. Use one `opencode::tools::mcp::Catalog`
per generation and principal. Pass client, application and plugin names
to `new` to reserve them. On each authenticated `mcp::Client`, call
`refresh(mcp::Catalog::Tools)` before binding it to its connected server.
Keep the connection open for the whole turn.

Pass the effective server `codemode` setting to `bind`. Review the raw
server, name, definition and permission action. Select `Exposure::Direct`,
choose a JavaScript path with `Exposure::Nested` or return `None` to hide
the tool. A server named `docs-api` offering `lookup.key` uses the action
`docs-api_lookup_key` on resource `*`. Collisions reject that server's
entire selection. Treat descriptions and schemas as untrusted input.

Use `bind_opencode` for OpenCode 2.7 listings. Pass the negotiated
resource capability. Inspect the original candidate and the projected
tool together. The projection stabilizes input schema ordering and
hides app view links when the server offers no resources. It preserves
app visibility metadata. Enforce that audience when choosing which
tools to expose. Approval and argument checks use the original contract.
Use `project_tool` separately for display or comparison.

Pass the projected definition to `app_view` for the model and app
audiences and optional view URI. Filter each audience before dispatch.
Treat `idempotent_hint` as untrusted metadata. Your product decides
which calls can safely be repeated.

For a warm interpreter, keep a `Listing::default()` within one workspace,
principal and policy. Call `reconcile(&catalog, install)` with each
freshly bound catalog. The callback receives the changed offers.
An unchanged listing skips installation. A failed installation leaves
the last published listing in place so you can retry. Use
`Catalog::listing()` for a standalone comparison. Always route new
calls through the fresh catalog and discard approvals on reconnect.

With `sessions`, pass `declarations(execute)` into request preparation.
Set `execute` to false if Code Mode is unavailable. This exposes the
nested tools directly. Pass the same choice to `dispatch` for a step
containing only hosted MCP tools. Review both the action and the original
destination and arguments. Select which result fields the model may see.

For individual calls use `prepare` and consume the approval with `invoke`.
With `opencode-execute`, pass each tool's `definition()` to the JavaScript
catalog below. During nested review use `Origin::Nested` with the direct
action. Keep approved calls in order for dispatch. Discard unused approvals
on cancellation, timeout or policy changes. A successful exchange may
contain `isError: true`. Inspect that flag and keep private metadata local.

Forward list changes with `notify` and call `disconnect` on loss of
readiness. Discard outstanding model requests before rebuilding the catalog.
Reconnect and discover again before retrying any operation whose effects
you have reconciled.

### Session context, prompts and resources

Use `Candidate::grouped` for a path such as
`tools.context_7.find_docs`. Use brackets for property names such as
`tools["docs-api"].lookup_key`. With `mcp::Connection`, the catalog's
`instructions` method exposes the original server text for review and
the visible script paths. It omits servers without exposed tools and
omits the paths for direct execution. The app decides whether to use
any instructions in a model request.

Use `bind_session` with an explicit session ID only for servers allowed
to receive it. This sends the ID to the server as `ai.opencode/sessionID`
in tool request metadata, including nested calls. It has no authority
and the recipient might log it. Ordinary `bind` omits it.

Refresh the prompt, resource and template lists of interest before
binding the connection. Call `bind_library` instead of `bind` for a
server that provides only those catalogs.

- Use `select_prompts` to reserve local commands and select MCP commands.
  Pass the normalized name without a slash to `prompt`. For example,
  `context_7:find_docs` with `react "server components"` fills the first
  two arguments in declaration order. Review their values before sending.
  Inspect the returned messages before using them.
- Authorize `resources` with `opencode_list_mcp_resources` on the server
  name. Separately authorize `read` or `read_template` with
  `opencode_read_mcp_resource` on the server name, a colon and the complete
  URI. For templates, review the expansion as well as the destination.
  Check every returned content item before disclosing it.

## Combine tools in JavaScript

Enable `opencode-execute` to use `opencode::tools::execute`. Construct a
`Catalog` from the direct names, descriptions and JSON argument schemas
you want to offer. Set a nested path such as `files.read` to allow use
from JavaScript. Leave it absent for direct-only tools, including MCP
servers that disable Code Mode.

To offer batching advice, call `execute::Guidance::for_limits` with
your limits and full Code Mode setting. Put the selected system text in
`instructions::Sections::code_mode` and use the execute text in your tool
description. Use the separate shell advice only if each call starts its
own process. You can edit or omit each piece. The host controls which
calls can run together and must check every call independently.

When execution is allowed, expose `Catalog::schema` and the definitions
from `direct(true)`. Build descriptions from `nested()` as appropriate for
your model. If the execute permission for `*` is denied, expose the tools
from `direct(false)` under their own permissions. Agent Kit does not insert
instructions into a session.

Pass an async function body to `Catalog::run` with explicit limits, a
`Cancel` handle and your implementation of `Host`. For example, given a
reviewed `files.read` tool accepting a `file` field, the model can request
two reads and return just the names.

```js
const pages = await Promise.all([
  files.read({ file: "guide.md" }),
  files.read({ file: "notes.md" })
])
return pages.map(page => page.file)
```

Review the source first. For each nested call, apply the same resource,
plugin and permission checks as for a direct call. The host receives
approved siblings together and may run independent calls concurrently.
Respect the deadline and cancellation in the transport, bound responses
and return one reply per call in request order. Reconcile any uncertain
side effects before retrying a script.

Each invocation has a fresh QuickJS context without a timer, ambient
filesystem access or module loader. Enable `fetch` explicitly for HTTP and HTTPS requests
through the same review and dispatch callbacks. The adapter supports text
and JSON response bodies. Check every requested method, header, body,
resolved destination and redirect. Keep credentials in the host.

Use a separately sandboxed process with an independent watchdog for
untrusted programs. The engine limits heap, stack, time, total exchange
bytes and nested calls. Native allocations, transport operations and
interpreter defects still require host isolation.

### Let scripts read and change files

Return a session-scoped `execute::files::Backend` from `Host::files` to
offer `file(path)`. Creating a handle or a chain of byte slices does no
I/O. A script can keep a handle through a write and use the new length
on its next read.

```js
const source = file("report.txt")
const trailer = source.slice(-12)
if (await source.exists()) return file("copy.txt").write(trailer)
```

Use `allow` to review each read or edit. Resolve paths in your own
environment, authorize external directories, recheck the target and
apply byte and time limits at every access. Use `stat` for metadata and
existence. Open one stable snapshot with `Body::open` and start the
reader at the supplied offset. Agent Kit limits the reader to the
selected length. The script can request `text()`, `json()` or `bytes()`.

Only whole handles can `write`, `append` and `delete`. A write accepts a
string, byte array, array buffer, readable response or another handle.
Copying a handle streams the selected bytes directly through the host.
Use `Backend::read_limit` to change the 50 MiB ceiling for reads into
memory. Smaller script message budgets also apply.
Limit that transfer separately from the JavaScript message budget.
In `apply`, stage all bytes under the destination lock and publish only
after a complete read. Record the change in your own history. Treat
`Error::Partial` as an uncertain outcome and reconcile before retrying.

To allow an HTTP upload such as
`fetch(url, { method: "POST", body: file("output.bin").slice(0, 512) })`,
enable HTTP on the catalog and bind `Host::uploads`. Review each URL and
method. In `files::Transport`, authorize the file and destination together,
pin the peer, disable automatic redirects and return only shareable
headers. Each followed redirect consumes another call. A 307 or 308
reopens the approved range, so bind the source to a stable snapshot.
A 303 switches to GET and discards the body. Only the content type can
carry over to another origin with a file. The host manages credentials.

For an approved HTTP fetch, return `Reply::Download` from `Host::dispatch`
with a bounded reader, a decompressed byte limit, the final URL and only
headers safe for the script. The host validates each redirect and peer.
Close the underlying transfer on drop. The reader must observe the
original deadline and cancellation while blocked.

```js
const response = await fetch(url)
if (response.ok) return file("output.bin").write(response)
await response.body.cancel()
```

The script can consume the response once. Passing it to `write` or
`append` transfers bytes through the host. Calling `text`, `json`,
`bytes`, `arrayBuffer` or reading chunks via `body.getReader()` uses the
script's exchange budget. Each read across the host boundary consumes a
call. A transfer limit is an upper bound even for streams of unknown
length. Read through EOF before committing a write.

When the decoded size is known, call `download.require_length(bytes)?`
before returning `Reply::Download`. This also rejects a clean EOF before
the promised byte count. Use the size of the decoded representation.
A compressed response's wire length does not measure the decoded data.
Keep the previous file until the transfer completes. Retry with a fresh,
approved response.

File bodies on `opencode://` requests use the separate local API.
They must fit in the remaining message budget and decode as UTF-8.
Session and workspace checks apply to the resulting document.

### Run one script with installed extensions

With `opencode` and `sessions`, bundle `opencode::sdk::CODEMODE` as
`cells.mjs` in your isolated host. Use `execute` for a single program.
It checks the current scope and revision around authorization and
execution. Review the code, bindings and extension names on the
`execute` action. Pass an abort signal for cancellation.

```js
import { CodeMode } from "@opencode/codemode"
import { CodeModeBun } from "@opencode/core/codemode/bun"
import { execute } from "./cells.mjs"

const extensions = [CodeModeBun.extension]
const runtime = CodeMode.make({ extensions, limits })
const result = await execute({
  runtime, extensions, run, scope, revision, current, authorize
}, "return await Bun.file(name).text()", { name: "sample.txt" }, signal)
```

Here the host opts into OpenCode's Bun compatibility functions. Bind
the file services, permission checks and deadline in your Effect runner
`run(effect, { signal })`. Include those grants in `revision`. Recheck
them during each operation. Single runs select no extensions by default.

### Keep bindings across Code Mode cells

With `opencode` and `sessions`, bundle `opencode::sdk::CODEMODE` as
`cells.mjs` in a trusted, isolated host. Supply the matching
`@opencode/codemode` runtime and an Effect runner. Grant each tool and
extension its own checks, including revocation during a running cell.

Pass the same trusted `extensions` array to the runtime and `open`
when using persistent extension handles. Include their configuration
in your revision. The interpreter restores handles with the currently
bound services. Recheck access when a restored handle is used.

```js
import { CodeMode } from "@opencode/codemode"
import { Effect } from "effect"
import { open } from "./cells.mjs"

const runtime = CodeMode.make({ tools, hooks, extensions, limits })
const options = {
  CodeMode, runtime, extensions, run: Effect.runPromise, scope, revision, maxBytes,
  current, authorize, store
}
const cells = await open(options)
try {
  await cells.evaluate("let n = initial", { initial: 3 })
  const result = await cells.evaluate("return ++n")
  if (result.ok === true) console.log(result.value)
  await persist(await cells.save())
} finally {
  await cells.close()
}
```

Set `scope` to a private identifier for one account, location and session.
Change `revision` with the runtime build, tools, policy and extensions.
Supply a synchronous `current()` predicate. Return true from
`authorize(event, signal)` only for an approved action. Review code and
bindings on `evaluate`, and confirm the run ID on `resume`. Set execution
limits on the runtime. Keep snapshots, tool data and diagnostics private.

Inspect `bindings()` between cells. Use `unload(names)` or
`trim({ idleCells, minBytes })` with a scoped `store` implementing
`put(bytes)` and `get(key)`. Retain its blobs while checkpoints reference
them. `maxBytes` bounds each checkpoint, excluding external blobs.
For recovery, pass a private string ticket to
`open({ ...options, ticket, claim })`. Implement
`claim({ scope, revision, ticket }, signal)` to authenticate and atomically
consume a private record. Never accept caller-supplied snapshot bytes.

While a call is active, another task can request `suspend()`. On success
the original call returns `{ ok: "suspended", record }`. Persist that
record and use `resume()` once on its restored handle. A non-interruptible
tool can prevent suspension. Keep waiting for the original result in
that case. Mark only safe reads idempotent and use the runtime's stable
call keys to reconcile repeated attempts. `close()` interrupts pending
work and waits for cleanup.

### Store checkpoints in SQLite

Bundle `sdk::CODEMODE_CHECKPOINTS` as `checkpoints.mjs`. Give it a
private Node 24 `DatabaseSync` or Bun SQLite connection. Use a separate
namespace per trust domain. The connection must allow the module to
create its three tables and take its own write transactions.

```js
import { checkpoints } from "./checkpoints.mjs"

const build = Effect.runSync(runtime.experimental.session().save()).header.build
const records = checkpoints(db, { namespace, build, CodeMode, maxBytes, maxBlobBytes })
const writer = records.session(scope, revision)
const first = await open({ ...options, ...writer })
let ticket
try {
  await first.evaluate("let n = 1")
  await first.trim({ all: true })
  ticket = writer.save(await first.save())
} finally {
  await first.close()
}
const reader = records.session(scope, revision)
const second = await open({ ...options, ...reader, ticket })
try {
  await second.evaluate("return ++n")
} finally {
  await second.close()
}
reader.release()
```

Keep the ticket private. Save a suspended result with
`writer.save(result.record)`. Each save replaces the previous ticket.
A claim consumes it before running interpreter code. After a crash
during restoration, reconcile the outcome before restarting work.
Use one handle per live interpreter. Only its current owner can replace
or explicitly release the checkpoint. Set `maxBlobBytes` for each of
the staged and committed sets of unloaded bindings.

Choose when to save or retire a checkpoint in your application.
The store deletes an unloaded binding only after the last checkpoint
referencing it in that namespace releases it.

### Give a script access to local routes

Implement `execute::local::Api` and return that binding from
`Host::local_api`. This enables local requests even when you pass
`false` for web access to `Catalog::new`. A web-only host cannot
receive a local request. A script can then read the available roles.

```js
const response = await fetch("opencode:///api/agent")
const { data } = await response.json()
return data.map(agent => agent.id)
```

For a separate interpreter use `local::Request::prepare`, inspect the
request and call `send` with the binding, deadline and cancellation
handle. `local::ROUTES` limits eligibility to the 2.7.0 API subset.
The adapter accepts text bodies and unique string headers, strips
credentials and origin headers, and rejects session permission writes.
It returns redirects to the script or rejects them for `redirect: "error"`.
It never follows them.

Resolve and authorize each supplied directory in `Api::directory`. Use
the host's trusted location when none is supplied. In `Api::approve`,
check the request body and target as well as `request.check()`. The
`opencode_api` resource includes the method and path. The suggested
pattern may cover multiple sessions. Save it only on explicit approval.
Bind dispatch to the same instance, use the exact reviewed path and
query, and expose only safe response fields. The host owns authentication
and any additional restrictions on reads and mutations.

### Choose script scheduling

Use `execute::Scheduling::native(release, full)` to match the selected
server or choose `Foreground` or `Jobs` directly. The development
profile offers timeout, background execution and cancellation even
when full Code Mode is off. File and agent access stay independent.
Use `execute(description, freeform)` and `cancel(description)` to
build the offers you want to register. Opting into freeform lets the
provider SDK add options instructions and select a supported grammar.

For a raw call, use `decode` on the complete text. In job mode, an
optional first line such as `// @options: {"background":true}` carries
the scheduling request. Pass the resulting object or structured SDK
arguments to `parse`. Review the request before running it and retain
the original header for `replay`. Dispatch cancellation through
`api::automation::cancel::run` with a fresh authorized snapshot.

### Keep multiline data out of script source

Use `execute::Program::schema` to offer a script with optional
`timeout` in milliseconds and `background`. Call `Program::parse` with
the admitted session ID, tool arguments and your source byte cap. Put
each delimiter on a line of its own and choose one absent from the data.

```js
// @input: notes <<'END'
First line
Second line
END
console.log("processing", sessionID)
return inputs.notes.split("\n").length
```

Review the original request, including all data. `code()` retains line
numbers and `bindings()` supplies the session ID and optional inputs for
your own runtime. After a syntax failure, `collision()` identifies a
possible early closing delimiter. `Program::run` executes in a fresh
QuickJS context, places nested paths under `tools` and returns the
result and console log lines separately. Use an explicit return and
review both outputs before disclosure.

`foreground(fallback)` computes the requested wait. Immediate background
work has a zero wait. Decide whether to accept that request and arrange
job execution and notification in your host. `Program::run` itself is
synchronous and always enforces the host's separate execution deadline.
To opt into a two-minute wait use `program.opencode_foreground(release)`.
The 2.7.0 policy caps an explicit wait at ten minutes.

For background scheduling, create a `Program::job` with a unique
`cm_` or `cmr_` ID and the original tool call ID. Use `job::Job::shell`
on the original top-level shell arguments before schema repair. Choose
the wait independently of any shell deadline. Start a trusted backend
with `Job::start` or use `Job::poll` in your own scheduler. A worker
thread provides no isolation. Bind the cancellation signal to the
runtime, subprocess and host calls.

Poll with monotonic time and a fresh permission list. At timeout, only
a matching session and source call renew the foreground wait. A manual
transfer or an explicit background start can proceed during approval.
Retain the same worker and stop forwarding foreground progress after
transfer. Collect completion once. Dropping a running handle requests
cooperative cancellation. Use `finish` to wait for cleanup.

Persist `Job::recovery()?.record()` privately before acknowledging a
handoff. Use `Background::restore` with trusted session and job IDs.
Reconcile ownership and saved execution separately. For a reviewed
result, use `submission` and claim its synthetic message once. Set
`resume` to false for an open worker. Suppress notices for closed
workers, stopping sessions and quiet cancellations. Only classify an
orphaned running job as cancelled after confirming the restart.

For discovery, call `definitions::Catalog::action_denied` with
`webfetch` before enabling HTTP. Use `execute::Catalog::offers_http`
to decide whether to advertise it. Local API access is independent.
An allow for `handoff` or `artifact_publish` must name that action.
For literal shell calls to `opencode api`, review the proposed method
or operation before saving its prefix.

### Let a script delegate work

Choose `Catalog::run_with_agents` and supply a separate
`execute::agents::Backend` for this script. It reserves the names
`agent` and `llm`. The ordinary `run` method leaves them available to
your catalog. Set model, cost, session and tool policy in your backend.

For native stateless results, account for usage and call
`Attempt::generation` with the complete response. It rejects filtered
and truncated output before schema repair. Provider errors and empty
text may be retried only with explicit permission. Returning bare blank
text from the backend fails the call without retrying.

```js
const worker = await agent.start({ agent: "general" })
try {
  const summary = await worker.ask("Summarize the selected change")
  return await llm(summary, {
    system: "Count distinct issues",
    schema: { type: "integer", minimum: 0 }
  })
} finally {
  await worker.close()
}
```

* `agent(prompt, options)` requests a single child. `agent.start`
  requests a reusable handle. Review the role, model and label before
  starting one. Return a unique child session ID for each handle.
* `ask` queues turns on one handle in order. Independent handles can
  share a dispatch batch. `stop` cancels queued prompts and asks the
  host to interrupt work while retaining the handle. `close` retires
  the handle. Use `workers::jobs` to select the worker's running
  shell and script jobs, then review command disclosure.
* `llm` requests one stateless generation. With `sessions`, use
  `Request::stateless` and `generated` to prepare the call and extract
  its reply. Choose the model and any tool choice in your transport.
  `workers::low_variant` optionally prefers a low-effort variant.

Return text or raw result arguments. The runtime checks schemas before
returning values to JavaScript. Review each correction under the same
attempt ID. Write your own repair instructions. Child turns allow one
correction and stateless calls allow two. An optional `retries` count
of zero through three permits extra attempts after exhausted corrections
or an explicit `Failure::Retryable`. Report uncertain effects as failures.
A quota or rate limit blocks further model calls in that invocation.
Use `finish` to confirm cleanup even after cancellation or script failure.

## Resolve an agent for a turn

Pass reviewed files to `config::Layer::markdown` at their original source
alongside JSON layers. Supply the path relative to the agent or command
directory. For example, `team/audit.md` defines `team/audit` unless the
frontmatter supplies a name. Rebuild the settings snapshot on change.
Commands replace an entire earlier definition. Agent rules append until a
layer disables the role. Defining it again starts with a fresh record.

An agent file with an empty or whitespace-only body keeps the existing
prompt unless the frontmatter sets `system`. Use `system: ''` to clear
it. A nonblank body replaces the prompt with its exact text. For agents
and commands, a separate `variant` supplies a suffix on a compact
`model` string only when the string has no suffix of its own.
Commands still use the trimmed body as their template.

Use `Catalog::role` after selecting an enabled agent. The optional system
text is a proposed replacement for the provider's base prompt. Decide which
instructions, references and skills to add. Treat `request` as private
input. The library sends no overrides on its own. Convert compact models
such as `local/group/model#quick` or expanded settings with
`roles::Model::parse`. Use `reference()` for the server model object.

For each user turn, call `role.allowance()` and reserve one step per model
invocation. Keep that reservation for retries. On `Step::FinalText` omit
tools and supply your own summary instruction if desired. A further
reservation fails until you admit a new turn with `user_input()`.

## Prepare a command

`commands::Plan::prepare` selects the session agent, model and background
mode and expands arguments. Inspect `blocks()` for the complete list of shell
commands from the template. Arguments inside blocks can change their meaning.
`render` requires review before any execution and calls your runner in order.
Impose process limits and check each final command. A later failure cannot
undo earlier shell effects. Text from arguments or shell output never creates
an additional block. The host attaches files and routes the completed input.

To use a server-owned template, submit `Action::Command` with its name,
arguments and attachments. For an application-owned template, use
`Session::prepare_command` instead. Refresh the session first. It needs
an active agent. In `command::Composer`, pass a new message ID, delivery
mode, resume choice and an object with any native `files`, `agents` and
`skills` arrays. A literal `@path` in the template stays text. Supply
`Background` with a fresh child ID, title and depth limit only for a
child command. Explicit `subagent` takes priority over `subtask` and mode.

Hold an exclusive session lease through `Command::dispatch`. Review the
plan, expanded shell blocks, target, model and attachments. Atomically
claim the invocation and any child ID before admitting it. Validate each
request against the server schema and enforce access to every reference.
Use a separate durable claim for the prompt journal. A foreground command
switches the agent and model as needed and verifies the new snapshot.
A child command leaves the parent selection intact. On failure inspect
the session, claims and any shell effects before deciding how to recover.

## Resolve skills

Pass approved directories in increasing priority to `skills::Index::scan`.
`skills::roots` helps assemble compatibility paths, global files and project
roots. Add explicit configured directories last. An ID comes from a top-level
Markdown filename or the parent directory of a nested `SKILL.md`. Later
roots win. Duplicate IDs within one root fail. Rebuild the index on changes.

For configured sources, call `skills::configured` with settings, the
configuration directories in priority order, workspace and optional
home. Review each returned directory or catalog before using it. The
plan includes both `skill` and `skills` under each configuration
directory, followed by unique configured sources.

Use `Index::scan_with` and `Discovery::OpenCode` to accept a directory
that is itself a skill. A `SKILL.md` in that directory takes precedence
over other files and descendants. This mode skips malformed Markdown
and uses the last path for a duplicate ID. It recognizes yes, no, on,
off, true, false and numeric flags 1 and 0. An explicit
`metadata.opencode/autoinvoke` value takes precedence over
`disable-model-invocation`. Check the winning source before use.

`advertised` lists permitted summaries for model discovery. `load` requires
the exact ID, checks current rules and verifies that the file still matches.
A skill hidden from discovery can be requested explicitly. The returned
document has its base path and a sample of supporting paths. The caller
decides whether to include any content.

For HTTP catalogs, create a `skills::catalog::Cache` per approved base URL
and signed-in identity. Supply a byte budget and a downloader to `refresh`.
Enforce the supplied limit while reading and reject redirects outside the
approved source. Each refresh reads the index and fetches changed versions
only. A failed refresh preserves the previous snapshot. Decide whether to
keep using it. Call `load` to check permission and access the body or named
supporting files. Use `skills::catalog::parse` for a custom cache.

To accept an index without versions, choose `Discovery::OpenCode`
with `Cache::refresh_with` or `catalog::parse_with`. The downloader
receives a `Request` identifying the index or the skill, optional
version and companion path. An empty version at approval or load
means the publisher supplied no version. Never use that as proof
that two downloads have the same content.

| Reuse setting | Files fetched after reading the index |
| --- | --- |
| `Reuse::Published` | New or changed versions, new files and all unversioned bundles |
| `Reuse::OpenCode` | New files and changed versions, retaining unversioned files across refreshes |
| `Reuse::Never` | All current files |

Native discovery permits new companions in a published version and
retires unlisted files. The default `refresh` requires an explicit
version and unchanged membership for cache hits. Keep files in memory
or enforce your own filesystem admission before writing anything.

Combine indexes and caches in `skills::Directory` in priority order. Call
`advertised` at each model step and `mentions` on selected user prose for
explicit choices such as `@check`. Each match supplies the source, metadata
and byte range. Resolve structured choices with `select`. Read a chosen
skill through its source under current policy. These calls leave the text
and model request untouched.

### Read skills over MCP

With `relay`, pass the capabilities from `server/discover`, a unique server
label and the authenticated transport to `skills::mcp::Server::new`. Review
the connection and authority before listing or looking up metadata. For
large resources, set `mcp::Connection::with_read_limit` to a wire limit
that accommodates encoding and framing. Also enforce a limit before parsing.

Use `list` for strict discovery. For mixed catalogs, `list_valid` skips
invalid entries and every copy of a repeated URI across pages. Both
reject invalid pages and cursor cycles. Call `get` for an approved
document URI, including one omitted from a partial listing. Register selected records with
`Directory::mcp`. If IDs collide, select explicitly by server and URI.
Create a `reader` on the originating server. Consult `directory` for direct
children and `read` only the requested file. A reconnect needs new records.

For a Markdown link, call `skill.resolve(Some("notes/Q&A.md#answer"))`
to inspect the target without reading it. The fragment stays local.
Static links resolve to the exact listed URI even if the server spells
the ampersand as `%26`. Generated links use percent-encoded segments.
Call `reader.read_ref` with that link, the current context, agent and
approval callback. Pass `None` for the entry document. Queries, parent
paths, encoded separators and other roots are rejected before approval.

Static reads verify the manifest, byte count and digest. Keep any permission
grant scoped to the exact version and origin. Generated files have no digest.
Only enable them when your product can request fresh consent for every
access. Both modes verify the entry document's YAML against the listing.
Reading a supporting file grants no permission to activate another skill
or run code. For a lower-level client, parse `skills::mcp::Manifest` from a
listed static entry and use `read` with that same client.

### Route skills from attached clients

Create a `skills::mcp::Stack` per location, account and reviewed server
name. The stack holds metadata. Your app keeps each `Server` and decides
when it may make requests.

1. Call `configure` for the ordinary server. Call `attach` for each
   authorized client in connection order. Both operations list skills.
   Use `attach_without_skills` for a tools-only client. Save the returned
   `Origin` alongside that connection.
2. Rebuild a `Directory` using `listed()` and `Directory::mcp`. Only
   the newest client participates. Its listed URIs take precedence over
   matching configured skills. Other configured entries remain visible.
3. Use `route(uri)?.matches(server)` to select the connection before
   calling `stack.get(server, uri)` for an unlisted skill. Unlisted
   lookups use the configured connection when present. For activation,
   call `stack.reader(server, skill)`. Keep the connection identity in
   every grant, even when two connections return identical bytes.
4. On a resource change, call `refresh` with the active server. Call
   `remove(&origin)` on disconnect, cancel outstanding work and close
   its transport. If removal returns another origin, refresh that client
   before resuming discovery. Rebuild the directory after any change.

### Use OpenCode skill IDs

To match OpenCode's skill plugin, pass a complete, effective listing and
any separately confirmed, unlisted handles to `skills::mcp::Skill::opencode`.
Register the returned handles with `Directory::mcp`. Register local
skills first so a conflicting remote ID cannot override them.

For example, two listed `check` skills under `acme/check` and
`other/check` on server `docs` become `docs:acme.check` and
`docs:other.check`. A single listed skill uses `docs:check`. Unlisted
skills use their full path. Rebuild after any change because a new
entry can change an existing name.

The projected reader checks both the original and projected identities.
Save only the exact approved version from the consent request, scoped
to the same account, origin and location. For version comparison alone,
use `Manifest::opencode_version`. Generated skills stay on the ordinary
per-read consent path.

For optional durable approval, derive `Skill::approval_key` from the
current skill and policy. Supply an opaque scope unique to the project,
principal and authenticated endpoint. Store the key privately only after
the user approves that version. On reconnect, relist and register the
current skills and derive a new key. Compare two present keys for exact
equality in the consent callback. Never grant access by comparing two
absent keys. Keep using the current reader for every file. It verifies
the listing, file digest and connection independently of saved consent.

## Use the Effect SDK

Use `sdk::Host::open_effect` with the same command, modes, capacity
and limits as `Host::open`. Select a single compatible installation.
For a network client, point the host at a reviewed module like this one.

```js
export { OpenCode } from "@opencode/client/effect"
export { OpenCode as BinaryClient } from "@opencode/client"
export { Effect, Scope, Exit, Stream, Schema } from "effect"
export { Mcp } from "@opencode/schema/mcp"
export { Session } from "@opencode/schema/session"
export { SessionMessage } from "@opencode/schema/session-message"
export { FetchHttpClient } from "effect/http"
```

For an embedded host, change the first export to
`export { OpenCode } from "@opencode/sdk/effect"`. Omit the HTTP
and `BinaryClient` exports. Use Effect plugin and RPC definitions. Native embedded Effect
methods do not accept extra HTTP headers. A network client applies
default and per-call headers through its selected fetch transport.

Use `Host::plugin` to register a plugin written for the selected SDK.
To use a Promise plugin on either embedded runtime, call
`Host::promise_plugin` with an absolute path to a trusted module.
For Effect, also export `fromPromise` from
`@opencode/core/plugin/promise` in your SDK entry. Wait for
`plugin.list` to show an active plugin at the requested location.
Plugins can call each other through `ctx.rpc(definition)`. Use
`Target::RpcEvents` to receive their declared events and check the
event location before applying an update. Close the host to run the
registered cleanup handlers. The selected database retains plugin
storage across host restarts.

Export `Schema` and the matching `@opencode/schema` modules to accept
JSON inputs for `session.view`, `experimental.session.import` and
`experimental.mcp.add`. Provide epoch milliseconds for `idle` and
session timestamps. Use encoded session and message records and an
unexpanded MCP definition. The bridge decodes these fields with the
selected installation before dispatch. Other arguments pass through.

Pass other inputs in the form expected by the selected SDK.
`experimental.session.log` on the Effect client accepts a numeric
`after` sequence and a boolean `follow`. The resulting HTTP query
contains strings.

The optional `BinaryClient` export supplies file reads and writes,
skill files, media downloads and artifact views. These calls share the
network URL, transport and headers with the Effect client. Omit it to
expose only the methods in the selected Effect package.

Poll and cancel tickets as for the Promise client. The bridge starts
stream consumption on the first poll and waits for demand between
items. Cancellation interrupts a pending read. Close the host to release
its Effect scope and registrations.

## Read the installed response contracts

With `opencode` and `sessions`, load the ES module in `sdk::CONTRACTS`.
Pass `HttpApi` from `effect/http-api`, `Schema` from `effect` and
`api: ClientApi` from `@opencode/protocol/client` to `contracts`.
Use `routes()` to inspect the available HTTP methods, templates and
status codes. Use `route("GET", "/api/info")` to select one operation.
Route lookups take templates such as `/api/session/{sessionID}`.

For a parsed request, call `decodeRequest` with the parts the route
declares. Use `params` for captures, `tail` for a trailing wildcard,
`query` for the query tree and `headers` for declared operation headers.
Keep authentication and transport headers separate. Supply a parsed
`payload` and a media type from `contentTypes` for bodies. A single
declared media type can be inferred. Use `encodeRequest` to convert
typed values back to these parts. Check path scope before dispatch.

For synchronous response schemas, pass a numeric status and the parsed
representation to `decode`. Pass the typed value to `encode` to get the
wire representation. Supply `undefined` for an empty 204. On an event
stream, use `eventStatuses` to identify streaming responses. Pass an
individual framed SSE record with string `data` to `decodeEvent` and
the typed frame to `encodeEvent`. Error responses still use the ordinary
codecs. Keep the returned values private. The host owns authentication,
request routing, body limits, stream framing and upgrades. Contract
lookup performs no I/O.

## Host selected OpenCode endpoints

With `opencode` and `sessions`, load the module in `sdk::HOST`. Pass
the following options to `layer` to build an Effect HTTP router layer.

- Supply `api: ClientApi` from `@opencode/protocol/client`, `Effect`
  from `effect`, `HttpApiBuilder` from `effect/http-api`, and `HttpRouter`
  and `HttpServerResponse` from `effect/http`.
- List `mounts` with the exact `method`, path template in `path` and
  an Effect endpoint handler in `handle`. For example, use `GET` and
  `/api/session/{sessionID}` to receive a decoded `params.sessionID`.
  Return the declared typed reply, including its envelope when required.
  For instance, return Effect UTC dates for session timestamps. The
  endpoint encodes those dates as milliseconds on the wire.
- Provide `middleware(service, route)` for every service the mounted
  endpoint declares. Return a middleware function. The route descriptor
  contains the group, endpoint ID, method and template. The application
  enforces authentication, location and session access and chooses how
  to map schema errors. An absent middleware prevents setup.

Use a dedicated router. All other published routes return 404, including
literal paths that could otherwise be mistaken for an identifier.
To serve an in-memory client, call `serve` with the same options and
add `Layer` from `effect`, `services` such as `HttpServer.layerServices`,
and a canonical HTTP or HTTPS `origin` without a path. Use `host.fetch`
as the client's fetch implementation. It opens no listener and never
forwards requests to the network. Await `host.close()` to interrupt
active requests and release the router. The application owns any
external transport, upgrade handling, limits, logging and data storage.

## Simulate model, tool and frontend exchanges

With `opencode` and `sessions`, load the ES module in `sdk::SIMULATION`.
Provide `protocol` from `@opencode/protocol/simulation`, `Schema` and
`Effect` from Effect. For a UI peer, also supply `surface` from the
protocol's `simulation/terminal` or `simulation/image` module. The
application opens one authenticated transport, bounds input before
parsing and controls deadlines. No model, tool or frontend starts on import.

Both ends take a byte `limit`, a synchronous `current()` check and an
`approve(direction, message, signal)` callback for individual requests
and backend notifications. Review the immutable message before returning
true. Treat all payloads as private. Handle any permitted side effects
under the application's own policy.

- For a client, pass `connect` the handshake `params` with client name
  and version, expected role, offered versions, required capabilities
  and optional capabilities. Supply `exchange(frame, signal)` for one
  correlated reply and `identify(info, signal)` to approve the server.
  Use `call(method, params)` and deliver notifications with `receive`.
- For a server, pass `endpoint` an `action` with role, server identity,
  capabilities and optional surface. Its `handle(method, params, signal)`
  returns the application result. Pass complete requests to `dispatch`
  and send the returned reply once. Use `notify` to prepare a model
  request, tool invocation or cancellation. The transport owns delivery.

Use the negotiated capabilities for streamed model chunks, pending
requests, tool progress, semantic clicks, state, capture and recording.
Keep model and tool IDs separate from transport IDs. Treat returned
paths and URLs as data. Call `close()` and honor `signal` when work ends.
After an uncertain delivery reconcile effects before starting a new peer.

## Run an embedded SDK or network client

Enable `opencode` and `sessions`. Use `sdk::Host::open` with a trusted
JavaScript runtime command and an absolute local module exporting
`OpenCode`. You can provide a reviewed entry module with
`export { OpenCode } from "@opencode/sdk"` for `Mode::Embedded`, or use
`@opencode/client` for `Mode::Client`. The runtime must support the chosen
package, ECMAScript modules and the Node standard library. Install the
dependencies yourself and pin their versions. This bridge never installs
anything. It uses a private child with a JSON pipe. The embedded router
handles requests in that child without an HTTP listener.

For either embedded client, use `Mode::EmbeddedWithOptions` to supply a
trusted JSON object to the SDK constructor. Version 2.6.7 stores sessions
in memory by default. To reopen them across processes, supply
`json!({"database":{"path":private_database}})` in `options` and allow
the runtime to write the database and its side files in that private
directory. The application chooses retention and cleanup. Supply
`plugins` as a separate list of reviewed paths. The constructor
settings reserve `plugins`, `fetch`, `instances` and `workspaceProviders`.

Use `Host::open_with(command, runtime, mode, modules, capacity, limits)`
when supplying executable application components. Select
`sdk::Runtime::Promise(entry)` or `sdk::Runtime::Effect(entry)`.
Start with `sdk::Modules::default()` and assign absolute paths to the
modules you need. Each module exports its value as the default export.
Use the SDK's own runtime installation. Network clients reject these
components.

- Set `instances` to a module with `key(session)` and `configure(key)`.
  The key selects which sessions at the same location share plugins.
  Derive it without side effects. Return `{ plugins }` from configuration,
  using a Promise or Effect matching the entry point. Be prepared to
  recreate that configuration after a restart. Include the account and
  trust boundary in your key when sessions must stay separate.
- On Effect hosts, set `workspace_providers` to a module exporting a
  record of named drivers built with `WorkspaceDriver.make` from
  `@opencode/sdk/effect`. Supply `create`, `connect`, `suspendForIdle`
  and `destroy`. Make provisioning idempotent by workspace ID. Destruction
  can receive a null binding after an interrupted or deferred creation.

Use `Target::Native("workspace.create")` with `{"provider":"staging"}`
to reserve an ID. Pass `{"workspaceID":id}` to `workspace.provision` or
`workspace.destroy`. Provision returns the stored binding on later calls.
To adopt a resource, use `workspace.attach` with `id`, `provider` and
`binding`. Replacing a binding requires the same provider. The application
owns cleanup of the previous resource. Keep bindings private.
Call `workspace.suspendIdle` without input to process idle deadlines.
The embedded SDK also exposes `sessions.*` and `events.subscribe`.
Use `Target::Events` for cancellable subscriptions.

Set `transport` to `None` for the SDK's HTTP implementation or to
`Some(path)` for a reviewed local module whose default export implements
`fetch`. The SDK uses it for its own model requests, remote MCP calls,
discovery and other HTTP work. Check each request independently. Enforce
OS isolation separately because tools and plugins can use other network
APIs. For other functions or platform services, supply a reviewed SDK
entry module.

Set an absolute working directory, clear inherited environment variables,
provide a private home and apply OS isolation before launch. Modules,
project settings and plugins can run code. Choose a maximum number of
outstanding calls, byte limits and a deadline for each pipe exchange.
Separately enforce a deadline and total output budget per operation.
Network clients require an approved HTTP(S) base URL and explicit headers.
Review redirect behavior, authentication and the server's identity.

Use `Mode::Fetch` to give the client an application-owned HTTP transport.
Pass a separate absolute path to a reviewed ECMAScript module whose
default export implements `fetch`. The transport receives the generated
request, including private headers and body data. Honor abort signals,
streaming responses and per-request policy. Treat the module and all
dependencies as trusted code. The bridge rejects an invalid transport
before opening the client.

Use `Mode::EmbeddedProxy` to answer embedded SDK fetches in Rust.
Pass `options` and `plugins` as for `EmbeddedWithOptions`. Keep each
account and policy in a separate host. The SDK can acknowledge a prompt
before starting its provider request. Calls can also originate from
background work. Use `take_host_request(wait_ms)` to claim one request
at a time, even after the initiating ticket completes. Interleave this
with short polls of outstanding operations. Continue servicing the host
until the session finishes. Refuse unapproved destinations and bound
the duration and total bytes independently.

Fetches during SDK construction fail because the host cannot serve
requests until it opens. Use a local module if startup needs HTTP.
Cancelling a ticket does not stop detached work. Use the session's
abort operation, refuse the exchange or close the host. Closing aborts
outstanding fetches before SDK shutdown. Apply OS isolation to other
network APIs used by plugins and tools.

Use `Mode::Proxy` to handle generated HTTP calls in Rust. Start the
operation as usual. For a lazy stream call `poll(ticket, 0)` once to
begin reading. While the operation is pending, interleave short polls
with `take_request(ticket, wait_ms)`. Each request is handed out once.
Review the method, URL, headers and optional bytes before deciding how
to answer. Keep credentials in your Rust transport if the SDK should
never see them. A request is private to the host that issued it.

Call `answer` with `sdk::http::Answer::Respond` and a status, headers
and body, or use `Answer::Fail` to refuse. For a streaming body, send
`Body::Stream`, then `Answer::Chunk` and finally `Answer::End`. For
readers that stop at a terminal event such as `[DONE]`, send the last
bytes and close together with `Answer::Finish(bytes)`. If either chunk
operation returns `Delivery::Backpressure`, retain the chunk until a reader
makes progress. Interleave consumption with writes. Each upload and
each reply frame must fit the record budget after JSON and base64
encoding. Limit total bytes and duration in the application.

In `Mode::Proxy`, cancelling a ticket retires its exchanges. The generated
event subscriptions share one connection. Claim its request with the
oldest active subscription and keep serving the stream until the last
subscriber closes. No HTTP client is started by the proxy.
It intercepts calls to the supplied fetch
function only. Use process isolation for code that can open sockets
independently.

Use `Host::inspect` to resolve HTTP operation IDs to generated methods
without sending requests. `Target::Operation` selects those methods,
including the file, permission and message list aliases. For example,
`fs.list` selects `file.list`. Use `Target::Native` for a literal client
name. Supply `Input::Omitted` for methods that take only request options,
such as `server.info`. A lookup confirms only that the client has a
method. Check the server's operation catalog and access policy separately.

For a unary SDK operation that accepts a location, you can use
`sdk::directory::Directory`. Capture `host.directories()` before starting
`location.get`. On that snapshot call `bind` with the expected server
directory and the result. A retired snapshot refuses late replies.
Inspect `project()` before authorizing work. Call `start` on the
binding with the same host, the operation ID and fields without a location.
Use `Reply::Data` for a location envelope. Polling checks the directory
and returns its data field. Choose `Reply::Bytes` or `Reply::Empty` for
operations returning bytes or no content. Those results carry no directory.

Use a separate binding for each account and instance. A directory argument
does not constrain paths or commands. Verify the method accepts the
location, authorize its arguments and confine access on the server.
Call `invalidate` for one binding or `host.invalidate_directories()`
for all bindings before a global reload, on account changes or after
event loss. Clones, pending polls and bound HTTP replies share this check. Cancel
the affected tickets and reconcile possible writes before continuing.
Background fetches in an embedded host remain scoped to that host.

Use dedicated targets for event and RPC subscriptions and RPC calls.
When registering an SDK plugin with `Host::plugin`, check its activation
before calling it. Use `plugin.list` with `{"location":{"directory":"/work"}}`.
Verify the location and look for the selected ID, `source.type` of `sdk`
and `state.status` of `active`. Registration can finish while the location
is still loading. Bound the wait and handle setup failures separately.
Avoid replaying an RPC to test readiness because it can have side effects.

Use the HTTP API for legacy text generation. Use the terminal, machine
and MCP API helpers for connection upgrades. A missing generated method
does not authorize a fallback.

### Run application tools from the embedded SDK

Use `Host::attach_tools` with a new plugin ID, the absolute project
directory, the optional workspace ID and a slice of reviewed SDK tool
definitions. For example, a host that can look up an item by key can
register this declaration.

```json
{
  "name": "lookup",
  "description": "Read an approved item",
  "input": {
    "type": "object",
    "properties": { "key": { "type": "string" } },
    "required": ["key"],
    "additionalProperties": false
  }
}
```

Attach once per host and check plugin activation for the selected
location. Use a fresh host to replace the set. For an Effect host,
re-export `fromPromise` from `@opencode/core/plugin/promise` in the
reviewed SDK module to adapt the tool plugin.

Interleave `take_tool(wait_ms)` with normal SDK polling. Validate the
call's context and arguments and apply the product's access rules.
The context includes session, agent, message and call IDs, Code Mode
and automation information. Use `tool_active` to check for cancellation.
Stop local work if the call has ended. Send `sdk::tools::Reply::Progress`
with metadata and finish with `Complete` and an SDK result object such
as `{"content":"value"}`. Use `Reject` to refuse without sending private
error text. A false reply result means the invocation has expired.
Check the effects of an interrupted call before deciding whether to retry.

### Start and poll SDK calls

1. Use `start` with a `Target::Native` method such as `session.create`.
   Provide SDK input, including any path parameters. For example, opening a
   session uses `session.get` with `{"sessionID":"ses_example"}`.
   `Input::Omitted`, `Input::Json` and `Input::Bytes` distinguish absent
   arguments, JSON including null, and a byte field on an object.
   For a catalog operation use `Target::Operation`. The ticket's
   `operation()` returns the requested operation ID even when the
   generated SDK uses a different namespace. Event streams and RPC
   calls return `event.subscribe` and `rpc.call`. A native name or a
   plugin event returns `None`. Use an allowlist before recording a
   caller-supplied name. Inspect the outcome separately.
2. Keep the ticket with its original host. Call `poll` with a wait in
   milliseconds shorter than the exchange deadline. `Pending` keeps the
   same read. Consume each `Item` through `Complete`. A rejected promise
   or iterator yields `Failed` without exposing its exception. Reconcile
   effects before retrying. A broken exchange can terminate the host.
3. Use `Target::Events` to subscribe with an optional type filter. RPC
   calls and RPC event subscriptions take a trusted definition module
   with a default export. Pass location separately from the RPC input.
   Event subscriptions take no input or per-request headers. Poll the
   subscription to start reading, and re-establish it after source loss.
4. Call `cancel` to abort an outstanding ticket and release the iterator.
   Cancelling a request does not undo server effects. Use `close` for
   cooperative cleanup. Dropping the host kills the private child.

Supply reviewed plugin modules with default exports at startup or call
`plugin` on an embedded host. Their setup runs inside the selected SDK.
The separate [local plugin host](hosting.md#load-a-reviewed-local-plugin)
lets an app implement individual services itself.

### Select failure details

By default, `poll` returns `Poll::Failed` for a rejected call or stream
without exposing the exception. To handle a specific declared error,
pass a reviewed absolute module path to `poll_with_failure` on each
poll. Its default export runs only on failure inside the private runtime.
It receives the original rejection. Return only approved JSON fields,
or `undefined` to withhold the details. For example, a method may
declare a numeric retry interval in its error schema.

```js
export default function classify(error) {
  if (error?.type === "busy" && Number.isSafeInteger(error.data) && error.data > 0) {
    return { retrySeconds: error.data }
  }
}
```

The result pairs the poll state with optional private JSON. A rejected
ticket is consumed. Never forward raw errors, stacks or headers to a
model or logs. Check the effect of a failed write before deciding to retry.

## Host selected HTTP operations

With `opencode` and `relay`, create `api::schema::router::Router`
from a trusted `Api` catalog. Mount each operation your application
implements. A new router exposes no operations. Keep the full catalog
for path matching so an unmounted literal route cannot fall through
to a mounted parameter route.

1. Authenticate the connection in your transport. Bound the request,
   check its media type and decode the body once. Use `Input::Empty`,
   `Json` or `Bytes`. Preserve JSON null and zero-byte uploads.
2. Call `admit` with the HTTP method, original encoded path, ordered
   decoded query pairs, input and your authorization callback. It sees
   the matched operation, path captures, query and body. Check the caller,
   origin, location, permissions and any operation-specific tickets.
3. Use `handle` for a synchronous handler. For asynchronous work, read
   `request()` and consume the admission with `finish` when ready.
   Send only the returned reply. An invalid reply can follow a successful
   write, so reconcile state before retrying.

Use `Reply` with the declared status and `Output` variant. The router
checks JSON success and error bodies against separate schemas. Bytes,
events and upgraded connections carry your own handles. The transport
owns ranges, response headers, stream encoding, cancellation and size
limits. For an upgrade, validate the handshake, pass `Input::WebSocket`,
authorize the ticket and return status 101 with `Output::WebSocket`.
Send the switch only after validation.

## Bind a server operation

Discover the selected server's OpenAPI catalog through `api::Api::discover`.
Use `prepare` with decoded path IDs and unencoded query pairs. A trailing
wildcard takes the key `*` and a relative path. For example, bind
`("*", "notes/review 1.md")` for `fs.read`. The URL path is already encoded.
The caller chooses the origin, authorization, headers, body and transport.

Use `route` with a method and canonical encoded path to bind inbound
operations. Check permissions and validate the request before dispatch.
For list operations with a cursor object, `api::Pages` keeps the filters and
scope while following one direction. A repeated cursor retires the traversal.
An event stream can miss changes during a disconnect. Re-read authoritative
state before continuing after an interruption.

## Run and recover a server session

Use a single authorized server and account for the lifetime of a session.
With `relay`, prepare a reusable `Api::contract` for each JSON operation. Its
`exchange` checks the method, route, path parameters, decoded query pairs
and JSON before calling the transport. It checks the returned body against
the actual success status. Async transports can call `request` and
`response` separately. Keep a missing body distinct from JSON null. Use a
dedicated transport for byte streams, tickets and server-sent events.

1. Call `create_session`, `open_session` or `import_session`. Inspect
   `info()` for the actual location, agent, permissions and model. A reused
   ID can return existing settings. A parent creates a linked child that can
   wake its parent. Use `fork` for a history copy at a selected boundary.
   Refresh the parent before forking. With no explicit cutoff a staged
   revert excludes the reverted message and all later messages. An
   explicit cutoff takes precedence.
   A new session with no messages has no boundary. For a full copy,
   `try_fork(None, send)` returns `Ok(None)` on the server's explicit
   empty-session refusal. Other errors still propagate. Neither method
   inserts a message to make the session eligible.
2. Use `api::session::Action` for approved changes. A move is queued or
   steered. Replacing an environment supplies the complete variable map.
   Commands and shell execution require their own review. Use `refresh`
   after changes. Use `request` to bind other operations such as context
   reads and message paging to the same session. With a generated SDK
   call `Action::operation` with the confirmed session ID and pass the
   resulting operation ID and JSON input to `Host::start`. The action
   carries the exact approved arguments. A command may expand templates
   or run shell substitutions on the server. Approve its definition as
   well as its inputs. Confirm the effect in the session after dispatch.
   For read receipts, capture `ReadMarker::unread` from the session the
   user saw. If present, dispatch its `operation` and call `confirmed` on
   a fresh session read. Check `unread` again for a more recent turn.

   To move a session, resolve the destination with `location.get`.
   Use `Relocation::prepare` with the session, destination, delivery
   mode and your approval callback. Review affected children and side
   threads in the same directory. Serialize writers and supply a fresh
   session to `operation`.
   After sending, check `confirmed` on each affected session using
   its own plan. OpenCode can queue a move while a turn runs and move
   children independently. If the original directory is still current,
   check the inbox and refresh before considering a retry.

   When checking the selected model, Agent Kit treats a missing variant
   and the server's stored `default` as equivalent. It sends the model
   as supplied and checks an explicit non-default variant exactly.
3. Choose a fresh message ID and give `submission` the native user,
   synthetic or compaction body. Pass `resume: false` for deferred user
   and synthetic input. Inspect the request, then call `submit`. The
   claim callback must atomically store the initial journal in private
   storage keyed by server, tenant and message ID. Refuse an existing key.
   Save the exact request separately only if your policy permits it.
4. After a receipt or a lost response, load that journal. Use `read` to
   prepare the durable log request. With the `sessions` feature,
   `stream().feed` accepts SSE chunks. For decoded items use `accept`.
   Commit each event's effects and the new checkpoint in one transaction
   against the old checkpoint. A failed commit or broken connection calls
   for a fresh read from the last saved sequence. Never resubmit on timeout.
5. Inspect `progress()` and the server transcript. An input can remain
   queued through several execution completions. A delivered input shares
   the next execution outcome with other inputs delivered in that run.
   Waiting for idle alone proves neither delivery nor success. An inbox
   cancellation can acknowledge an item that was already delivered.
6. For manual compaction, inspect staged history before submission. The
   server commits an active revert when accepting compaction. After the
   log confirms delivery, use `Journal::compaction_operation` to look up
   the original message. Call `compaction` on the result. Check for a
   running job, a failure, or a completed summary with optional native
   state. Keep that state with its provider and model. Inspect the new
   active context separately from the full message history.

For a server-initiated checkpoint, pass the message from the selected
session to `Compaction::automatic`. A context limit and a provider
overflow both use reason `auto`. Check the execution outcome and the
next assistant message separately from the summary.

To skip unrelated native checkpoints before loading their contents,
call `CheckpointRoute::candidate` with the saved route and message
header. Keep the session, credentials and deployment scope exact.
Recover a provider checkpoint with `NativeWindow::recover`. Pass the
original `CheckpointRoute`, its completed message and the delivered
journal for a manual request (`None` for automatic). The route includes
the server's provider and model IDs, the adapter's canonical provider
and API, and the original credential ID if present. Set the binding
scope to a private identifier for the tenant, account and deployment.
Save that scope with the original request even for environment credentials.
Never infer it from the currently selected account.

Call `replay` with the current route and an approval callback before
passing the returned messages to the provider SDK. On failure, retain
the original history. A null provider summary cannot replace it. Use
the raw message API for custom checkpoint formats.

To retain a replayable log with an embedded SDK, explicitly supply
`{"events":{"persist":true}}` in the host options and choose private
database storage. Review retention first. With persistence off, a sync
marker can describe a sequence for which no events are available. Stop
on that gap and reconcile independently. Never advance to that marker.

For SDK delivery use `api::session::Input::admit` with the session ID,
reviewed body and the same atomic claim callback. Supply the returned
method and input to the SDK once. Use `Journal::check_receipt` on a
successful reply. It checks the identity and leaves progress unchanged.
Read with `log_operation` and pass each decoded item to `accept`. Require
one matching sync marker before treating a finite read as complete.
After an interruption restore the last committed journal. Only a durable
pending item can prepare an `inbox_operation` to steer, queue or cancel.
Read the log again to confirm what happened.

For optional project and model mentions, call `mentions::expand` on
the draft before admission. Supply one `Pick` per selection, using the
UTF-16 offset of the `@` in the displayed text. Each selection holds
the exact identity and label the user chose. Unselected text stays
literal. Expansion names the provider and model or the project and
its directory. Review those disclosures and the final metadata. Picking
a model leaves the active model unchanged.

Use `mentions::reopen` on a saved queue item's `payload` to recover
the editor text and picks. The adapter adjusts file, agent and skill
mention offsets in both directions. Preserve the original payload for
reconciliation and reauthorize each target before resubmission. Handle
presentations with additional text transformations in the application.

Use `Requests::Forms` or `Requests::Permissions` to create and list requests.
Inspect the permission effect before acting. Only `ask` needs a reply.
Use `pending` with a form or permission ID to inspect its current details.
Decide explicitly whether to answer, cancel, allow once, persist a grant
or reject. Review save patterns before granting persistent access. Keep
feedback private, including a form cancellation message in the URL query.

With an SDK host, call the method and input from `Review::operation`.
Pass its unwrapped result and the original session ID to `Review::snapshot`.
Present the validated detail. Immediately before sending a decision,
read the detail again from the same host. `ReviewSnapshot::reply` compares
every field and consumes the snapshot to prepare a single SDK call.
Refresh the queues afterward. A rejection can settle other requests
from the same message. Saving a permission can settle requests in
other sessions in the project.

Use `stage` to preview a revert. Choosing file changes can change the
working tree immediately. Review the returned boundary before committing
or clearing it. Reopen and call `staged` to recover a pending boundary.
Both settlement and pending replies refresh the exact reviewed content
before writing. Serialize competing writers across the read and write.
`remove` deletes a session and its children. Authorize it separately.

With the SDK, confirm support for both settlement calls before sending
`RevertSnapshot::stage`. Pass `false` for a history-only change.
Check the returned boundary and read `session.get` on the same host.
Use `RevertSnapshot::from_info` on the confirmed session, review
`detail()` and supply a fresh session read to `settle`. Send the
result once under the same exclusive lease. Recheck state if the
acknowledgement is lost.

### Ask a side question

On a 2.7 server, opt into the experimental side-thread workflow with
`Session::create_side(question, send)`. The server forks current context,
adds its own side-thread notice and queues the question immediately.
Approve that disclosure and model use first. A session needs history to
fork. Use a regular fork and your own submission if you want to choose
the instructions or defer the question.

Use `api::session::side::question` to recognize `/btw` or `/side`.
Offer those shortcuts only when appropriate for the application.
Read `side_threads` on the main session and `side_metadata` on the
selected thread. With an SDK use `side::Action::operation`,
`side::validate` and `side::Metadata::confirm` with the corresponding
snapshots. An ordinary fork returns no side metadata. After an uncertain
creation, inspect the list and thread history before issuing another
request. Use ordinary session prompts for follow-ups.

To present a session list, keep a `side::Index` per authorized server
and account. Pass the number of recent deletions to remember. Call
`begin` for each session descriptor and dispatch `Lookup::operation`
when it returns a ticket. Use `finish` with the SDK data or `response`
with an HTTP reply. Drop the ticket to allow retry. Pass confirmed
metadata to `remember` or feed ordered fork and deletion events to
`observe`. Recompute `listed` after a lookup. An exact ID can still
select a thread or child. Always check authorization separately.

Use `side::window` on chronological message pages for display. Supply
the first reverted message ID if present. Use its offset for source
positions and stop fetching history when `older` becomes false.
`side::text_finished` lets the host display finalized assistant text
while tools in the same step are still running. For permission review,
`side::handoff_message` preserves the suggestion's line breaks and
prefers request metadata over tool metadata and input.

For a custom runner, apply `side::blocked` in addition to your normal
policy. The native restrictions block edits and delegation to roles
other than Explore. Review shell access separately. When handling a
handoff yourself, use `Metadata::questions` on the complete chronological
transcript. Keep the user's requests separate from the model's suggestion
in your text. Call `Metadata::handoff` with the reviewed text and a fresh
message ID. Require one-time approval, durably claim the returned journal
in the callback and send the queued synthetic message once. When OpenCode
handles the tool, answer its permission request instead.

## Export a session

Use `Session::transcript` with the desired server-side `sanitize` flag.
Treat the result as private even when you requested sanitization.
Inspect the original JSON with `data`. Use `into_data` to store it or pass
it to `Api::import_session` after review. Check the destination and new
session identity after importing.

For Markdown, pass a byte limit and a review callback to `markdown`.
Each fragment has a kind, value and optional message index. Return
`transcript::Disclosure::Include`, `Replace` with reviewed text or `Omit`.
For a conversation-only export, include `Kind::User` and `Kind::Assistant`
and omit the rest. This excludes tool activity, reasoning, attachments
and metadata. User and assistant text can itself contain secrets.
Review those fields for the recipient. Full exports include structured
records as fenced JSON. The renderer returns the entire document or an
error and leaves the original transfer available.

For a downloaded transfer, check `SessionTransfer.Data` with
`Api::component` under `relay`, then call `transcript::Transcript::new`.
No attachment or nested resource is fetched by the renderer.

## Search approved transcripts

### Index a selection in memory

Enable `opencode-search` for `opencode::search`. Create one `Index`
per authorized scope. Pass `Limits` for serialized source, query and
response bytes. The index keeps decoded history and a private SQLite
full-text index in memory. Budget process memory separately.
Use `replace` with a confirmed session and its complete oldest-first
message list. A failed replacement keeps the previous version. Use
`remove` when access ends and `set_partial` while rebuilding.

For example, after admitting snapshots, search for all words in one
title, user message, assistant reply or completed compaction summary.

```rust
use canonic_agent_kit::opencode::search::{Query, Scope, Sort};

let input = Query {
    query: Some(r#""release notes" sched*"#.into()),
    scope: Scope::Project,
    sort: Sort::Recent,
    since: Some("2026-01-01".into()),
    ..Query::default()
};
let result = index.search(&input, Some(project_id))?;
```

Search returns up to three matches per session. The default is five
sessions ranked by relevance. Recent order uses the matching source time.
Omit the query to list sessions by update time, then use `next` as the
next offset. Lists default to twenty sessions and exclude subagents.
Date bounds are inclusive. A bare date for `until` includes the whole UTC
day. A session or directory selector replaces project scope. Never rely
on a model-supplied filter to enforce access.

Use `Read` with a hit's `sessionID` and `messageID` for a chronological
window. To continue, pass `older` with `Direction::Before` or `newer` with
`Direction::After`. Reads include history before compaction. Only approve
full output after reviewing system text, shell output and tool details.
Short call summaries also contain arguments. Hidden messages cannot
serve as anchors. Use `Tool::Search` and `Tool::Read` for input schemas
or, with `opencode-execute`, call `definition` with your description.

## Browse sessions and inspect context

With `opencode` and `relay`, pass `session::browse::Search` and a page
budget to `Api::sessions`. Read confirmed session handles with `next`.
Use `parent: Some("null")` for root sessions. The server interprets
`%` and `_` as wildcards in title searches. Read running session IDs from
`Api::active_sessions`. Use `Api::activity` to retrieve costs, token totals
and tool statistics over a time window. Select the time zone explicitly
when local calendar days matter.
For an SDK client, pass the result of `session.active` to
`session::browse::active`. It covers only the responding server process.
Use the session's own wait or log to confirm completion.

Use `Session::context` for messages in the active epoch, `message` for one
body and `context_report` for usage buckets or the ordered wire index. With
`Disclosure::Metadata`, unexpected prompt bodies fail the request. Select
`Disclosure::Prompt` only for a recipient allowed to see the system and
tool definitions. Compare the session and `throughSeq` when combining
reports. For the SDK use `ContextView::check` on the unwrapped report
to check the session and disclosure and return its sequence. Even with
prompt access, read message bodies separately using `ref.messageID`.
Keep index titles private because they can include message excerpts.
Read `instructions` and turn `diff` results separately.

Pass the exact approved prompt, file and skill choices to `generate_text`
for transient text. The server bills usage to the session without adding
a message. Keep the cost and token receipt. Reconcile an uncertain request
before submitting another one.

Select types, source, message, order, counts and duplicate handling with
`Session::assets`. Each `Gallery::next` returns a page with any counts. A
blob records the bytes as shown while a path may point to changed data.
Use `Gallery::observe` to retire stale results on asset changes, reverts
and reconnections. Restart the listing after a missed event.

For an SDK client, call `Assets::start` with the session ID and a page
budget. If `AssetList::input` returns a request, send it to
`experimental.session.asset` and pass the result to `accept`. Feed events
to `observe` while waiting. Keep only one page in flight and reopen after
a transport failure. Counts include all types matching the source, message
and distinctness filters, even when you request just images.

## Bind a location and transfer bytes

Resolve a directory with `Api::location` and check the returned directory
and project identity before using either. On servers advertising
`experimental.location.scratch`, use `scratch_directory` to allocate a
persistent directory. For 2.7.0 choose an existing directory or provision
one in the host application. The application owns cleanup.
Use the resulting `Location` for requests, including file and MCP operations.
Forward shutdown events to `observe`. Clones share retirement. Invalidate
every handle on a missed event, account change or server-wide reload.
A prepared request can outlive its handle. Discard stale requests before
dispatch and authorize each response before displaying it.

- `list_files` accepts an explicit path or the resolved location.
  Pass an empty string to `find_files` to request the initial suggestions
  in server order, including outside Git. You can filter by type or limit
  the result count. `read_file` prepares a relative
  read. Use `watch_file` to start, renew or stop a watch. Watches expire
  after 24 hours. Refresh the bytes on a change.
- For a hosted read use `files::ranges::Representation::select` after
  opening an authorized file and checking metadata. Supply parsed cache
  conditions and at most one Range header value. Send the selected status
  and Content-Range. Limit the read to the returned half-open byte range
  on the same descriptor. Malformed or multiple ranges select the full
  response, which still needs the application's byte limits.
- `write_file` can target an absolute server path and create parent
  directories. Approve the original path and bytes together. The location
  parameter does not confine writes. Enforce path boundaries at the server.
  Use `Upload::bytes` as the entire raw request body with the binary media
  type. Never serialize that payload through the JSON body field.
- Store an attachment with `store_blob`. A session label does not delete the
  blob when the session ends. Page with `blob::List`, inspect metadata with
  `Api::blob` and authorize a separate content read. Updates affect labels
  and metadata. A deletion can return `Referenced` while a session uses it.
- With the SDK, upload raw bytes as `payload` to `experimental.blob.create`.
  Give its unwrapped result, the byte count and the session label to
  `blob::Record::uploaded`. For an existing attachment, use `Record::bind`
  with the expected ID and the result of `experimental.blob.get`. Keep
  records with the account and server that supplied them. Use `key` to
  read content or perform an authorized removal. Multiple IDs can share
  the same bytes.
- Pass a replacement name or metadata object to `Record::edit` and send
  the result to `experimental.blob.update`. Omit fields you want to keep.
  Metadata replaces the whole object and may use up to 100 KiB as JSON.
  Call `refresh` on the receipt. Reconcile a failed write by reading the
  record again before deciding whether to retry.

## Manage location MCP connections

Use `mcp_servers` to check status. Inspect a runtime `mcp::Change` and supply
the decision to `change_mcp`. Installation can start a process. Connecting
can override a disabled configuration until restart. After acknowledgement,
refresh status and resources. Remove stale tools on disconnection. Treat
server diagnostics, command environments and authentication headers as private.

For an SDK host, `mcp::Change::operation` checks the directory, server
and installation input and calls your approval function before returning
a method and input. After dispatch, call `mcp.list` with that location,
check the returned location and pass its data array to
`mcp::Server::from_entries`. Wait for the server to report `Connected`
before forwarding requests.

Bind `mcp::App` to a reviewed server, session and location. Only forward
operations allowed for the view. Treat resource content as untrusted. A
successful HTTP response can still carry a tool error in `isError`.

For client-hosted tools use an authenticated `mcp_upgrade` or request
`mcp_ticket` with the required header. Use the server's time units for the
expiry callback. Consume the ticket once and immediately open the socket
at the same origin. Never log the URL. With `relay`, construct a fresh
`mcp::Host` for the connection. Pass one complete WebSocket text message to
`receive` and use `protocol` to handle MCP Kit actions. The host owns network
framing, cancellation, tool authority and scheduling. Send each reply as
one text message. On shutdown close the protocol and cancel outstanding work.

### Expose client tools from JavaScript

Bundle `opencode::api::mcp::CLIENT` and use its `attach` function with
`connectClientMcp` from `@opencode/client/mcp`. Provide the approved
HTTP(S) origin, directory, server name, tool definitions and a positive
in-flight capacity. Supply these callbacks.

- `open(url, signal)` creates a WebSocket at the checked destination.
  Add a fresh ticket or authentication headers here. Disable redirects,
  limit frames and enforce a connection deadline.
- `current()` checks the live registration. Close the handle on revocation.
- `review(call)` validates the actual arguments against the schema and
  checks access for this tool, directory and session. Only an explicit
  `true` admits execution. A session ID from the peer needs verification.
- Each tool's `handler(args, call)` receives the same frozen arguments
  and a cancellation signal in `call.signal`. Return MCP text or image
  content. Keep private errors inside the handler.

For a browser, use `await attachWithTicket(options, issue)`. The host's
`issue({url, method, headers})` sends one authenticated POST to the
approved origin with the supplied ticket header. Enforce your own deadline,
reject redirects and return the successful JSON envelope. The adapter checks
the location and lifetime in seconds, then appends the single-use ticket
to the socket URL. In this mode `open` receives the complete private URL.
Keep that URL out of diagnostics. A name can contain ASCII letters,
digits, underscores and hyphens.

Call `close()` on shutdown. A disconnect cancels pending work. Recheck
authority and attach again with a new ticket for a new connection.

## Serve event and session streams

For a mounted `event.subscribe` call, use `Admitted::subscribe`.
For `experimental.session.log`, capture the last committed sequence
in the authorized session and use `Admitted::session_log`. Pass
`None` for an empty log. Both return an `Output::Events` handle.
Use a catalog that declares the JSON schema of each SSE data item.

* Send a fresh `server.connected` event through `Live::publish` first.
  Supply your own event and stream IDs. The marker always reaches the
  subscriber. Subsequent writes honor the requested type filters.
  Select only events this caller is authorized to receive.
* Read the session log after `Log::after()` up to the captured sequence.
  Send each committed event through `Log::publish` in order. Call
  `sync` once when caught up. If it returns true, continue from the next
  sequence, including events committed while reading. Otherwise end
  the response.

Each write receives one complete SSE record. Return true only after
accepting the whole record for that client. A refused write or a record
over one MiB ends that stream. Discard its handle and release the
transport. A successful write does not confirm client persistence.

## Share a live event connection

Keep one `api::events::Subscribers` per server and authorization context.
Call `subscribe` when a consumer starts listening. The first consumer gets
a `Source`. Use `Api::event_stream` to prepare its request and check the
HTTP status and content type before reading. Keep that source with the
transport even if the first consumer leaves.

With the `sessions` feature, pass SSE bytes to `Source::feed`. For an
existing transport decoder use `deliver` with complete JSON objects.
Callbacks run in order. Use a bounded queue for slow work and return
`ControlFlow::Break(())` when a listener cannot keep up. Tell that consumer
to refresh before listening again. The native connection marker is the only
event delivered to a late subscriber from earlier in this connection.

`Filter::native` selects event types. An empty list receives everything.
`Filter::rpc` selects one plugin event by ID and local name. Both receive
events across locations unless you add `at(directory)`. Directory strings
and event types are routing hints. Authorize access independently.

Cancel an individual subscription with its token. Stop the transport when
`cancel` returns true, `feed` or `deliver` returns false, or an error ends
the stream. Call `disconnect` for EOF and transport failures. Subscribe
again and fetch current state on a fresh connection. Never treat event IDs
as replay cursors.

## Invoke a plugin method

For a remote server, construct `api::rpc::Call` with a reviewed contract
ID, method and optional directory. Call `invoke` with a JSON value and a
transport. The directory goes into the query, separate from the argument.
For a method with no argument, send `prepare_optional(&api, None)` and
decode the response with `Reply::decode`. A successful empty envelope
gives `Reply::Void`. An explicit JSON null gives `Reply::Output(Value::Null)`.
Keep outputs, declared method errors, framework failures and other
HTTP responses private.
An unavailable service or withheld peer call returns `rpc.unavailable`.
An unknown method on an available service returns `rpc.method_not_found`.

For a [local Node plugin](hosting.md#load-a-reviewed-local-plugin), enable
`opencode`, `sessions` and `relay`. A Promise plugin can register methods
with `ctx.rpc.register`, use `ctx.rpc(contract)` within that process, emit
events and dispose its registrations. Use `rpc_methods()` to discover active
methods. Authenticate the caller, select the right process for its location
and call `Plugin::rpc` with the same `Call`. Its approval callback sees the
original argument. Run only trusted contracts. Standard Schema functions
can change values after that review. JSON Schema validation runs offline.
Use `Reply::decode` to inspect the returned response.

Use `Plugin::rpc_optional_with` and `Host::rpc_method_optional` to review
omitted arguments separately from nulls. Only an executable validator
that accepts an absent value can admit a void input or output. JSON
Schema methods still require a value.

Drain `take_events()` after opening and after each exchange. Check the
contents and decide which clients may see them. Emissions must happen
during a host exchange. The process handles one plugin at a time. Cross-process
calls and publication to a shared service belong to the embedding application.

## Supply plugin services and model sources

Use `Plugin::open_with` and a separate `plugin::Host` per process. Only
register the services you want the plugin to call. For example,
`host.provide("session.prompt", callback)` supplies that one method. A
callback receives a private array of arguments and returns an optional
JSON result. Apply your own authorization, cancellation and deadline inside
the callback. It can be called during setup. Never forward arbitrary
plugin-supplied headers, paths, account selections or executable names.

With `opencode`, implement `plugin::reviews::Service` for one approved
plugin and account. Register each selected `Method::name()` with
`Host::provide`. In the callback, call
`method.invoke(&args, &mut service).await` for that method.
This supports `session.form` list, create, get, reply
and cancel, plus `permission` list, get and reply. Read access grants
no write methods. Check access to the requested session ID first and
then to the resolved project and location.

Use an unwrapped SDK transport in `Service::call`. Resolve `session.get`
without opening the directory. Bind every other operation and its events
to the resolved owner. Use a host registry or an authorized
`debug.location.list` result for `loaded`. Listing an idle directory
returns an empty array. Keep the diagnostic list private.

Review the proposed change and current request in `approve`. The adapter
checks ownership again after approval and compares the entire pending
record before replying. Serialize moves and other writers through dispatch.
The SDK cannot make those reads and the write atomic. Inspect settled
forms with `GetForm`. Reconcile an interrupted write before retrying.

Pass application metadata and a private inventory to `Host::new`. A minimal
source for one account looks like this.

```json
{
  "providers": [{
    "info": { "id": "demo", "integrationID": "team", "activation": "enabled" },
    "models": [{ "id": "fast", "providerID": "demo", "enabled": true }],
    "sourceConnection": { "type": "credential", "id": "blue" }
  }],
  "active": { "demo": { "type": "credential", "id": "blue" } }
}
```

Use a null binding in `active` for an anonymous provider. An environment
binding contains `type` set to `env` and a variable `name`. Keep credential
values out of the inventory. Include `preferred` with `providerID` and
`modelID` for an explicit default. Integration and skill sources use
`integration` and `skill` arrays of records with an ID. Use `mcp` and
`reference` for arrays of name and configuration pairs.

`Plugin::catalogs(None)` returns source definitions, active provider IDs,
transformed models, the available default, commands and the other catalogs.
To replace the source and replay registrations, pass `Some(&inventory)`.
Switching accounts hides models tied to the previous account. A provider
reload also invalidates the model result. No transform installs a package,
connects an MCP server or activates credentials on behalf of the caller.

Resolve a `models::Selection` with the current host-selected binding and
policy. Inspect the provider, raw model, optional variant and combined request
fields. The resolver applies top-level settings, header and body keys in
that order of precedence from provider through variant. It leaves endpoint,
transport, schema and credential validation to the host.

## Refresh a models.dev catalog

With `opencode` and `sessions`, bundle `opencode::sdk::CATALOG` as
`catalog.mjs` with the approved OpenCode 2.7 runtime. Your application
supplies a private source, transport and clock. Use one scope per source
and account. Change the revision with the runtime or policy.

```js
import { ModelsDev } from "@opencode/core/models-dev"
import { open } from "./catalog.mjs"

const catalog = await open({ ModelsDev, run, scope, revision, current,
  maxBytes, checkpoint, signal })
try {
  const status = await catalog.refresh({
    now: Date.now(), interval: 300_000, request, signal
  })
  if (status !== "fresh") await savePrivate(catalog.checkpoint())
  const today = new Date().toISOString().slice(0, 10)
  const providers = catalog.view(today, { speeds: true, promotions: true })
  await review(providers)
} finally {
  catalog.close()
}
```

Pass `undefined` for an absent checkpoint. Only restore protected data
from the same scope and revision. A checkpoint includes the original
source text. Run decoding with a bounded Effect runner and private logs.
Return true from `current()` only while the binding remains valid.
Implement `request({ scope, revision, etag, signal })` for your approved
source. Limit bytes while reading and return `{ status: 200, text, etag }`
or `{ status: 304 }` for an unchanged conditional request. A forced refresh
omits the validator. The host decides when to retry, whether to allow
older data after a failed refresh and who to notify on `"refreshed"`.

Use the UTC date to select current prices even between refreshes.
Speeds and promotions are opt-in. The view includes private routing
fields. Review it before use. For gateway metadata, pass the approved
provider array to `models::gateway::Database::from_snapshots` and use
its lookup with `refresh_with`. Keep route and credential selection in
the application.

## Discover gateway models

Use `models::gateway::Gateway` for an application-managed provider.
Create one instance per trusted configuration and account scope. Supply
the provider ID and its reviewed entry from `providers`. Recreate the
instance after editing settings. The endpoint accepts HTTP and HTTPS.
Check the scheme, host, port and path against your transport policy
before sending credentials.

1. Supply `Connection` with the current binding and verified policy
   account. Increase its revision on a key or sign-in change, even if
   the stored credential name stays the same.
2. Call `refresh` with a monotonic time, effective policy, a GET callback
   and a lookup function for trusted model metadata. Repeated calls
   inside ten minutes reuse the result for that connection. Restrict
   redirects and bound transport time and response size. Return the
   status code even for authorization failures. Attach approved
   credentials only in your transport. `Authentication::headers` supplies
   optional key conventions. Keep these and the provider headers private.
3. Return normalized model definitions from the lookup callback, or
   return `None`. The kit checks exposed and upstream IDs with and
   without a leading provider segment. A gateway's prices take precedence.
   The generic reader uses reference prices only for Portkey. Check
   `status()` to distinguish unavailable, invalid, rejected and denied
   sources. A temporary outage retains a complete same-account snapshot.
4. Call `catalog` with the current connection and policies. Match the
   exact binding with `Selection::resolve_as` using the same account.
   Discard the private snapshot when settings, policy or credentials change.
   Call `disconnect` on sign-out. With no connection, configured models
   remain visible and routing is inactive.

Generic formats are `openai`, `openrouter` and `litellm`. A custom
`discovery.path` replaces the path on the same origin. Canonical provider
IDs `kong`, `bifrost`, `portkey` and `litellm` select their own routes.
For LiteLLM, a restricted model-info endpoint can fall back to the
plain model list. Repeated deployments share the lowest reported
limits and only their common reasoning levels. A configured model
override wins over discovery. No returned deployment can set the
request's package, base URL, headers, body or credentials.

### Match the OpenCode gateway plugins

Use `Gateway::opencode` for Portkey, Bifrost or Kong. Supply a reviewed
base URL for every provider. The preset normalizes the chat endpoint
and selects the OpenAI-compatible package unless one was supplied.
Approve both the resulting package and URL before dispatch. The key
convention for Kong with an explicit package is bearer authentication.

For provider-aware metadata, call `Database::new` with approved
`model.list` entries and use `refresh_with` with a callback such as
`|query| database.lookup(query)`. The query also supports an application
lookup. Treat its ID and prefix as untrusted. Recreate the gateway on
changes to the reference catalog.

| Plugin | How discovery works |
| --- | --- |
| Portkey | Count all returned rows for the next offset. Match slugs, canonical slugs or the model after a tenant prefix against upstream IDs. |
| Bifrost | Follow opaque page tokens. Match enabled models by provider and alias. Report input, context and output limits and per-million prices including cached tokens. |
| Kong | Remove a trailing `/chat/completions`. Match full then short target names, including configured aliases. Project text and image input. |

The preset skips invalid individual entries, keeps the final valid
description for a repeated ID and filters non-chat routes for Portkey
and Bifrost. The latter two can inherit reference prices. A repeated
Bifrost cursor or a continuation beyond the page budget rejects the
refresh. Keep provider overrides in the application configuration.

### Replay tool calls on another model

The installed 2.7.0 history converter preserves the original IDs.
Choose the following adaptation for a destination with shorter limits.

Pass all selected pages together to `models::tool_ids::project` with
the destination `providerID` and `id`. It returns a private copy of
the session rows. An ID longer than 40 UTF-16 units gets a stable alias
on a model change. Hosted calls keep their IDs within a provider.
Native checkpoints reserve short IDs and stay intact. Apply your own
authorization and provider metadata filters before forwarding history.

For a Messages request from one known model, use
`models::tool_ids::for_messages` before `Route::prepare`. It pairs
client tool uses and results without touching instructions or nested
arguments. Keep the original request for the source model.

### Share credential renewal across sessions

With `opencode` and `sessions`, keep one `credentials::Refresh` for
each authorized credential in its account scope. Supply a long-lived
Tokio runtime, a private `Store` and two deadlines. Choose your own
limits or use `Limits::opencode()` for a 30-second caller wait and a
five-minute exchange limit.

1. In `Store::select`, lock the account, recheck access and read its
   latest revision. Hold an exclusive lease across the exchange if
   renewal is needed. Serialize competing processes in the store.
2. In `exchange`, send one renewal using the reviewed endpoint.
   In `settle`, compare the stored revision before saving the result.
   Preserve a newer login or deletion. Mark ambiguous exchanges for
   recovery even if the runtime exits and drops the lease. Bound
   storage waits and cleanup independently of the network deadline.
3. Call `refresh()` to start or join a renewal, or `start()` for a ticket
   with its own wait. A caller timeout leaves the worker running.
   Re-read the authorized store after success. Tickets contain no secret.
   Reconcile any uncertain exchange or stopped worker before creating
   another coordinator. Do not resend an old refresh token.

### Discover models on named LiteLLM proxies

Call `Gateway::litellm(id, config)` for the built-in `litellm`
provider or a named proxy. Use one gateway per approved definition.
For example, a provider named `lab` can supply this configuration.

```json
{
  "canonical": "litellm",
  "settings": { "baseURL": "https://example.com/proxy" },
  "discovery": { "format": "openai", "path": "/lab/catalog" }
}
```

Here discovery reads `/lab/catalog` on the approved origin. Chat uses
`/proxy/v1`. Named proxies can also select `openrouter` or `litellm`
discovery. Omit `discovery` for native deployment metadata. The
built-in provider always uses that mode. The host supplies credentials,
headers, TLS configuration, timeouts and transport. Bind the login to
the proxy and advance the connection revision on credential changes.
Rebuild when the proxy, discovery options or model definitions change.

Use `refresh_with` and the approved model database for provider-aware
lookup. Native discovery checks upstream targets before the deployment
alias, includes the alias in the display name and routes by that alias.
Review tool and media support across deployments. The basic model list
can serve as a fallback when detailed deployment information is
restricted. Transient failures leave the previous list available for
the same connection. Rejection clears the list.

### Sign in to a LiteLLM gateway

With `opencode` and `relay`, use `models::gateway::litellm` for
application-managed browser sign-in. The app provides every request,
listener, prompt and storage decision. Use the same reviewed provider
ID, account scope and base URL as for discovery. Check connection policy
before starting. To use an installed plugin's credential store instead,
select its `browser` method through `api::auth::Integration`.

For both LiteLLM and MCP browser attempts, `complete_with_denial`
lets the app inspect a private `BrowserDenial` for the matching attempt.
Use `message()` to get the description or, when absent or empty, the
provider error code. Treat this text as untrusted and possibly sensitive.
The default `complete` discards it. Neither method exchanges a rejected
callback or includes provider text in the returned error.

1. Call `Contract::discover` with a stable private principal, the
   integration ID, the approved base URL and a transport. This reads
   the gateway's version 1 CLI sign-in document. It checks the issuer,
   origins and S256 support. Use HTTPS or a trusted loopback server.
2. Open an ephemeral listener on 127.0.0.1. Supply its bound port and
   your client name to `begin`. Review and open the private authorization
   URL after consent. Accept a GET on `/callback` or a full pasted
   redirect. Give `complete` the full URL, current Unix milliseconds
   and your transport. Close the listener and discard the attempt on
   cancellation or timeout.
3. Use `lookup_team` if a display alias is needed. Treat the account
   fields as private display text. Store the serialized grant only in
   an authenticated credential store. Recheck the contract for the
   current principal before loading the credential. Use `access` only
   for an approved request to the bound gateway.
4. Serialize renewals per account. Call `renew` once and atomically
   replace the grant. Rotate the catalog connection revision. Sign in
   again on `SignInRequired` or uncertain delivery. On disconnect use
   `revoke` for remote sign-out and clear local credentials and catalog
   state even if revocation fails.

Map `Discover` to GET, `Register` to a JSON POST and `Team` to a GET
with its bearer token. POST the supplied URL-encoded forms for
`Exchange`, `Renew` and `Revoke`. Review every destination and bound
response bytes and request time. Disable redirects and automatic
retries. Return a `gateway::Reply` with the original status and body.
Never log URLs, forms, grants or response bodies.

## Warm a paused session

Warming makes real model requests that can incur charges. Leave it
disabled unless the application and user authorize those calls.
`warming::resolve` reads the selected route and effective settings.
Pass `None` to require a configured prompt, supply your own fallback
or explicitly choose `Some(warming::PRESET)`. Inspect the plan and any
ignored override. A model override takes precedence over its provider.

For OpenCode 2.7 use `warming::resolve_for(Release::V2_7_0, settings,
model, capabilities, fallback)`. Supply the runtime model's capabilities
after provider resolution. Automatic warming requires `cache.explicit`.
A configured lifetime takes priority over the shortest valid lifetime
in `cache.explicit.ttl`. When neither is available, allow four minutes
between requests and expire the cache after five. Skip automatic
warming if the cache already lasts through the window. A fixed interval
works even without explicit caching. In this mode cache expiry limits
waiting for a busy request, and an idle session may run late within
the active window. Use `resolve` for the 2.6.7 timing rules.

1. Keep a `Schedule` for one session and binding. Call `sent` at the
   start of every regular model request, including compaction. If using
   native generation hooks instead, pass the message list to `observe`.
   It skips a last user message containing just the selected warming
   text. Use `sent` if an ordinary message has that same text. Supply
   monotonic times from one clock. Call `stop` and cancel pending work on
   archive, logout, route change or withdrawal of permission.
2. Use `next` to schedule a check. Report a busy model whenever a request
   or compaction is running. The default interval is four minutes, or
   90% of the configured cache lifetime. Only ordinary activity extends
   the default 30-minute window. For a busy session, check
   `wait_deadline` and wake when the model finishes or the deadline
   arrives. Without a known lifetime, the wait ends at the later of
   five minutes or one interval from the last send, within the window.
   Use positive integer lifetimes with `ms`, `s`, `m`, `h` or `d` in
   provider `cache.ttl`. Use native warming durations such as `2 minutes`
   or `500 millis` when sharing settings with OpenCode. Its duration
   parser accepts `millis` and rejects `milliseconds`.
3. With `sessions`, use `run_once` for a single synchronous call.
   Supply the latest authorized context. Inspect and authorize the
   transient body before sending it. For asynchronous transport, call
   `begin`, inspect `prompt` or `body`, then call `finish` even on failure.
   Discard all generated content and tool calls. Store no warming turns.
4. Report only `Outcome`. Use `Outcome::usage` with token counts from
   OpenCode or Messages. Reading fewer cached tokens than were written
   stops warming until ordinary activity resumes. A missing count leaves
   the schedule active. Failed attempts wait for the next interval.

## Discover local models

Choose `models::gateway::local::Provider::Ollama`, `LmStudio` or `Vllm`
and call `plan` with resolved settings. The plan honors plugin controls
such as `"-opencode.provider.ollama"`. Rebuild it when settings change.
Review the provider's `settings.baseURL`, headers and authentication.
The presets use HTTP on 127.0.0.1 with ports 11434, 1234 and 8000
respectively. A custom URL can point at another host.

Use `plan_with_base(&settings, None)` to require an explicit address,
for example on a remote worker. Pass an approved fallback URL in
`Some` to supply the application's own default. The discovery paths
preserve prefixes such as `/team`. An Ollama base can end in `/api`
and an LM Studio base can end in `/api/v1`.

Call `Inventory::refresh` with your clock, refresh interval, connection,
policies and transport. For each approved URL, apply the selected
credentials, if any, and send a GET or a JSON POST when a body is
present. Limit redirects, response bytes and time in your transport.
Use `local::REFRESH` for OpenCode's 30-second polling interval and
`local::TIMEOUT` for its 15-second request limit if appropriate.
No background task runs inside the library.

* Ollama uses the model identifier for inspection and keeps the display
  name separate. It reuses projected capabilities for an unchanged
  identifier and digest within one inventory and connection revision.
  Without a digest it inspects the model each time. A successful refresh
  retires absent entries. The default requires complete inspections and
  prefers the architecture's context limit.
* LM Studio includes language and decision models. The latter use the
  decisions provider package and report decision output. By default
  the smallest active instance limit and the model maximum bound context.
* vLLM checks health first. Only models owned by `vllm` appear. The
  preset reads `max_model_len` and assumes text only, without tools.

Select `with_discovery(Discovery::OpenCode)` before refresh to supply
the OpenAI-compatible provider package and native model IDs for
discovered models. This preset skips unavailable Ollama inspections,
selects the first positive context field and uses LM Studio's active
instance limits in preference to the unloaded maximum. Credential
rejection still clears the listing. Changing the preset disconnects
the inventory.

Use `catalog` with the same connection to get a private snapshot for
`Selection`. Explicit model overrides take precedence. Rotate the
connection revision on credential changes. Call `disconnect` and
discard snapshots on sign-out.

## Adapt an existing provider request

Use `models::compatibility::Adapter::resolve` with a private model
selection and a reviewed compatibility object. Supply an empty object
when you need no package defaults. Explicit provider values override
that baseline and model values take precedence field by field. Inspect
`options` before dispatch, including support for system and effort
updates, thinking block binding, and media placement.

Use `options().updates(protocol, model_id, capabilities, native, body)`
before placing mid-conversation effort or system changes. Supply the
actual adapter, the resolved model capabilities, the native settings
and any HTTP body overlay. Use empty objects for omitted layers.
Check `system`, `effort` and `thinking_binding` separately. For Messages,
`reset` gives the model effort used when a change returns to the default.
The plan does not add any messages. Check the preceding user turn and
pending tool results before placing a system change.

Call `prepare` with the wire format and the completed JSON request.
It returns a separate body. Authorize the result before sending.

* For Chat, the adapter selects the token limit field, maps prior
  reasoning, applies streaming usage preferences and checks support for
  prompt cache keys. If an endpoint requires a message between a tool
  reply and a user turn, provide the exact assistant text as the third
  argument. Without that text, conversion fails. Read streamed reasoning
  with `options().reasoning` and check the final reason with `options().finish`.
* Messages keeps signed thinking blocks by default. Set
  `requireSignature` to false only on a compatible endpoint. Empty
  thinking blocks are omitted.
* Messages and Converse place cache markers at the tool, system and
  latest message boundaries. Chat does this for an explicit cache format.
  Alibaba omits tool markers. A model lifetime overrides its provider.
  A conflicting marker or retention value rejects the conversion.
  Use `Automatic` for providers managing their own caches.

### Place media in a System One decision

Use `options().decision_layout(fallback)` to resolve the route's
input shape. A configured `mediaInput` takes precedence. Choose
`decision::Layout::Standard` with `MediaInput::Assets` for image
references, `State` for an ordered list including files, or `Root`
for separate image, audio and video lists. The Baseten route uses
`Layout::Baseten` as its fallback. It wraps mixed input in one user
message and serializes JSON parts as text. With no media, all four
layouts keep a lone value or the ordered input list.

Pass reviewed `decision::Part` values to `fields`. Supply inline bytes
and a media type for each attachment. Only the file form uses the
optional filename. No URL is fetched and no decoder verifies the bytes.
Keep the returned fields private. Check for conflicts when combining
them with model, question and transport fields. Authorize the complete
request before sending it.

Use `decision::Questions::compile` on an ordered SDK question array.
The conversion preserves your instructions, predicate criteria, choice
values and score labels. A boolean and its string spelling cannot share
a choice map. Inspect `fields()` to build your own envelope or call
`body(model, layout, parts)` to prepare a complete System One request.
Keep the compiled questions with the pending call.

After checking the response source and model, call `read` on those same
questions. Answers follow request order. A refusal affects only that
question. Review `usage` for reported token counts and provider cost.
The borrowed `native` response may include private metadata. Reject
unknown choices and out-of-range level indices before taking action.

### Check context limits and estimated cost

Use `models::pricing::InputPrice::classify` on a normalized model's
`cost` for the OpenCode 2.7 picker. An empty array is `Unpriced`.
Any positive input tier is `Paid`. A `Free` input classification can
still have output charges. Apply your own account and visibility rules.

Pass the selected model's `cost` to `models::pricing::Prices::parse`.
Choose whether unreported cache rates should block an estimate or
use the input rate. A reported zero remains zero. Keep token buckets
disjoint when calling `estimate`. A higher tier applies above its
context threshold, counting both ordinary and cached input. Estimates
exclude any additional provider fees.

Use `Window::budget` with the model's `limit` and intended output.
`Catalog` respects only the model limits. `BeforeIncrease` adds a
cap at the first price increase. `Cap` takes a host-selected input
ceiling. The optional `STANDARD` and `EXTENDED` presets cap input at
272,000 and 500,000 tokens respectively. Select them explicitly for
the matching model and authentication route.

To apply OpenCode's model policy explicitly, pass the resolved server
model and current OAuth method ID to `models::pricing::opencode_limits`.
Pass `None` for other authentication types. Use the returned limits with
`Window::Catalog.budget` and recalculate after switching accounts.
This handles OpenAI ChatGPT methods, current Sol and Terra models on
other providers and GPT context tiers priced above the base rate.
It never raises a narrower input limit or changes the source catalog.

To reproduce the final model published after explicit configuration,
use `configured_limits(model, method, overrides)` instead. Pass the
model's configured limit fields as `overrides`. OpenCode restores these
fields after the provider policy runs. Apply your own hard ceiling with
`Window::Cap` when budgeting a request.

### Keep tool definitions stable across turns

For primary requests that support changes during a conversation, opt
into `models::updates::Timeline`. Give each session a private byte
budget and a scope identifying the account and disclosure policy.
For each `Frame`, provide the provider/model key without the variant,
the active tools and ordered messages. Pair persistent messages with
their transcript sequence. Use `None` for transient items.

`apply` proposes the initial tools and messages with later changes
placed after any consecutive results. Review the full proposal before
accepting it. It can contain definitions you have since withdrawn.
Check each invocation against the current registry and permissions.
Use `compatibility::Options::supports_tool_updates` together with the
route's capabilities. Pass their intersection to `Projection::plan`
and check the position, added definitions and removed definitions
in its callback. If you decline a placement, the plan folds that
change and all earlier changes into the initial list. Pass an empty
slice to fold all changes. Use `updates::flatten` when a route
needs flat tool names. Use the same names in the dispatch map.

Use `save` and `restore` with authenticated private storage. Save the
record with its transcript and serialize writers per session. Call
`rewind` at the first reverted sequence, `fork` through the last copied
one, `clear_if_model_changed` on a model selection and `clear` after
compaction. Start over when the account or disclosure policy changes.

### Choose a portable reasoning level

Call `models::reasoning::resolve` with an explicit effort, the model's
`capabilities.reasoning` and your six token budgets. Use
`reasoning::OPENCODE` for the published package's budget table.
Review the selected setting. An unavailable level rounds up first,
then down, so an always-on model can raise `none` to a positive
effort. Custom names pass through. Use `Setting::native` with the
protocol ID to prepare an options overlay between model defaults
and request overrides. A missing setting leaves defaults intact.

For model-specific Bedrock Converse requests, use
`Setting::bedrock(model, adaptive)` or `bedrockReasoning` with a
model ID, effort string, boolean toggle or numeric budget, and the
Claude adaptive-thinking capability. Apply `body` to HTTP body options
and `settings` to native settings before the final application
overrides. Choose one effort encoding per call. Nova, Claude and
models using a nested reasoning object have distinct field names.

## Retain recent messages

Use `api::session::retention::Cache` for one server, tenant and account.
Pass the API and a nonzero page size. Check authorization on each
`newest` call, including hits. The first read requests the newest
messages in descending order. Use `discard` after message changes.
Drop the whole cache on disconnect or a change of authority.

To drop several pages at once, call `cache.retain(|id, messages| ...)`.
Return true for each page your application wants to keep. Dropping
a page leaves the session on the server intact. The next read requests
a fresh page.

## Classify session failures

Use `api::session::failure::Provider::resolve` with the SDK error's
bounded `reason` object. Keep `trace` for event and span labels.
`diagnostic` holds the session category, HTTP status, retry delay,
private message and response body. A subscription or budget failure
can have a more specific category than its original provider error.

When the SDK includes raw HTTP headers, use `Provider::resolve_at`
with the receipt time in Unix milliseconds. For a transport of your
own, call `failure::retry_after_ms` with the original `retry-after-ms`
and `retry-after` values and that time. In JavaScript, pass a
`Headers` instance and the receipt time to `retryAfterMs`.
A zero delay is valid. Invalid millisecond values allow a fallback
to seconds or an HTTP date. Apply your retry budget separately.

For tool calls map trusted exceptions to `Cause`. Call
`Diagnostic::tool` with your summary and the optional cause.
A machine failure can explain a wrapped file or process error. A local
file failure keeps the summary and adds its available detail. Use
`render(public_message, None)` to omit the original body and message.
Choose any retry, account change or model switch separately.

## Drive a Responses WebSocket

Use `opencode::responses::Channel` when your application owns the
WebSocket frames. Keep one channel per private connection. Call
`prepare` with an opaque scope that distinguishes the endpoint,
session, account, credential generation and provider. Pass the
complete `response.create` input and enable appending only for a
route that supports incremental sends. An explicit nonblank
`previous_response_id` takes precedence. The channel sends that
request unchanged and does not save it as a replay baseline.

Review `frame()` before sending. Bound the request and each response
in your transport. Feed decoded, ordered events to `observe` and
stop at a terminal outcome. Only classify a failure as an invalid
request after checking for more specific failures such as context
overflow. `Recovery::Full` suggests resending the original request
without automatic appending. `Recovery::Rotate` suggests opening a
fresh connection. Retain explicit IDs on rotation. Review each retry
separately. On a disconnect retire the channel and reconcile any
uncertain delivery before resubmission.

For Meta Responses use `responses::meta_audio` with an approved
inline data URI or URL. With `opencode-ai`, `responses::meta_asset`
also accepts the Rust SDK's typed assets. Inspect the returned
`input_audio` part before disclosure. The remote service may read
the URL. Use the ordinary file or image representation for other
media. These helpers apply to host-prepared bodies. They do not
modify an SDK's internal serialization.

## Native provider requests

After resolving a chat model, use `Resolved::variant_ids` to list its
current choices in catalog order. For a Persistent choice use the exact
identifier from the selected provider's catalog. Resolve again with that
variant and the current account. Use `Resolved::reference` with
`session::Action::SwitchModel` to send only the server alias, provider
and selected variant. Recheck the session before submitting input.
The server owns variant behavior. For direct provider calls, inspect
the private request settings and decide which ones to forward.

### Persistent reminders in an application-owned loop

Use `api::session::persistent` when implementing the reminder hooks in
your own host. Leave them to the native plugin when it is active.

1. Call `selected` on the account's resolved model. Pass the current
   instruction entries, activation decision and your text to `instruction`.
   Apply the returned session action only after reviewing the change.
2. Before each step, read the instruction list again. Set `Step::enabled`
   from the presence of `KEY`. Supply the parent status, first-step flag,
   Unix time in milliseconds and visible messages in chronological order.
3. Call `Timing::plan` with that step and the same session's trusted
   synthetic messages newest first. The optional `NATIVE` timing policy
   uses a 24-hour budget, 12-hour renewal and one-second clock interval.
   A new user turn starts a fresh budget. A turn resumed at a reminder
   keeps the old one. Enforce application time limits independently.
4. If a plan is due, call `render` with your formatter. Keep the metadata
   on each delivered synthetic message for recovery. Only promote verified
   host messages to developer instructions. A metadata key alone never
   proves who supplied a message. An inactive or child session can receive
   a final clearing notice.

### Service discovery

Enable `opencode` for service discovery. After checking the resolved
project and directory, call `Location::catalog` with the model types you
want, the provider IDs the application has activated and an authenticated
HTTP callback. An empty type list requests chat. An empty active list
lets you browse without enabling any model. Use `Location::provider` and
`Location::integration` to inspect individual records. The server's
`default_model` is an optional suggestion.

To schedule the reads yourself, call `Location::prepare_catalog(types)`.
It returns an `api::catalog::Inventory<Request>` with separate
`providers`, `integrations` and `models` requests and a pending read.
Match replies to those fields even if they arrive in a different order.
After all three succeed, call `pending.finish(active, replies)` with
the provider IDs you have activated and an `Inventory<Response>`.
Discard the read if the location changes. A late response cannot
reactivate an invalidated location.

Use `Catalog::select` with the model alias, binding, optional variant,
modality and current policies. The inventory is private. The three list
requests can observe different server revisions. Invalidate the location
and refresh the inventory when the user switches accounts, the provider
reloads or the event stream disconnects.

Enable `opencode-ai` to use the [Rust AI SDK](https://opencode.ai/docs/build/ai/rust/)
through `opencode::ai::sdk`. Use `ai::client` with a transport that enforces
your origin, redirect, deadline and byte limits. The SDK builder also accepts
custom protocols and middleware. Keep provider credentials under application
control. A provider handle configured to use the environment may look up
credentials at send time.

For a scoped chat turn, construct `ai::Language` with the catalog, selection,
current policies and native SDK provider ID. The alias in the catalog and
the native provider ID may differ. Call `text` for a string or `stream` for
typed events. Each call asks your closure to inspect the resolved model
and create an SDK request or return `None` to decline. Explicitly bind
the selected account and review the endpoint, settings, body and headers.
Only include the prompt, tools and overrides you intend to send. The
adapter checks the native provider ID and model ID before dispatch.

The checked Rust stream and JavaScript connection fill a missing
Mistral reasoning token count from the native completion details.
Use `ai::mistral_usage` on raw SDK usage for the same mapping.
The count is included in the output tokens. Keep it out of any sum
of input and output tokens.

Image calls return SVG with media type `image/svg+xml`, including
stream previews. Treat SVG as untrusted content. To retain separate
authoring costs, pass the approved, bounded image response document
from the same transport call to `ai::media::images::svg_usage`
or `svgUsage` with the provider ID and the Rust usage slot or JavaScript
result. The author's `svg_usage` record remains in native metadata.
The image token total excludes that separate model.

To opt out of implicit caching on Google's Developer API, set
`CachePolicy::None` on the Rust request or `cache: "none"` on the
JavaScript input. Checked language routes apply the Generate Content
or Interactions control. For a direct Rust SDK request, call
`ai::gemini::apply_cache_policy` before dispatch. Other providers,
including Vertex AI, receive no extra field. Your explicit
`http.body` fields take precedence.

For Gemini Generate Content, checked Rust streams and the JavaScript
connection preserve the provider's finish code. They report policy
stops such as `ESCALATION` as content filtering. To include the private
finish message on a stream, explicitly opt into raw frames as described
below. Use `ai::gemini::Finish` or `GeminiFinish` for direct frame
processing. Use a fresh instance per request. A continuation clears
the prior detail.

An Anthropic contract or tier spending limit can arrive as HTTP 429.
The Rust adapter marks this failure as nonretryable. JavaScript reports
`quota-exceeded`. To inspect a private, size-limited response body
directly, use `api::session::failure::spend_limit` or `spendLimit`.
Ordinary throttling still follows the SDK's retry classification.

For a private Chat Completions reasoning display, opt into raw frames
with `request.include_raw = true` in Rust or `includeRaw: true` on the
JavaScript input. Create one `models::reasoning::ChatReasoning` (or
`ChatReasoning` from `provider.mjs`) per choice and attempt. Pass each
approved raw `choices[i].delta` to `push` and display only the returned
fragments. Use `with_field` or a JavaScript constructor argument for a
custom scalar key. The projection suppresses repeated signed detail
text after a scalar arrives. Keep original events private and use the
SDK's original content for any approved replay.

Use `prepare` for access to the complete SDK request before calling
`Client::generate`. For media, embeddings and decisions, select the
corresponding modality and use the SDK's typed client directly. Treat
events, raw errors and results as private. Invalidate the location when
account access changes. The text helper discards a reply from a retired
location. For event-by-event checks, use `Language::checked_stream` and
read with `while let Some(event) = stream.next().await?`. The raw
`stream` method hands subsequent checks to the caller. Invalidation
doesn't wake a stalled read. Drop it on cancellation or timeout and close
the client when the application is done.

For interruptible use, give `ai::Connection::new` an owned client and
your approved `Language` route. Save a copy of `connection.revocation()`
with the account owner. For each `text` or `stream` call, pass the current
route and an approval closure. You can select a different model within
the same catalog, provider alias, native provider and account. A changed
account or catalog needs a fresh connection.

When a provider offers more than one protocol, you can also require a
specific API. Use `ai::Connection::for_api(client, &route, "responses")`
to reject a model using a different wire format before dispatch. This
checks the SDK's resolved API name. Keep the transport's endpoint and
credential checks in place.

On a credential or policy change, revoke the handle and invalidate the
location. Revocation wakes pending calls, including a blocked stream read.
Call `connection.close().await` to retire the SDK client. The host must
still cancel separate network work and reconcile uncertain deliveries.

### Run native media requests

Use `ai::Route` (the same fields as `Language`) with a catalog that
includes the selected model type. On `ai::Connection`, use `embed`,
`decide`, `image`, `speech`, `video`, `transcription` or experimental
`extract`. Return the corresponding SDK request from your approval
closure. Check which operations your chosen provider and API support.
For example, configure an embedding model with your own credentials,
then pass it to the client.

```rust,ignore
let response = connection.embed(&route, |selection| {
    approve(selection).then(|| ai::sdk::EmbeddingRequest::new(model, inputs))
}).await?;
```

Use `stream_image`, `stream_speech`, `stream_video` or
`stream_transcription` and call `next().await` for one event at a time.
Keep SDK replies private and review output URLs before fetching them.

For a queued API call `start_image`, `start_video` or
`start_transcription` with a nonempty scope, route and approval closure.
Choose an opaque scope per project, endpoint and authenticated account.
Store `job.ticket()` privately with integrity protection. Keep the binding
metadata free of secret values. After a restart, check the saved record,
then pass the current scope, route, ticket and configured SDK model to
`resume_job`. Approve the specific ticket on resume and on each call.
The host serializes access across processes and controls polling.

Call `status` before `cancel` or `result`. A running job permits a
cancellation attempt. A completed job permits retrieval. Other terminal
states end the handle. After a lost cancellation reply, check status
again. If submission itself failed after delivery, reconcile with the
provider before starting another job.

### Discover Copilot models

Load `opencode::sdk::COPILOT` as a private ES module. Call `copilot`
with `CopilotModels` from `@opencode/core/github-copilot/models`,
`Effect` from `effect`, an Effect HTTP client as `http`, and an approved
`baseURL`. Use a separate instance per account and location.

- Supply a synchronous `current()` check for the account binding.
  `authorize({ url, method }, signal)` must approve each GET before
  `headers(target, signal)` obtains its credentials. Enforce destinations,
  redirects, timeouts and byte limits in the transport. Keep any
  `diagnose` callback private. It can receive raw provider errors.
- Use `pending()` for a provisional Auto entry. Call
  `refresh({ existing, signal })` with reviewed previous model rows to
  read the model inventory and Auto tiers. Supply `tiers` to skip the
  metadata request. A newer refresh cancels the previous one.
- The result has a `models` map, an optional `auto` model and `tiers`.
  Select which enabled entries to publish. Settings, headers and body
  overlays are private. Recheck the account before publishing or
  dispatching. Call `close()` on logout or replacement.

### Connect a JavaScript model provider

For the Promise API, put `api::catalog::PROVIDER_RUNTIME` in your
JavaScript host as `provider.mjs`. Pass the published `AI` factory and
a provider configured by your application. Set credentials and endpoints
explicitly. Some adapters consult the environment at model creation or
dispatch. Run them in a private environment.

Use `modelCatalog(provider, groups)` to inspect an approved catalog
grouped by API name, then model ID. Each row includes a `route` and
the model facts used to bind it. Supply those same groups as `catalog`
to `connect` to restrict calls to the snapshot. Choose the exact route
when several APIs serve the same ID and kind. This also preserves the
declared limits, modalities and cost for language models when selecting
an API explicitly. Omit `catalog` for custom IDs and provider defaults.

```js
import { AI } from "@opencode/ai"
import { connect, inventory } from "./provider.mjs"

const catalog = inventory(provider)
const session = connect({
  AI, provider, current: accountIsCurrent, authorize: review,
  transport: sendApprovedRequest,
})
try {
  for await (const event of session.stream(target, { prompt })) {
    await receive(event)
  }
} finally {
  await session.close()
}
```

Inspect `catalog.methods` for model types and named APIs. Use
`Catalog::target` to resolve one alias into a native provider ID, model
ID, kind and optional API after checking the selected account, variant
and policy. Map accounts to separate connections. Recreate a target when
selection changes. Pass only host-approved model input and options.
For a custom adapter supply the same model constructors, API metadata
and explicit provider ID.

Use `run(target, action, input, options)` for text, generation and
compaction. For supported job APIs use `start` with a request or
`status`, `result` and `cancel` with a reviewed job ID. Use
`stream(target, input, options, "loop")` for a tool loop with trusted
host tools. Review effects in every tool handler.

On a language request, set `input.reasoning` to a portable effort or
supply native controls in `input.native`. Explicit native controls win.
Omit both to use the model defaults.

The JavaScript provider bridge applies explicit compatibility fields
for system and effort changes, thinking block binding, streaming usage
and prompt caching to the selected language model before call approval.
Inspect the effective capabilities at that boundary. Check the final
wire request for any fallback text generated by the provider SDK.

Supply `tools` and `messages` from a reviewed projection to `generate`
or `stream`. The SDK rejects tools on `text` requests. By default
the adapter folds changes into a single list. Pass `toolUpdates: true`
to `connect` to follow model capabilities across language requests.
Set `toolUpdates` in the call options to override that choice for a
single request. An explicit `false` folds changes for that request.
`compatibility.supportsToolUpdates` overrides `capabilities.tools.updates`.
Review the encoded HTTP request as well. OpenAI Responses can emit
developer notices for tool additions and removals and retain old
definitions. Decline those requests if the notices or disclosures
are unsuitable. Anthropic Messages can send native tool blocks.

For a separate compaction request, inspect `session.compactionMethods(target)`.
Choose `"trigger"` for a streamed checkpoint or `"endpoint"` for a replacement
history. No method is selected automatically.

```js
const saved = await session.compact(target, { messages }, { mechanism, signal })
const retained = await saved.replay(target, { signal })
```

Replay checks the same connection, provider, model and resolved API,
then calls `authorize` with stage `"replay"`. It returns a private copy.
Review and combine it with the next input yourself. Invalidate the
connection on account or deployment changes. For in-band compaction,
pass your own native context management settings to `stream`. Keep
compaction parts separate from visible text and scope them to the
original connection and route.

Return `true` synchronously from `current` only for a valid provider,
credential and location. The `authorize(event, signal)` callback must
approve each call and HTTP request. Honor the signal to dismiss pending
approvals. Aborting a call stops the local wait even when a callback
or read stalls. Use a private transport to constrain redirects,
destinations, limits and cancellation. Supply only trusted middleware,
tools and optional WebSocket connectors with independent permission
checks. If Fetch rejects a request during construction, the adapter
discards the validation error because it can quote a credential.
Raw SDK events, assets and optional `diagnose` callbacks can
contain private data. Closing invalidates new calls and aborts the
signal on each pending HTTP request, even if the SDK omitted its own
signal. Honor `request.signal` in the transport. The host controls
remote job cancellation separately.

For a queued API, set `jobScope` on the connection to a stable opaque
string distinguishing the workspace, provider deployment and account.
Use a fresh scope when that identity changes. A job ticket holds only
this scope, the route and the remote job ID. Store it privately.

```js
const job = await session.startJob(target, input)
await saveTicket(job.ticket)
// In a new process with the same approved account
const resumed = await nextSession.resumeJob(target, await readTicket())
const status = await resumed.status()
if (status.status === "completed") await useResult(await resumed.result())
```

Approve `stage: "resume"` only after checking the ticket ID and route
against a trusted record. A matching scope alone cannot prove ownership.
Keep one handle per job. Calls on a handle are serialized by rejecting
overlap. Check status after resuming and after a failed `cancel()` before
another cancellation. Retrieve results only after completion. Terminal
states end polling and cancellation, including when a job expires.
The original submission response is available as `job.receipt`. Use the
raw methods if your provider needs its own recovery policy.

For multiple active accounts, use `connections()` from the same module.
Choose an opaque key per trust domain. `replace(key, configure)` revokes
the previous handle, waits for cleanup, then calls `configure(signal)`
for new connection options. The factory may also return a `release`
callback for its private resources. Respect the signal during setup and
release partial resources yourself if the factory throws. A superseded
factory cannot install its result. Use `get(key)` for an active handle,
`remove(key)` to sign out locally and `close()` on the collection for
shutdown. Revoke remote credentials separately.

## Server inference and search

Enable `opencode` and `relay` to call a server with its published schema.
The generation and voice endpoints use the server's global configuration.
Approve the server, its active account and each exact request first. A
project's model list alone cannot establish which account the server uses.
Restrict deadlines and bytes in your transport, including encoded images.

- Use `Api::generate` with a task and the original JSON body for text,
  images, transcription or decisions. The legacy text route has a separate
  task. Inspect the complete result for costs, warnings or individual question
  failures. Use `generate::image` to bound the decoded bytes of one output.
  For an SDK call, use `generate::Task::prepare` with the same body. Send
  the returned `input()` to `operation()` and pass the unwrapped JSON to
  `confirm`. This checks question names, types, probabilities and score
  labels or transcript timings. Keep each refusal alongside its question.
  The legacy text route is HTTP-only.
- Use `Api::speech` for binary replies. Return the response status, actual
  media type and bounded body from the HTTP callback.
  The SDK returns `Output::Bytes` for `experimental.generate.speech`.
  Set the SDK reply limit before requesting audio.
- Use `Api::start_video` once and store the ID with the server identity.
  Call `Video::poll` on your own schedule or recover with `Api::video`.
  Read completed blob metadata from `state()`. Stop polling at your deadline.
  The service can continue working after a client disconnects.
  With the SDK, pass the result of `experimental.generate.video.create`
  to `generate::VideoJob::started`. While `poll_input()` returns a value,
  use it with `experimental.generate.video.get` and pass each result to
  `refresh`. After reconnecting, read by the saved ID on the same server
  and account, then call `VideoJob::resume` with that ID and the result.
  Check ownership, media type and byte limits before downloading any blob.
- Inspect `Api::voices` before calling `Voices::begin` with a model, transport
  offer and optional session settings. Use the returned SDP answer with
  your peer connection. For a socket, verify the destination and expiry
  before supplying the private ticket to your connector.
  Use `Voices::keyless` only for a provider you configured for anonymous
  access. It requires an empty token. The ordinary socket flow requires a
  credential. Neither retries in the other mode.

For the SDK, pass the result of `experimental.voice.models` to
`generate::VoiceOffer::prepare` with the model, transport and optional
session settings, or use `VoiceOffer::keyless` for an anonymous socket.
Send `input()` to `experimental.voice.session` on the same server. Call
`confirm` with its result. Keep the offer and reply private.

For either path, call `Handshake::socket` just before connecting. Supply
the current Unix time in seconds and approve the exact destination,
including its query. Require a trusted address and transport. The returned
credential can be a provider key. Keep it out of logs and redirects.
Your application owns the audio stream and connection lifetime.

Search and usage reports are location-scoped. Use
`Location::search_providers` and `Search::visible` with the current policy.
Choose a provider explicitly for `Search::query`. Treat result URLs and
content as untrusted. `Location::usage_limits` distinguishes a missing
report from a workspace's budgets and usage meters. The application
decides which limits to enforce.

## Terminals and shell output

Enable `opencode` and `relay`. Bind a terminal collection with
`Location::terminals` or `Api::persistent_terminals` for a server session.
Inspect the command, directory, environment and omitted server defaults
before allowing creation. Reopen an existing terminal with `get` and check
its identity before sending any input. Keep raw output and metadata private.
Use `update` for title or size and `remove` to request termination.

For an SDK host, use `api::terminal::Record::bind(None, info)` for a
local terminal in a current directory or pass `Some(session)` for a
persistent terminal. Look up `key()` in the same scope just before an
approved change. Use `edit` with the fresh result and your patch, then
`refresh` with the update receipt. Use `removal` with a fresh result to
prepare termination. Confirm exit separately. For persistent terminals
only, pass the snapshot result and a checkpoint byte limit to `snapshot`.
Limit the entire reply before decoding it.

Choose `Attach::Local` for a location socket. A cursor of -1 starts at
the current end. Choose `Attach::Persistent` for a session socket. Supply
an attachment ID, absolute cursor, role and choice of framed or raw input.
Review a takeover separately. The client prepares an authenticated upgrade
or a single-use ticket. Send the supplied ticket header and keep upgrade
URLs out of logs. The application owns the socket and may handle raw frames.

For a local terminal, create one `LocalStream` per socket with the same
cursor as the request and a nonzero byte limit. Pass each text frame to
`text`. Keep replay private while it returns `None`. Pass the binary
marker to `metadata` to release the retained text. A positive `missing`
means that the server discarded part of the requested history. Reset the
view before displaying the retained tail. For each subsequent text frame,
display the text once and save the returned cursor. Cursors count UTF-16
units. Discard the stream on any error or disconnect.

The JavaScript equivalent is `bindLocal` from `terminal::PORT`. Pass
`socket`, `cursor`, a byte `limit`, a synchronous `current()` authority
check and `receive(event)`. A `replay` event contains `text`, `missing`
and `cursor`. Later `output` events contain `text` and `cursor`. Use
`send(text, approve)` only after replay. The application reviews the
exact text and current cursor. Use the HTTP update for size changes.
Bound frames in the transport and close the binding on revocation.

For a persistent socket, load the optional ES module in
`terminal::PORT`. Pass `bind` the private WebSocket, the namespace from
`@opencode/client/solid` as `codec`, the approved `attachmentID` and
`role`, a byte `limit`, a synchronous `current()` check and a synchronous
`receive(event)` callback. Set the same payload bound on the transport
before connecting. Install the binding before the first message. The
host sets connection and inactivity deadlines and calls `close()` on
expiry or revocation. Do not reuse a disconnected binding.

With the native server, pass `expected: { ptyID, sessionID, cursor }`
from your approved request. The port checks the attached terminal,
session and replay range before delivering any output. Save the byte
`cursor` on each output and `endOffset` at `replay_complete`. Use
these values to reconnect. If `attached.replay.truncated` is true,
some requested bytes are gone. Reset the view before drawing the
remaining bytes from `availableOffset`. A `keepalive` carries no
output. Use `exited.finalOffset` to identify the final position.
The port closes on a stale controller generation or inconsistent byte
counts. Omit `expected` only for trusted peers that send the smaller
client projection without terminal identity or replay metadata.

The callback receives decoded control messages and binary `output`
events with `bytes` and a `replay` flag. Treat titles and terminal
sequences as untrusted. For a controller, use
`send({ cols, rows }, bytes, approve)` for input or pass `undefined`
instead of bytes for resize alone. The synchronous callback reviews the
attachment, dimensions and a copy of the input. A write requires
explicit approval, negotiated input protocol 1 and completed replay.
False means the port refused or failed the write. Never retry blindly.
Observe `signal` for closure. Closing detaches without stopping the PTY.

Read the session's most recently controlled terminal with `recent`.
Recover display text and the binary checkpoint with `Pty::snapshot`.
Keep the terminal service's handoff material private. Handoff and shutdown
apply to the entire persistent service.

To move the service to a replacement embedded host, obtain a handoff
with `Api::terminal_handoff` or the SDK's
`experimental.persistentPty.handoff`. If the ticket is present, close
the first host and call `terminal::prepare_restart` with the new private
options, the inner handoff object, current Unix time in milliseconds and
an approval callback. Check the canonical directory, daemon instance
and socket against a trusted private registration. Launch immediately
with those options and discard them. Verify each recovered terminal
with `Record::refresh` and a new snapshot before resuming. The SDK can
start fresh if the transfer expires or the daemon is unavailable.

When hosting a terminal, keep one `terminal::control::Console` per process.
Authenticate every connection and associate its lease with that socket.
Send writes, resizes and interrupts through `control`. A takeover demotes
the previous controller to a reader. Append contiguous output and use
`replay` for bounded pages. If the reader has fallen behind, obtain a new
snapshot before resuming. Detach each lease on disconnect and call
`finish` after draining the exited process.

Use `Api::shell_options` to inspect configured shells. For noninteractive
commands, `Location::start_shell` returns a handle. Save the returned
byte cursor after each `Shell::output` page. Check final command status
with `Location::shell`. A missing start receipt requires reconciliation
before submitting another command.

## Attach a browser

With `relay`, supply a `tools::browser::Host` for one authenticated
attachment. Use a separate `Browser` for each session. Give it an
explicit subset of `Action::ALL`. Resolve `browser::check()` once for
catalog visibility and again when dispatching. A denial hides every
action. Route direct calls through `Browser::run`. With Code Mode, use
`Action::definition` with your own descriptions and route nested calls
through the same dispatcher. The host enforces its navigation, transfer
and data disclosure rules without prompting for each browser operation.

Open a tab and use its returned `tabID` for every page operation. The
handle belongs to this attachment. Take a snapshot or search the page
before targeting elements. The host checks the native tab and document
identity at dispatch. A reused tab ID or uncertain action retires the
handle. Do not repeat an uncertain click. Track native tabs separately
for cleanup after losing the connection.

`Action::driver` translates common navigation and input arguments for a
browser driver. Use separate callbacks for uploads and captures. Open
only reviewed server-local files. Each transfer is capped at 5 MiB.
Save captures at host-selected paths. Recheck focus and visibility when
taking screenshots. Treat observations, diagnostic records and downloads
as untrusted. Enforce redaction and limits before returning them.

For a Chromium transport, call `Call::key_events` on an approved
`Press` action. Choose `keys::Platform` for the attached browser.
The result contains ordered down and up parameters for
`Input.dispatchKeyEvent`. Check the destination and input budget
before sending the sequence. On macOS, the down event for Meta+A
includes `selectAll`. The helper refuses clipboard and context-menu
shortcuts. No caller-supplied editing commands are forwarded.

## Delegate to a child session

Use `api::session::subagent::Task` for model input. Supply agent
definitions, an application-assigned child ID and message ID and a
maximum depth in `Options`. A depth of one permits children of the root.
Review the selected agent, description, prompt, access and proposed
grants. Enabled roles with `mode: subagent` or `mode: all` qualify.
`Task::available` omits hidden roles from discovery.

`Session::delegate` creates the child, submits the exact prompt and
returns the child handle and message journal without waiting for an
answer. Use the same child ID and a new message ID to steer a follow-up.
Reattach with `Session::child`. A changed parent, project or role blocks
delivery. Do not start another child after a lost receipt.

New children use the configured agent model, then the parent model.
Continued children keep their selection. The native server forwards a
child's final reply to its parent. Skip manual reporting on that server.
On a host that delegates reporting to you, reconcile the turn journal
and verify its intake and idle timestamps
before calling `Child::report`. Supply the text approved for the parent
and decide whether to resume it. `Child::tagged` is an optional formatter.
Claim creation, prompts and results atomically in private application
storage. For results, claim both the child and idle timestamp pair and
the parent message ID. Keep uncertain claims for reconciliation. Deliver
each later round with its own new message ID.

### Allow explicit model or role changes

Offer `subagent::Invocation::schema` and parse the response with
`Invocation::parse` to accept the native optional `model` field.
An empty model or session ID means omitted. Other malformed inputs
fail. Read the task and check access to the requested role and child.

1. Call `selection` with the application's chosen account binding. For
   a model override, resolve the selection as `chat` in a fresh
   inventory under the current policy. Supply the result in `Route`.
2. For a follow-up, set `previous` to the child's expected current
   role. Check any change of role against your own policy. Set the
   delivery mode and choose whether to resume immediately.
3. Hold an exclusive lease. Use `Invocation::dispatch` to reserve
   the invocation before any requests, then claim creation and the
   prompt separately as needed. Reconcile a partial switch before retry.

An explicit model wins. A new child otherwise takes the role model or
inherits the parent's selection without the persistent variant. A role
change uses the new role model when configured. Other follow-ups keep
the child's model. The prompt text passes through unchanged.

### Decide when to report

If your application manages background jobs, use
`subagent::completion::Round::begin` with the confirmed child, optional
agent display name, a job generation and the last sequence before work
started. For a restored job with no recorded boundary, pass `None`.
Only the latest qualifying answer can be reported in this case.
Sequence zero is a known boundary and keeps every later turn eligible.
Save this checkpoint in private storage. Select a policy.

* `EachIdle` selects the last completed assistant message without an
  error. `Notice::state` can still indicate running work. Inspect
  `outstanding` before deciding what to tell the parent.
* `Join` holds successful rounds until work drains. It takes the final
  assistant message in each idle interval, skipping incomplete or
  failed finals. A persistent shell alone does not keep a hold open.
  Failure and interruption end the hold without exposing partial text.

On idle or recovery, reconcile the input journal. Refresh the session,
job generation and entire authorized subtree. Supply descendants in
parent-first order, pending inbox entries, active sessions and all jobs
awaiting acknowledgement, including running jobs. Filter cancelled and
stopping sessions from active IDs. Retain acknowledgement state in your
application. A server job listing alone cannot establish delivery.

Call `Round::assess` with this snapshot and the child's sequenced
history in increasing order. For `session.message.list`, request
`order: "asc"` on the first page and follow the returned cursors.
`api::MessagePages::new` prepares this SDK traversal for a session,
page size and page budget. Pass the result of each `operation` to the
SDK and give the matching response to `accept`. Accumulate rows until
`operation` returns `None`. Allow an extra request for an empty page
even when the previous page was short. Discard the traversal on error.
On `Wait`, keep the same checkpoint and
recheck after activity. On `Wake`, arrange a wakeup for pending intake.
On `Ready`, review the selected text and choose your own description of
an empty response or failure. For a host that accepts native result
metadata, `Child::forward` sends your approved text with steer delivery.
It leaves resumption to you. Recheck the generation and snapshot during
the claim. Suppress delivery if the parent or an ancestor is stopping.

### Recover background work

Use `subagent::restart::Recovery::new` to pair a round with a parent
notification ID before starting a background job. Save it under the
same server, account and session lease as the job. On restart, recover
the record with a fresh `Snapshot`. Use `None` for a confirmed deletion
only. Decide how many attempts to allow. `Recovery::OPENCODE_ATTEMPTS`
selects the installed server's limit of ten.

| Decision | Host action |
| --- | --- |
| `Observe` | Observe the existing active execution. |
| `Recheck` | Restore the held job and assess its current tree with the original cursor. |
| `Resume` | Continue suspended work once. Reserve the incremented count durably before resumption. |
| `Exhausted` | Settle the job under your failure policy. |
| `Reconcile` | Check the original notification claim for a terminal job before delivery. |
| `Retire` | Close the orphaned claim without notifying another session. |

No decision resubmits a prompt. Keep the host's shutdown and quiet
cancellation checks ahead of recovery. Reload after an uncertain write.

## Expose session and worktree tools

With `relay`, create one `Session::workspace` dispatcher for each acting
session. Select entries from `api::session::workspace::Tool::ALL`. Use
`direct()` and `schema()` to offer direct tools. With `opencode-execute`,
pass your description to `definition()` for a matching Code Mode tool.
Send both forms to `Workspace::run`. Keep dependent operations in order.

Review another session ID before accessing that session. Resolve moves
relative to the selected session on the server. In `Host::resolve`,
verify the directory, including external access and any worktree
exception. Apply the supplied `opencode_session_rename` check to the
session ID and `opencode_session_move` to the resolved path. Show the
trimmed title or resolved path to the reviewer. A move queues a change.
Save `pending_move()` if the reply is lost and stop the batch. On restart,
restore that barrier with `expect_move`. Use `confirm_move` at a later
boundary. Rebind to the new project after a cross-project move.

On the server, use `workspace::Directories::resolve` with the approved
location, an optional home and the project's verified worktree roots.
Pass the selected session's directory separately as the base. Review
each `external_directory` request before lookup and any new boundary
after resolving a symlink. Use `resolve_with` for a host filesystem
snapshot. Check the directory identity again before applying a change.

Feed confirmed events to each location in order. Pass the session ID,
that service's location and the event to `warming::Schedule::event`.
Cancel the transport on `Stopped`. Recheck busy work on `Wake` and
refresh cached model choices on `Refresh`. An existing warmup at the
destination survives a move, including a directory spelling change.
The workspace ID must also match.

Use `api::session::Move::from_event` and `retarget` on a local batch
of automation records in the same transaction as the move. Prompts
addressed to another session stay put. Project changes apply to the
other automations created by the moving session. On local moves, code
and prompt timers also follow the new directory. Fixed shell commands
and event watches retain their approved directories. Use `Record::relocate`
for stored schedules. A move preserves timestamps and history. Review
permissions before executing. Refresh remote snapshots separately.

The dispatcher selects the acting session's project. Review setup scripts
before creation. Apply the `edit` check to the current checkout root
from `location.get`. The dispatcher resolves it again after approval.
The server chooses the checkout location. Removal needs
a recorded directory, an edit decision and a fresh inspection. Reject
active users, changed records and dirty checkouts without explicit force.
Check filesystem identity and activity again at the actual deletion.
The server does not provide an atomic compare-and-remove request.

### Direct another session

Offer entries from `workspace::cross::Tool::ALL` separately. Use
`Workspace::run_cross` with the same workspace and move barrier. The
direct and Code Mode names address the same handlers. Keep the actor,
server and authenticated account fixed for each operation.

- **Create** an independent root with a fresh ID and a visible primary
  agent. Resolve and authorize the directory on the server. Confirm the
  selected model, variant and account in `cross::Host::allow`. Choose
  whether to inherit the actor's model or permissions. Review any
  initial prompt together with the new session.
- **Prompt** an authorized peer with a fresh message ID. Set `queue`
  to wait behind the current work or omit it to steer. Your `resume`
  setting controls whether to wake the agent. Delivery confirms the
  inbox receipt. Inspect execution separately. The text stays intact.
  Read `cross::origin` to display your own notice during context assembly,
  compaction or generation. Verify attribution against private claims.
- **Interrupt** a session and its descendants. The dispatcher rejects the
  caller and its ancestors, cancels each session's jobs before and after
  interrupting and pages through children. Bind `cancel_jobs` to the
  owning scheduler and suppress completion notifications. An idle process
  can acknowledge interruption without stopping work on another server.

Choose depth, session and page limits. Persist `Claim` records before
effects. Refuse duplicate IDs and keep the operation ID with interrupt
claims. A new session can survive a failed prompt. An interrupted parent
can have active children after a page limit, denial or disconnect.
Reconcile the confirmed subset before continuing.

## Match a Git project

Enable `opencode-projects` and use `opencode::api::project::identity`.
Parse a reviewed Git origin with `Remote::parse`. The parser makes
no network calls. It recognizes URL and SCP-style addresses, rejects
local paths and preserves repository case on generic SSH hosts.
Keep the resulting name and IDs private.

### Resolve remote workspaces

Create one `project::workspace::Resolver` per workspace binding and
account. Supply `Limits` or use `workspace::OPENCODE` for a five-second
probe with 64 KiB per stream, up to 512 cached results, five minutes
for success and 30 seconds for transient failures.

1. Supply an absolute canonical POSIX directory. If the workspace is
   disconnected, call `disconnected` with approved session rows. It
   can recover a previous project and root without contacting the
   workspace. A new directory gets a directory ID.
2. Only after confirming a live binding, use `connected` under a Tokio
   timer. The callback receives one `Probe` at a time. Check authority
   for the workspace, working directory and Git arguments. Use an
   approved Git executable with prompts disabled, bound both streams,
   and stop and reap the process when cancelled. Return an error on
   refusal. Use `Ok(None)` for a transient failure. Call `invalidate`
   when metadata changes. Discard the resolver if the binding changes.
3. For your own storage, use `Reconciliation::prepare` with the result
   and session links for the old directory IDs and global project.
   Include other workspaces so their projects stay active. Check
   `changes()` and `unused()` and call `reviewed` in a transaction with
   fresh records. Recheck the binding and permissions there. Preserve
   local checkout metadata and session timestamps. Archive an unused
   directory only after verifying it has no VCS or remaining sessions.

## Projects, worktrees and configuration

Use one `Api` per authenticated server. With `opencode` and `relay`,
inspect `Api::projects` and select a project by ID. Include archived
projects only when needed. Review canonical directory and startup
command changes before sending `Project::update`.

Keep a `project::Visibility` per server if your application remembers
closed projects. Populate `closed` and `used` from your own settings.
On a verified project ID change, pass the replacement and superseded
IDs to `adopt`. For a refresh, pass live and prior project listings
to `reconcile`. On reconnect, `recover` requests the archived listing
only if a closed project is missing. Supply the set of explicitly
used IDs from storage before inferring activity from recent sessions.
Choose a directory key for the server's filesystem and return `None`
for uncertain matches. When a method reports a change, save `closed`.
These preferences never archive a server project or grant access.

List saved checkouts with `Project::worktrees`. In `create_worktree`,
`from` selects a listed source checkout and `branch` selects the source
revision. Use `directory` for the canonical **parent** directory and
`name` for a child name. If the name is taken, the server can append
`-2` through `-10`. Read back the actual path. The server runs the
project's setup script, so authorize the project configuration along with
the request. On a lost receipt, use `refresh` and list the results. To
remove a checkout, select a listed `Worktree`, verify its filesystem
identity and local changes on the server, and choose the force setting
explicitly. A directory string is insufficient evidence of ownership.

For SDK calls use `project::Worktrees::bind` with the reviewed project.
Pass `key()` to `worktree.list` or `worktree.refresh`. Use `create` to
prepare the request, dispatch `input()` once and call `confirm` on the
receipt. For `remove`, compare the selected entry with a fresh list
before sending the returned arguments. A different strategy needs
another review.

Call `Location::vcs` with a view for branch metadata, comparison base,
file status, filtered branch names or a diff. A working diff compares
the checkout with HEAD. Branch and committed comparisons start at the
merge base and end at the checkout and HEAD respectively. Inspect
`more` on each file before treating a patch as complete. Initialization
requires a provider and retires the location before dispatch.
With an SDK host use `View::operation` with `Directory::start` and
`Reply::Data`. For initialization or eviction, finish or cancel pending
requests and use `Directory::change`. This retires all directory bindings
and pending lookups on that host. Reconcile the result and resolve fresh
handles even if the reply was lost.

On a server where you have diagnostic access, pass the SDK result of
`debug.location.list` to `api::loaded_directories`. This lists loaded
services, including ones that other clients may be using. Keep paths
private. Evict only an approved directory with `Change::Evict`.

Read location references, flags and ordered sources with `references`,
`flags` and `config_entries`. `Api::patch_config` changes the server's
highest-priority global document. Omit fields to leave them alone.
Use `Release::experimental_patch` with the experimental fields alone
to prepare the request body. The published versions accept `mcp_apps`.
A boolean sets an explicit value and JSON null removes it. Read the
effective flags again before using a changed setting.
The call invalidates all locations for this catalog, including discoveries
in progress. Resolve fresh handles after the write settles. Call
`invalidate_locations` on external account changes or global reloads.
`Api::migration_status` is read-only.
Use `api::project::Migration::inspect` with this response or the SDK's
`experimental.migration.v1.status` result. Distinguish required, running,
completed and failed migrations. A running job may supply only a label.
Keep labels and errors private.

## Server discovery, pairing and extensions

With `opencode` and `relay`, use `Api::server_info` to inspect the server
version and capabilities. Bind the catalog to one verified server. Use
`Api::pair` after identifying the peer and obtaining consent. Supply the
current policies and a local limit for the server's `expires_in` in
seconds. The shorter duration applies from before the request.
Share the invitation only over a private channel. `Pairing::redeem`
consumes the invitation using the approved peer's transport. Send the
supplied JSON Accept header, refuse redirects and suppress path logging.
Store the result privately. Start a fresh invitation after an ambiguous
exchange.

For a separate transport use `api::server::Issue::review` before
`server.pair`. Pass the successful response to `accept` and call
`Invitation::into_input` once on the approved channel. Redeem the code
with a JSON request to `server.connect` and pass only a successful JSON
reply to `Paired::accept`. Keep the issuer's credentials off that channel.

Use `Location::records` for private agent, skill, command, form or
permission inventories. A form or permission request belongs to a session
as well as a location. Use `agent` to read one agent. Apply your visibility
policy before showing the raw records. A skill with an empty body can be
loaded on demand. Call `skill_file` with the acting agent's permission
context and the exact relative path. The host checks the version, transport
limits and response before sending content to a model.

Use `saved_permissions` for grants stored by the server. Review the
project, action, resource and version before updating or removing one.
On conflict, refresh the project list of grants. Changes to remote grants
do not change local policy.

Use `plugins` for the current inventory and `check_plugins` to request
a registry check. Omit the target to check every package. To request a
package update, provide verified configured and resolved identities and
review the whole batch. Each update can change running extensions.
Rediscover locations and inspect every target even after a failed reply.

With the SDK and `relay`, use `Directory::update_plugins` with the
complete response from a fresh `plugin.list` or `plugin.check` on the
same host and directory. Verify the origin of that response yourself.
Supply the configured target and independently resolved source for each
package. Finish outstanding requests first. Dispatch invalidates all
directory bindings on that host. Wait for `Output::Undefined`, resolve
a new directory and confirm the installed revisions.

## Automations and background jobs

### Offer project automation tools

With `opencode` and `relay`, select from `api::automation::tools::Tool::ALL`.
Use `direct` for names such as `automation_create`, or `path` for
`automation.create` in Code Mode. With `opencode-execute`, `definition`
accepts your own description. Only listing is idempotent. Your application
chooses which tools and commands to register and supplies any command text.

For local execution, implement `tools::Host` and call `tools::run`.
Read the authenticated caller and current availability for its directory.
Require local access and recheck after approval. Project lists can include
other sessions and worktrees. Approve each visible record, including its
action, state and last output, before returning it. Provide the current
UTC time in ISO format and a callback for local times with offsets.
The result omits the directory, project ID, storage timestamps and
running flag. Choose how to summarize or redact it before display.

To manage the steps separately, use `Call::bind` with a trusted caller ID
and session. For creation it supplies the session ID itself. Review
`input` and `previous`. Check changes to the effective action and its
permissions, including unattended access. Under a single writer, call
`confirm` against fresh data or use `sdk` for a timer mutation. Keep
project listings and authenticated event watches local. Provide the
confirmed `Receipt` to `output`. On error reconcile any submitted work.

For a paused automation, `allows_missing_directory` identifies edits
that preserve the current trigger and action. Only use this exception
when the saved directory is gone. Continue checking the caller's
permissions, project scope and any explicit disablement.

### Manage timers

Enable `opencode` and `relay`. For server timers, use
`Api::create_automation` with an authorized action, schedule and scope.
Omitting the session and directory leaves the server to choose its working
directory. Inspect the result with `info`. Reopen with `Api::automation`,
or list entries with `Api::automations` and an explicit filter.
`Automation::change` supports edits, pause, resume and a manual timer run.
Supply at least one of `name`, `trigger`, `action`, `expires`, `timeout`
or `state` in an edit. Put a replacement prompt inside a prompt action.
Use `false` to clear a timeout or expiry and `null` for empty state.
A manual run preserves the existing schedule. After a lost reply, read
current state before deciding what to do next.

After reconnecting to the same server as the same principal, use
`Snapshot::reopen` to check a reviewed automation over HTTP. The call
issues a single GET and returns an `Automation` only if the entire
record still matches, including its target and run count. Hold the
exclusive writer through any subsequent change. A read cannot prevent
a different writer from changing the record afterward.

After a hard stop the replacement scheduler may still be waiting for
the previous lease to expire. A successful resume confirms active
status. Check delivery separately through the run count, outcome and
target session before deciding whether to retry.

With the SDK, choose a session and directory in `automation::Filter`.
Call `snapshot` with the expected automation ID and the unwrapped record.
Review the full action and target. Under an exclusive lease, read it
again with `experimental.automation.get` and pass that value to
`Snapshot::change` or `remove`. Dispatch the returned operation once.
If any field changed, start a new review. After a manual run, reconcile
the run count, outcome and destination session before scheduling more
work. A timer can submit input before the model finishes.

For a local host, use `automation::host::Plan`. Resolve the schedule
and expiry in your chosen calendar and review them with the original
payload. Give each approved version a stable name and version. Supply
the actual directory or creating session. A local MCP event watch
requires an authorized live subscription. The HTTP client refuses
creation of an event watch.

Use `Delivery::Subscription` to deliver a validated MCP event record.
Supply the authenticated server name from the connection. Verify the
principal and session in the host. The plan matches the server, event
name and exact subscription arguments and uses the event ID for the
workflow receipt.

1. Persist the approved payload, clock interpretation, last scheduling
   cursor and current code state in application storage.
2. Use `Plan::next` to calculate the next occurrence. The host supplies
   time zone and daylight-saving behavior for cron. Use the previous due
   time for catch-up, or the current time to skip missed intervals.
3. Use `Plan::deliver` with the private workflow store. Give manual runs
   and authenticated events a stable delivery ID. The saved step holds
   the exact prompt, code or fixed shell action. Store input includes
   the event and the caller's current state.
4. Dispatch only through a successful claim, for example with
   `Store::execute`. Apply your sandbox, deadline, cancellation, agent
   permissions and output budget in the handler. A running receipt on
   restart requires reconciliation. Serialize runs that share state and
   commit the next state and cursor after recording the result.

### Resolve times and intervals

With `opencode` and `sessions`, bundle `sdk::AUTOMATION_CALENDAR`
as `calendar.mjs` for a host with Effect and OpenCode 2.7.0.

```js
import { Cron, DateTime, Option, Result } from "effect"
import { AutomationLifecycle as lifecycle } from "@opencode/core/automation/lifecycle"
import { calendar } from "./calendar.mjs"

const clock = calendar({ Cron, DateTime, Option, Result, lifecycle })
const floor = input.action.type === "code" ? 15000 : 60000
const schedule = clock.resolve(input, now, zone, floor)
```

Supply an IANA zone and Unix milliseconds. The example selects
OpenCode's minimum intervals. Choose your own when hosting locally.
Use `resolve` for new or replaced triggers. It normalizes relative
one-shots into absolute timestamps. It rejects impossible dates,
non-ISO absolute times, expired first slots and timeouts on prompts.
Use `time` for a single instant and `following` for the next
interval or cron slot. Review the resolved values before persistence.

### Manage a local schedule across restarts

Use `api::automation::lifecycle::Record` with resolved, authorized
automation info. Store each `row` privately. Pass decoded JSON columns
to `restore` after a restart. Recheck ownership, schema and current
access before each dispatch.

Choose the expiry rule when approving a definition. The default for
`host::Plan` is an exclusive cutoff. To match OpenCode timer timing,
use `Expiry::OPENCODE` with both the record and `Plan::with_expiry`.
This admits a slot exactly at expiry and allows an overdue slot after
expiry until it is one minute late. Manual runs and event watches still
stop at expiry. Assign new definition versions for timing policy changes.

1. Under an exclusive lease, apply `expire` and check availability.
   Use `defer` with a host-selected retry time for disabled work. Check
   `watch` against the live owner and resolved agent before subscribing
   and on each event. Verify permission to watch that server separately.
2. Ask `claim` for a scheduling decision. Record the decision and claim
   the workflow occurrence durably before performing any effects.
   A position-only event can settle without a run. Use `Claim::prompt`
   with the approved text, target, current inbox and lateness threshold
   for synthetic admission. Use 60000 milliseconds for OpenCode.
   The host supplies any event text, checks for stopped or closed
   sessions and authorizes the resolved model. Create or adopt a child
   under `child_id`. A pending timer prompt suppresses duplicates.
3. Apply `settle` once to a fresh row after a confirmed result.
   Set `ran` only for an actual run. Supply a calendar for repeating
   timers that returns the first slot strictly after completion.
   Keep the original phase for intervals. Persist by comparing against
   the exact row read. Reconcile conflicts without replaying effects.
   Use `note` with the admitted run number for a later shell exit.
4. For an edit, authorize the replacement and mark explicit changes
   to state or expiry in `Edit`. A changed trigger resets its position.
   On resume, a missed one-shot stays due. Repeating timers skip
   missed slots. Paused watches retain their replay position.

For an event, you can supply just your own instructions, or opt into
the 2.7 event format. After verifying the source and approving disclosure,
use `api::automation::Event::from(record)` with a borrowed MCP record.
You can also construct this view over filtered data. Pass the approved
instructions to `opencode_prompt`. It adds a labeled JSON block with the
event ID, timestamp and payload. It returns `None` for an unsupported
payload or a result over 32 KiB. Skip or review that delivery explicitly.
The label and escaping cannot make publisher content trustworthy.

Select `opencode_description(name, server, event)` separately to include
a summary in the session. That summary may expose publisher data even
when you omit the JSON block. Neither projection sends anything. Use
the original event ID and record for authorization and replay tracking.

Use `Api::jobs` to find a background job by session, kind or status.
If you include descendants, check the session tree before acting.
Use quiet cancellation only when your application reports the outcome.
For the SDK, `Jobs::operation` supplies the listing method and filters.
Call `check` on the unwrapped array. Select the owning session directly
and disable descendants for `cancel_operation`. Supply the reviewed
running job and a fresh page. After dispatch, list again to confirm the
job has stopped. A normal exit can race with cancellation.

### Run an approved code action

For a local `host::Plan`, call `run_code` on the ready occurrence.
Serialize runs that share state. Supply the original project, current
creating session, current Unix milliseconds, prior run count and the
event timestamp when applicable. Recheck the caller and action permissions
before granting tools or accepting a handoff.

The evaluator receives the claim's operation ID, original code, timeout
and private bindings. A script can read `state`, `now`, `runs`, `args`
and, for an event, `event.id`, `event.timestamp` and `event.data`. These
are also available under `input`. Treat event data as untrusted.
Return a `code::Report` with the interpreter's JSON value and log lines.
Use `None` for a known failure. Return an error on uncertain execution.

The optional `opencode::sdk::AUTOMATIONS` module works with the selected
OpenCode 2.7.0 runtime. Enable `sessions` and bundle it as `automation.mjs`
in your isolated host. Supply `CodeMode` from `@opencode/codemode`,
`prepare` from `@opencode/core/codemode/tool` and `Result` from `effect`.

1. At creation, use `inspect({ CodeMode, prepare, Result }, code)`.
   Review every tool path, global use and module. Dynamic tool lookups,
   automation mutations and session moves are refused.
2. At dispatch, use `execute(options, invocation, signal)` with those
   dependencies, a private `scope`, a `revision`, a synchronous `current`
   predicate, an Effect runner `run` and `limits`. Resolve the action
   timeout into the host's `limits.timeoutMs` and set `maxToolCalls`.
   Supply only authorized `extensions` and `hooks`. For each static path,
   `resolve(path, signal)` returns a single bound `{ tool, action }`.
   Implement `authorize(review, signal)` to recheck the code, bindings,
   permission actions and extensions. Check permissions again inside
   each tool. Keep claims and their outputs private.
3. A return may be null or contain `state`, `done` and one `send`.
   Keep it within 32 KiB. Only a prompt to the creator or a permitted
   child with an optional model is accepted. Confirm delivery under the
   operation ID before returning true. A refusal commits no new state
   or stop flag. An error can leave a running claim. Reconcile before
   another attempt. Apply only committed output fields, including an
   explicit null state, to the next occurrence.

### Cancel selected background work

Use `api::automation::cancel::schema` for the direct `cancel` tool.
Choose a maximum number of IDs and bind the call to its authenticated
session. `run` reads each distinct ID in order through your `Host`.
Record each outcome before the next stop. On an uncertain result,
reconcile the affected ID and the remaining work before proceeding.

To manage the steps yourself, call `cancel::Snapshot::decide` with a
current job listing and the caller's pending synthetic reports. For a
direct child include its authorized tree, pending inbox rows and active
sessions. Automation runs and Code Mode workers have separate controls.

- For `Quiet`, call `quiet_operation` with a fresh exact-owner job list.
  A final report can arrive while the stop is in progress.
- For `StopTree`, review the entire scope. Use `stop_tree` with bounds on
  sessions and rounds. Implement `Drain::hold` with a guard that blocks
  new work and suppresses late reports while stopping. The helper drains
  pending input, cancels jobs before and after interruption, waits for
  idle, then rechecks for new children and messages. Read the caller's
  inbox once more before reporting cancellation.
- A settled job or undelivered report means `Finished`. A direct child
  with no outstanding work or report is `Idle`. Missing and unauthorized
  IDs have the same result.

## Artifacts

Inspect `Location::artifact_providers` and choose a provider and audience
explicitly. Authorize every file and the intended visibility in
`Providers::create`. Publication can expose content to other users.
Treat URLs, files and active content as untrusted. Use `Artifact::content`
to check the source and omitted files before replacing a bundle. Replacement
sends a complete file set. Review it against the existing URL and audience.
Use `view` for a binary read through the host transport. Enforce size and
origin limits before rendering any file.

Use `Plugin::command` with an `Invocation` to review a registered command
and its complete input before execution. Choose queue or steer delivery.
If the plugin requests a session action, authorize it separately inside the
service callback.

## Paired machines and referenced media

Use a trusted server with machines enabled. Use `Api::machines` to check
the current transport, version or incompatibility. Review replacement and
reach addresses before `invite_machine`, then check the returned destinations
and expiry with `Invite::accept`. Keep the single-use invitation private.
Use Unix milliseconds for machine invitation expiry.

With the SDK, pass the result of `experimental.machine.list` to
`machine::inventory`. Create a request with `machine::InviteRequest::prepare`.
Review every URL and the replacement flag, then send `input()` once to
`experimental.machine.add`. Pass the reply to `confirm`. Before releasing
the join string, call `Invite::accept` to review the actual target and
addresses. The server can add a direct transport or additional relays.
Only hand the invitation to the intended worker on a private channel.
Refresh the inventory to distinguish an unpaired worker from an offline
worker or a protocol refusal.

Choose `Update::Drain` or authorize interruption with `Update::Force` in
`update_machine`. Verify the new version after reconnect. To revoke the
pairing, call `remove_machine`.

For an SDK update, use `UpdateRequest::prepare` to review the name,
version and mode. Omit the version only to accept the server recommendation.
Submit `input()` once to `experimental.machine.update`. Pass the reply
to `confirm`. Read the initial state and any outstanding work from
`data()`. After reconnection, call `online` with fresh inventory from
the same server to check its reported version.

Authorize the exact machine or workspace path, such as `worker:~/out/a.png`.
Use `machine_directory` to list children and `machine_read` for authenticated
reads. A workspace may wake on read. Use `machine_ticket` for media elements.
For each range, call `FileTicket::read` with current Unix milliseconds and
send to the issuer without credentials or redirects. Protect queries from
logs and referrers. Discard grants on a credential or server change.

For an SDK workspace or machine, use `RemotePath::review` before reading.
For example, resolve `gpu:~/out` with a trusted home of `gpu:/home/demo`.
The application reviews both the request and `gpu:/home/demo/out`. For
an absolute path, omit the home. Keep the same destination and home
binding throughout. Use an absolute request if the home could change.

- Send `input()` to `experimental.machine.file.list`. Pass the result
  to `entries`. Only distinct files and directories directly under the
  reviewed directory are accepted. For HTTP, `RemotePath::list` makes the
  request and checks the response. Approve the selected child separately.
- For an authenticated SDK read, use the child's `input()` with
  `experimental.machine.file.read`. For a grant, send it to
  `experimental.machine.file.ticket` and give the private response to
  `ticket`. An embedded server without authentication can return a
  direct URL. A grant can be issued before a worker is available.
- For each grant read, use `FileTicket::input(now)` with the read
  operation. Keep that input out of logs. Apply the same issuer,
  transport and expiry checks as for HTTP.

For a content-addressed attachment, use `Api::media` and `Media::verify`
on bounded bytes. Before each cache hit, `Media::serve` checks that the
viewer still has access to a referencing message or inbox entry.
Use `Media::asset_hash` to recognize a content key in an authorized
session asset. OpenCode can index an inline attachment with
`experimental.session_asset` alone. Its digest identifies the content
even when there is no stored copy to download. To store eligible new
attachments, enable `experimental.media_blob` on a server with a blob
store. For stored media, pass the digest to `experimental.media.get`
and verify the complete bytes before caching.

The host supplies the binary socket transports. Use `machine_link` with the
native pairing handshake and check frames with `machine_message`.
Do not send server passwords on the machine link.

For a browser attachment, call `Location::browser` with a verified
session and a new connection ID. Review the selected desktop and server.
Start the returned v4 attach request on an authenticated channel. Keep it
pending and route its outcome, including transport loss, to `Browser::finish`.
Use `invalidate` before cancelling or replacing a control.

While attached, `Browser::ticket` can request one v1 binary socket.
An unavailable result can mean streaming is disabled. Pass a short
local lifetime. Use `Upgrade::connect` on the same verified origin.
Send its directory query and four headers exactly once. Disable redirects,
retries and tracing. Close the socket on cancellation, replacement or
loss of the attachment. The app approves individual destinations and
actions separately. Hosts that already manage the control can supply
a reviewed ticket to `Attachment::new` and `browser_upgrade`. In that
case the host adds the directory, session, connection and protocol.

To use the published browser streams in Node or Bun, stage
`sdk::BROWSER_STREAMS` as an ES module. Wrap the open WebSocket with
`binarySocket` or pass your own binary transport. Supply `StreamMux`
from `@opencode/plugin-browser/experimental/stream` to
`browserStreams({ StreamMux }, transport, approve, options)`.
Pass the plugin's buffer, concurrency and heartbeat settings in `options`.
Each `open({ host, port }, signal)` passes a frozen copy of the target
and a cancellation signal to `approve`. Return `true` only after checking
the current attachment and exact destination. Honor cancellation during
review. The server must also enforce access at connection time.

The result is a Node duplex stream. The signal cancels opening.
Destroy an established stream to cancel its transfer. Observe
`activeStreams()`, `bufferedBytes()` and the `closed` promise. Call
`close()` when the owning attachment ends. Obtain a new grant after
disconnect and review any retry separately.

For an independently authorized diagnostic, use `Api::diagnostic_receipt`
with an HTTP response or `api::server::Diagnostic::from_sdk` with the
SDK result. Pass the expected ID from the process supervisor. Both
return only the process ID and five memory statistics. Snapshots
can contain credentials and private conversation data. Keep collection and
access within the server administrator's private environment.

## Connect an integration

To persist a discovered integration over HTTP, use `Location::add_integration_source`
with the exact URL, a destination approval callback and an authorized
transport. Check DNS and redirect policy on the server. Refresh the
integration list after the server confirms the addition.

For the SDK, build `api::auth::Integration` from the canonical HTTPS
`Endpoint::id` and the optional directory. Pass the current policies and
an approval callback to `register_source`. Dispatch the returned operation
and JSON input once. Registration lets the server retrieve a manifest.
Approve the resulting login command separately.

Choose a trusted server and review its integration and method first.
`api::auth::Integration` binds an integration ID to an optional directory.
Use `connect` to prepare a key or external-reference request. For server-run
OAuth or command methods, pass a reviewed input to `begin`. Before starting
a command, inspect its executable and arguments. Before opening a sign-in
URL, verify the destination in the application.

Keep each returned `Attempt` with its original account and transport.
Use `instructions` to display private directions, `submit` once for a code
or requested redirect, `status` to reconcile, and `cancel` to stop an
outstanding attempt. A response lost during a write leaves the attempt
uncertain. Only polling remains available. Choose your own polling interval,
deadline and response to a failed or expired attempt.

For the SDK, use `Integration::direct` for a key or external reference.
For an interactive or command login, use `Integration::authorize` and
dispatch the returned `Start::operation` on the approved SDK host. Pass
the whole reply to `accept`. Keep its `Login` with this host and account.
Even when the initial request omits a directory, follow-up requests use
the one returned by the server.

Use `Login::status` for the next poll and pass its result to `update`.
Use `submit` or `cancel` to prepare a write. Dispatch the pending operation
once. Call `confirm` on empty success. Drop the pending write if its
outcome is unknown, then reconcile by polling. Confirm an actual login
through completion and a refreshed credential list. Never log request
bodies, instructions or command output.

Credential operations are server-wide. `Credential::list` receives secrets
from the server and projects only ID, integration, label and active state.
Disable transport logging of bodies. Review `Credential::create` requests
before sending them. Creating the first credential can activate it.
For a single approved request, `Credential::register` uses your HTTP
transport and verifies the returned account identity. A conflict returns
`Ok(None)`. Reconcile through `list` before choosing another action.
Use `Change::apply` only after authorizing the exact global account change.
Refresh the active model sources after switching.

For SDK calls, pass the result of `Credential::create_input` to
`credential.create`. Check the returned entry with `Credential::created`
using the requested integration and optional ID. Pass the array returned
by `credential.list` to `Credential::from_entries`. Discard both raw results
immediately. Use `Change::operation` to obtain the method name and input
for a rename, activation or removal. Read the list again after any write
or uncertain result. Removing the active account can select another one.

## Validate JSON bodies offline

Enable `relay` with `opencode` to compile an advertised JSON request
with `Api::input`, a response with `Api::output` and an event with
`Api::component`. Use `check` on the resulting schema before accepting
a decoded value. Reuse the schema with the same server version. Only
local component references are linked. Missing shapes and unsupported
schema features fail closed. Validate status, content type, headers, query
parameters and stream framing separately.

## Synchronize key spaces

After a backup restore, stop writes and subscriptions before reconnecting
clients. With `relay`, use `spaces::reset_after_restore` to invalidate saved
cursors and request a new server epoch. Include every replica of that
server in recovery. Keep writes stopped on an uncertain reset. Once
confirmed, synchronize from snapshots and recreate subscriptions.

Keep `api::spaces::Replica` instances separate by server, project and
account. Restore a trusted checkpoint for its original space. Obtain the
stream name from `Event::stream` on the connection marker. Use `sync` with
a request bound and up to 100 spaces. It follows partial pages and retries
spaces omitted from a response. Store the resulting checkpoints together.

Use `Follow::Subscribe` with that stream and the synchronized replicas.
Buffer events until the server acknowledges the request. Apply each event
to the relevant replica with its source stream name. On `Outcome::Resync`,
repeat sync and subscribe for that space. On reconnect, use the fresh stream
and the last checkpoints. If the event source fails, discard any unprocessed
frames from it. Use `Follow::Unsubscribe` when done.

Send ordered key changes with `write`. A string replaces the value. A null
deletes it. Confirm local state through the event stream or sync before
advancing a checkpoint. Another writer may have changed unrelated keys
before your transaction committed.

The SDK and asynchronous transports can use these operations directly.

1. Pass the replicas and a request limit to `spaces::Sync::begin`. Send
   `input()` to `experimental.space.sync`. Call `accept` on the returned
   pages object. Continue with the next request until you get `None`.
   Dropping an incomplete read preserves all previous checkpoints.
2. Start a subscription change with `Follow::begin`. Dispatch the method
   and arguments from `operation`. Call `confirm` only on empty success.
   Discard buffered events after an error and obtain a fresh subscription.
3. Use `Transaction::prepare` to check keys and value sizes. Keys allow up
   to 1024 UTF-16 units. Send the input once to `experimental.space.write`
   and pass the response to `confirm`. Resolve an uncertain outcome through
   sync before deciding whether to write again.
4. For a server-wide restore, use `spaces::invalidate` with the callback
   that forgets saved state before invoking `experimental.space.reset`.
   Apply the same recovery procedure as for HTTP.
