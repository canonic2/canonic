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

For a direct connection, use `connection.endpoint()` and validate the model and
key with `accepts_model` and `accepts_key`. POST to the returned host and path
over verified HTTPS with `anthropic-version: 2023-06-01`. Use `x-api-key` for
`Auth::ApiKey` and `Authorization: Bearer …` for `Auth::Bearer`. The application
provides the HTTP client, message validation, streaming and cancellation.
A local format check cannot verify an account's entitlement.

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
