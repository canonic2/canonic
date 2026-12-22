//! Multi-event hook metadata, path resolution, and host-specific JSON codecs
//! for Claude Code, Codex, Gemini CLI, Copilot CLI, and Antigravity.

use crate::{Error, Result, Scope, claude};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Portable lifecycle hook event shared across supported coding agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Event {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    PermissionRequest,
    UserPromptSubmit,
    SessionStart,
    Stop,
    SessionEnd,
    Interrupt,
}

/// JSON envelope family used by a host's native hook configuration file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvelopeFormat {
    /// `{"hooks": {"<Event>": [{"matcher"?: ..., "hooks": [handler, ...]}]}}`
    /// (`claude`, `codex`, `gemini`).
    NestedGroups,
    /// `{"version": 1, "hooks": {"<event>": [handler, ...]}}` (`copilot-cli`).
    CopilotFlatList,
    /// `{"<name>": {"enabled": true, "<Event>": [group, ...]}}` (`agy`).
    NamedObject,
}

/// Command hook parameters encoded into a host's native hook format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandHook<'a> {
    pub command: &'a str,
    pub matcher: Option<&'a str>,
    /// Timeout in seconds (converted to milliseconds for Gemini CLI).
    pub timeout: Option<u64>,
    pub status_message: Option<&'a str>,
    pub description: Option<&'a str>,
}

/// Hook envelope format for `host`, or `None` when `host` has no shared JSON hook format.
#[must_use]
pub const fn envelope_format(host: &str) -> Option<EnvelopeFormat> {
    match host.as_bytes() {
        b"claude" | b"codex" | b"gemini" => Some(EnvelopeFormat::NestedGroups),
        b"copilot-cli" => Some(EnvelopeFormat::CopilotFlatList),
        b"agy" => Some(EnvelopeFormat::NamedObject),
        _ => None,
    }
}

/// The host's native name for `event`, if `host` supports it.
#[must_use]
pub fn native_event(host: &str, event: Event) -> Option<&'static str> {
    match host {
        "opencode" => match event {
            Event::PreToolUse => Some("tool.execute.before"),
            Event::PostToolUse => Some("tool.execute.after"),
            _ => None,
        },
        "copilot-cli" => match event {
            Event::PreToolUse => Some("preToolUse"),
            Event::PostToolUse => Some("postToolUse"),
            Event::PostToolUseFailure => Some("postToolUseFailure"),
            Event::UserPromptSubmit => Some("userPromptSubmitted"),
            _ => None,
        },
        "gemini" => match event {
            Event::PreToolUse => Some("BeforeTool"),
            Event::PostToolUse => Some("AfterTool"),
            Event::UserPromptSubmit => Some("BeforeAgent"),
            _ => None,
        },
        "agy" => match event {
            Event::PreToolUse => Some("PreToolUse"),
            Event::PostToolUse => Some("PostToolUse"),
            _ => None,
        },
        "claude" | "codex" => match event {
            Event::PreToolUse => Some("PreToolUse"),
            Event::PostToolUse => Some("PostToolUse"),
            Event::PostToolUseFailure if host == "claude" => Some("PostToolUseFailure"),
            Event::PermissionRequest => Some("PermissionRequest"),
            Event::UserPromptSubmit => Some("UserPromptSubmit"),
            Event::SessionStart => Some("SessionStart"),
            Event::Stop => Some("Stop"),
            Event::SessionEnd => Some("SessionEnd"),
            Event::Interrupt if host == "codex" => Some("Interrupt"),
            Event::PostToolUseFailure | Event::Interrupt => None,
        },
        _ => None,
    }
}

/// Whether `event` is one of Copilot CLI's flat-list hook event keys.
#[must_use]
pub fn is_copilot_event(event: &str) -> bool {
    matches!(
        event,
        "preToolUse" | "postToolUse" | "postToolUseFailure" | "userPromptSubmitted"
    )
}

