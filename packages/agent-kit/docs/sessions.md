# Model sessions

Enable the `sessions` Cargo feature for applications that connect to models.
Choose the account from trusted application settings. The application controls
who may use it and supplies the Messages conversation, including prior turns.

## Choose a connection

| Connection | Account and transport |
| --- | --- |
| `Claude` | Run `claude auth login` as the service user. Claude Code manages the subscription login. |
| `Bedrock` | Claude Code uses AWS credentials and region settings. |
| `Foundry` | Set `ANTHROPIC_FOUNDRY_RESOURCE` and provide Foundry credentials or an Azure login. |
| `Vertex` | Set `ANTHROPIC_VERTEX_PROJECT_ID`, `CLOUD_ML_REGION` and Google application credentials. |
| `Anthropic` | Direct Messages with a Console key. |
| `KimiCodeCom`, `KimiCodeAi` | Direct Messages with a Kimi Code membership key in the corresponding region. |
| `KimiPlatformCom`, `KimiPlatformAi` | Direct Messages with a metered Kimi Platform key in the corresponding region. |

For another Messages-compatible provider, call `Direct::custom` with an
`Endpoint` (host, path and `Auth::Bearer` or `Auth::ApiKey`), a model catalog
path and a key. Choose the host and both paths from trusted application
configuration. Check the key format and model eligibility in your application.
Both requests use that host. Custom endpoints omit Anthropic beta features.

## Prepare a Messages request

Use `sessions::messages::prepare_model` for JSON bytes or `prepare_value` for a
decoded request. Supply the authorized model and maximum output tokens. This
strict subset accepts client tools and inline content. It rejects unknown
envelope fields, remote media and provider-managed tools. Text, schemas and
tool inputs are still caller-supplied content. Bound the request before parsing.
When replaying a cited response, keep the text and remove citation annotations.
The strict request subset accepts document citation settings and plain text blocks.

```rust
use canonic_agent_kit::sessions::{Connection, Direct, Error, messages};

fn prepare(key: &str, body: &[u8]) -> Result<(), Error> {
    let account = Direct::new(Connection::Anthropic, key)?;
    let input = messages::prepare_model("claude-sonnet-4-6", 4096, body)
        .ok_or(Error::Request)?;
    let request = account.messages(&input)?
        .body(input.json)
        .map_err(|_| Error::Request)?;
    // Dispatch this request only to account.host() over verified HTTPS.
    assert_eq!(request.headers()["host"], account.host());
    Ok(())
}
```

`Direct` selects the provider path, authentication header, API version and
response media type. Thinking block binding selects the corresponding beta
only on Anthropic. Call `Direct::supports` before reserving the validated
`Prepared::max_tokens` for a request. Supply verified HTTPS transport, deadlines and
cancellation. Never forward caller headers or follow redirects carrying
these credentials. Keep prepared requests and response bodies out of logs.

Use a fresh `messages::Decoder` per response. For a successful JSON response,
call `json`. For server-sent events, forward the complete records returned by
`feed` and check `complete` and `failed` before accepting the result.
Use `Direct::reflected` to check complete output records for the exact key.
Usage counters are cumulative. Missing counts stay distinct from zero.

## Discover models

Use `Direct::models` for a GET on the same host. Limit the response to
`ModelList::MAX_BYTES` and pass a successful body to `decode_models`.
Check `has_more` before treating the list as complete. For a CLI account,
check login and use `ClaudeCode::model_ids` to run just the initialization
exchange. `Connection::model_aliases` filters and deduplicates IDs and
resolves collisions. `suggested_models` gives configuration examples.
The application still decides which models a caller may use.

## Isolate accounts and conversations

On Unix, call `ClaudeCode::enroll` with a trusted absolute program path and
a private profile root. Subscription login uses the terminal. For a cloud
connection, supply a dedicated launcher that provides its own credentials.
Save `PendingProfile::id()` in your own account record. Call `keep()` only
after that record is committed. Dropping an unsaved enrollment removes its
new directory. This does not sign out of the CLI or clear credentials stored
by the operating system. Use `ClaudeCode::from_profile` with the same root, connection,
program and saved ID on subsequent runs.
Private profiles set both `TMPDIR` and `CLAUDE_CODE_TMPDIR` to their
own `tmp` directory. If you supply a sandbox, allow writes there for
Claude Code's temporary tool output.

