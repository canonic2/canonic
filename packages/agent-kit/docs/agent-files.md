# Read and write agent files

Use these modules when your product writes agent configuration through its own
workflow instead of [guided setup](server-setup.md).

## Encode entries and hooks

These are the encoders setup uses. They return values and write no files:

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

## Edit configuration documents

`document` edits JSON/JSONC, TOML and YAML entries and approval/hook lists.
JSON/JSONC and TOML preserve unrelated formatting. YAML is normalized to
equivalent JSON and the review discloses that conversion. Malformed or
ambiguous documents fail before publication.

## Directory access

`access` edits the setting that lets an agent work in folders outside its
project without asking. `access::destination(agent)` names the file, key and
shape for each agent that has a project setting:

| Agent | File | Setting |
| --- | --- | --- |
| `claude` | `.claude/settings.local.json` | `permissions.additionalDirectories` |
| `codex` | `.codex/config.toml` | `sandbox_workspace_write.writable_roots` |
| `gemini` | `.gemini/settings.json` | `context.includeDirectories` |
| `opencode` | `opencode.json` | `permission.external_directory`, as `"<root>/**": "allow"`, only in a document that already uses this permission map |

Other agents return `None`. Your product records which roots it added and
passes them back on the next call:

```rust
use canonic_agent_kit::access::{self, Roots};

let destination = access::destination("claude").expect("Claude Code has a setting");
let previous = Roots::new(); // the roots your product added last time
let wanted: Roots = ["/home/acme/acme-review".to_owned()].into();
let merged = access::merge(destination, current.as_deref(), &previous, &wanted)?;
if merged.changed {
    // write merged.source, then record merged.owned
}
```

`merge` adds only missing roots and removes one occurrence of each root in
`previous` that is no longer wanted. Entries it didn't add, duplicates and the
rest of the document stay as they were, and a root that was already present
isn't recorded as yours. When removing your last root empties the setting,
`merge` removes it, and its parent object too if nothing else is left there.
A malformed document or list fails without a result.

OpenCode applies the last pattern that matches a path, so `merge` appends new
entries and leaves every other pattern where it was. It doesn't grant a root
whose name contains `*`, `?`, `[`, `]`, `{` or `}`, or a root with a non-`allow`
pattern of someone else's below it; such a root that you owned is withdrawn.
`access::collapse` drops roots inside other roots, `validate_root` checks one
absolute root, and `without` and `with_member_of` split the setting out of a
document and put it back, for products that recover the rest of the file
separately. Roots are absolute paths on this computer, so write them only into
files the user keeps out of version control.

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
