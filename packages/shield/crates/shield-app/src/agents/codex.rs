//! Vendor native-hook formats, tool normalization and setup configuration.
use super::{AgentAdapter, AgentSpec, Decision, Event, Reply, Request, absolute, envelope, text};
use crate::{enforcement::protocol::NativeApproval, review::Error};
use serde_json::{Value, json};
use std::path::Path;

mod connections;
mod mcp_scopes;
pub(crate) mod permissions;
mod review;
mod setup;
mod web;
pub(super) struct Codex;
static SPEC: AgentSpec = AgentSpec {
    id: "codex",
    label: "Codex",
    events: &[
        ("PreToolUse", Event::Before),
        ("PermissionRequest", Event::Permission),
        ("PostToolUse", Event::Completed),
        ("Stop", Event::Ended),
        ("SessionEnd", Event::Ended),
        ("Interrupt", Event::Ended),
    ],
    hooks_path: ".codex/hooks.json",
    mcp_path: Some(".codex/config.toml"),
    // Codex reads hooks only from hooks.json and config.toml, both owned above.
    settings_paths: &[],
    prefix_rules_path: Some(".codex/rules/shield.rules"),
    approval_notes: false,
    needs_default_mode: true,
    approval_action: "Codex cannot prompt here. Revised requests are evaluated again; policy_propose can prepare a narrow rule for review.",
};
impl AgentAdapter for Codex {
    fn accepts_unpinned_hook_events(&self) -> bool {
        true
    }
    fn historical_hook_profiles(&self) -> &'static [&'static [&'static str]] {
        &[
            &["PreToolUse", "PostToolUse"],
            &["PreToolUse", "PermissionRequest", "PostToolUse"],
        ]
    }
    fn discover_mcp(
        &self,
        root: &Path,
        cwd: &Path,
    ) -> Result<Option<super::mcp_scopes::Observation>, Error> {
        mcp_scopes::discover(root, cwd).map(Some)
    }
    fn supports_published_permissions(&self) -> bool {
        true
    }
    fn supports_published_hooks(&self) -> bool {
        true
    }
    fn check_mcp_scopes(&self, root: &Path, cwd: &Path, alias: &str) -> Result<(), Error> {
        mcp_scopes::check(root, cwd, alias)
    }
    fn merge_connections(
        &self,
        source: &str,
        previous: &Value,
        desired: &std::collections::BTreeMap<String, crate::mcp_connections::Transport>,
    ) -> Result<super::SettingsUpdate, Error> {
        connections::merge(source, previous, desired)
    }
    fn portable_mcp_launcher(&self) -> bool {
        true
    }
    fn connection(
        &self,
        source: &str,
        alias: &str,
    ) -> Result<Option<crate::mcp_connections::Transport>, Error> {
        setup::connection(source, alias)
    }
    fn is_installed(&self, search_path: &[std::path::PathBuf]) -> bool {
        super::detection::on_path("codex", search_path)
    }
    fn review(&self) -> &'static dyn crate::agents::review::ReviewAdapter {
        &Codex
    }
    fn working_file_categories(&self) -> &'static [&'static str] {
        &["temporary", "skills", "runtime_assets"]
    }
    /// Codex's hook `cwd` can name the local tool target on current hosts.
    fn session_dir(
        &self,
        host: &Value,
        _env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<std::path::PathBuf> {
        host["cwd"]
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
    }
    fn working_files(&self, _: &Value, project: &Path) -> crate::location::WorkingFiles {
        let config = super::working_files::configuration("CODEX_HOME", ".codex");
        let mut scope = super::working_files::temporary(config.as_deref());
        let mut candidates = vec![
            (project.to_path_buf(), ".codex/skills"),
            (project.to_path_buf(), ".agents/skills"),
        ];
        if let Some(config) = config {
            candidates.push((config.clone(), "skills"));
            // Installed plugins' skills and files are readable, never writable.
            scope.read.extend(
                super::working_files::skill_directories([(config, "plugins/cache")])
                    .into_iter()
                    .filter(|path| path.is_dir()),
            );
        }
        candidates.extend(
            scope
                .home
                .as_ref()
                .map(|home| (home.clone(), ".agents/skills")),
        );
        #[cfg(unix)]
        candidates.push((std::path::PathBuf::from("/etc/codex"), "skills"));
        scope
            .skills
            .extend(super::working_files::skill_directories(candidates));
        scope
    }
    fn spec(&self) -> &'static AgentSpec {
        &SPEC
    }
    fn approval(&self, event: Event) -> NativeApproval {
        if event == Event::Permission {
            NativeApproval::ExistingPrompt
        } else {
            NativeApproval::Fallback
        }
    }
    fn request_for_project<'a>(
        &self,
        host: &'a Value,
        event: Event,
        project: &Path,
    ) -> Option<Request<'a>> {
        let mut request = self.request_for_event(host, event)?;
        if !event.post() && request.tool == "Bash" && crate::review::uses_explicit_policy(project) {
            request.context_complete = match host.get("tool_target_is_remote") {
                Some(Value::Bool(false)) => true,
                None => request.input.get("workdir").is_some(),
                _ => false,
            };
            if host["tool_target_is_remote"] == true {
                request.operation.as_mut()?["dialect"] = json!("unsupported");
            }
        }
        Some(request)
    }
    fn request<'a>(&self, host: &'a Value) -> Option<Request<'a>> {
        let mut r = envelope(host, self)?;
        let tool = text(&host["tool_name"], 128)?;
        if SESSION_TOOLS.contains(&tool) {
            return Some(r);
        }
        // Reading or interrupting a command that already ran with approval.
        if tool == "write_stdin" && signal_only(host) {
            r.harmless = true;
            return Some(r);
        }
        if tool == "Bash" && r.event == Event::Permission {
            r.context_complete = host["tool_input"].get("workdir").is_some();
        }
        if tool == "Bash"
            && let Some(w) = host["tool_input"].get("workdir")
        {
            r.cwd = text(w, 4096)?.into();
            Path::new(r.cwd.as_ref()).is_absolute().then_some(())?;
        }
        // Encoded MCP calls always require a valid mapping. An invalid MCP
        // namespace must not become an unknown internal tool and bypass policy.
        if tool.starts_with("mcp__") {
            host["tool_input"].as_object()?;
            if tool
                .strip_prefix("mcp__shield__")
                .is_some_and(crate::review::mcp::is_tool)
            {
                return Some(r);
            }
            r.operation = Some(super::mcp_operation(tool, &host["tool_input"])?);
            return Some(r);
        }
        // Shared native dispatch leaves unmodeled internal tools to the host.
        r.operation = Some(operation(host)?);
        Some(r)
    }
    fn reply(&self, event: Event, r: &Reply) -> Value {
        if event == Event::Permission {
            return match r.decision {
                Decision::Ask => json!({}),
                Decision::Allow => {
                    json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}})
                }
                Decision::Deny => {
                    json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":r.reason}}})
                }
            };
        }
        if r.decision == Decision::Allow {
            let mut value = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse"}});
            // The agent context carries what the agent needs next, such as the
            // conversation reference that session tools require.
            let context = [Some(r.reason.as_str()), r.agent_context.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !context.is_empty() {
                value["hookSpecificOutput"]["additionalContext"] = json!(context);
            }
            value
        } else {
            let mut value = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":r.reason}});
            if let Some(context) = &r.agent_context {
                value["hookSpecificOutput"]["additionalContext"] = json!(context);
            }
            if r.decision == Decision::Ask {
                // Offered only when the hook added the in-session approval route.
                let offer = if r.reason.ends_with(super::hook::OFFER) {
                    super::hook::OFFER
                } else {
                    ""
                };
                value["hookSpecificOutput"]["permissionDecisionReason"] = json!(format!(
                    "Shield: approval required. Codex cannot request approval here.{offer}"
                ));
                let context = r
                    .agent_context
                    .as_deref()
                    .filter(|context| !context.is_empty())
                    .map_or_else(
                        || r.reason.clone(),
                        |context| format!("{}\n{context}", r.reason),
                    );
                value["hookSpecificOutput"]["additionalContext"] = json!(context);
            }
            value
        }
    }
    fn completion(&self, _: &str, _: Option<&str>) -> Value {
        json!({})
    }
    fn hook_group(&self, command: &str) -> Value {
        json!({"matcher":".*","hooks":[{"type":"command","command":command,"timeout":10,"statusMessage":"Shield project enforcement"}]})
    }
    fn mcp_entry(&self, binary: &Path, root: &Path, approved: &[String]) -> String {
        setup::mcp(binary, root, approved)
    }
    fn has_mcp_entry(&self, source: &str) -> Result<bool, Error> {
        setup::has_mcp_entry(source)
    }
    fn prefix_rules(
        &self,
        prefixes: &[crate::policy::rules::agent_outputs::CodexPrefix],
    ) -> Option<String> {
        setup::prefix_rules(prefixes)
    }
    fn owns_prefix_rules(&self, source: &str) -> bool {
        source.starts_with(setup::PREFIX_RULES_HEADER)
    }
    fn same_prefix_rules(&self, existing: Option<&str>, rendered: Option<&str>) -> bool {
        setup::same_prefix_rules(existing, rendered)
    }
    fn capture_hooks(
        &self,
        source: Option<&str>,
        expected: &super::setup::HookGroups,
    ) -> Result<super::setup::HookGroups, Error> {
        super::setup::capture(source, expected)
    }
    fn merge_hooks(
        &self,
        source: Option<&str>,
        previous: &super::setup::HookGroups,
        desired: &super::setup::HookGroups,
    ) -> Result<String, Error> {
        super::setup::merge(source, previous, desired)
    }
    fn merge_mcp(
        &self,
        before: Option<&str>,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<String, Error> {
        setup::merge_mcp(before, old, new)
    }
    fn repair_hooks(
        &self,
        source: Option<&str>,
        desired: &super::setup::HookGroups,
    ) -> Result<String, Error> {
        super::setup::repair(source, desired)
    }
    fn migrate_hooks(
        &self,
        source: &str,
        permitted: &super::setup::PortableHookGroups,
        desired: &super::setup::HookGroups,
    ) -> Result<Option<String>, Error> {
        super::setup::migrate(source, permitted, desired).map(Some)
    }
    fn portable_mcp_entry(
        &self,
        source: &str,
        binary: &Path,
        roots: &[&Path],
    ) -> Result<Option<String>, Error> {
        setup::portable_mcp(source, binary, roots).map(Some)
    }
    fn repair_mcp(&self, before: Option<&str>, desired: Option<&str>) -> Result<String, Error> {
        setup::repair_mcp(before, desired)
    }
    fn diagnose_published_hooks(
        &self,
        hooks: Option<&str>,
        expected: &super::setup::HookGroups,
        extra: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        super::setup::diagnose(hooks, expected, diagnostics)?;
        setup::diagnose_hook_loading(extra, diagnostics)
    }
    fn diagnose(
        &self,
        hooks: Option<&str>,
        owned: &super::setup::HookGroups,
        extra: Option<&str>,
        d: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        super::setup::diagnose(hooks, owned, d)?;
        setup::diagnose(extra, d)
    }
}
/// Native local function tools that act only within the Codex session:
/// planning, questions and permission requests the user answers, tool search,
/// timing and context, subagents and MCP resource listing. Other unmodeled
/// internal tools also defer to the host through the operation mapping below.
/// A subagent's own tool calls reach the hook separately.
const SESSION_TOOLS: &[&str] = &[
    "close_agent",
    "current_time",
    "clocksleep",
    "followup_task",
    "get_context_remaining",
    "interrupt_agent",
    "list_agents",
    "list_available_plugins_to_install",
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "new_context_window",
    "request_permissions",
    "request_user_input",
    "request_user_input_async",
    "resume_agent",
    "send_input",
    "send_message",
    "sleep",
    "spawn_agent",
    "tool_search",
    "update_plan",
    "wait_agent",
    "wait_for_environment",
];

