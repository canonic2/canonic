# Using Agent Kit

Add the library to your Rust package with `cargo add canonic-agent-kit`.

For a product that inherits the agent host's current project directory,
`relocate_project(&context, &previous_root)` migrates an exactly owned
registration by removing its old absolute `cwd`. It preserves the launcher and
tool approvals, leaves the original copy's registration intact, and starts no
catalog process. Edited or unowned entries stay unchanged. Other launch changes
use the normal reviewed setup workflow. Reload the host after a migrated entry
is written.

## Review a registration

This example prints a proposed Codex registration without writing configuration,
prompting or starting a server. Add the dependency from the package README and
save this as your Rust application's `src/main.rs`:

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

Run `cargo run -- /path/to/acme-project`, selecting an existing project
directory. The JSON describes the project scope, configuration path, proposed
`acme mcp serve` entry and tool approval choices. Existing malformed or conflicting
configuration is refused. No configuration is applied by this example.

The example only prepares a review; it does not implement an MCP server.
For real installation, embed this flow in your installed server executable,
implement its declared launch arguments and catalog-check mode, and use `run`
for guided preflight and confirmation. If you compose `Plan::apply` yourself,
perform `check_catalog` and obtain authorization before applying; `prepare`
alone does neither. See the integration details below.

## Integrate your server

Construct `Context::local(product, root, arguments)` and supply the product's
tools through `with_tools`. `launch_command` can require a stable PATH name in
both scopes; otherwise project configuration uses the product name and user
configuration uses the installed executable path. `check_arguments` defaults
to `--check` and is appended to the trusted executable's launch arguments.

Set `Context.prompt_hook` to a prompt-submission hook group when your product
supplies prompt context, for example
`serde_json::json!({"hooks":[{"type":"command","command":"acme hook user-prompt","timeout":5}]})`.
Setup reviews and publishes it alongside the selected Claude Code
(`UserPromptSubmit`), Codex (`UserPromptSubmit`), Gemini CLI (`BeforeAgent`),
and GitHub Copilot CLI (`userPromptSubmitted`) registrations. Claude hooks share
its permission settings file; Codex hooks use `hooks.json` beside its MCP
configuration; Gemini CLI shares `.gemini/settings.json` with its MCP server
entry (converting timeout seconds to milliseconds and mapping `statusMessage` to
`description`); Copilot CLI writes `.github/hooks/<product>.json` in project
scope (`$COPILOT_HOME/hooks/<product>.json` in user scope) with `"version": 1`
and `timeoutSec`, refusing project-scope coexistence with Claude Code hooks. Hub
definitions carry the equivalent portable hooks for those four agents. Other
hosts receive MCP only.
The consumer owns hook behavior, launch quoting, timeout and host compatibility.
Groups support `hooks` and an optional string `matcher`; handlers support
`type: "command"`, a nonempty `command`, an optional positive integer `timeout`
in seconds and an optional string `statusMessage`. Unsupported fields refuse
before publication rather than being dropped from a Hub definition. Commands
cannot contain `{project}`, `{agent}`, `{event}` or `{command}`: Hub expands
those tokens and native hosts do not, so the same group would run differently.
Reruns repair missing owned groups; removal preserves unrelated and pre-existing
equivalent groups. A matching command in a different group conflicts for review.
For Codex, an equal group in the same layer's inline `[[hooks.UserPromptSubmit]]`
in `config.toml` counts as pre-existing, so setup writes no second copy to
`hooks.json`. Removal leaves an emptied `UserPromptSubmit` list and a
`hooks.json` that setup created in place.
Writing a hook does not establish host approval or invocation.

`run(context, options, machine)` handles selection, review and confirmation.
Project scope is the default; user scope is explicit. `Options` supports
repeated agent IDs, removal, dry run and explicit `yes`. `--tool-permissions`
opens the permissions picker before applying. Ordinary setup reuses each
agent's saved approvals or the product defaults. A saved selection keeps the
tools the user left unmarked, also when a product release drops one and a
later release offers it again; tools the product added since it was saved
take their defaults, which setup reviews before writing. A Hub
definition or Claude Code selection saved by an Agent Kit release up to 0.8.0
keeps every unmarked tool until the user chooses again with
`--tool-permissions` or `--reset-tool-permissions`; a Codex selection from any
release gives added tools their defaults. `--reset-tool-permissions`
starts from the consumer's current tool defaults instead of configured approvals.
It supports dry-run review, conflicts with removal and retains the normal
publication authorization. Combine it with `--tool-permissions` to edit the
defaults in the picker. The permissions page labels saved selections.
Without explicit agents, reset skips the action picker and starts agent selection.
Explicit `Options.approved`, including an empty vector, can revise reset defaults.
`prepare` returns a `Plan` with `review` and `apply` when the product owns the
interaction instead.

Use `Context::local_at_root` when the consumer already selected an explicit root;
it canonicalizes that root without replacing it with an enclosing checkout.
`run_with_policy` and `prepare_with_policy` accept `SetupPolicy` for terminal-only
authorization, optional project cwd on supported adapters, exclusive install routes
(Hub alone or native agents alone), omitting default tool approvals on fresh setup
(`omit_default_approvals`), and project-relative ownership ledgers (`project_ledger_dir`,
which also reads and retires earlier per-user ledgers). `Authorization::TerminalOnly`
rejects `yes` on every request and requires confirmation for material changes
and removal. A repeat verifies existing registrations or repairs an exact value
from its owned record without a new prompt. For a command line without `--yes`,
parse `TerminalOptions` instead of `Options` and convert it with `into()`.
The optional catalog observer receives only the executable path and returns a
guard held through the shared bounded check, for tracing. It cannot replace
execution or turn an invalid catalog result into success.

