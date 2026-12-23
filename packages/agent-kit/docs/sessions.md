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
Always send the full conversation. The library disables transcript persistence
and built-in tools. A dropped turn cancels its child. Discard partial output
after an error. Reconnect the account if login fails and start a new
conversation when changing accounts.

Use `messages::Reply::new` with the client-facing model name to turn native
output into Messages. Choose either `json(turn)` to collect a complete body
or `encode(event)` once per event for streaming. The reply assigns fresh
message and tool IDs. Inspect `usage()` after a terminal event.

## Configure OpenCode

Enable the separate `opencode` feature. Set `opencode::Provider` fields
`id`, `name` and `base_url` from trusted configuration. Use `fixed` to
render selected model IDs with the first as the default or `discovery` to render a discovery profile.
Both take an environment variable name for the key. On Unix,
`opencode::Update::prepare` stages a provider and command identity in a
selected global configuration directory. Pass a trusted command argument
vector. Review the selected path and call `publish` to commit the change.
Conflicts and concurrent edits leave the previous file intact.