For multiple chats, create `Conversations::new(idle, total, per_owner)`.
Choose an owner scope from the authenticated user, account and account
revision. `open` accepts `Selection::New`, `Selection::Alias` or
`Selection::Id`. Keep the lease for the whole turn and pass
`lease.conversation()` to `start`. Only `lease.id()` is the client handle.
Call `expire` periodically to release idle conversations between requests.

## Run a native turn

Use a Tokio runtime with I/O and timers enabled. Supply a trusted absolute
path to a recent Claude Code executable with restricted mode and structured
output support. Keep one conversation per account and chat. Submit only one
turn at a time for that conversation.

`ClaudeCode::start` uses the restricted preset. It passes a lone user string
to stdin as written. For history, structured content or client tools it sends
the JSON envelope without `system`. It delivers a client's system string in a
private file, joining text blocks with two newlines. Without that field it
leaves the CLI system prompt alone. It adds no instructions to the prompt.

```rust,no_run
use canonic_agent_kit::sessions::{ClaudeCode, Connection, Conversation, Error, Event};
use std::path::Path;

async fn ask(binary: &Path) -> Result<(), Error> {
    let cli = ClaudeCode::new(Connection::Claude, binary)?;
    let chat = Conversation::new()?;
    let request = br#"{"model":"claude-sonnet-4-6","max_tokens":1024,"messages":[{"role":"user","content":"What is a Rust borrow?"}]}"#;
    let mut turn = cli.start(&chat, request).await?;
    loop {
        match turn.next_event().await? {
            Event::Text(delta) => print!("{delta}"),
            Event::Done { block, .. } => {
                if let Some(content) = block {
                    println!("{content}");
                }
                return Ok(());
            }
        }
    }
}
```

A text turn can stream deltas. A tool-enabled turn returns one validated block
at completion. For `tool_use`, assign a unique tool ID, check the arguments
against your schema and policy, execute the approved tool on your client,
and include the tool call and matching result in the next request.
Always send the full conversation on this path. The preset disables transcript persistence
and built-in tools. A dropped turn cancels its child. Discard partial output
after an error. Reconnect the account if login fails and start a new
conversation when changing accounts.

Use `messages::Reply::new` with the client-facing model name to turn native
output into Messages. Choose either `json(turn)` to collect a complete body
or `encode(event)` once per event for streaming. The reply assigns fresh
message and tool IDs. Inspect `usage()` after a terminal event.

## Ask without tools or ambient context

Use `ClaudeCode::open_isolated` when an agent should answer from supplied text
alone. The process starts in an empty private directory and receives only your
instructions and messages. It has no tools, settings files, project
instructions, skills, hooks, MCP servers or saved transcript. `@path` text in a
message stays text. Claude Code still adds basic facts: the date, operating
system, model and the temporary directory's path.

```rust,no_run
use canonic_agent_kit::sessions::{ClaudeCode, Connection, Error};
use std::{path::Path, time::Duration};

async fn sort(binary: &Path) -> Result<String, Error> {
    let cli = ClaudeCode::new(Connection::Claude, binary)?;
    let mut chat = cli
        .open_isolated("You sort customer messages.", Some("sonnet"))
        .await?;
    let limit = Duration::from_secs(60);
    let answer = chat.ask("Name one topic: my parcel is late.", limit).await?;
    chat.ask(&format!("Is \"{answer}\" one word? If not, shorten it."), limit)
        .await
}
```

Each `open_isolated` call starts a new conversation. Later questions to the
same value see the earlier ones. Pass the time left each time when several
questions share one deadline. An error, a timeout or a dropped `ask` stops the
process, and that conversation accepts no more questions. Without
instructions, a short neutral system prompt replaces Claude Code's own.
`accepts_isolated_model` checks a model ID or alias before you launch.

`Error::Refused` means the provider rejected the request and repeating it won't
help. `Error::Response` can be temporary.

The selected account and its service still apply their own policies, and so do
settings an organization manages on the machine. The
private directory and reduced environment are not an OS sandbox.

## Choose instructions and process lifetime

`ClaudeRequest::from_messages` prepares the same turn for editing. Change
`input` to supply exact stdin bytes. To use the library's JSON conversation
instructions and tool guidance, choose `ClaudeRequest::json_conversation`.
That preset sends the full request, including `system`, as data. You can
replace either preset's instructions before launch.

```rust,no_run
use canonic_agent_kit::sessions::{ClaudeCode, ClaudeRequest, Conversation, Error, SystemPrompt, Turn};
use std::time::Duration;

async fn run(cli: &ClaudeCode, chat: &Conversation, body: &[u8]) -> Result<Turn, Error> {
    let mut request = ClaudeRequest::from_messages(chat, body)?;
    request.options.system_prompt = SystemPrompt::Append("Use short sentences.".into());
    request.options.max_turns = Some(2);
    request.limits.timeout = Some(Duration::from_secs(90));
    request.start(cli).await
}
```

