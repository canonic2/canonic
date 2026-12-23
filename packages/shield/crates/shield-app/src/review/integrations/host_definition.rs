//! Shield's MCP definition for Hub: the shared
//! `<folder>/mcp/shield.yml` the manager publishes to the agents each
//! developer chose, and the private `<folder>/local/mcp/shield.yml` that pins
//! this Shield binary. The shared file names the bare `shield` command and its
//! hooks name `{command}`, which the manager expands to the pinned binary.
use super::{
    Error,
    files::{self, Change},
};
#[cfg(not(windows))]
use crate::agents::{self, AgentAdapter};
use serde::{Deserialize, Serialize};
#[cfg(not(windows))]
use serde_json::{Map, Value, json};
use std::path::Path;

/// One agent manager Shield can write a definition for. Messages are static
/// because review errors and diagnostics carry static text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Host {
    /// The integration ID used in selection or saved ownership records.
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    /// The shared, portable definition.
    pub(crate) path: &'static str,
    /// The private local layer, which replaces the shared connection with the
    /// pinned binary for this checkout.
    pub(crate) local_path: &'static str,
    /// The project configuration whose presence makes a folder this host's project.
    config: &'static str,
    /// How the host publishes the definition to agents.
    pub(crate) publish: &'static str,
    /// The setup review line for the shared file.
    pub(crate) write_note: &'static str,
    /// The post-setup notice.
    pub(crate) next_step: &'static str,
    edited_removal: &'static str,
    edited_switch: &'static str,
    missing_config: &'static str,
    unowned: &'static str,
    missing: &'static str,
    changed: &'static str,
    config_missing: &'static str,
}

macro_rules! host {
    ($id:literal, $label:literal, $folder:literal, $init:literal, $publish:literal) => {
        Host {
            id: $id,
            label: $label,
            path: concat!($folder, "/mcp/shield.yml"),
            local_path: concat!($folder, "/local/mcp/shield.yml"),
            config: concat!($folder, "/config.yml"),
            publish: $publish,
            write_note: concat!(
                "Write ",
                $folder,
                "/mcp/shield.yml; ",
                $label,
                " publishes it to each developer's agents"
            ),
            next_step: concat!(
                "Shield's ",
                $label,
                " MCP definition is in ",
                $folder,
                "/mcp/shield.yml. Run ",
                $publish,
                " so ",
                $label,
                " publishes it to your agents."
            ),
            edited_removal: concat!(
                "the ",
                $label,
                " MCP definition (",
                $folder,
                "/mcp/shield.yml or ",
                $folder,
                "/local/mcp/shield.yml) was edited; restore it with shield mcp setup --agent ",
                $id,
                ", or delete it yourself, before removal"
            ),
            edited_switch: concat!(
                "the ",
                $label,
                " MCP definition (",
                $folder,
                "/mcp/shield.yml or ",
                $folder,
                "/local/mcp/shield.yml) was edited, so Shield cannot replace it with the other host's; restore it with shield mcp setup --agent ",
                $id,
                ", or delete it yourself, before switching hosts"
            ),
            missing_config: concat!(
                "this project has no ",
                $folder,
                "/config.yml; run ",
                $init,
                " first, then shield mcp setup --agent ",
                $id
            ),
            unowned: concat!(
                "a ",
                $label,
                " MCP definition for shield exists that Shield did not write; move ",
                $folder,
                "/mcp/shield.yml and ",
                $folder,
                "/local/mcp/shield.yml aside before setup"
            ),
            missing: concat!("owned ", $label, " MCP definition is missing"),
            changed: concat!("owned ", $label, " MCP definition was changed"),
            config_missing: concat!(
                $label,
                " project configuration ",
                $folder,
                "/config.yml is missing"
            ),
        }
    };
}

pub(crate) const HUB: Host = Host {
    id: canonic_agent_kit::HUB.id,
    label: canonic_agent_kit::HUB.name,
    publish: canonic_agent_kit::HUB.init,
    ..host!("hub", "Hub", ".hub", "hub setup", "hub setup")
};
pub(in crate::review) const RETIRED_SETUP: &str = "A retired publisher owns Shield's definition. Configure Hub to review moving it, or run shield mcp setup --remove --agent box to review removing it";

