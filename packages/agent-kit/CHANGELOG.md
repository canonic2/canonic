# Changelog

## 0.21.0

- **Breaking:** requires MCP Kit 0.40. The `Request`, `Requests`, and `Response` types in `relay` come from MCP Kit, so applications that also depend on it directly must use 0.40.
- **Breaking:** Added `sessions::Error::Refused` for a request the provider rejected, such as a refused account or unknown model. Busy and overloaded providers still return `Error::Response`. Native turns no longer accept a result that carries an API error status.
- Added `ClaudeCode::open_isolated` and `IsolatedConversation` for tool-free conversations that receive only the instructions and messages the application supplies. Follow-up questions reuse the same process.
- Added `acp::Setup::antigravity_eager_mcp` and `acp::Setup::open_for_agent` so Antigravity ACP sessions (`>= 1.5.26`) can eagerly initialize named MCP servers before the first prompt and fall back to advertised transports on older peers.
- Interactive OpenCode terminal launches now refuse an explicit `--model` argument (`agent_capability`), matching OpenCode 2's interactive command.
- `mcp::Client::read_skill_file` and OpenCode MCP skill file reads now validate the skill manifest and file URI before requesting approval and invalidate stale snapshots after list-change notifications.
- Split agent domains into 23 component workspace crates (`canonic-agent-kit-*`) re-exported behind the `canonic-agent-kit` facade, keeping public imports and feature names on `canonic-agent-kit`.

## 0.20.0

- **Breaking:** `ClaudeCode::start` now delivers client system text separately without adding built-in instructions. Use `ClaudeRequest::json_conversation` for the previous prompt and input format, or `ClaudeRequest::from_messages` with `ClaudeOptions`, `SystemPrompt`, `ClaudeDecoder` and `NativeProcess`.
- Added native launch and runtime controls: `Agent::args`, `Agent::codex_base_instructions`, `Agent::text_limit` and `relay::Launch::text_limit` (with `text_truncated`), custom ACP v1 providers via `runtime::AcpConfig`, bounded raw event observation with `relay::Monitor`, post-restart cleanup via `runtime::recovery::Inventory`, `usage::trace::Collector`, macOS `sandbox::Seatbelt` write and network guards, `worktree`, `registration`, `Probe` exports, and bounded reconnectable terminal replay through `terminal::output::Window`, `terminal::output::History` and `terminal::display::Display`.
- Added ACP, provider and hosting modules: `acp` (native ACP v1/v2 clients, presets for Grok Build, Kiro, Muse, Fx and OpenCode, terminal hosting and permission/form handling), `copilot`, `cursor`, `dispatch`, `mcp` (tool routing and optional `mcp-webhooks`), `muse`, `pi`, reviewed Node plugins (`plugin`), durable SQLite workflows (`workflow-sqlite`), `codex-mcp`, compressed and SQLite history (`history-zstd`, `history-sqlite`) and T3 workflow helpers (`t3-links`, `t3-attachments`, `t3-inbox`).
- Added direct inference and Messages gateway translation in `sessions::inference`, `sessions::proxy` and `sessions::sse` across Messages, Chat Completions, Responses and Gemini `generateContent` endpoints, plus `NativeProcess` for custom JSON-lines CLIs.
- Expanded OpenCode support under `opencode` and optional features `opencode-ai`, `opencode-web`, `opencode-execute`, `opencode-images`, `opencode-search` and `opencode-projects`, covering the native provider SDK bridge, server route and client operations, local compaction and prompt attachments, image resizing, text retrieval, QuickJS tool execution, transcript search and Git project resolution.

## 0.19.0

- **Breaking:** requires MCP Kit 0.39. The `Request`, `Requests`, and `Response` types in `relay` come from MCP Kit, so applications that also depend on it directly must use 0.39.
- Guided setup shows its review with an emphasized heading, one bullet per change and wrapped details. The confirmation after it still defaults to **Cancel**.
- The tool permissions prompt has a shorter explanation that says whether the marked tools come from a saved or default selection.
- Interactive prompts use TUI Kit 0.9, with distinct colors for questions, selected choices and keyboard shortcuts, and explanations that wrap at word boundaries.

## 0.18.0

- Added `terminal::Rendered` (with `Rendered::from_rows`), `terminal::Layout`, `TerminalScreen::layout`, and `TerminalScreen::shown` to judge Claude Code terminals from the full rendered screen rather than only the latest output chunk. Idle auto-mode turns without redrawn mode lines, permission prompts above blinking tool calls, auto-mode prompts after rejected input, and drafts or shell commands in the input box are now recognized reliably, and turns are reported as ended only when a summary or interrupt notice follows agent text.
- Added `terminal::stream::Tracker::input_sent` so open dialogs must settle again after caller input.
- Added `claude::session::file` to locate a profile's saved conversation file and `claude::transcript::Messages` (`from_start`, `from_end`, and bounded `read`, on Unix with `control`) to follow assistant text blocks incrementally with stable IDs while skipping prompts, thinking, tool calls, and subagents.
- **Breaking:** replaced `runtime::Input.question` and `Input::screen_with_question` with `Input.rendered`, and updated `terminal::stream::Tracker::observe` to accept a closure returning the rendered screen (`Option<Rendered>`).
- **Breaking:** requires MCP Kit 0.38. The `Request`, `Requests`, and `Response` types in `relay` come from MCP Kit, so applications that also depend on it directly must use 0.38.
- Interactive prompts use TUI Kit 0.8, bringing unified terminal styling and choice row layout across themes and color modes.

