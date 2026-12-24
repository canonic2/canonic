//! Inspect update support before planning a provider request. The result
//! does not insert messages, change effort or send any headers.
use super::{Invalid, Options, Value};

/// Choose the actual adapter. The request path alone can be ambiguous.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Messages,
    MantleMessages,
    Converse,
    OpenAiResponses,
    OpenResponses,
    GoogleInteractions,
}

/// Support for mid-conversation changes, before message placement.
/// Individual system updates also need a valid preceding turn.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Updates {
    pub system: bool,
    pub effort: bool,
    pub thinking_binding: bool,
    /// Effort sent when resetting a Messages marker to the model default.
    pub reset: Option<String>,
}

impl Options {
    /// Inspect a resolved model's capabilities, native options and raw
    /// HTTP body overlay. Use empty objects for missing inputs. Explicit
    /// compatibility settings precede capabilities and model ID detection.
    ///
    /// # Errors
    /// Rejects malformed inputs and invalid selected capability types.
    pub fn updates(
        &self,
        protocol: Protocol,
        model: &str,
        capabilities: &Value,
        native: &Value,
        body: &Value,
    ) -> Result<Updates, Invalid> {
        if model.trim().is_empty() || ![capabilities, native, body].iter().all(|v| v.is_object()) {
            return Err(Invalid);
        }
        let flag =
            |explicit: Option<bool>, pointer: &str| match (explicit, capabilities.pointer(pointer))
            {
                (None, Some(value)) => value.as_bool().map(Some).ok_or(Invalid),
                _ => Ok(explicit),
            };
        let system = || flag(self.supports_system_updates, "/systemUpdates");
        let effort = || flag(self.supports_effort_updates, "/reasoning/updates");
        let mut plan = Updates::default();
        let id = model.to_ascii_lowercase();
        match protocol {
            Protocol::Messages | Protocol::MantleMessages | Protocol::Converse => {
                let version = claude(&id);
                let modern = version.is_some_and(|v| v.at_least(5, 1));
                let disabled = native
                    .pointer("/thinking/type")
                    .is_some_and(|v| v == "disabled");
                let blocked = protocol == Protocol::Converse
                    && matches!(
                        body.pointer("/additionalModelRequestFields/thinking/type")
                            .and_then(Value::as_str),
                        Some("disabled" | "between_tools")
                    );
                plan.thinking_binding = !disabled
                    && !blocked
                    && flag(
                        self.supports_thinking_block_binding,
                        "/reasoning/blockBinding",
                    )?
                    .unwrap_or(modern);
                if protocol != Protocol::Converse {
                    let opus = version.is_some_and(|v| v.family == "opus");
                    plan.system = system()?.unwrap_or_else(|| {
                        version.is_some_and(|v| v.at_least(5, 0) || opus && v.at_least(4, 8))
                    });
                    let early = protocol == Protocol::Messages
                        && opus
                        && version.is_some_and(|v| v.at_least(5, 0));
                    plan.effort = !disabled && effort()?.unwrap_or(modern || early);
                    if plan.effort {
                        plan.reset = Some(reset(capabilities, version)?.to_owned());
                    }
                }
            }
            Protocol::OpenAiResponses => {
                plan.effort = native.get("contextManagement").is_none()
                    && native
                        .pointer("/experimental/persistentReasoning")
                        .is_none()
                    && native["reasoningMode"] != "pro"
                    && body.pointer("/reasoning/mode").is_none_or(|v| v != "pro")
                    && effort()?.unwrap_or_else(|| gpt(&id));
            }
            Protocol::OpenResponses => plan.effort = effort()?.unwrap_or(false),
            Protocol::GoogleInteractions => plan.system = system()?.unwrap_or(false),
        }
        Ok(plan)
    }
}

#[derive(Clone, Copy)]
struct Version<'a> {
    family: &'a str,
    major: u64,
    minor: u64,
}

impl Version<'_> {
    fn at_least(self, major: u64, minor: u64) -> bool {
        (self.major, self.minor) >= (major, minor)
    }
}

fn digits(text: &str) -> Option<(u64, &str)> {
    let count = text.bytes().take_while(u8::is_ascii_digit).count();
    let (value, rest) = text.split_at(count);
    (!value.is_empty()).then(|| (value.parse().unwrap_or(u64::MAX), rest))
}

fn claude(id: &str) -> Option<Version<'_>> {
    for (at, _) in id.match_indices("claude-") {
        if at > 0 && !id[..at].ends_with(['.', '/']) {
            continue;
        }
        let Some((family, numbers)) = id[at + "claude-".len()..].split_once('-') else {
            continue;
        };
        if family.is_empty() || !family.bytes().all(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let Some((major, tail)) = digits(numbers) else {
            continue;
        };
        let boundary = |s: &str| s.is_empty() || s.starts_with(['-', ':', '@']);
        let mut version = Version {
            family,
            major,
            minor: 0,
        };
        // A long hyphenated snapshot is a suffix, never a minor release.
        if let Some(next) = tail.strip_prefix(['.', '-'])
            && let Some((minor, suffix)) = digits(next)
            && next.len() - suffix.len() <= 2
            && boundary(suffix)
        {
            version.minor = minor;
            return Some(version);
        }
        if boundary(tail) {
            return Some(version);
        }
    }
    None
}

fn gpt(id: &str) -> bool {
    let boundary = |s: &str| s.is_empty() || s.starts_with('-');
    id.match_indices("gpt-").any(|(at, _)| {
        if at != 0 && !id[..at].ends_with('/') {
            return false;
        }
        digits(&id[at + 4..]).is_some_and(|(major, tail)| {
            major >= 6
                && (boundary(tail)
                    || tail
                        .strip_prefix('.')
                        .and_then(digits)
                        .is_some_and(|(_, suffix)| boundary(suffix)))
        })
    })
}

fn reset<'a>(capabilities: &'a Value, version: Option<Version<'_>>) -> Result<&'a str, Invalid> {
    if let Some(default) = capabilities.pointer("/reasoning/default")
        && default["type"] == "effort"
    {
        return default["value"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Invalid);
    }
    let medium = version.is_some_and(|v| match v.family {
        "opus" | "haiku" => v.at_least(5, 5),
        "sonnet" => v.at_least(5, 6),
        _ => false,
    });
    Ok(if medium { "medium" } else { "high" })
}
