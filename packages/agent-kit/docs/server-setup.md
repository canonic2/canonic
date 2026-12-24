# Set up your server

A matching project definition can be used without a local receipt. A plain
stdio definition with the expected command and arguments can also be reused
when the product needs no prompt hook. It grants no tool approvals. Setup
leaves these files unowned and refuses removal. Interactive project callers can offer
scoped publication with `offer_hub_publication` after registration. It
requires a co-installed Hub outside the project and asks before starting
it.

Embed setup in your installed server executable so people can register it with
their coding agents. Your executable implements its declared launch arguments
and a catalog-check mode; the library handles selection, review, confirmation
and publication.

## Describe your server

Construct `Context::local(product, root, arguments)` and supply the product's
tools through `with_tools`. `launch_command` can require a stable PATH name in
both scopes; otherwise project configuration uses the product name and user
configuration uses the installed executable path. `check_arguments` defaults
to `--check` and is appended to the trusted executable's launch arguments.

Use `Context::local_at_root` when the consumer already selected an explicit root;
it canonicalizes that root without replacing it with an enclosing checkout.

The OS home directory must exist and be accessible. Native context creation
reports that exact path if resolution fails. Optional agent configuration
directories may be absent while preparing a dry run; preparation creates none.

## Run guided setup

`run(context, options, machine)` handles selection, review and confirmation.
Project scope is the default; user scope is explicit. `Options` supports
repeated agent IDs, removal, dry run and explicit `yes`.

Install and repair check the trusted executable's catalog before publication. The
child has a 30-second deadline and a 16 MiB output limit; timeout kills and reaps
the direct child and reports an error without changing agent configuration.
On non-zero exit, up to 8 KiB of trimmed stderr is included in the error instead
of written to protocol stdout. The check must not start detached workers; this
does not provide process-tree containment.

Agent trust and reload requirements still apply after publication; writing
configuration does not prove a live MCP connection.

### Present the plan yourself

`prepare` returns a `Plan` with `review` and `apply` when the product owns the
interaction instead. `prepare` alone neither checks the catalog nor authorizes
anything: perform `check_catalog` and obtain authorization before calling
`Plan::apply`.

## Choose tool approvals

`--tool-permissions` opens the permissions picker before applying. Ordinary setup
reuses each agent's saved approvals or the product defaults. A saved selection
keeps the tools the user left unmarked, also when a product release drops one and
a later release offers it again; tools the product added since it was saved take
their defaults, which setup reviews before writing. A Hub definition or Claude
Code selection saved by an Agent Kit release up to 0.8.0 keeps every unmarked
tool until the user chooses again with `--tool-permissions` or
`--reset-tool-permissions`; a Codex selection from any release gives added tools
their defaults.

`--reset-tool-permissions` starts from the consumer's current tool defaults
instead of configured approvals. It supports dry-run review, conflicts with
removal and retains the normal publication authorization. Combine it with
`--tool-permissions` to edit the defaults in the picker. The permissions page
labels saved selections. Without explicit agents, reset skips the action picker
and starts agent selection. Explicit `Options.approved`, including an empty
vector, can revise reset defaults.

## Publish a prompt hook

Set `Context.prompt_hook` to a prompt-submission hook group when your product
supplies prompt context, for example
`serde_json::json!({"hooks":[{"type":"command","command":"acme hook user-prompt","timeout":5}]})`.
Setup reviews and publishes it alongside the selected registrations:

| Agent | Event | Where the hook is written |
| --- | --- | --- |
| Claude Code | `UserPromptSubmit` | Its permission settings file |
| Codex | `UserPromptSubmit` | `hooks.json` beside its MCP configuration |
| Gemini CLI | `BeforeAgent` | `.gemini/settings.json`, shared with its MCP server entry. Timeout seconds become milliseconds and `statusMessage` becomes `description`. |
| GitHub Copilot CLI | `userPromptSubmitted` | `.github/hooks/<product>.json` in project scope, `$COPILOT_HOME/hooks/<product>.json` in user scope, with `"version": 1` and `timeoutSec`. Project scope refuses to coexist with Claude Code hooks. |