// The retired publisher is recognized only for existing ownership receipts.
pub(crate) const BOX: Host = Host {
    publish: "",
    write_note: "Review removal of the retired publisher definition",
    next_step: RETIRED_SETUP,
    edited_removal: "the retired publisher definition was edited; restore its recorded content or remove the edited files yourself before retrying removal",
    edited_switch: "the retired publisher definition was edited; restore its recorded content or remove the edited files yourself before retrying Hub setup",
    missing_config: RETIRED_SETUP,
    ..host!("box", "Box", ".box", "", "")
};

/// Hosts available for new registrations.
pub(crate) const HOSTS: [&Host; 1] = [&HUB];

pub(super) const RECEIPT_HOSTS: [&Host; 2] = [&HUB, &BOX];

/// Tools earlier releases published that no longer dispatch.
const RETIRED_TOOLS: [&str; 4] = [
    "cache_prepare",
    "policy_receipt",
    "policy_repair",
    "protection_set",
];

/// The host an integration ID names.
pub(crate) fn find(id: &str) -> Option<&'static Host> {
    HOSTS.into_iter().find(|host| host.id == id)
}

/// The publisher a persisted ownership record names.
pub(in crate::review) fn find_receipt(id: &str) -> Option<&'static Host> {
    RECEIPT_HOSTS.into_iter().find(|host| host.id == id)
}

/// The host whose definition files include `path`.
pub(crate) fn owning(path: &str) -> Option<&'static Host> {
    RECEIPT_HOSTS
        .into_iter()
        .find(|host| host.path == path || host.local_path == path)
}

/// The persisted host of a definition; records written before Hub existed
/// name none and are Box's.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::review) enum HostId {
    Hub,
    #[default]
    Box,
}

impl HostId {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    fn is_box(&self) -> bool {
        *self == Self::Box
    }

    pub(in crate::review) fn host(self) -> &'static Host {
        match self {
            Self::Hub => &HUB,
            Self::Box => &BOX,
        }
    }

    #[cfg(not(windows))]
    fn of(host: &Host) -> Self {
        if host.id == HUB.id {
            Self::Hub
        } else {
            Self::Box
        }
    }
}

/// The exact texts Shield wrote, owned and diagnosed together.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct Definition {
    /// Omitted for Box, so Box records keep their earlier encoding.
    #[serde(default, skip_serializing_if = "HostId::is_box")]
    pub(in crate::review) host: HostId,
    pub(in crate::review) shared: String,
    pub(in crate::review) local: String,
}

impl Definition {
    fn texts(&self) -> [&str; 2] {
        [&self.shared, &self.local]
    }