/// Resolve the native hook file path for `host` in `scope`, or `Ok(None)` for
/// hosts without a shared JSON hook file.
///
/// Honors `CLAUDE_CONFIG_DIR` (`claude`), `CODEX_HOME` (`codex`),
/// `GEMINI_CLI_HOME` (`gemini`), and `COPILOT_HOME` (`copilot-cli`) from
/// `agent_homes` in user scope.
///
/// # Errors
/// Returns an error if an explicit agent-home override is relative.
pub fn hooks_path(
    host: &str,
    scope: Scope,
    root: &Path,
    home: &Path,
    agent_homes: &BTreeMap<String, PathBuf>,
    server: &str,
) -> Result<Option<PathBuf>> {
    let absolute = |directory: &Path, label: &str| {
        if directory.is_absolute() {
            Ok(())
        } else {
            Err(Error::invalid(format!("{label} must be an absolute path")))
        }
    };
    let path = match host {
        "claude" => match scope {
            Scope::Project => root.join(".claude/settings.local.json"),
            Scope::User => claude::UserConfigDir::resolve(
                home,
                agent_homes.get("claude").map(PathBuf::as_path),
            )?
            .settings_dir()
            .join("settings.json"),
        },
        "codex" => match scope {
            Scope::Project => root.join(".codex/hooks.json"),
            Scope::User => {
                let dir = match agent_homes.get("codex") {
                    Some(dir) => {
                        absolute(dir, "CODEX_HOME")?;
                        dir.clone()
                    }
                    None => home.join(".codex"),
                };
                dir.join("hooks.json")
            }
        },
        "gemini" => match scope {
            Scope::Project => root.join(".gemini/settings.json"),
            Scope::User => {
                let base = match agent_homes.get("gemini") {
                    Some(dir) => {
                        absolute(dir, "GEMINI_CLI_HOME")?;
                        dir.as_path()
                    }
                    None => home,
                };
                base.join(".gemini/settings.json")
            }
        },
        "copilot-cli" => {
            let file = format!("hooks/{server}.json");
            match scope {
                Scope::Project => root.join(".github").join(file),
                Scope::User => {
                    let dir = match agent_homes.get("copilot-cli") {
                        Some(dir) => {
                            absolute(dir, "COPILOT_HOME")?;
                            dir.clone()
                        }
                        None => home.join(".copilot"),
                    };
                    dir.join(file)
                }
            }
        }
        "opencode" => {
            let file = format!("plugins/{server}.js");
            match scope {
                Scope::Project => root.join(".opencode").join(file),
                Scope::User => agent_homes
                    .get("xdg")
                    .filter(|dir| dir.is_absolute())
                    .map_or_else(|| home.join(".config/opencode"), |dir| dir.join("opencode"))
                    .join(file),
            }
        }
        "agy" => match scope {
            Scope::Project => root.join(".agents/hooks.json"),
            Scope::User => home.join(".gemini/config/hooks.json"),
        },
        _ => return Ok(None),
    };
    Ok(Some(path))
}

/// Encode a command hook group/handler in `host`'s native JSON shape.
///
/// # Errors
/// Returns an error if `hook` sets fields unsupported by `host` or a timeout overflows.
pub fn encode_group(host: &str, name: &str, hook: &CommandHook<'_>) -> Result<Value> {
    if host == "copilot-cli"
        && (hook.matcher.is_some() || hook.status_message.is_some() || hook.description.is_some())
    {
        return Err(Error::invalid(
            "hook matchers, status messages, and descriptions are unsupported for Copilot CLI",
        ));
    }
    if host == "agy" && (hook.status_message.is_some() || hook.description.is_some()) {
        return Err(Error::invalid(
            "hook status messages and descriptions are unsupported for Antigravity",
        ));
    }
    if host != "gemini" && hook.description.is_some() {
        return Err(Error::invalid(
            "hook descriptions are unsupported for this host",
        ));
    }
    let mut handler = Map::new();
    handler.insert("type".into(), json!("command"));
    handler.insert("command".into(), Value::String(hook.command.to_owned()));
    if let Some(timeout) = hook.timeout {
        let value = if host == "gemini" {
            timeout
                .checked_mul(1000)
                .ok_or_else(|| Error::invalid("hook timeout overflows milliseconds"))?
        } else {
            timeout
        };
        handler.insert(
            if host == "copilot-cli" {
                "timeoutSec"
            } else {
                "timeout"
            }
            .into(),
            json!(value),
        );
    }
    if host == "copilot-cli" {
        return Ok(Value::Object(handler));
    }
    if host == "gemini" {
        if hook.status_message.is_some() {
            return Err(Error::invalid(
                "hook status messages are unsupported for Gemini",
            ));
        }
        handler.insert("name".into(), json!(name));
        if let Some(description) = hook.description {
            handler.insert("description".into(), json!(description));
        }
    }
    if let Some(message) = hook.status_message {
        handler.insert("statusMessage".into(), json!(message));
    }
    let mut group = Map::new();
    if let Some(matcher) = hook.matcher {
        group.insert("matcher".into(), json!(matcher));
    }
    group.insert("hooks".into(), json!([handler]));
    Ok(Value::Object(group))
}

