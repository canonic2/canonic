//! Antigravity CLI native hooks, including pre-1.5.4 payloads.
use super::{AgentAdapter, AgentSpec, Decision, Event, Reply, Request, optional, text};
use crate::{enforcement::protocol::NativeApproval, review::Error};
use serde_json::{Value, json};
use std::path::Path;

mod artifacts;
mod mcp_scopes;
mod setup;
pub(super) struct Antigravity;
const HTTP: super::json_mcp::Http = super::json_mcp::Http {
    key: "serverUrl",
    legacy: Some("url"),
    discriminator: None,
};
/// The project MCP file, relative to each folder Antigravity loads it from.
const MCP_FILE: &str = ".agents/mcp_config.json";
static SPEC: AgentSpec = AgentSpec {
    id: "agy",
    label: "Antigravity CLI",
    events: &[
        ("PreToolUse", Event::Before),
        ("PostToolUse", Event::Completed),
    ],
    hooks_path: ".agents/hooks.json",
    mcp_path: Some(MCP_FILE),
    settings_paths: &[],
    prefix_rules_path: None,
    needs_default_mode: false,
    approval_notes: false,
    approval_action: "Allow this request?",
};

impl AgentAdapter for Antigravity {
    fn portable_mcp_launcher(&self) -> bool {
        true
    }
    fn hook_launch_dir(
        &self,
        raw_root: &Path,
        mut launch: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, &'static str> {
        if raw_root == Path::new(".") && launch.ends_with(".agents") {
            let self_project = crate::layout::discovery_root(&launch);
            let parent_project = launch.parent().is_some_and(crate::layout::discovery_root);
            if self_project && parent_project {
                return Err(
                    "Shield could not determine whether the Antigravity hook belongs to `.agents` or its parent project",
                );
            }
            if !self_project {
                launch.pop();
            }
        }
        Ok(launch)
    }
    fn native_forms_unavailable(&self, version: Option<&str>) -> bool {
        matches!(version, Some("1.5.1" | "v1.0.0"))
    }
    fn supports_published_hooks(&self) -> bool {
        true
    }
    fn published_hook(&self, command: &str) -> Option<Value> {
        Some(json!({"matcher":"*","command":command,"timeout":10,
            "name":"shield-project-enforcement"}))
    }
    fn mcp_session<'a>(&self, metadata: &'a serde_json::Map<String, Value>) -> Option<&'a str> {
        let session = text(metadata.get("antigravity.google/conversation_id")?, 128)?;
        session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            .then_some(session)
    }
    fn review(&self) -> &'static dyn super::review::ReviewAdapter {
        &super::review::FORM
    }
    fn invalid_input_guidance(&self) -> Option<&'static str> {
        Some(
            "Check the tool's required path fields and use an absolute Cwd when selecting a shell directory. Shield cannot infer a reused terminal's working directory. Revise malformed tool arguments; do not propose a broader policy rule to work around missing host context.",
        )
    }
    fn merge_connections(
        &self,
        source: &str,
        previous: &Value,
        desired: &std::collections::BTreeMap<String, crate::mcp_connections::Transport>,
    ) -> Result<super::SettingsUpdate, Error> {
        super::json_mcp::connections(&SPEC, source, previous, desired, HTTP)
    }
    fn connection(
        &self,
        source: &str,
        alias: &str,
    ) -> Result<Option<crate::mcp_connections::Transport>, Error> {
        super::json_mcp::connection(source, alias, HTTP)
    }
    fn discover_mcp(
        &self,
        root: &Path,
        cwd: &Path,
    ) -> Result<Option<super::mcp_scopes::Observation>, Error> {
        mcp_scopes::discover(root, cwd).map(Some)
    }
    fn check_mcp_scopes(&self, root: &Path, cwd: &Path, alias: &str) -> Result<(), Error> {
        super::json_mcp::check_scope(
            &mcp_scopes::user_file()?,
            "the user's Antigravity MCP settings",
            alias,
        )?;
        for parent in super::mcp_scopes::repository_parents(root) {
            super::json_mcp::check_scope(
                &parent.join(MCP_FILE),
                "a parent folder's Antigravity MCP settings",
                alias,
            )?;
        }
        for layer in super::mcp_scopes::project_layers(root, cwd)?.iter().skip(1) {
            super::json_mcp::check_scope(
                &layer.join(MCP_FILE),
                "a nested folder's Antigravity MCP settings",
                alias,
            )?;
        }
        Ok(())
    }
    fn spec(&self) -> &'static AgentSpec {
        &SPEC
    }
    fn is_installed(&self, paths: &[std::path::PathBuf]) -> bool {
        super::detection::on_path("agy", paths)
    }
    fn input_event_for(&self, host: &Value, expected: Event) -> Option<Event> {
        if host.get("hook_event_name").is_some() {
            return None;
        }
        match host.get("hookEventName") {
            Some(value) => self.event(text(value, 128)?),
            None => matches!(expected, Event::Before | Event::Completed).then_some(expected),
        }
    }
    fn request<'a>(&self, host: &'a Value) -> Option<Request<'a>> {
        self.request_for_event(host, Event::Before)
    }
    fn request_for_event<'a>(&self, host: &'a Value, event: Event) -> Option<Request<'a>> {
        if self.input_event_for(host, event) != Some(event) {
            return None;
        }
        let paths = host["workspacePaths"].as_array()?;
        let workspace = absolute(paths.first()?)?;
        if paths.len() > 64 || paths[1..].iter().any(|p| absolute(p).is_none()) {
            return None;
        }
        host["stepIdx"].as_u64()?;
        // Explicit helper keeps absent legacy fields as None while rejecting present malformed values.
        let reported_cwd = optional(host.get("cwd"), absolute).ok()?;
        let tool_call = &host["toolCall"];
        let tool_id = optional(tool_call.get("id"), |v| text(v, 128)).ok()?;
        let input = &tool_call["args"];
        input.as_object()?;
        let tool = text(&tool_call["name"], 128)?;
        let shell = tool == "run_command";
        let (cwd, incomplete_shell) = if shell {
            shell_context(input, workspace, reported_cwd, paths.len() > 1)?
        } else {
            (workspace, false)
        };
        let ambiguous_file = paths.len() > 1
            && matches!(tool, "read_file" | "edit_file" | "write_file")
            && absolute(&input["Path"]).is_none();
        let mcp_call = tool == "call_mcp_tool";
        // Shield observes MCP files of the first workspace only, so another
        // workspace could define the same server alias.
        let partial = incomplete_shell || ambiguous_file || (mcp_call && paths.len() > 1);
        let mcp = if mcp_call {
            let alias = text(&input["ServerName"], 128)?;
            (alias == "shield" || crate::mcp_connections::valid_name(alias)).then_some(())?;
            let name = text(&input["ToolName"], 128)?;
            input["Arguments"].as_object()?;
            Some((alias, name))
        } else {
            None
        };
        let shield_tool = mcp
            .filter(|(alias, name)| *alias == "shield" && crate::review::mcp::is_tool(name))
            .map(|(_, name)| name);
        if mcp.is_some_and(|(alias, _)| alias == "shield") && shield_tool.is_none() {
            return None;
        }
        let operation = if shield_tool.is_some() {
            None
        } else if let Some((alias, name)) = mcp {
            Some(json!({"kind":"mcp","alias":alias,"tool":name,"arguments":input["Arguments"]}))
        } else {
            let operation = operation_at(tool, input, cwd)?.into_operation();
            if partial {
                operation.map(
                    |operation| json!({"kind":"batch","operations":[operation],"unmodeled":true}),
                )
            } else {
                operation
            }
        };
        if event == Event::Completed && host.get("error").is_some_and(|e| !e.is_string()) {
            return None;
        }
        Some(Request {
            event: if event == Event::Completed
                && host["error"].as_str().is_some_and(|s| !s.is_empty())
            {
                Event::Failed
            } else {
                event
            },
            event_name: if event == Event::Before {
                "PreToolUse"
            } else {
                "PostToolUse"
            },
            tool,
            input: if shield_tool.is_some() {
                &input["Arguments"]
            } else {
                input
            },
            tool_id,
            shield_tool,
            session: text(&host["conversationId"], 4096)?,
            cwd: cwd.into(),
            operation,
            approval: self.approval(event),
            context_complete: !partial
                && (shell
                    || paths.len() == 1
                    || input["Cwd"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).is_absolute())
                    || input["Path"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).is_absolute())),
            working_files: None,
            harmless: false,
            session_mode: crate::review::session_modes::Mode::Default,
        })
    }
    fn working_file_categories(&self) -> &'static [&'static str] {
        &[
            "temporary",
            "skills",
            "session_tool_results",
            "runtime_assets",
            "non_temporary_scratch",
        ]
    }
    fn working_files(&self, host: &Value, project: &Path) -> crate::location::WorkingFiles {
        let config = std::env::home_dir().map(|home| home.join(".gemini"));
        let mut scope = super::working_files::temporary(config.as_deref());
        let mut candidates = vec![
            (project.to_path_buf(), ".agents/skills"),
            (project.to_path_buf(), ".agent/skills"),
        ];
        if let Some(config) = config {
            if let Some(root) = artifacts::root(host, project, &config) {
                // The agent keeps its session scratch files here; the host owns the rest.
                scope
                    .session_temp
                    .extend(super::working_files::skill_directories([(
                        root.clone(),
                        "scratch",
                    )]));
                scope.read.push(root);
            }
            scope.read.extend(host_files(&config));
            candidates.extend([
                (config.clone(), "config/skills"),
                (config.clone(), "skills"),
                (config, "antigravity-cli/skills"),
            ]);
        }
        scope
            .skills
            .extend(super::working_files::skill_directories(candidates));
        scope
    }
    fn preview_read_roots(&self, _: &Path, _: &str) -> Vec<std::path::PathBuf> {
        std::env::home_dir()
            .map_or_else(Vec::new, |home| host_files(&home.join(".gemini")).collect())
    }
    fn approval(&self, _: Event) -> NativeApproval {
        NativeApproval::Prompt
    }
    fn reply(&self, _: Event, reply: &Reply) -> Value {
        let reason = [Some(reply.reason.as_str()), reply.agent_context.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        json!({"decision":match reply.decision {Decision::Allow=>"auto_approve",Decision::Ask=>"force_ask",Decision::Deny=>"deny"},"reason":reason})
    }
    fn abstain(&self, event: Event) -> Value {
        if event.post() {
            json!({})
        } else {
            json!({"decision":"allow"})
        }
    }
    fn approves_policy_allow(&self) -> bool {
        true
    }
    fn completion(&self, _: &str, _: Option<&str>) -> Value {
        json!({})
    }
    fn pack_offer_instruction(&self) -> Option<&'static str> {
        None
    }
    fn hook_group(&self, command: &str) -> Value {
        json!({"matcher":"*","hooks":[{"type":"command","command":command,"timeout":10}]})
    }
    fn capture_hooks(
        &self,
        source: Option<&str>,
        expected: &super::setup::HookGroups,
    ) -> Result<super::setup::HookGroups, Error> {
        setup::capture(source, expected)
    }
    fn merge_hooks(
        &self,
        source: Option<&str>,
        old: &super::setup::HookGroups,
        new: &super::setup::HookGroups,
    ) -> Result<String, Error> {
        setup::merge(source, old, new)
    }
    fn mcp_entry(&self, _binary: &Path, root: &Path, _: &[String]) -> String {
        super::setup::stdio_mcp_entry(root, SPEC.id)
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
        super::setup::portable_json_mcp(source, SPEC.id, &[], binary, roots).map(Some)
    }
    fn has_mcp_entry(&self, source: &str) -> Result<bool, Error> {
        super::json_mcp::present(source)
    }
    fn merge_mcp(
        &self,
        source: Option<&str>,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<String, Error> {
        super::json_mcp::merge(source, old, new)
    }
    fn diagnose(
        &self,
        source: Option<&str>,
        owned: &super::setup::HookGroups,
        _: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        setup::diagnose(source, owned, diagnostics)
    }
}