    pub(in crate::review) fn host(&self) -> &'static Host {
        self.host.host()
    }

    pub(in crate::review) fn covers(&self, agent: &str) -> bool {
        let Some(adapter) =
            crate::agents::find(agent).filter(|adapter| adapter.supports_published_hooks())
        else {
            return false;
        };
        crate::policy::parse::<serde_json::Value>(&self.shared).is_ok_and(|definition| {
            definition["hooks"].as_array().is_some_and(|hooks| {
                hooks.iter().any(|hook| {
                    hook["agents"]
                        .as_array()
                        .is_some_and(|agents| agents.iter().any(|agent| agent == adapter.spec().id))
                })
            })
        })
    }

    /// The pin has its own exact generated codec. Direct installations can
    /// retain a different historical binary path in the shared registration.
    pub(in crate::review) fn portable_codec(&self, approved: &[String]) -> bool {
        let Ok(local) = crate::policy::parse::<serde_json::Value>(&self.local) else {
            return false;
        };
        let Some(command) = local["connection"]["command"].as_str() else {
            return false;
        };
        let binary = Path::new(command);
        binary.is_absolute()
            && render(self.host(), binary, approved)
                .is_ok_and(|expected| self.equivalent(&expected))
    }

    // A receipt is still evidence for the remaining hooks after deletion.
    // Require exact equality for everything else, including the private pin.
    fn retained_shared(&self, shared: &str) -> bool {
        let parse = crate::policy::parse::<serde_json::Value>;
        let (Ok(actual), Ok(mut recorded)) = (parse(shared), parse(&self.shared)) else {
            return false;
        };
        let Some(hooks) = recorded["hooks"].as_array_mut() else {
            return false;
        };
        let Some(remaining) = actual["hooks"].as_array() else {
            return false;
        };
        hooks.retain(|hook| {
            !matches!(hook["agents"][0].as_str(), Some("copilot-cli" | "opencode"))
                || remaining.contains(hook)
        });
        recorded == actual
    }

    /// Compare the entire generated contract, allowing formatting and the
    /// closed historical tool inventory and the original four-hook definition.
    fn equivalent(&self, expected: &Self) -> bool {
        if self.host != expected.host {
            return false;
        }
        let parse = crate::policy::parse::<serde_json::Value>;
        let (Ok(mut actual), Ok(mut generated), Ok(local), Ok(pin)) = (
            parse(&self.shared),
            parse(&expected.shared),
            parse(&self.local),
            parse(&expected.local),
        ) else {
            return false;
        };
        if local != pin {
            return false;
        }
        let Some(tools) = actual["permissions"]["tools"].as_object_mut() else {
            return false;
        };
        // These names no longer dispatch a tool. Historical allow/ask entries
        // grant no current authority and must not orphan the approval channel.
        for name in RETIRED_TOOLS {
            if let Some(decision) = tools.remove(name)
                && !matches!(decision.as_str(), Some("allow" | "ask"))
            {
                return false;
            }
        }
        let Some(current) = generated["permissions"]["tools"].as_object_mut() else {
            return false;
        };
        // An older publisher has no entry for a new tool. Its omission is
        // retained, and registration grants no automatic approval for it.
        current
            .retain(|name, decision| tools.contains_key(name) || decision.as_str() != Some("ask"));
        if let Some(hooks) = actual["hooks"].as_array_mut() {
            for hook in hooks {
                if hook["agents"][0] == "opencode"
                    && crate::agents::opencode::generated_plugin(&hook["plugin"])
                    && let Some(current) = generated["hooks"].as_array().and_then(|hooks| {
                        hooks.iter().find(|entry| entry["agents"][0] == "opencode")
                    })
                {
                    hook["plugin"] = current["plugin"].clone();
                }
                if hook["agents"]
                    .as_array()
                    .is_some_and(|agents| agents.len() == 1 && agents[0] == "copilot-cli")
                    && let Some(command) = hook["command"].as_str()
                    && command.contains("--agent copilot --event ")
                {
                    hook["command"] = serde_json::Value::String(
                        command.replace("--agent copilot --event ", "--agent {agent} --event "),
                    );
                }
            }
        }
        for optional in ["copilot-cli", "opencode"] {
            if !actual["hooks"]
                .as_array()
                .is_some_and(|hooks| hooks.iter().any(|hook| hook["agents"][0] == optional))
                && let Some(hooks) = generated["hooks"].as_array_mut()
            {
                hooks.retain(|hook| hook["agents"][0] != optional);
            }
        }
        actual == generated
    }

    pub(in crate::review) fn pinned_to(&self, binary: &Path) -> bool {
        crate::policy::parse::<serde_json::Value>(&self.local)
            .is_ok_and(|local| local["connection"]["command"].as_str() == binary.to_str())
    }
}

/// Whether `root` is this host's project, without reading its configuration.
pub(in crate::review) fn configured(host: &Host, root: &Path) -> bool {
    std::fs::metadata(root.join(host.config)).is_ok_and(|m| m.is_file())
}

/// The first configured host for `root`, in [`HOSTS`] order.
pub(in crate::review) fn project_host(root: &Path) -> Option<&'static Host> {
    HOSTS.into_iter().find(|host| configured(host, root))
}

/// The portable name for a native event: `PreToolUse` becomes `pre_tool_use`.
#[cfg(not(windows))]
fn portable(event: &str) -> Result<String, Error> {
    if matches!(event, "BeforeTool" | "tool.execute.before") {
        return Ok("pre_tool_use".into());
    }
    if matches!(event, "AfterTool" | "tool.execute.after") {
        return Ok("post_tool_use".into());
    }
    let mut name = String::new();
    for (index, c) in event.chars().enumerate() {
        if c.is_ascii_uppercase() && index > 0 {
            name.push('_');
        }
        name.push(c.to_ascii_lowercase());
    }
    if !EVENTS.contains(&name.as_str()) {
        return Err(Error::Invalid(
            "an agent hook event has no Hub equivalent; set the agent up directly",
        ));
    }
    Ok(name)
}

