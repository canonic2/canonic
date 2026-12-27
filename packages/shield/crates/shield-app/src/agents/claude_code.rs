//! Vendor native-hook formats, tool normalization and setup configuration.
use super::{AgentAdapter, AgentSpec, Decision, Event, Reply, Request, absolute, envelope, text};
use crate::{enforcement::protocol::NativeApproval, review::Error};
use serde_json::{Value, json};
use std::path::Path;

mod artifacts;
mod connections;
mod mcp_scopes;
pub(crate) mod permissions;
mod review;
mod setup;

pub(super) struct ClaudeCode;
static SPEC: AgentSpec = AgentSpec {
    id: "claude",
    label: "Claude Code",
    events: &[
        ("PreToolUse", Event::Before),
        ("PostToolUse", Event::Completed),
        ("PostToolUseFailure", Event::Failed),
        ("Stop", Event::Ended),
        ("SessionEnd", Event::Ended),
    ],
    hooks_path: ".claude/settings.local.json",
    mcp_path: None,
    // Shared project settings can set `disableAllHooks` or replace hooks.
    settings_paths: &[".claude/settings.json"],
    prefix_rules_path: None,
    needs_default_mode: false,
    approval_notes: true,
    approval_action: "Allow this request?",
};
impl AgentAdapter for ClaudeCode {
    fn accepts_unpinned_hook_events(&self) -> bool {
        true
    }
    fn historical_hook_profiles(&self) -> &'static [&'static [&'static str]] {
        &[&["PreToolUse", "PostToolUse", "PostToolUseFailure"]]
    }
    fn allow_reason(&self, _: super::AllowNotice) -> &'static str {
        ""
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
    fn connection_settings(
        &self,
        source: &str,
        previous: &Value,
        aliases: &[String],
    ) -> Result<super::SettingsUpdate, Error> {
        connections::settings(source, previous, aliases)
    }
    fn connection(
        &self,
        source: &str,
        alias: &str,
    ) -> Result<Option<crate::mcp_connections::Transport>, Error> {
        let document = crate::json::parse(source.as_bytes())
            .map_err(|_| Error::Invalid("invalid MCP JSON"))?;
        super::unambiguous_mcp_alias(
            "claude",
            alias,
            document["mcpServers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, _)| key.as_str()),
        )?;
        let Some(entry) = document.get("mcpServers").and_then(|s| s.get(alias)) else {
            return Ok(None);
        };
        connections::decode(entry).map(Some)
    }
    fn is_installed(&self, search_path: &[std::path::PathBuf]) -> bool {
        super::detection::on_path("claude", search_path)
    }
    fn review(&self) -> &'static dyn crate::agents::review::ReviewAdapter {
        &ClaudeCode
    }
    fn working_file_categories(&self) -> &'static [&'static str] {
        &["temporary", "session_tool_results", "skills", "memory"]
    }
    fn approved_folder_recovery(&self, folder: &str, posix: bool) -> String {
        if posix {
            format!(
                "Claude Code does not keep a standalone `cd` outside its working directories; run `cd '{folder}' && ...` in the same call, use a declared directory option, or ask the user to add the folder with `/add-dir` and then run with that folder as the working directory, so Shield decides it like a project command."
            )
        } else {
            "Ask the user to add the folder with `/add-dir` and run with that folder as the working directory, or use a declared directory option, so Shield decides it like a project command."
                .to_owned()
        }
    }
    /// Claude gives hooks the folder whose settings it loaded; the hook
    /// input's `cwd` instead follows the agent's `cd`.
    fn session_dir(
        &self,
        _host: &Value,
        env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<std::path::PathBuf> {
        env("CLAUDE_PROJECT_DIR")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
    }
    fn working_files(&self, host: &Value, project: &Path) -> crate::location::WorkingFiles {
        let config = super::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude");
        let mut scope = super::working_files::temporary(config.as_deref());
        let mut candidates = vec![(project.to_path_buf(), ".claude/skills")];
        candidates.extend(config.as_ref().map(|config| (config.clone(), "skills")));
        scope
            .skills
            .extend(super::working_files::skill_directories(candidates));
        if let Some(config) = config {
            scope.skills.extend(artifacts::memory(project, &config));
            let started = self.session_dir(host, &|name| std::env::var_os(name));
            let session = artifacts::session_folder(project, started);
            scope.read.extend(artifacts::root(host, &session, &config));
        }
        scope
    }
    fn preview_read_roots(&self, project: &Path, request: &str) -> Vec<std::path::PathBuf> {
        super::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude").map_or_else(
            Vec::new,
            |config| {
                let started = self.session_dir(&Value::Null, &|name| std::env::var_os(name));
                let session = artifacts::session_folder(project, started);
                artifacts::named_roots(&session, &config, request)
            },
        )
    }
    fn spec(&self) -> &'static AgentSpec {
        &SPEC
    }
    fn approval(&self, _: Event) -> NativeApproval {
        NativeApproval::Prompt
    }
    fn request<'a>(&self, host: &'a Value) -> Option<Request<'a>> {
        let mut r = envelope(host, self)?;
        if r.event == Event::Before && host["permission_mode"].as_str() == Some("auto") {
            r.approval = NativeApproval::ShieldReview;
        }
        let tool = text(&host["tool_name"], 128)?;
        if SESSION_TOOLS.contains(&tool) {
            return Some(r);
        }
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
        r.operation = Some(operation(host)?);
        Some(r)
    }
    fn reply(&self, _: Event, r: &Reply) -> Value {
        let d = match r.decision {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        };
        let mut value = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":d,"permissionDecisionReason":r.spoken()}});
        if let Some(context) = &r.agent_context
            && !context.trim().is_empty()
        {
            value["hookSpecificOutput"]["additionalContext"] = json!(context);
        }
        if r.decision == Decision::Allow {
            value["hookSpecificOutput"]["permissionDecisionReason"] = json!("Shield: allowed.");
            let context = [Some(r.reason.as_str()), r.agent_context.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !context.is_empty() {
                value["hookSpecificOutput"]["additionalContext"] = json!(context);
            }
        }
        value
    }
    fn completion(&self, event: &str, note: Option<&str>) -> Value {
        note.map_or_else(
            || json!({}),
            |n| json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":n}}),
        )
    }
    fn hook_group(&self, command: &str) -> Value {
        json!({"matcher":".*","hooks":[{"type":"command","command":command,"timeout":10,"statusMessage":"Shield project enforcement"}]})
    }
    #[cfg(windows)]
    fn direct_hook_group(&self, _binary: &Path, _root: &Path, event: &str) -> Option<Value> {
        Some(
            json!({"matcher":".*","hooks":[{"type":"command","command":"shield",
            "args":["__internal","native-hook","--project",".","--agent",SPEC.id,"--event",event],
            "onFailure":"block","timeout":10,"statusMessage":"Shield project enforcement"}]}),
        )
    }
    fn mcp_entry(&self, _binary: &Path, root: &Path, _approved: &[String]) -> String {
        super::setup::stdio_mcp_entry(root, SPEC.id)
    }
    fn has_mcp_entry(&self, source: &str) -> Result<bool, Error> {
        let config = crate::json::parse(source.as_bytes())
            .map_err(|_| Error::Invalid("invalid MCP configuration JSON"))?;
        if !config.is_object() || config.get("mcpServers").is_some_and(|v| !v.is_object()) {
            return Err(Error::Invalid("invalid MCP configuration shape"));
        }
        Ok(config["mcpServers"]
            .as_object()
            .is_some_and(|servers| servers.contains_key("shield")))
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
        super::setup::portable_json_mcp(source, SPEC.id, &["claude-code"], binary, roots).map(Some)
    }
    fn merge_mcp(
        &self,
        before: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<String, Error> {
        Ok(before.unwrap_or_default().into())
    }
    fn merge_settings(
        &self,
        source: Option<&str>,
        owned: Option<&Value>,
        approved: Option<&[String]>,
    ) -> Result<super::SettingsUpdate, Error> {
        setup::merge(source, owned, approved)
    }
    fn diagnose_published_hooks(
        &self,
        hooks: Option<&str>,
        expected: &super::setup::HookGroups,
        _: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        let config = super::setup::diagnose(hooks, expected, diagnostics)?;
        if config["disableAllHooks"] == true {
            diagnostics.push("native hooks are disabled in project settings");
        }
        Ok(())
    }
    fn diagnose(
        &self,
        hooks: Option<&str>,
        owned: &super::setup::HookGroups,
        _: Option<&str>,
        d: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        let config = super::setup::diagnose(hooks, owned, d)?;
        setup::diagnose(&config, d);
        if config["disableAllHooks"] == true {
            d.push("native hooks are disabled in project settings");
        }
        Ok(())
    }
}
/// Native tools that act only within the Claude Code session: planning, task
/// lists, scheduling, questions, subagents, agent listing, background task
/// control and MCP resource listing. Other unmodeled internal tools also retain
/// host permissions through shared native dispatch. A local subagent's or
/// scheduled prompt's own tool calls reach the hook separately.
const SESSION_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "CronCreate",
    "CronDelete",
    "CronList",
    "EndConversation",
    "EnterPlanMode",
    "ExitPlanMode",
    "ListAgents",
    "ListMcpResourcesTool",
    "ReportFindings",
    "ScheduleWakeup",
    "SendFeedback",
    "Skill",
    "SubagentHandback",
    "Task",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskOutput",
    "TaskStop",
    "TaskUpdate",
    "TodoWrite",
    "ToolSearch",
    "WaitForMcpServers",
    "Workflow",
];