`SystemPrompt::None` passes no flag. `Replace` and `Append` use the
[Claude Code prompt file flags](https://code.claude.com/docs/en/cli-reference).
Selecting `Append` appends to Claude's own prompt. Combine any client and
application instructions yourself when you need both.

For raw access, call `ClaudeCode::launch` with `ClaudeOptions::restricted()`
or build options from scratch. The default options leave tools and storage
to the CLI. Treat arguments and environment overrides as trusted code. They
can change the account, persistence and tool access. Private directories
and a reduced environment provide no OS sandbox.

1. Set `stream_input` for a long-lived Claude process. Pass your own complete
   newline-terminated user frame to `process.exchange(bytes, InputMode::Interactive, limits)`.
   Use `InputMode::Once` for a final write followed by EOF.
2. Call `next_record` for unfiltered JSON and `send` to answer native requests.
   Raw records may contain private data. For filtered Claude events, wrap the
   exchange with `Turn::new(exchange, ClaudeDecoder::default())` or use
   `ClaudeDecoder::from_messages` to validate client tool decisions.
3. After validating the terminal record, call `exchange.finish().await`.
   A filtered turn does this before returning `Event::Done`. Recover its
   interactive process with `turn.into_process()`. Recheck login, owner,
   account, launch settings and matching history before reusing it. Drop it
   on a mismatch. The library never pools processes.

For a different JSON-lines CLI, pass a trusted Tokio command with absolute
program and working directory to `NativeProcess::spawn`. Call `env_clear`
and supply the intended environment. `ClaudeCode::base_command` makes a
profile-bound command for your own supervisor without checking login.
Keep commands private. Use `Limits` to bound record and total bytes and set
the exchange timeout. Supply `timeout: None` when your supervisor manages
execution time separately from a human wait. Drop an unfinished exchange to
cancel the child and its Unix process group.

The launcher discards standard error by default. To inspect native
diagnostics separately, pass an already open file to
`NativeProcess::spawn_with_stderr`. For example, use an anonymous
temporary file and retain a duplicate handle for private inspection.
For ACP, pass that fresh child to `acp::native::Process::from_native`
before initialization. The child writes directly to the supplied file.
Exchange byte limits cover the protocol only. Bound storage and access
separately. Treat diagnostics as private and keep raw bytes out of
errors, logs and transcripts.

For a one-shot launcher use `NativeProcess::capture_with_tail` with a
positive diagnostic byte budget. It drains both streams concurrently.
The result keeps stdout and the final stderr bytes separate, flags
truncation and reports the actual exit status. Check `input_written`
before using the reply. A launcher can close stdin early. A complete
write alone does not establish prompt acceptance.

With Claude wrappers you can pass the exit code, whether the first
native message arrived, a bounded private stderr slice, the current
time in Unix milliseconds and your ISO timestamp parser to
`claude::launcher::refusal`. Use the parser only for zoned reset times.
A quota refusal can include the earliest future reset. An access-mode
refusal is separate. Treat a missing result as inconclusive. If the
tail omitted relevant text, check the account through the application
before making a decision. The helper never signs in or retries.

For an idle deadline, call `exchange.renew_timeout()` immediately after
confirming that a record advances the expected operation. This restarts
the original interval without increasing the byte budget. An expired
exchange stays closed. Ignore unrelated traffic when measuring progress.

For a live human question on an interactive exchange, call
`exchange.wait_for_input(&mut answer)` with a pinned answer future. A
ready child record takes priority over the answer. On `Wait::Agent`,
handle that record, check for withdrawal or termination and wait again
only while the question is live. On `Wait::Input`, recheck authorization
before sending a response. The exchange pauses its execution timer while
waiting and carries partial child output into the next read. An outer
timeout must account for human waits separately.

## Configure OpenCode

Enable the separate `opencode` feature. Set `opencode::Provider` fields
`id`, `name` and `base_url` from trusted configuration. Use `fixed` to
render selected model IDs with the first as the default or `discovery` to render a discovery profile.
Both take an environment variable name for the key. On Unix,
`opencode::Update::prepare` stages a provider and command identity in a
selected global configuration directory. Pass a trusted command argument
vector. Review the selected path and call `publish` to commit the change.
Conflicts and concurrent edits leave the previous file intact.