/// The command shared files name, found on `PATH`.
#[cfg(not(windows))]
const COMMAND: &str = "shield";
/// The launch arguments the host expands with the project root and agent ID.
#[cfg(not(windows))]
const ARGS: [&str; 6] = ["mcp", "serve", "--project", ".", "--agent", "{agent}"];
/// The portable hook event names Hub accepts.
#[cfg(not(windows))]
const EVENTS: &[&str] = &[
    "pre_tool_use",
    "post_tool_use",
    "post_tool_use_failure",
    "permission_request",
    "user_prompt_submit",
    "session_start",
    "stop",
    "session_end",
    "interrupt",
];
/// Tools that ask for every agent: Codex always prompts before applying policy.
#[cfg(not(windows))]
const ALWAYS_ASK: &str = "policy_apply";

/// One adapter's portable hook settings, preserving its native metadata and
/// timeout units through the host's POSIX command projection.
#[cfg(not(windows))]
fn hook(adapter: &dyn AgentAdapter) -> Result<Value, Error> {
    let spec = adapter.spec();
    let command = super::native::posix_hook_command("{command}", ".", "{agent}", "{event}");
    let mut settings = adapter.published_hook(&command).ok_or(Error::Invalid(
        "an agent's hook settings have no Hub equivalent; set the agent up directly",
    ))?;
    let events = spec
        .events
        .iter()
        .map(|(event, _)| portable(event))
        .collect::<Result<Vec<_>, _>>()?;
    settings["agents"] = json!([spec.id]);
    settings["events"] = json!(events);
    Ok(settings)
}

/// The definition texts: the shared file with Shield's server for each agent,
/// every tool's decision (`approved` tools allow, the rest ask) and every
/// adapter's hooks, and the local file pinning `binary`.
pub(in crate::review) fn render(
    host: &Host,
    binary: &Path,
    approved: &[String],
) -> Result<Definition, Error> {
    #[cfg(windows)]
    {
        let _ = (host, binary, approved);
        Err(Error::Invalid(
            "the Hub integration needs POSIX hook commands and is not available on Windows; set up claude or codex directly",
        ))
    }
    #[cfg(not(windows))]
    {
        let text = binary
            .to_str()
            .ok_or(Error::Invalid("integration path is not UTF-8"))?;
        // The host quotes the pinned command for hooks; it must be one valid word.
        super::native::quoted(binary)?;
        let hooks = agents::ADAPTERS
            .iter()
            .filter(|adapter| adapter.supports_published_hooks())
            .map(|adapter| hook(*adapter))
            .collect::<Result<Vec<_>, _>>()?;
        let mut shared = json!({"schema_version":1,
            "connection":{"transport":"stdio","command":COMMAND,"args":ARGS},
            "hooks":hooks});
        // Every tool has a decision, as a direct Codex installation records
        // one for each, so the host renders the identical entry it can adopt.
        let tools: Map<String, Value> = crate::review::mcp::tool_summaries()
            .into_iter()
            .map(|(name, _)| {
                let allow = name != ALWAYS_ASK && approved.contains(&name);
                (name, json!(if allow { "allow" } else { "ask" }))
            })
            .collect();
        let permission_agents: Vec<_> = agents::ADAPTERS
            .iter()
            .filter(|adapter| adapter.supports_published_permissions())
            .map(|adapter| adapter.spec().id)
            .collect();
        shared["permissions"] = json!({"agents":permission_agents,"tools": tools});
        let local = json!({"schema_version":1,
            "connection":{"transport":"stdio","command":text,"args":ARGS}});
        let encode = |value: &Value| {
            crate::policy_files::render(value)
                .map_err(|_| Error::Invalid("MCP definition encoding"))
        };
        Ok(Definition {
            host: HostId::of(host),
            shared: encode(&shared)?,
            local: encode(&local)?,
        })
    }
}