/// Folders Antigravity maintains and tells the agent to read: each MCP tool's
/// schema and the skills shipped with the CLI.
fn host_files(config: &Path) -> impl Iterator<Item = std::path::PathBuf> {
    ["antigravity-cli/mcp", "antigravity-cli/builtin/skills"]
        .into_iter()
        .filter_map(move |folder| super::working_files::existing_directory(config.into(), folder))
}

fn shell_context<'a>(
    input: &'a Value,
    workspace: &'a str,
    reported_cwd: Option<&'a str>,
    multi_workspace: bool,
) -> Option<(&'a str, bool)> {
    let explicit_cwd = input.get("Cwd");
    let cwd = match explicit_cwd {
        Some(value) => absolute(value)?,
        None => reported_cwd.unwrap_or(workspace),
    };
    // Policy decides the command's effects, so leaving Antigravity's sandbox
    // changes nothing it models; only a malformed flag is refused.
    input
        .get("BypassSandbox")
        .map_or(Some(false), Value::as_bool)?;
    Some((
        cwd,
        input.get("RequestedTerminalID").is_some() || (explicit_cwd.is_none() && multi_workspace),
    ))
}

fn absolute(value: &Value) -> Option<&str> {
    let value = text(value, 4096)?;
    Path::new(value).is_absolute().then_some(value)
}