## 0.17.0

- Setup with `opencode` selected works in projects configured for OpenCode 2. It writes the server directly under `mcp`, which both versions read, and keeps the existing `mcp.servers` map. If that map already defines a server with the same name, setup stops with `Error::Conflict` because OpenCode 2 would use that definition instead. Remove or rename it, then run setup again.
- Added `hosts::opencode_v2_defines` to check whether an OpenCode 2 `mcp.servers` map defines a given server.
- **Breaking:** removed `hosts::OPENCODE_V2_REFUSAL`. Use `hosts::opencode_v2_defines` to detect a conflicting server instead of refusing every OpenCode 2 file.
- **Breaking:** requires MCP Kit 0.37. The `Request`, `Requests` and `Response` types in `relay` come from MCP Kit, so applications that also depend on it directly must use 0.37.
- Interactive prompts use TUI Kit 0.7. On Windows, pasting text that contains line breaks no longer confirms a prompt.

## 0.16.0

- Added named answers for Claude Code choice questions. On Unix, `Terminal::question` reads the rendered question and `Terminal::answer` selects an option by its label, checks the highlight after each move and submits only on the chosen option. It refuses changed questions, multiple-selection dialogs, free-text options and ambiguous labels. Custom transports can drive the same steps with `Question::answer` and `Answer::step`.
- Added `Terminal::observe` and `terminal::ScreenWatch` to report when an agent needs input, when a prompt is resolved and when a turn settles, including fast changes between polls. A turn that ends shortly after an interrupt is reported as interrupted.
- Added `Agent::start_claude_session` to start or resume a Claude Code terminal with a chosen conversation ID on Unix, using `claude::session::Conversation`.
- Added `terminal::lifetime::Lifetime` to decide when a terminal can end after a verified completion report, taking operator takeovers and newer reports into account.
- Added `Turn::pending_input`, which returns the oldest outstanding request and whether it is a native approval or a question. Codex tool confirmations sent as MCP elicitations are identified as approvals, and their display parameters are shown when the raw parameters are absent.
- Added permission review helpers in `permissions`: `codex_decision_change`, `codex_permission_change` and `codex_adds_approval` compare Codex server entries, and `claude_tool_pattern` and `claude_tool_matches` interpret Claude Code MCP rules.
- Added `Event::claude_transcript`, `Event::codex_history`, `Event::starts_session` and `Event::tool_id` for reading transcripts and thread history from hook events.
- The `runtime` feature now depends on `vt100`.

## 0.15.0

- Added the `runtime` feature. On Unix, `Agent` runs a coding CLI in a checkout with an explicit environment, as a foreground turn with approvals, cancellation and follow-up turns, or as an open Claude Code or Codex terminal that accepts messages and interrupts. Applications with their own supervisor can implement `runtime::Transport` and reuse the same protocol driver and terminal input checks.
- Added Messages request preparation and bounded response decoding in `sessions::messages`, with `Direct` for provider paths, authentication headers and key reflection checks. `messages::Reply` turns native Claude Code output into a Messages response.
- Added model discovery for direct accounts and Claude Code, isolated Claude Code profiles through `ClaudeCode::enroll` and `from_profile`, and `Conversations` leases that keep each owner's chats separate.
- Added the `opencode` feature to render OpenCode provider profiles and, on Unix, stage a provider and command in its global JSONC configuration without replacing conflicting or concurrent edits.
- Added `claude::session` to start Claude Code with a chosen conversation ID, resume it and find the folders it was saved for. `claude::workspace::launch_settings` prepares reviewed MCP server settings for one launch.
- Added `TerminalScreen::question` to read a Claude Code question with its options, `Provider::interrupt_key` for ending a running turn, and `Event::activity` for session, turn, model, tool and subagent transitions. Claude Code's newer interruption notice is recognized.
- The `full` feature includes `runtime` and `opencode`.

## 0.14.0

- Run coding agents from Rust applications with host-specific launch arguments, terminal tracking, foreground turns, connected Codex control, workspace trust and MCP approvals. Integrations can observe subagents and track usage.
- Start model sessions with Claude Code or the Anthropic, Kimi Code and Kimi Platform Messages APIs. Stream replies and return tool results within a conversation.
- Render and distribute native skills and diagnose agent configuration errors independently of registration.
- Enable `full` for all integrations, or select individual features on `canonic-agent-kit`. Applications can also depend directly on `canonic-agent-kit-core`, `canonic-agent-kit-sessions`, `canonic-agent-kit-skills` or `canonic-agent-kit-lint`. Existing `canonic_agent_kit` imports continue to work.

## 0.13.0