fn operation(host: &Value) -> Option<Value> {
    let tool = text(&host["tool_name"], 128)?;
    let input = host["tool_input"].as_object()?;
    match tool {
        // A command watch runs its command like Bash; other watches defer.
        "Monitor" if input.contains_key("command") => {
            if input
                .keys()
                .any(|k| !["command", "description", "timeout_ms"].contains(&k.as_str()))
            {
                return None;
            }
            let source = text(&input["command"], 65_536)?;
            Some(json!({"kind":"shell","source":source,"dialect":"bash"}))
        }
        "Bash" | "PowerShell" => {
            if input.keys().any(|k| {
                ![
                    "command",
                    "description",
                    "timeout",
                    "run_in_background",
                    "dangerouslyDisableSandbox",
                ]
                .contains(&k.as_str())
            }) {
                return None;
            }
            let source = text(&input["command"], 65_536)?;
            let dialect = if tool == "PowerShell" {
                "powershell"
            } else {
                "bash"
            };
            Some(json!({"kind":"shell","source":source,"dialect":dialect}))
        }
        "Read" => {
            if input.iter().any(|(key, value)| match key.as_str() {
                "file_path" | "offset" | "limit" => false,
                "allow_large" => !value.is_boolean(),
                "pages" => text(value, 4096).is_none(),
                _ => true,
            }) {
                return None;
            }
            // Claude reads the file itself, so any file type is decided by its path.
            let path = text(&host["tool_input"]["file_path"], 4096)?;
            Some(
                json!({"kind":"file","action":"read","path":absolute(path, host)?,"recursive":false}),
            )
        }
        // Claude file tools are decided by the file they change or the tree they read.
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            let key = if tool == "NotebookEdit" {
                "notebook_path"
            } else {
                "file_path"
            };
            let path = text(&host["tool_input"][key], 4096)?;
            Some(
                json!({"kind":"file","action":"write","path":absolute(path, host)?,"recursive":false}),
            )
        }
        "Glob" | "Grep" => {
            let path = match host["tool_input"].get("path") {
                Some(value) => text(value, 4096)?,
                None => text(&host["cwd"], 4096)?,
            };
            // Glob lists names matching its pattern; Grep reads the contents of
            // the files its glob and type select.
            let selection = |key: &str| match input.get(key) {
                Some(value) => text(value, 4096).map(|s| vec![s.to_owned()]),
                None => Some(vec![]),
            };
            let search = if tool == "Glob" {
                json!({"names_only":true,"globs":selection("pattern")?,"types":[]})
            } else {
                json!({"names_only":false,"globs":selection("glob")?,"types":selection("type")?})
            };
            Some(
                json!({"kind":"file","action":"read","path":absolute(path, host)?,"recursive":true,"search":search}),
            )
        }
        // Domain filters and search mode leave the query subject to web policy.
        "WebSearch" => {
            if input.iter().any(|(key, value)| match key.as_str() {
                "query" | "allowed_domains" | "blocked_domains" => false,
                "mode" => !matches!(value.as_str(), Some("standard" | "extended")),
                _ => true,
            }) {
                return None;
            }
            let query = text(input.get("query")?, 8192)?;
            Some(json!({"kind":"web","action":"search","query":query,"url":null}))
        }
        "WebFetch" => web_fetch(input),
        _ => Some(json!({"kind":"unsupported","name":tool})),
    }
}

fn web_fetch(input: &serde_json::Map<String, Value>) -> Option<Value> {
    if input.iter().any(|(key, value)| match key.as_str() {
        "url" | "prompt" => false,
        "offset" => !value.is_u64(),
        _ => true,
    }) {
        return None;
    }
    let url = text(input.get("url")?, 8192)?;
    Some(json!({"kind":"web","action":"fetch","query":null,"url":url}))
}