Custom inspection can use `PreparationSession::new(context, scope, policy)`:
call `inspect` for typed host status and `prepare` with the same scope to share
file snapshots and prepared codecs. Drop the session after building the plan;
apply still reads fresh bytes. `surfaces()` and `surface(id)` expose structured
`Surface` metadata (canonical IDs, display labels, discovery executables,
per-scope destinations, shared project-file links and version caveats);
`catalog` supplies stable IDs/discovery names and `discovery_defaults` accepts
an explicit PATH snapshot without executing agents.

The host catalog covers Claude Code, Codex, Copilot in VS Code and its CLI,
Cursor, Gemini CLI, Antigravity CLI (`agy`), Kilo Code, Kiro, Kimi Code,
OpenCode (1.x, explicit), Qwen Code, Amp, Factory Droid, Windsurf, Cline,
Augment (and Auggie CLI 1.x project scope, explicit) and Goose. Unsupported
automatic scopes return a manual-setup reason. The `hub` choice writes a whole
server definition to
`.hub/mcp/<product>.yml`; installation requires
that host's `config.yml` marker in the selected scope (a project's Hub
configuration may instead be in `.config/hub/`, which then holds the
definition), and removal can
withdraw an owned definition after the marker is gone. Where both markers
exist, the picker preselects Hub.
Install/repair checks the trusted executable's catalog before publication. The
child has a 30-second deadline and a 16 MiB output limit; timeout kills and reaps
the direct child and reports an error without changing agent configuration.
On non-zero exit, up to 8 KiB of trimmed stderr is included in the error instead
of written to protocol stdout. The check must not start detached workers; this
does not provide process-tree containment.
Agent trust and reload requirements still apply after publication; writing
configuration does not prove a live MCP connection.

`document` edits JSON/JSONC, TOML and YAML entries and approval/hook lists.
JSON/JSONC and TOML preserve unrelated formatting. YAML is normalized to
equivalent JSON and the review discloses that conversion. Malformed or
ambiguous documents fail before publication.

## Encode entries and hooks yourself

When your product writes agent configuration through its own workflow, use the
same encoders that setup uses. They return values and write no files:

| You want to | Use |
| --- | --- |
| Encode an MCP server for one agent | `entries::encode` with a `Connection` for stdio or Streamable HTTP, including environment references, headers and OAuth client settings |
| Find an agent's hook file and event names | `hooks::hooks_path`, `hooks::native_event`, `hooks::envelope_format` |
| Encode a command hook | `hooks::encode_group`, or `hooks::encode_named_object` for Antigravity CLI |
| Separate Codex tool approvals from a server entry | `codex::split_approvals`, `codex::with_approvals` |
| Edit Codex tool approvals in an existing `config.toml` | `codex::patch_table_approvals`, which keeps comments, formatting and settings it doesn't own |

The shared hook encoders cover Claude Code, Codex, Gemini CLI, GitHub Copilot
CLI and Antigravity CLI. An encoder returns an error for a setting the agent
can't represent, such as renaming an environment variable for Codex.

## Claude Code's state file

`claude` reads and edits Claude Code's user state file, `.claude.json`, for a
product that launches Claude Code in folders it prepares. Point
`claude::Profile::new` at the profile folder: the home folder, or the folder an
absolute `CLAUDE_CONFIG_DIR` names. Choosing that folder, and deciding which
folders to trust, stays with your product.

```rust
use canonic_agent_kit::{Result, claude::Profile};

fn trust_checkout(home: &std::path::Path, checkout: &str) -> Result<()> {
    let profile = Profile::new(home);
    // `None` means Claude Code has not been signed in with this profile yet.
    let Some(state) = profile.read()? else {
        return Ok(());
    };
    // Writes only when the folder lacks its own record; returns whether it wrote.
    profile.record_trust(&state, checkout)?;
    Ok(())
}
```

`record_trust` saves the record Claude Code's trust dialog saves,
`projects[<folder>].hasTrustDialogAccepted: true`. `forget_folder` removes a
folder's whole record, for example after deleting a checkout; every other
folder's record stays. `State::rejected_mcp_servers` and
`collect_rejected_mcp_servers` read the MCP servers the profile or a Claude
settings file rejects.

Edits take the `.claude.json.lock` folder lock Claude Code takes for its own
saves, read the file again under it, change only the selected record, and
replace the file in one rename that keeps its permissions. A lock Claude Code
holds for about 12 seconds refuses with `Error::Conflict`; a lock left
unrefreshed for 10 seconds by a killed process is taken over. The state file
may be up to 32 MiB. A linked state file, malformed records, or an edit that
would pass the bound refuse without changing the file. The profile folder
itself may be reached through a link.

## Storage

`storage` provides bounded no-follow reads, path-identity locks and durable
staged replacement. Records retain the previous and desired entry for repair
and removal. Application rechecks reviewed bytes before publication and refuses
externally changed owned entries. Limits apply to complete host files (16 MiB).
Keep product-specific authority and host capability policy in the consumer.
