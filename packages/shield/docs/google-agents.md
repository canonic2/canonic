# Connect Gemini CLI and Antigravity CLI

Gemini CLI and Antigravity CLI use Shield's shared policy engine, setup ownership,
proposal validation and session grants. Both are verified on macOS only. The
[capability table](#compare-the-two-agents) lists the tested versions.

From an initialized Shield project, run:

```sh
shield mcp setup --agent gemini
shield mcp setup --agent agy
```

Choose the agent you use, review the proposed settings, then restart it.
Gemini stores hooks and MCP in `.gemini/settings.json`. Antigravity uses
`.agents/hooks.json` and `.agents/mcp_config.json`. Setup preserves unrelated
entries and refuses changes to owned entries that you edited manually. Check
the result with `shield doctor`. Remove an integration with
`shield mcp setup --remove --agent gemini` or the corresponding `agy` command.
In a Hub project, `shield mcp setup --agent hub`
writes a shared definition and private binary pin in that host's folder. With
the matching build, `hub setup --adopt` can take
over existing identical Google registrations. The host publishes their hooks
and MCP entries; native per-tool approvals in this definition apply to Claude
and Codex. Google clients retain their native permissions; in-session policy
confirmation has the limitations described below.

On macOS, Gemini CLI 0.73.0 intercepted tool calls and loaded the Shield MCP
server from Hub-published `.gemini/settings.json`. Antigravity CLI 1.5.27
intercepted headless tool calls from Hub-published `.agents/hooks.json`. That
version starts workspace hooks in the project's `.agents` directory. For a
relative `--project .` launcher, Shield uses its parent when `.agents` is not
itself a Shield project root, and refuses fail-closed if both `.agents` and its
parent contain Shield project roots.

## Start Antigravity with plain agy

After the project hooks are installed, interactive `shield setup`,
`shield init`, and `shield mcp setup` (including `--repair` and pending
review) can offer a separate **Antigravity CLI startup for all projects**
choice. In a Hub project, interactive `hub setup` opens the same Shield
review, even when the hooks are already up to date. Choose **Save for all
projects** once. Then start `agy` as usual. Look for `accept-edits` in the
status bar.

When Antigravity hooks are installed and enforcement is enabled, `shield status`
and `shield doctor` also show an advisory note if `~/.gemini/antigravity-cli/settings.json`
still lets `agy` start in `auto` mode or without the terminal sandbox. The note
clears once you save the startup preference or configure another explicit mode.

This changes two personal defaults in
`~/.gemini/antigravity-cli/settings.json`. It sets `agentMode` to
`accept-edits` and `enableTerminalSandbox` to `true`. Antigravity accepts
workspace edits automatically and uses ordinary command prompts that
Shield can answer. This skips [auto mode's extra command review](#when-antigravitys-auto-mode-still-asks).
Existing command rules and `toolPermission` values stay in place. Each
project's hook still decides according to that project's own Shield policy.

These defaults also apply in folders **without Shield**, where Antigravity
may ask about more commands. **Keep current settings** is selected by
default. Removing Shield from a project leaves the personal preference
alone. To change it, open `/config` in Antigravity and adjust **Agent
Mode** and **Sandbox Mode**.

Setup skips this offer if the settings already match, if you selected
default or plan mode explicitly, or if `toolPermission` is set to
`strict` or `always-proceed`. `proceed-in-sandbox` remains eligible and is
preserved because Antigravity still honors Shield's `force_ask` and `deny`
under it. The offer requires a terminal and working project hooks.
MCP tools and dry runs never change your personal settings.

## Request coverage

Both integrations check mapped shell commands, file reads and writes, searches
and MCP calls through the shared policy. Unmapped internal tools retain the
agent's permission system. Neither integration replaces the host sandbox.

Gemini CLI 0.67.0 lets a tool call continue if Shield's pre-tool hook times out.
Shield installs a 10-second hook limit. When that limit is exceeded, Gemini
records the hook failure and continues under its native permissions without a
Shield decision. A hook timeout therefore leaves Shield enforcement unavailable
for that call.

Relative file paths and omitted shell directories use the available workspace
context. Explicit directories are honored. Gemini can verify its project directory
through its native project marker; otherwise its reported cwd is the best available
context. Searches and multi-file reads retain host permissions when additional
workspace roots are unknown. Fetch prompts check every extracted HTTP(S) target,
including the raw-content host for GitHub blob links.
Gemini fetch calls must supply either `prompt` or `url`, never both. Mixed inputs
are refused because the host's fetch modes select different fields.

Antigravity supports fresh shell commands in a single workspace and explicit
absolute `Cwd`. When a command omits `Cwd`, Shield uses the host's reported
default command directory when available. Reused terminals and ambiguous
workspace defaults retain host permissions after Shield checks the modeled
command. Relative file paths use workspace context. Use an absolute file path
when several workspaces are open. Malformed mapped arguments receive recovery
guidance.
Antigravity's `view_file_outline` and `view_code_item` receive file-read checks.
Input to an existing terminal through `send_command_input` is blocked; start a
fresh mapped command instead. Gemini's legacy `save_memory` is blocked; current
memory edits use its ordinary file tools. Extended Gemini glob syntax such as
`@(..)` and `+(..)` is refused; use explicit directories and ordinary globs.
Antigravity CLI 1.5.4 and later document a shared tool-call ID for pre-tool and
post-tool events. Shield uses it to associate completion with its decision.
Gemini and older Antigravity payloads leave the tool-call ID absent.

Gemini returns native `ask` decisions; a headless run waits for confirmation
without returning the requested content.

When policy allows a call, Shield approves it for Antigravity, which then
normally runs it without its own prompt. Antigravity can still ask because of
its [auto mode](#when-antigravitys-auto-mode-still-asks) or a
`permissions.ask` rule in its settings. With `schema_version: 2`, Shield
approves calls a rule allows, and reads and changes in approved folders,
including shell commands that write files there. In a command that also writes a
file, such as `cat a.txt > b.txt`, the reading program needs a rule, which the
Baseline pack has for common tools. A command that runs another program, such as
`docker exec`, is approved when a rule with `trust_execution: true` covers it.
Antigravity keeps its own prompt for other such commands, and for a call no rule
or approved folder covers.

In its own auto mode, Antigravity can run those calls without asking. It starts
in that mode where your account and platform support it. To start in the
prompting mode, set `"agentMode": ""` in
`~/.gemini/antigravity-cli/settings.json`. Hub does this for the agents it
starts in a checkout where Shield is the permission authority.

Changes to Shield's policy and to agent settings, such as
`.agents/hooks.json`, follow your
[access lists](project-review.md#protected-files) like any other file.

Shield replies `auto_approve` for an approved call and `force_ask` for Ask. On
Antigravity CLI 1.5.27, headless checks confirm `auto_approve` approves a
default write prompt while honoring explicit
`permissions.ask` rules, `allow` delegates to native permissions (which Shield
also uses for unmodeled tools, calls no rule decides under schema v2, or
disabled enforcement, because an empty `{}` reply denies the call), `force_ask`
rejects unavailable headless approval, and `deny` blocks the call with the hook
reason. On the tested Antigravity CLI 1.5.1,
`--dangerously-skip-permissions` bypasses `force_ask` while native Deny still
blocks. [Google hook reference](https://antigravity.google/docs/hooks/)

Antigravity CLI 1.5.25 changed how user and workspace hooks handle execution
failures, and headless checks on CLI 1.5.27 confirm a non-zero (`exit 2`) hook
fails open into native permissions. A missing hook executable, a timeout, or an
invalid reply can likewise leave a call under native permissions without a Shield
decision. Keep the host's permissions active and verify a Shield decision in
request history after setup.
[Antigravity CLI 1.5.25 release notes](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.25)

These integrations support Shield's MCP confirmation forms when the client can
present them. Unavailable confirmation closes the unapplied attempt. The
result identifies the missing capability; closed reviews cannot be approved
later from a terminal. They are retained for outcome
inspection, not later approval.
Gemini CLI 0.67.0 and 0.73.0 omit MCP form capability during initialization.
Shield reports `approval_unavailable` when applying a proposal requires a form.
Antigravity CLI 1.5.1 advertises forms and cancels them without an approval UI
in both interactive and headless operation, including skip-permissions.
Antigravity CLI 1.5.28 identifies its MCP client as `v1.0.0` on both classic
and modern MCP protocol modes; classic forms cancel without UI and modern
`input_required` responses fail to decode the confirmation reply. Shield
reports `approval_unavailable` immediately for both `1.5.1` and `v1.0.0`
without requesting a form.

A session grant proposal stays open when its form is unavailable. The result
names the command that lets you review it in your terminal,
`shield session grant approve PROPOSAL_ID`. See
[Session grants](session-grants.md).

Ordinary native Ask dialogs are independent: Gemini supports acceptance and
cancellation even in yolo mode, and Antigravity's Yes action releases the
withheld read while No withholds it. On Antigravity CLI 1.5.28, `force_ask`
also overrides a matching native `permissions.allow` rule.

Gemini must trust the workspace before it loads project hooks. A successful
setup or `--skip-trust` alone does not establish that the running CLI loaded them.
Antigravity doctor reports a disabled Shield hook as a diagnostic. Removing its
integration deletes an empty owned MCP configuration file and preserves unrelated
server entries and settings.

### When Antigravity's auto mode still asks

Auto mode can still ask about a command that Shield approved. Antigravity
reviews each command that needs to run outside its own terminal sandbox, and
asks when it judges the command risky or irreversible, such as `gate push` or
`git push`.
If Shield's history shows Allow for the same command, a second Shield
rule won't change that review.

The [personal startup preference](#start-antigravity-with-plain-agy)
keeps automatic workspace edits. To review workspace edits too, choose
`default` in Antigravity's [Agent Mode setting](https://antigravity.google/docs/cli/modes/)
and keep Sandbox Mode on. Both choices skip auto mode's extra command
review. If a Shield rule allows all forms of `git push`, a force push can
run without confirmation. Use a narrow Allow or an explicit Ask for
commands you want to confirm.

On macOS with Antigravity CLI 1.6.4 and 1.6.5, commands approved by Shield
(including `BypassSandbox: true` calls and outside-workspace reads and writes)
ran without another prompt in `accept-edits` sessions. Shield Ask
and native Ask still prompted, including for sandboxed commands under
`toolPermission: "proceed-in-sandbox"`. Either source of Deny blocked the
command. Antigravity can still ask about a call Shield leaves to it.

If you stay in auto mode, a matching [native command rule](https://antigravity.google/docs/permissions/)
can settle that review. Check its scope before saving it. Global rules
in `~/.gemini/antigravity-cli/settings.json` apply to every project.
Antigravity's default CLI project can also span several folders,
including ones without Shield. Shield leaves those lists unchanged.

On macOS and Linux, a prefix such as `command(git push)` covers
additional arguments, including `--force`, both inside and outside
the sandbox. In PowerShell and Command Prompt, match the whole command
line or use a `regex:` rule. Explicit Deny and Ask take precedence over
a matching Allow.

## Compare the two agents

| Capability | Gemini CLI | Antigravity CLI |
| --- | --- | --- |
| Shared policy, setup/repair/removal, explicit MCP identity | Supported | Supported |
| Native Allow/Ask/Deny | Verified on 0.67.0 and 0.73.0, including interactive Ask | Verified on 1.5.1, 1.5.27 (headless only), 1.5.28 (interactive Ask and `force_ask` overriding native `permissions.allow`), 1.6.4 (interactive command decisions in default and accept-edits modes) and 1.6.5 (`accept-edits`, `proceed-in-sandbox`, and outside-workspace reads/writes) |
| Policy confirmation | Native 0.67.0 and 0.73.0 omit MCP form capability | Native 1.5.1 and 1.5.28 (`v1.0.0`) lack usable MCP forms; Shield reports `approval_unavailable` immediately |
| Skills and current-session files | Editable skills; read-only session outputs | Editable skills and session scratch folder; read-only session outputs, MCP tool schemas and built-in skills |
| Session grants | Supported; untested in a live session | Supported; untested in a live session |
| Hub-managed publication | Hook interception and MCP server load verified on macOS 0.73.0 | Headless hook interception verified on macOS 1.5.27 |
| Linux and Windows | Untested | Untested |

## Skill folders

The integrations supply default temporary-folder access and read/write access
to their own skill libraries. Gemini recognizes project and user
`.gemini/skills` and `.agents/skills`; `GEMINI_CLI_HOME` selects the parent
containing the two user folders.

Antigravity recognizes project `.agents/skills` and legacy `.agent/skills`,
plus `~/.gemini/config/skills`, `~/.gemini/skills` and
`~/.gemini/antigravity-cli/skills`. Plugin libraries are not automatically
discovered. Skill files can be created and edited; credential siblings and agent
settings stay protected. Ordinary command and file policy still apply.
Symlinked library folders cannot appoint another protected namespace.

Skill editing does not require settings-change approval. Shield applies ordinary
file and command policy, but does not inspect skill content for executable hooks
or permission directives. Host-internal execution may occur outside intercepted
tool calls, and changes to user skill libraries can affect other projects.

## Session files, MCP tool schemas and built-in skills

Gemini receives read-only access to its current session's output directory
under `.gemini/tmp`, after matching the transcript layout, session ID and
`.project_root` marker to the enrolled project. Its chats directory is not granted.

Antigravity keeps each conversation's files in
`~/.gemini/antigravity-cli/brain/<conversation-id>/`. Shield matches the
workspace, conversation ID, artifact directory and transcript layout, then lets
the agent read its current conversation's folder. In the `scratch/` folder
inside it, the agent can also create, edit and remove files, for example to
prepare a commit message. That verified `scratch/` folder also supplies the
`session_temp` policy root (and satisfies `accept: verified_session_temp` on
`argument_paths`). Ordinary command and file policy still applies there.
Creating the folder with `mkdir -p` works whether or not it exists; removing or
replacing it is refused.
The rest of the conversation folder stays read-only. Commands still run from the
project or another approved folder, so they name scratch files by absolute path.

Antigravity can also read the MCP tool schemas under
`~/.gemini/antigravity-cli/mcp/`, which it looks up before calling a tool, and
the skills that ship with the CLI under
`~/.gemini/antigravity-cli/builtin/skills/`. It can't change either, and
Antigravity's MCP settings files stay protected.

Other sessions and symlinked folders receive no automatic access. A
`policy_evaluate` preview doesn't know the current conversation, so it reports
scratch files as refused even though the agent can use them.

## Shield commands inside Antigravity's sandbox

On macOS, Antigravity's terminal sandbox blocks some files that Shield's own
commands use, such as `~/.gemini/config/mcp_config.json` and the project's
Shield state. Shield's hooks and MCP server run outside it, so policy still
applies. See
[A sandboxed command cannot inspect everything](troubleshooting.md#a-sandboxed-command-cannot-inspect-everything)
for what `shield status` and `shield doctor` report there.