- Setup reuses matching project definitions without a local ownership receipt and keeps them unowned, so removal remains refused. Products that need no prompt hook can also reuse a plain stdio definition with the expected command and arguments without granting tool approvals.
- Added `offer_hub_publication` to offer reviewed publication of a newly written project definition through a co-installed Hub. It requires an interactive terminal, asks before starting Hub, and preserves registration if publication fails.
- Interactive project setup selects Hub automatically when it is the sole default under an exclusive-route policy. Unchanged registration checks use a shorter confirmation message when no version requirements or other registrations need attention.

## 0.12.0

- Added the `access` module for agents' native directory-access settings: per-agent destinations (Claude Code `permissions.additionalDirectories`, Codex `writable_roots`, Gemini CLI `context.includeDirectories`, OpenCode version 1 `permission.external_directory`), root validation, parent collapse, and an owned merge that adds only missing entries, withdraws one occurrence of each owned root and preserves user entries, duplicates and surrounding settings. OpenCode allow maps keep their pattern order, and roots that would widen access there are not granted. A withdrawal that empties the setting removes it, and its parent object when nothing else is left.
- `native_state` names the home directory and how to fix it when the directory cannot be resolved.
- Requires serde-saphyr 3.0.

## 0.11.0

- Added shared MCP entry codecs in `entries`, multi-event hook codecs in `hooks`, Codex approval helpers in `codex`, configuration-host metadata, native PATH discovery, and `TerminalOptions` for consumers that require terminal confirmation.
- Setup now publishes prompt-context hooks for Gemini CLI and GitHub Copilot CLI alongside Claude Code and Codex. Gemini hooks share the MCP settings file; Copilot hooks use versioned hook files and refuse project-scope coexistence with Claude Code hooks.
- Added `SetupPolicy::omit_default_approvals` and `SetupPolicy::project_ledger_dir` for explicit initial tool selection and project-relative ownership records. Earlier per-user records are migrated when the project record is published. Consumers constructing every `SetupPolicy` field must supply the new fields or use `..SetupPolicy::default()`; constant policies can use `..SetupPolicy::DEFAULT`.
- Added plan inspection methods, permission-picker defaults, and version requirements in review output so consumers can compose the shared setup workflow.
- Claude Code setup honors `CLAUDE_CONFIG_DIR`, manages the owned `enabledMcpjsonServers` entry, and refuses conflicting disabled-server settings or a manually withdrawn owned approval.
- Hub definitions scope tool approvals to the agents that enforce them and upgrade earlier generated definitions, including their portable prompt hooks.
- Gemini project relocation checks the decoded working directory, and failed catalog checks include up to 8 KiB of stderr while keeping output bounded.

## 0.10.0

- Added the `claude` module for Claude Code's user state file (`.claude.json`): `Profile::record_trust` records a folder's trust and `Profile::forget_folder` removes a folder's record, both under Claude Code's own lock and with a 32 MiB read bound. Edits preserve unrelated fields and fail without writing when the file cannot be parsed.
- Added the Antigravity CLI (`agy`) host in project scope (`.agents/mcp_config.json`) and user scope (`.gemini/config/mcp_config.json`). Relocation skips hosts that do not record a project working directory.
- Exported the `Surface`, `SurfaceFile` and `VersionRequirement` catalog types, so consumers can inspect each host's files and version gates.
- Added an explicit project scope for `augment-cli` with scope-aware version gating.
- Setup honors `GEMINI_CLI_HOME`, `CLINE_DATA_DIR`, `CLINE_DIR` and Windsurf's XDG configuration overrides when locating user-scope files.
- Replaced files keep the destination's permissions: private files stay `0600`, and other files keep their existing mode.

## 0.9.0

- Repeat setup preserves earlier approval choices, including for unapproved tools that leave the catalog and later return. When a saved selection records which tools were offered, newly offered tools use the consumer's defaults after review.
- Hub definitions now record unapproved offers in an `# Offered without approval:` comment, and Claude Code ownership records store the offered tools in a `tools` list. Hub and Claude Code selections saved through 0.8.0 retain their format and leave new tools unapproved until the user chooses again with `--tool-permissions` or `--reset-tool-permissions`. Codex selections already record which tools were offered.
- Setup adopts an unowned Hub definition that exactly matches one generated by an earlier release and preserves its format.
- Removed the `box` setup target. Use `hub` for a shared server definition or select the native agents directly.
- Updated the `serde-saphyr`, `sha2`, and `nix` dependencies.

## 0.8.0

- Added `Options::tool_permissions` and the `--tool-permissions` flag to open
  the permissions picker. Callers that initialize every field of `Options`
  must supply the new field. Set it to `false` for ordinary setup.
- Repeat setup preserves each agent's saved approvals and can verify or repair
  an exact owned registration without prompting. Material changes and removal
  still follow the consumer's confirmation policy.

## 0.7.0

- First crates.io release of the Rust library for registering MCP servers and
  managing the configuration entries an application owns.
- Review configuration changes before applying them, and repair or remove
  registrations while preserving unrelated agent settings.
