//! `OpenCode`'s owned plugin transport. One plugin file serves versions 1 and 2;
//! the envelope names version 2, whose tools and approvals differ.
use super::{AgentAdapter, AgentSpec, Decision, Event, Reply, Request, text};
use crate::{enforcement::protocol::NativeApproval, review::Error};
use serde_json::{Value, json};
use std::path::Path;

mod setup;
#[cfg(test)]
mod tests;
mod tools;
pub(crate) use setup::{earlier as earlier_plugin, generated as generated_plugin};

pub(super) struct OpenCode;

#[derive(Clone, Copy)]
enum Version {
    One,
    Two,
}
impl Version {
    const fn shell(self) -> &'static str {
        match self {
            Self::One => "bash",
            Self::Two => "shell",
        }
    }
}
static SPEC: AgentSpec = AgentSpec {
    id: "opencode",
    label: "OpenCode",
    events: &[
        ("tool.execute.before", Event::Before),
        ("tool.execute.after", Event::Completed),
    ],
    hooks_path: ".opencode/plugins/shield.js",
    mcp_path: Some("opencode.json"),
    settings_paths: &[
        "opencode.jsonc",
        ".opencode/opencode.json",
        ".opencode/opencode.jsonc",
    ],
    prefix_rules_path: None,
    needs_default_mode: true,
    approval_notes: false,
    approval_action: "OpenCode 1 cannot prompt from its tool hook. policy_propose can prepare a narrow rule for review.",
};

impl AgentAdapter for OpenCode {
    fn spec(&self) -> &'static AgentSpec {
        &SPEC
    }
    fn initial_legacy_default_mode(&self) -> crate::review::integrations::DefaultMode {
        crate::review::integrations::DefaultMode::DenyAsks
    }
    fn request<'a>(&self, host: &'a Value) -> Option<Request<'a>> {
        if host["protocol_version"] != 1 {
            return None;
        }
        let event_name = text(&host["hook_event_name"], 128)?;
        let event = self.event(event_name)?;
        let tool = text(&host["tool"], 256)?;
        let input = &host["arguments"];
        input.as_object()?;
        let base = text(&host["cwd"], 4096)?;
        Path::new(base).is_absolute().then_some(())?;
        let version = match host.get("host_version") {
            None => Version::One,
            Some(version) if *version == 2 => Version::Two,
            Some(_) => return None,
        };
        let shell_tool = version.shell();
        let cwd = if tool == shell_tool {
            match input.get("workdir") {
                None => base.to_owned(),
                Some(value) if matches!(version, Version::Two) => tools::path_v2(value, base)?,
                Some(value) => {
                    let path = Path::new(text(value, 4096)?);
                    if path.is_absolute() {
                        path.to_str()?.into()
                    } else {
                        Path::new(base).join(path).to_str()?.into()
                    }
                }
            }
        } else {
            base.to_owned()
        };
        let shell = host.get("shell").and_then(Value::as_str);
        // Version 2 names the MCP server separately from the encoded tool name.
        let mcp = match host.get("mcp") {
            Some(mcp) => Some((text(&mcp["alias"], 128)?, text(&mcp["tool"], 256)?)),
            None => None,
        };
        let shield_tool = match version {
            Version::One => tool.strip_prefix("shield_"),
            Version::Two => mcp
                .filter(|(alias, _)| *alias == "shield")
                .map(|(_, name)| name),
        }
        .filter(|name| crate::review::mcp::is_tool(name));
        let operation = match (version, mcp) {
            _ if shield_tool.is_some() => None,
            (Version::One, _) => Some(tools::operation(tool, input, &cwd, shell)?),
            (Version::Two, Some(("shield", _))) => return None,
            (Version::Two, Some((alias, name))) => {
                Some(json!({"kind":"mcp","alias":alias,"tool":name,"arguments":input}))
            }
            (Version::Two, None) if tools::known_v2(tool) => {
                Some(tools::operation_v2(tool, input, &cwd, shell)?)
            }
            // The plugin decides other host tools from what they report to the
            // permission hook, and a subagent's own calls arrive separately.
            (Version::Two, None) => None,
        };
        let event = if event == Event::Completed && host["failed"] == true {
            Event::Failed
        } else {
            event
        };
        Some(Request {
            event,
            event_name,
            tool,
            input,
            tool_id: Some(text(&host["callID"], 4096)?),
            shield_tool,
            session: text(&host["sessionID"], 4096)?,
            cwd: cwd.into(),
            operation,
            approval: match version {
                Version::One => self.approval(event),
                Version::Two => NativeApproval::Prompt,
            },
            // Mutable plugin configuration and shell startup files do not
            // establish the actual launch cwd, dialect or command resolution.
            // OpenCode merges MCP servers from several files, so a project
            // entry does not establish which server a call reaches.
            context_complete: tool != shell_tool && mcp.is_none(),
            working_files: None,
            harmless: false,
            session_mode: crate::review::session_modes::Mode::Default,
        })
    }
    fn working_file_categories(&self) -> &'static [&'static str] {
        &["temporary"]
    }
    fn working_files(&self, _: &Value, _: &Path) -> crate::location::WorkingFiles {
        super::working_files::temporary(None)
    }
    fn approval(&self, _: Event) -> NativeApproval {
        NativeApproval::Fallback
    }
    fn reply(&self, event: Event, reply: &Reply) -> Value {
        let reason = reply.agent_context.as_ref().map_or_else(
            || reply.reason.clone(),
            |context| format!("{}\n{context}", reply.reason),
        );
        json!({"protocol_version":1,"event":if event==Event::Before {"tool.execute.before"}else{"tool.execute.after"},"decision":match reply.decision {Decision::Allow=>"allow",Decision::Ask=>"ask",Decision::Deny=>"deny"},"reason":reason})
    }
    fn completion(&self, _: &str, note: Option<&str>) -> Value {
        json!({"protocol_version":1,"event":"tool.execute.after","decision":"observed","reason":note.unwrap_or_default()})
    }
    fn hook_group(&self, _: &str) -> Value {
        json!({"protocol_version":1,"source":setup::plugin()})
    }
    fn supports_published_hooks(&self) -> bool {
        true
    }
    fn published_hook(&self, _: &str) -> Option<Value> {
        Some(
            json!({"plugin":{"adapter":"shield-opencode-v2","sha256":setup::digest(&setup::plugin())}}),
        )
    }
    fn direct_hook_group(&self, _: &Path, _: &Path, _: &str) -> Option<Value> {
        Some(self.hook_group(""))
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
    fn mcp_entry(&self, _: &Path, root: &Path, _: &[String]) -> String {
        super::setup::stdio_mcp_entry(root, SPEC.id)
    }
    fn has_mcp_entry(&self, source: &str) -> Result<bool, Error> {
        setup::has_mcp(source)
    }
    fn borrow_mcp_entry(
        &self,
        source: &str,
        binary: &Path,
        root: &Path,
    ) -> Result<Option<String>, Error> {
        setup::borrow_mcp(source, binary, root)
    }
    fn merge_mcp(
        &self,
        source: Option<&str>,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<String, Error> {
        setup::merge_mcp(source, old, new)
    }
    fn diagnose(
        &self,
        source: Option<&str>,
        owned: &super::setup::HookGroups,
        extra: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), Error> {
        if let Some(source) = extra {
            setup::diagnose_mcp(source, diagnostics);
        }
        if setup::capture(source, owned)? != *owned {
            diagnostics.push("Shield OpenCode plugin is missing");
        }
        Ok(())
    }
}
