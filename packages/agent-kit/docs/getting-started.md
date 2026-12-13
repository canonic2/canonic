# Quick start

Print a proposed Codex registration for your application. The example writes no
configuration, asks no questions and starts no server.

## Before you begin

You need Rust 1.102 or newer, a Rust application, and an existing project
directory to review.

## 1. Add the library

```sh
cargo add canonic-agent-kit
```

## 2. Prepare a review

Save this as your application's `src/main.rs`:

```rust
use canonic_agent_kit::{Context, Options, Result, Tool, prepare};
use std::path::Path;

fn main() -> Result<()> {
    let project = std::env::args_os().nth(1).expect("pass a project directory");
    let context = Context::local(
        "acme",
        Path::new(&project),
        vec!["mcp".into(), "serve".into()],
    )?
    .with_tools(vec![Tool::new("acme_status", "Read service status", false)]);
    let options = Options {
        agents: vec!["codex".into()],
        dry_run: true,
        ..Options::default()
    };
    let plan = prepare(&context, &options)?;
    println!("{}", plan.review());
    Ok(())
}
```

## 3. Read the result

```sh
cargo run -- /path/to/acme-project
```

The JSON describes the project scope, configuration path, proposed
`acme mcp serve` entry and tool approval choices. Existing malformed or
conflicting configuration is refused.

The example only prepares a review; it does not implement an MCP server.

## Next steps

- [Set up your server](server-setup.md) to add guided preflight, confirmation
  and publication to your installed executable.
- [Read and write agent files](agent-files.md) when your application owns the
  complete workflow.