/// The committed shared definition when it has the contract `binary` renders,
/// with the approved tools it names. The private pin may be absent, as in a
/// fresh checkout, but an existing pin must be the one `binary` renders.
pub(in crate::review) fn committed(
    host: &Host,
    root: &Path,
    binary: &Path,
) -> Result<Option<(Definition, Vec<String>)>, Error> {
    let Some(shared) = files::read(root, host.path)? else {
        return Ok(None);
    };
    let Ok(parsed) = crate::policy::parse::<serde_json::Value>(&shared) else {
        return Ok(None);
    };
    let approved: Vec<String> = parsed["permissions"]["tools"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, decision)| decision.as_str() == Some("allow"))
        .map(|(name, _)| name.clone())
        .collect();
    let Ok(rendered) = render(host, binary, &approved) else {
        return Ok(None);
    };
    let owned = Definition {
        host: rendered.host,
        shared,
        local: files::read(root, host.local_path)?.unwrap_or_else(|| rendered.local.clone()),
    };
    if !owned.equivalent(&rendered) {
        return Ok(None);
    }
    // Retired names never become permissions if a future catalog reuses them.
    let active = crate::review::mcp::tool_summaries();
    let approved = approved
        .into_iter()
        .filter(|name| active.iter().any(|(tool, _)| tool == name))
        .collect();
    Ok(Some((owned, approved)))
}

/// Plan both definition files for `host` and return the texts Shield then owns.
///
/// `binary` is `None` when removing. Owned files are deleted only while they
/// still hold the recorded content, and edited ones are rewritten only when
/// the host is `selected`; a file Shield never wrote is never replaced. A
/// `previous` definition for the other host is removed when `host` is written.
/// `selected` lists the direct installations handed over to this host, whose
/// optional hooks the definition keeps.
pub(in crate::review) fn prepare(
    host: &'static Host,
    root: &Path,
    previous: Option<&Definition>,
    binary: Option<&Path>,
    selected: Option<&[String]>,
    approved: &[String],
    changes: &mut Vec<Change>,
) -> Result<Option<Definition>, Error> {
    if let Some(old) = previous.filter(|old| old.host() != host) {
        // Switching hosts removes the other host's owned files first, and an
        // edited one stops the switch rather than a removal the operator never asked for.
        prepare(old.host(), root, Some(old), None, None, approved, changes).map_err(|error| {
            match error {
                Error::Invalid(text) if text == old.host().edited_removal => {
                    Error::Invalid(old.host().edited_switch)
                }
                error => error,
            }
        })?;
        return prepare(host, root, None, binary, selected, approved, changes);
    }
    if previous.is_none() && binary.is_none() {
        return Ok(None);
    }
    let paths = [host.path, host.local_path];
    let current = [
        files::read(root, host.path)?,
        files::read(root, host.local_path)?,
    ];
    let owned = previous.map(Definition::texts);
    let Some(binary) = binary else {
        if current
            .iter()
            .enumerate()
            .any(|(i, text)| text.is_some() && text.as_deref() != owned.map(|o| o[i]))
        {
            return Err(Error::Invalid(host.edited_removal));
        }
        for (path, text) in paths.into_iter().zip(current) {
            if text.is_some() {
                changes.push(Change {
                    path: path.into(),
                    before: text,
                    after: None,
                });
            }
        }
        return Ok(None);
    };
    if !crate::layout::launch_args(root)?.is_empty() {
        return Err(Error::Invalid(
            "the Hub definition selects the default configuration; move it to .config/shield/ instead of --config, or set the agents up directly",
        ));
    }
    let retained = previous.is_some_and(|old| {
        current[0]
            .as_deref()
            .is_some_and(|text| old.retained_shared(text))
    });
    let unchanged = (retained || current[0].as_deref() == owned.map(|o| o[0]))
        && current[1].as_deref() == owned.map(|o| o[1]);
    // An unselected refresh, the portable re-pin, keeps an edited or orphaned
    // definition as recorded.
    if selected.is_none() && (!unchanged || !configured(host, root)) {
        return Ok(previous.cloned());
    }
    if !configured(host, root) {
        return Err(Error::Invalid(host.missing_config));
    }
    let mut desired = render(host, binary, approved)?;
    let existing = Definition {
        host: desired.host,
        shared: current[0].clone().unwrap_or_else(|| desired.shared.clone()),
        local: current[1].clone().unwrap_or_else(|| desired.local.clone()),
    };
    if previous.is_none() && !existing.equivalent(&desired) {
        return Err(Error::Invalid(host.unowned));
    }
    // Re-pinning never migrates executable code or restores omitted hosts.
    // A reviewed permissions change may regenerate the other fields.
    let candidate = Definition {
        local: desired.local.clone(),
        ..existing
    };
    if current[0].is_some() && candidate.equivalent(&desired) {
        // Setup the operator asked for also moves to the current plugin; an
        // earlier one doesn't run in OpenCode 2.
        desired.shared = selected
            .and_then(|_| update_plugin(&candidate.shared, &desired.shared))
            .unwrap_or(candidate.shared);
    } else {
        retain_optional_hooks(root, previous, &current, selected, &mut desired)?;
    }
    let texts = desired.texts();
    for ((path, before), after) in paths.into_iter().zip(current).zip(texts) {
        changes.push(Change {
            path: path.into(),
            before,
            after: Some(after.to_owned()),
        });
    }
    Ok(Some(desired))
}

