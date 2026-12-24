# Quick start

Build an MCP server that offers one tool, `acme_status`, over stdio.

## Before you begin

You need Rust 1.102 or newer and a Rust package for the server. Until Rust 1.102
reaches the stable channel, build with a nightly toolchain such as
`nightly-2026-11-09`.

## 1. Add the library

<a id="add-the-dependency"></a>

Add the library and `serde_json` to your package:

```sh
cargo add canonic-mcp-kit serde_json
```

The guides name the optional feature each one uses.

## 2. Publish a tool

<a id="publish-a-tool"></a>

A `Catalog` is your validated tool list. Each tool has a name, one sentence on
what it returns or changes, and an object schema for its arguments:

```rust,ignore
use canonic_mcp_kit::{Annotations, Catalog, Tool};
use serde_json::json;

let catalog = Catalog::new(vec![
    Tool::new(
        "acme_status",
        "Return the state of one Acme service.",
        json!({
            "type": "object",
            "properties": {"service": {"type": "string", "minLength": 1}},
            "required": ["service"],
            "additionalProperties": false
        }),
    )
    .with_annotations(Annotations {
        read_only_hint: Some(true),
        ..Annotations::default()
    }),
])?;
```

`Catalog::new` refuses invalid names, duplicates and invalid schemas, then
prepares validators once. Arguments are validated before your code runs.
Hosts discover tools through paginated `tools/list` replies and follow
`nextCursor` until it is absent; see [tool discovery](guides/pagination.md).
The supported dialect is JSON Schema 2020-12, including `pattern` and `$ref`
siblings. See [argument and result schemas](guides/schemas.md) for bundled
references, output contracts and resource limits.

## 3. Implement the handler

<a id="implement-the-handler"></a>

```rust,ignore
use canonic_mcp_kit::{
    stdio::{Context, Handler, Outcome, Request},
    Client, Content, RpcError, ServerInfo, ToolResult,
};

struct Acme;

impl Handler for Acme {
    fn initialize(&self, _client: &Client) -> Result<ServerInfo, RpcError> {
        Ok(ServerInfo::new("acme", env!("CARGO_PKG_VERSION"))
            .with_instructions("Acme reports service state. Call acme_status with a service name."))
    }

    fn call(&self, request: Request, _context: &Context) -> Outcome {
        let Request::Tool(call) = request else {
            return Outcome::Done;
        };
        let service = call.arguments["service"].as_str().unwrap_or_default();
        Outcome::Tool(ToolResult::success(vec![Content::text(format!(
            "{service} is running."
        ))]))
    }
}
```

## 4. Serve

<a id="serve"></a>

```rust,ignore
use canonic_mcp_kit::stdio::{self, Options};
use std::{io, sync::Arc};

let result = stdio::serve(
    Arc::new(Acme),
    Arc::new(catalog),
    io::BufReader::new(io::stdin()),
    io::stdout().lock(),
    &Options::default(),
);
```

`serve` returns when the host closes stdin and admitted work has settled, or
with a `ServeError` for a broken connection. Write diagnostics to stderr or a
file, never to stdout.

## Next steps

- [Serve over stdio](guides/stdio.md) to choose lanes and deadlines and handle
  disconnection.
- [Validate tool arguments and results](guides/schemas.md) with richer schemas.
- [Serve over Streamable HTTP](guides/http.md) for remote hosts.