Hub definitions carry the equivalent portable hooks for those four agents. Other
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

## Set a stricter policy

`run_with_policy` and `prepare_with_policy` accept `SetupPolicy` for:

- terminal-only authorization;
- optional project cwd on supported adapters;
- exclusive install routes (Hub alone or native agents alone);
- omitting default tool approvals on fresh setup (`omit_default_approvals`);
- project-relative ownership ledgers (`project_ledger_dir`), which also reads and
  retires earlier per-user ledgers.

`Authorization::TerminalOnly` rejects `yes` on every request and requires
confirmation for material changes and removal. A repeat verifies existing
registrations or repairs an exact value from its owned record without a new
prompt. For a command line without `--yes`, parse `TerminalOptions` instead of
`Options` and convert it with `into()`.

The optional catalog observer receives only the executable path and returns a
guard held through the shared bounded check, for tracing. It cannot replace
execution or turn an invalid catalog result into success.

## Inspect before preparing

Custom inspection can use `PreparationSession::new(context, scope, policy)`:
call `inspect` for typed host status and `prepare` with the same scope to share
file snapshots and prepared codecs. Drop the session after building the plan;
apply still reads fresh bytes. `surfaces()` and `surface(id)` expose structured
`Surface` metadata (canonical IDs, display labels, discovery executables,
per-scope destinations, shared project-file links and version caveats);
`catalog` supplies stable IDs/discovery names and `discovery_defaults` accepts
an explicit PATH snapshot without executing agents.

## Choose a CLI for one launch

Use `detection::locate` with an ordered list of bare CLI aliases and an
explicit search path. To probe all entries in a custom registration
catalog, call `Catalog::probes`. Keep returned paths private. A successful
metadata check establishes neither compatibility nor permission to run.

```rust
use canonic_agent_kit::{detection::{choose, locate, Choice}, search_path};

let paths = search_path();
let local = locate(["acme", "acme-cli"], &paths);
let other = locate(["other-agent"], &paths);
let choice = choose([("local", &local), ("other", &other)], Some("local"));
assert!(!matches!(choice, Choice::Selected { id: "other", .. }));
```

An explicit unknown ID returns `Choice::Unknown`. An unavailable selection
retains its reason. Check the supported version or protocol in your
application and supply `Err(Unavailable::Incompatible)` if it fails.
With no requested ID, one eligible entry is selected automatically.
Multiple entries return `Choice::Required` in the supplied order. Only
open a picker when both input and output are interactive. With no match,
`Choice::None` lets you offer a manual workflow. The application supplies
all prompts, model options and arguments.

## Relocate a registration

For a product that inherits the agent host's current project directory,
`relocate_project(&context, &previous_root)` migrates an exactly owned
registration by removing its old absolute `cwd`. It preserves the launcher and
tool approvals, leaves the original copy's registration intact, and starts no
catalog process. Edited or unowned entries stay unchanged. Other launch changes
use the normal reviewed setup workflow. Reload the host after a migrated entry
is written.

## Supported agents

The host catalog covers Claude Code, Codex, Copilot in VS Code and its CLI,
Cursor, Gemini CLI, Antigravity CLI (`agy`), Kilo Code, Kiro, Kimi Code,
OpenCode (explicit), Qwen Code, Amp, Factory Droid, Windsurf, Cline,
Augment (and Auggie CLI 1.x project scope, explicit) and Goose. Unsupported
automatic scopes return a manual-setup reason.

The `hub` choice writes a whole server definition to `.hub/mcp/<product>.yml`.
Installation requires that host's `config.yml` marker in the selected scope (a
project's Hub configuration may instead be in `.config/hub/`, which then holds
the definition), and removal can withdraw an owned definition after the marker
is gone. Where both markers exist, the picker preselects Hub.