#[cfg(test)]
fn operation(tool: &str, input: &Value) -> Option<super::ToolMapping> {
    operation_at(tool, input, "")
}
fn operation_at(tool: &str, input: &Value, base: &str) -> Option<super::ToolMapping> {
    let file = |key, write, recursive| {
        Some(super::ToolMapping::Operation(
            json!({"kind":"file","action":if write {"write"} else {"read"},"path":absolute(&input[key])?,"recursive":recursive}),
        ))
    };
    match tool {
        "run_command" => Some(super::ToolMapping::Operation(
            json!({"kind":"shell","source":text(&input["CommandLine"],65536)?,"dialect":"bash"}),
        )),
        "read_file" | "edit_file" | "write_file" => {
            let value = text(&input["Path"], 4096)?;
            let path = if Path::new(value).is_absolute() {
                Path::new(value).to_path_buf()
            } else {
                if !Path::new(base).is_absolute() {
                    return None;
                }
                Path::new(base).join(value)
            };
            Some(super::ToolMapping::Operation(
                json!({"kind":"file","action":if tool=="read_file" {"read"} else {"write"},"path":path,"recursive":false}),
            ))
        }
        "view_file" | "view_file_outline" => file("AbsolutePath", false, false),
        "view_code_item" => file("File", false, false),
        // Input to an existing terminal can execute code in an unknown shell/cwd.
        "send_command_input" => None,
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
            file("TargetFile", true, false)
        }
        "list_dir" => file("DirectoryPath", false, true),
        "grep_search" => file("SearchPath", false, true),
        // Name search patterns can traverse outside SearchDirectory; reject that
        // ambiguity rather than authorizing just the starting tree.
        "find_by_name" => {
            let pattern = text(&input["Pattern"], 4096)?;
            if Path::new(pattern).is_absolute() || pattern.split(['/', '\\']).any(|p| p == "..") {
                return None;
            }
            file("SearchDirectory", false, true)
        }
        "search_web" => Some(super::ToolMapping::Operation(
            json!({"kind":"web","action":"search","query":text(&input["query"],8192)?,"url":null}),
        )),
        "read_url_content" => Some(super::ToolMapping::Operation(
            json!({"kind":"web","action":"fetch","query":null,"url":text(&input["Url"],8192)?}),
        )),
        _ if tool.starts_with("mcp_") => None,
        _ => Some(super::ToolMapping::Unmapped),
    }
}

#[cfg(test)]
mod tests;