/// Build an Antigravity named-object hook entry (`{"enabled": true, "<Event>": [group]}`).
#[must_use]
pub fn encode_named_object(events: &[(&str, Value)]) -> Value {
    let mut object = Map::new();
    object.insert("enabled".into(), Value::Bool(true));
    for (event, group) in events {
        object.insert((*event).to_owned(), json!([group]));
    }
    Value::Object(object)
}

/// Validate a Copilot CLI hook file envelope (`version` absent or `1`, and
/// `hooks` absent or an object of arrays), rejecting duplicate JSON object keys.
///
/// # Errors
/// Returns an error if `source` is not valid strict JSON or violates the
/// Copilot CLI hook envelope schema.
pub fn validate_copilot_envelope(source: &str, path: &str) -> Result<Value> {
    let invalid = || Error::invalid(format!("{path}: invalid Copilot CLI hook settings"));
    let config = crate::document::parse_json_object(source).map_err(|_| invalid())?;
    if !config.is_object() {
        return Err(invalid());
    }
    if config
        .get("version")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(Error::invalid(format!(
            "{path}: Copilot CLI hooks require version 1"
        )));
    }
    if config.get("hooks").is_some_and(|hooks| {
        hooks
            .as_object()
            .is_none_or(|events| events.values().any(|event| !event.is_array()))
    }) {
        return Err(invalid());
    }
    Ok(config)
}

/// Whether two nested hook groups share the same non-`hooks` header fields
/// (such as `matcher`), allowing sibling callbacks to coexist in one group.
#[must_use]
pub fn same_group_header(actual: &Value, expected: &Value) -> bool {
    actual
        .as_object()
        .zip(expected.as_object())
        .is_some_and(|(actual, expected)| {
            actual.keys().filter(|key| key.as_str() != "hooks").count()
                == expected
                    .keys()
                    .filter(|key| key.as_str() != "hooks")
                    .count()
                && expected
                    .iter()
                    .all(|(key, value)| key == "hooks" || actual.get(key) == Some(value))
        })
}

/// Events that carry session, subagent or tool observations on each supported host.
#[must_use]
pub fn trace_hook_events(host: &str) -> Vec<&'static str> {
    if !matches!(host, "claude" | "codex") {
        return Vec::new();
    }
    let mut events = vec![
        "SessionStart",
        "SessionEnd",
        "UserPromptSubmit",
        "PostToolUse",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "Interrupt",
    ];
    if host == "claude" {
        events.extend(["PostToolUseFailure", "PostModelSwitch"]);
    }
    events
}

/// Locate the only matching Codex group. The last coordinate selects its first handler.
/// Resolve the real file path before looking up the corresponding app-server approval.
#[must_use]
pub fn codex_slot(
    source: &Path,
    document: &Value,
    container: &str,
    event: &str,
    group: &Value,
) -> Option<String> {
    let mut matches = document[container][event]
        .as_array()?
        .iter()
        .enumerate()
        .filter(|(_, value)| *value == group);
    let (index, _) = matches.next().filter(|_| matches.next().is_none())?;
    // Codex indexes command handlers within each native event's matcher list.
    let mut key = String::new();
    for (index, letter) in event.chars().enumerate() {
        if index != 0 && letter.is_ascii_uppercase() {
            key.push('_');
        }
        key.push(letter.to_ascii_lowercase());
    }
    Some(format!("{}:{key}:{index}:0", source.display()))
}