/// `shared` with its earlier `OpenCode` plugin replaced by the one in
/// `generated`, or `None` when it names no earlier plugin.
fn update_plugin(shared: &str, generated: &str) -> Option<String> {
    let parse = |text| crate::policy::parse::<serde_json::Value>(text).ok();
    let (mut shared, generated) = (parse(shared)?, parse(generated)?);
    let hook = shared["hooks"].as_array_mut()?.iter_mut().find(|hook| {
        hook["agents"][0] == "opencode" && crate::agents::opencode::earlier_plugin(&hook["plugin"])
    })?;
    let current = generated["hooks"]
        .as_array()?
        .iter()
        .find(|hook| hook["agents"][0] == "opencode")?;
    hook["plugin"] = current["plugin"].clone();
    crate::policy_files::render(&shared).ok()
}

fn retain_optional_hooks(
    root: &Path,
    previous: Option<&Definition>,
    current: &[Option<String>; 2],
    handed_over: Option<&[String]>,
    desired: &mut Definition,
) -> Result<(), Error> {
    let host = desired.host();
    // Existing shared scope wins over the receipt, which in turn wins
    // over a selection hint. A fresh project never gets optional plugins
    // merely because this build knows how to render them.
    let actual = current[0]
        .as_deref()
        .and_then(|text| crate::policy::parse::<serde_json::Value>(text).ok());
    let present = actual.as_ref().and_then(|value| value["hooks"].as_array());
    let selected = if current[0].is_none() && previous.is_none() {
        crate::agents::hub_workspace::selected_agents(root)
    } else {
        Vec::new()
    };
    let mut next: serde_json::Value =
        crate::policy::parse(&desired.shared).map_err(|_| Error::Invalid(host.changed))?;
    if let Some(hooks) = next["hooks"].as_array_mut() {
        hooks.retain(|hook| match hook["agents"][0].as_str() {
            Some(id @ ("copilot-cli" | "opencode")) => {
                handed_over.unwrap_or_default().iter().any(|a| a == id)
                    || match (present, previous) {
                        (Some(rows), _) => rows.iter().any(|old| old["agents"] == hook["agents"]),
                        (None, Some(old)) => old.covers(id),
                        _ => selected.iter().any(|a| a == id),
                    }
            }
            _ => true,
        });
    }
    desired.shared =
        crate::policy_files::render(&next).map_err(|_| Error::Invalid(host.changed))?;
    Ok(())
}