/// Input to an already running command that only reads its output (none) or
/// interrupts or ends it (Ctrl-C, Ctrl-D). Typed text could run commands in an
/// interactive program, so other input retains the host's permission prompt.
fn signal_only(host: &Value) -> bool {
    host["tool_input"]["chars"]
        .as_str()
        .is_some_and(|chars| chars.chars().all(|c| matches!(c, '\u{3}' | '\u{4}')))
}

fn operation(host: &Value) -> Option<Value> {
    let tool = text(&host["tool_name"], 128)?;
    let input = host["tool_input"].as_object()?;
    match tool {
        // Codex reads the image file itself, so the read is decided by its path.
        "view_image" => {
            if input
                .keys()
                .any(|k| !["path", "detail", "environment_id"].contains(&k.as_str()))
            {
                return None;
            }
            // A named environment resolves the path against its own cwd and
            // filesystem, which may be remote; only the primary one is modeled.
            if !input.get("environment_id").is_none_or(Value::is_null) {
                return Some(json!({"kind":"unsupported","name":tool}));
            }
            let path = text(&input["path"], 4096)?;
            Some(
                json!({"kind":"file","action":"read","path":absolute(path, host)?,"recursive":false}),
            )
        }
        "Bash" => {
            if input.keys().any(|k| {
                ![
                    "command",
                    "description",
                    "timeout_ms",
                    "workdir",
                    "yield_time_ms",
                    "max_output_tokens",
                    "shell",
                    "login",
                    "tty",
                    "sandbox_permissions",
                    "justification",
                    "prefix_rule",
                ]
                .contains(&k.as_str())
            }) {
                return None;
            }
            let source = text(&input["command"], 65_536)?;
            // The native Windows default is PowerShell. Its aliases, quoting
            // and operators cannot be interpreted using the POSIX grammar.
            // The hook lacks the effective launch environment. Non-login Bash
            // can still run startup code through BASH_ENV.
            let dialect = if input.contains_key("shell") {
                "unsupported"
            } else if cfg!(windows) {
                "powershell"
            } else {
                "posix"
            };
            Some(json!({"kind":"shell","source":source,"dialect":dialect}))
        }
        "apply_patch" => {
            if input.keys().any(|k| k != "command") {
                return None;
            }
            let changes = patch_changes(text(&host["tool_input"]["command"], 1_048_576)?, host)?;
            Some(json!({"kind":"batch","operations":changes}))
        }
        "webrun" => web::operation(&host["tool_input"]),
        _ => Some(json!({"kind":"unsupported","name":tool})),
    }
}
/// The files a Codex patch adds, updates, moves or deletes. Text outside the
/// patch grammar's headers is refused rather than guessed.
fn patch_changes(source: &str, host: &Value) -> Option<Vec<Value>> {
    let lines: Vec<&str> = source.trim().lines().collect();
    let (first, rest) = lines.split_first()?;
    let (last, body) = rest.split_last()?;
    if first.trim_end() != "*** Begin Patch" || last.trim_end() != "*** End Patch" {
        return None;
    }
    let mut changes: Vec<Value> = Vec::new();
    let mut updating = false;
    // Content lines start with a space, + or -; only headers start with ***.
    for header in body.iter().filter_map(|line| line.strip_prefix("*** ")) {
        let header = header.trim_end();
        let (action, path) = if let Some(path) = header.strip_prefix("Add File: ") {
            ("write", path)
        } else if let Some(path) = header.strip_prefix("Update File: ") {
            ("write", path)
        } else if let Some(path) = header.strip_prefix("Delete File: ") {
            ("remove", path)
        } else if let Some(path) = header.strip_prefix("Move to: ") {
            // A moved file leaves its source path.
            if !updating {
                return None;
            }
            changes.last_mut()?["action"] = json!("remove");
            ("write", path)
        } else if header == "End of File" {
            continue;
        } else {
            return None;
        };
        updating = header.starts_with("Update File: ");
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        changes.push(
            json!({"kind":"file","action":action,"path":absolute(path, host)?,"recursive":false}),
        );
    }
    (!changes.is_empty() && changes.len() <= 256).then_some(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_shell_mapping_never_parses_windows_defaults_as_posix() {
        let mut host = json!({"tool_name":"Bash", "tool_input":{"command":"cat report.txt"}});
        let mapped = operation(&host).unwrap();
        assert_eq!(
            mapped["dialect"],
            if cfg!(windows) { "powershell" } else { "posix" }
        );
        for (shell, login) in [
            (json!("powershell.exe"), json!(false)),
            (json!("cmd.exe"), json!(false)),
            (json!("bash.exe"), json!(false)),
            (json!("bash"), json!(false)),
            (json!("./bin/bash"), json!(false)),
            (json!("/bin/bash"), json!(true)),
            (json!("/bin/bash"), Value::Null),
            (json!("/bin/bash"), json!(false)),
            (Value::Null, json!(false)),
        ] {
            host["tool_input"]["shell"] = shell;
            host["tool_input"]["login"] = login;
            assert_eq!(
                operation(&host).unwrap()["dialect"],
                "unsupported",
                "{host}"
            );
        }
    }

    #[test]
    fn codex_ask_preserves_both_the_reason_and_agent_context() {
        let adapter = crate::agents::find("codex").unwrap();
        for context in [None, Some("Acme instructions to propose a narrow change.")] {
            let reply = Reply {
                decision: Decision::Ask,
                reason: "Acme request needs approval.".into(),
                agent_context: context.map(str::to_owned),
            };
            let value = adapter.reply(Event::Before, &reply);
            assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
            let instructions = value["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap();
            assert!(instructions.contains(&reply.reason));
            if let Some(context) = context {
                assert!(instructions.contains(context));
            }
        }
    }

    /// An allowed call still delivers the hook's agent context, such as the
    /// conversation reference that `session_mode_show` and session grants need.
    #[test]
    fn codex_allow_delivers_agent_context() {
        let adapter = crate::agents::find("codex").unwrap();
        let reply = Reply {
            decision: Decision::Allow,
            reason: String::new(),
            agent_context: Some("Shield conversation reference: acme-ref.".into()),
        };
        let value = adapter.reply(Event::Before, &reply);
        assert!(
            value["hookSpecificOutput"]
                .get("permissionDecision")
                .is_none(),
            "{value}"
        );
        assert_eq!(
            value["hookSpecificOutput"]["additionalContext"],
            "Shield conversation reference: acme-ref.",
            "{value}"
        );
    }
    #[test]
    fn explicit_codex_prefix_context_distinguishes_tool_and_session_cwd() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 2\npacks: []\n", &[], None)
                .unwrap();
        crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let mut host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call",
            "session_id":"acme-session","cwd":root.path(),"tool_input":{"command":"gh pr list"}});
        let complete = |host: &Value| {
            Codex
                .request_for_project(host, Event::Before, root.path())
                .unwrap()
                .context_complete
        };
        assert!(!complete(&host));
        host["tool_input"]["workdir"] = json!(root.path());
        assert!(complete(&host));
        host["tool_target_is_remote"] = json!(true);
        assert!(!complete(&host));
        host["tool_input"]
            .as_object_mut()
            .unwrap()
            .remove("workdir");
        host["tool_target_is_remote"] = json!(false);
        assert!(complete(&host));
    }
}