/// Validate metadata before expanding command templates. The native encoder
/// independently checks fields of the expanded command.
///
/// # Errors
/// Returns an error for named fields, descriptions or status messages unsupported by the host.
pub fn validate_metadata(host: &str, named: bool, description: bool, status: bool) -> Result<()> {
    if !matches!(host, "gemini" | "agy") && (named || description) {
        return Err(Error::invalid(
            "named hook metadata is unsupported for this host",
        ));
    }
    if host == "agy" && (status || description) {
        return Err(Error::invalid(
            "hook status messages and descriptions are unsupported for this host",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hook_paths_for_every_supported_host_and_scope() {
        let abs = |rel: &str| {
            if cfg!(windows) {
                PathBuf::from(r"C:\").join(rel)
            } else {
                PathBuf::from("/").join(rel)
            }
        };
        let root = abs("proj");
        let home = abs("home/acme");
        let claude_home = abs("custom/claude");
        let codex_home = abs("custom/codex");
        let gemini_home = abs("custom/gemini");
        let copilot_home = abs("custom/copilot");
        let homes = BTreeMap::from([
            ("claude".to_owned(), claude_home.clone()),
            ("codex".to_owned(), codex_home.clone()),
            ("gemini".to_owned(), gemini_home.clone()),
            ("copilot-cli".to_owned(), copilot_home.clone()),
        ]);
        assert_eq!(
            hooks_path("claude", Scope::Project, &root, &home, &homes, "shield").expect("claude"),
            Some(root.join(".claude/settings.local.json"))
        );
        assert_eq!(
            hooks_path("claude", Scope::User, &root, &home, &homes, "shield").expect("claude user"),
            Some(claude_home.join("settings.json"))
        );
        assert_eq!(
            hooks_path("codex", Scope::User, &root, &home, &homes, "shield").expect("codex user"),
            Some(codex_home.join("hooks.json"))
        );
        assert_eq!(
            hooks_path("gemini", Scope::User, &root, &home, &homes, "shield").expect("gemini user"),
            Some(gemini_home.join(".gemini/settings.json"))
        );
        assert_eq!(
            hooks_path(
                "copilot-cli",
                Scope::Project,
                &root,
                &home,
                &homes,
                "shield"
            )
            .expect("copilot"),
            Some(root.join(".github/hooks/shield.json"))
        );
        assert_eq!(
            hooks_path("copilot-cli", Scope::User, &root, &home, &homes, "shield")
                .expect("copilot user"),
            Some(copilot_home.join("hooks/shield.json"))
        );
        assert_eq!(
            hooks_path("agy", Scope::Project, &root, &home, &homes, "shield").expect("agy"),
            Some(root.join(".agents/hooks.json"))
        );
        assert_eq!(
            hooks_path("agy", Scope::User, &root, &home, &homes, "shield").expect("agy user"),
            Some(home.join(".gemini/config/hooks.json"))
        );
        assert_eq!(
            hooks_path("opencode", Scope::Project, &root, &home, &homes, "shield")
                .expect("opencode"),
            Some(root.join(".opencode/plugins/shield.js"))
        );
        assert_eq!(
            hooks_path("opencode", Scope::User, &root, &home, &homes, "shield")
                .expect("opencode user"),
            Some(home.join(".config/opencode/plugins/shield.js"))
        );
        assert_eq!(
            native_event("opencode", Event::PreToolUse),
            Some("tool.execute.before")
        );
        assert_eq!(
            native_event("opencode", Event::PostToolUse),
            Some("tool.execute.after")
        );
        assert_eq!(
            native_event("gemini", Event::UserPromptSubmit),
            Some("BeforeAgent")
        );
        assert_eq!(
            native_event("copilot-cli", Event::UserPromptSubmit),
            Some("userPromptSubmitted")
        );
        assert!(is_copilot_event("userPromptSubmitted"));
        assert_eq!(native_event("agy", Event::UserPromptSubmit), None);
        assert_eq!(native_event("opencode", Event::UserPromptSubmit), None);
        assert_eq!(
            hooks_path("cursor", Scope::Project, &root, &home, &homes, "shield").expect("cursor"),
            None
        );
    }

    #[test]
    fn encodes_host_specific_hook_groups_and_validates_copilot_envelope() {
        let hook = CommandHook {
            command: "acme hook",
            matcher: Some(".*"),
            timeout: Some(10),
            status_message: None,
            description: Some("Acme check"),
        };
        assert_eq!(
            encode_group("gemini", "acme-hook", &hook).expect("gemini"),
            json!({
                "matcher": ".*",
                "hooks": [{
                    "type": "command",
                    "command": "acme hook",
                    "timeout": 10000,
                    "name": "acme-hook",
                    "description": "Acme check"
                }]
            })
        );
        let copilot = CommandHook {
            command: "acme hook",
            timeout: Some(10),
            ..CommandHook::default()
        };
        assert_eq!(
            encode_group("copilot-cli", "acme-hook", &copilot).expect("copilot"),
            json!({"type": "command", "command": "acme hook", "timeoutSec": 10})
        );
        assert!(encode_group("copilot-cli", "acme-hook", &hook).is_err());
        assert!(
            validate_copilot_envelope(r#"{"version":1,"hooks":{"preToolUse":[]}}"#, "a").is_ok()
        );
        assert!(validate_copilot_envelope(r#"{"version":2,"hooks":{}}"#, "a").is_err());
        assert!(validate_copilot_envelope(r#"{"version":2,"version":1,"hooks":{}}"#, "a").is_err());
        assert!(
            validate_copilot_envelope(r#"{"version":1,"hooks":{"preToolUse":[]},"hooks":{}}"#, "a")
                .is_err()
        );
        assert!(same_group_header(
            &json!({"matcher": ".*", "hooks": []}),
            &json!({"matcher": ".*", "hooks": [{"type": "command"}]})
        ));
    }
}