/// The owned definition's state: `installed`, `missing` or `changed`.
pub(in crate::review) fn diagnose(
    root: &Path,
    owned: &Definition,
    diagnostics: &mut Vec<&'static str>,
) -> &'static str {
    let host = owned.host();
    let read = [
        files::read(root, host.path),
        files::read(root, host.local_path),
    ];
    let texts = owned.texts();
    let state = if matches!(&read[0], Ok(Some(text)) if text == &owned.shared || owned.retained_shared(text))
        && matches!(&read[1], Ok(Some(text)) if text == &owned.local)
    {
        "installed"
    } else if read.iter().zip(texts).all(|(text, owned)| {
        matches!(text, Ok(None)) || matches!(text, Ok(Some(text)) if text == owned)
    }) {
        diagnostics.push(host.missing);
        "missing"
    } else {
        diagnostics.push(host.changed);
        "changed"
    };
    if !configured(host, root) {
        diagnostics.push(host.config_missing);
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn a_published_hub_definition_keeps_approval_after_tool_retirement_and_reformatting() {
        let root = assert_fs::TempDir::new().unwrap();
        let binary = Path::new("/acme/bin/shield");
        // A generic published definition from the previous YAML renderer.
        let shared = include_str!("../../../fixtures/hub-shield-definition.yml");
        let parsed: Value = crate::policy::parse(shared).unwrap();
        let approved: Vec<_> = parsed["permissions"]["tools"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, decision)| *decision == "allow")
            .map(|(name, _)| name.clone())
            .collect();
        let generated = render(&HUB, binary, &approved).unwrap();
        std::fs::create_dir_all(root.path().join(".hub/local/mcp")).unwrap();
        std::fs::create_dir_all(root.path().join(".hub/mcp")).unwrap();
        std::fs::write(root.path().join(HUB.path), shared).unwrap();
        // Private pins may be formatted independently by the host too.
        let local =
            serde_json::to_string_pretty(&crate::policy::parse::<Value>(&generated.local).unwrap())
                .unwrap();
        std::fs::write(root.path().join(HUB.local_path), &local).unwrap();
        let (owned, tools) = committed(&HUB, root.path(), binary)
            .unwrap()
            .expect("equivalent definitions retain the approval connection");
        assert_eq!(owned.shared, shared);
        assert_eq!(owned.local, local);
        assert!(
            tools
                .iter()
                .all(|name| !RETIRED_TOOLS.contains(&name.as_str()))
        );
        assert!(owned.portable_codec(&tools));
    }

    #[cfg(not(windows))]
    #[test]
    fn host_definition_compatibility_preserves_missing_tool_restrictions_and_rejects_changed_authority()
     {
        let root = assert_fs::TempDir::new().unwrap();
        let binary = Path::new("/acme/bin/shield");
        let generated = render(&HUB, binary, &crate::review::mcp::default_approved()).unwrap();
        std::fs::create_dir_all(root.path().join(".hub/mcp")).unwrap();
        std::fs::create_dir_all(root.path().join(".hub/local/mcp")).unwrap();
        std::fs::write(root.path().join(HUB.local_path), &generated.local).unwrap();
        let original: Value = crate::policy::parse(&generated.shared).unwrap();
        let mut reduced = original.clone();
        reduced["hooks"].as_array_mut().unwrap().truncate(4);
        assert!(generated.retained_shared(&reduced.to_string()));
        reduced["hooks"].as_array_mut().unwrap().remove(0);
        assert!(!generated.retained_shared(&reduced.to_string()));
        let mut missing = original.clone();
        missing["permissions"]["tools"]
            .as_object_mut()
            .unwrap()
            .remove("status");
        std::fs::write(root.path().join(HUB.path), missing.to_string()).unwrap();
        let (owned, approved) = committed(&HUB, root.path(), binary).unwrap().unwrap();
        assert!(!approved.iter().any(|name| name == "status"));
        assert!(owned.portable_codec(&approved));
        for (pointer, replacement) in [
            ("/connection/command", json!("acme-shield")),
            ("/connection/args/3", json!("/acme/another-project")),
            ("/hooks/1/command", json!("acme-hook")),
            ("/hooks/1/timeout", json!(11)),
            ("/hooks/1/events", json!(["post_tool_use"])),
            ("/hooks/4/command", json!("acme-copilot-hook")),
            ("/hooks/4/agents", json!(["acme-unknown"])),
            ("/hooks/5/plugin", json!("// tampered plugin\n")),
            ("/hooks/5/agents", json!(["acme-unknown"])),
            ("/permissions/tools/policy_apply", json!("allow")),
            ("/permissions/agents", json!(["codex"])),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = replacement;
            std::fs::write(root.path().join(HUB.path), changed.to_string()).unwrap();
            assert!(
                committed(&HUB, root.path(), binary).unwrap().is_none(),
                "{pointer}"
            );
        }
        for index in 0..4 {
            let mut changed = original.clone();
            changed["hooks"].as_array_mut().unwrap().remove(index);
            std::fs::write(root.path().join(HUB.path), changed.to_string()).unwrap();
            assert!(
                committed(&HUB, root.path(), binary).unwrap().is_none(),
                "{index}"
            );
        }
        let mut duplicate = original.clone();
        duplicate["hooks"]
            .as_array_mut()
            .unwrap()
            .push(original["hooks"][4].clone());
        std::fs::write(root.path().join(HUB.path), duplicate.to_string()).unwrap();
        assert!(committed(&HUB, root.path(), binary).unwrap().is_none());
        for (tool, decision) in [("acme-unknown", "allow"), ("cache_prepare", "acme-invalid")] {
            let mut changed = original.clone();
            changed["permissions"]["tools"][tool] = json!(decision);
            std::fs::write(root.path().join(HUB.path), changed.to_string()).unwrap();
            assert!(
                committed(&HUB, root.path(), binary).unwrap().is_none(),
                "{tool}"
            );
        }
        std::fs::write(root.path().join(HUB.path), &generated.shared).unwrap();
        let mut local: Value = crate::policy::parse(&generated.local).unwrap();
        local["connection"]["command"] = json!("/acme/foreign/shield");
        std::fs::write(root.path().join(HUB.local_path), local.to_string()).unwrap();
        assert!(committed(&HUB, root.path(), binary).unwrap().is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn native_events_map_to_portable_names() {
        for (native, portable_name) in [
            ("PreToolUse", "pre_tool_use"),
            ("PostToolUse", "post_tool_use"),
            ("PostToolUseFailure", "post_tool_use_failure"),
            ("preToolUse", "pre_tool_use"),
            ("postToolUse", "post_tool_use"),
            ("postToolUseFailure", "post_tool_use_failure"),
            ("tool.execute.before", "pre_tool_use"),
            ("tool.execute.after", "post_tool_use"),
            ("PermissionRequest", "permission_request"),
            ("UserPromptSubmit", "user_prompt_submit"),
            ("SessionStart", "session_start"),
            ("Stop", "stop"),
            ("SessionEnd", "session_end"),
            ("Interrupt", "interrupt"),
        ] {
            assert_eq!(portable(native).unwrap(), portable_name);
        }
        assert!(portable("Notification").is_err());
    }

    #[test]
    fn hosts_have_their_own_folders_and_box_records_keep_their_encoding() {
        assert_eq!(HUB.path, ".hub/mcp/shield.yml");
        assert_eq!(HUB.local_path, ".hub/local/mcp/shield.yml");
        assert_eq!(BOX.path, ".box/mcp/shield.yml");
        assert_eq!(find("hub"), Some(&HUB));
        assert_eq!(owning(".box/local/mcp/shield.yml"), Some(&BOX));
        let root = assert_fs::TempDir::new().unwrap();
        assert!(project_host(root.path()).is_none());
        for folder in [".box", ".hub"] {
            std::fs::create_dir_all(root.path().join(folder)).unwrap();
            std::fs::write(root.path().join(folder).join("config.yml"), "").unwrap();
        }
        // Hub wins where both are configured.
        assert_eq!(project_host(root.path()), Some(&HUB));
        // An earlier Box record has no host and reads as Box; Box records
        // serialize without it, Hub records with it.
        let earlier: Definition = serde_json::from_str(r#"{"shared":"a","local":"b"}"#).unwrap();
        assert_eq!(earlier.host(), &BOX);
        assert_eq!(
            serde_json::to_string(&earlier).unwrap(),
            r#"{"shared":"a","local":"b"}"#
        );
        let hub = Definition {
            host: HostId::Hub,
            ..earlier
        };
        assert!(
            serde_json::to_string(&hub)
                .unwrap()
                .contains(r#""host":"hub""#)
        );
    }
}
