//! Claude context observations for one parent or one child. A reading
//! describes the current window, never cumulative cost or resume authority.
use crate::relay::{Result, error};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io,
};

fn invalid() -> crate::relay::Error {
    error("claude_context", "Invalid Claude context evidence")
}

fn id(raw: &str) -> Result<&str> {
    if raw.is_empty() || raw.trim() != raw || raw.len() > 512 || raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(raw)
}

/// Inspect an already authorized file before a background SDK fork.
/// The SDK loads the whole transcript through Node.js. This size check
/// grants no authority to read or compact it.
///
/// # Errors
/// Fails on a metadata error or a non-file handle.
pub fn fits_sdk_fork(transcript: &File) -> io::Result<bool> {
    let metadata = transcript.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(metadata.len() < (1_u64 << 31))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Window {
    pub limit: Option<u64>,
    pub compact_at: Option<u64>,
}

impl Window {
    /// Estimate from a host-resolved model and compaction policy. The
    /// reserve is the amount kept free for compaction. Prefer a provider
    /// summary when available. Unknown model capacity stays unknown.
    #[must_use]
    pub fn estimate(model: Option<u64>, configured: Option<u64>, reserve: u64) -> Self {
        let model = model.filter(|n| *n > 0);
        let lower = configured.filter(|n| *n > 0 && model.is_none_or(|limit| *n < limit));
        Self {
            limit: model.map(|n| lower.unwrap_or(n)),
            compact_at: lower.and_then(|n| n.checked_sub(reserve)),
        }
    }
}

/// A Claude Code setting resolved from caller-approved data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compaction {
    Disabled,
    Automatic,
    Window(u64),
}

impl Compaction {
    /// Read settings in descending precedence, such as launch, project
    /// and user. The first explicit enablement flag wins. Supply the
    /// effective environment, any explicit application override and
    /// the canonical model ID including any long-context suffix.
    #[must_use]
    pub fn resolve<'a>(
        model: &str,
        configured: Option<u64>,
        env: impl Fn(&str) -> Option<&'a str>,
        settings: &[&Value],
    ) -> Self {
        let off = ["DISABLE_COMPACT", "DISABLE_AUTO_COMPACT"]
            .iter()
            .any(|key| {
                env(key).is_some_and(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                })
            });
        if off
            || settings
                .iter()
                .find_map(|s| s["autoCompactEnabled"].as_bool())
                == Some(false)
        {
            return Self::Disabled;
        }
        if let Some(limit) = configured
            .filter(|n| *n > 0)
            .or_else(|| env("CLAUDE_CODE_AUTO_COMPACT_WINDOW").and_then(tokens))
        {
            return Self::Window(limit);
        }
        let model = model
            .strip_suffix("[1m]")
            .or_else(|| model.strip_suffix("[1M]"))
            .unwrap_or(model);
        for source in settings {
            let specific = &source["modelSettings"][model]["autoCompactWindow"];
            if specific == "auto" {
                return Self::Automatic;
            }
            for value in [specific, &source["autoCompactWindow"]] {
                if let Some(n) = value.as_u64().filter(|n| (100_000..=1_000_000).contains(n)) {
                    return Self::Window(n);
                }
            }
        }
        Self::Automatic
    }

    /// Estimate a context window without changing the native settings.
    #[must_use]
    pub fn estimate(self, model_limit: Option<u64>, reserve: u64) -> Window {
        let limit = match self {
            Self::Window(n) => Some(n),
            Self::Automatic | Self::Disabled => None,
        };
        Window::estimate(model_limit, limit, reserve)
    }
}

fn tokens(value: &str) -> Option<u64> {
    let text = value.trim();
    let (number, places) = match text.as_bytes().last()? {
        b'k' | b'K' => (&text[..text.len() - 1], 3_u32),
        b'm' | b'M' => (&text[..text.len() - 1], 6),
        _ => (text, 0),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let fraction = fraction.trim_end_matches('0');
    let digits = u32::try_from(fraction.len()).ok()?;
    if digits > places || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?.checked_mul(10_u64.pow(places))?
    };
    let remainder = fraction.parse::<u64>().unwrap_or_default() * 10_u64.pow(places - digits);
    value
        .checked_add(remainder)
        .filter(|n| (100_000..=1_000_000).contains(n))
}

/// Sanitized subset of a native control reply. No contents, tool names
/// or memory file paths are retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub used: u64,
    pub window: Window,
    pub automatic: bool,
}

/// One private control request. Use a fresh ID on the bound stream.
pub struct Query(String);

impl Query {
    /// # Errors
    /// Rejects an empty, invalid or excessively long correlation ID.
    pub fn new(request: &str) -> Result<Self> {
        Ok(Self(id(request)?.into()))
    }

    /// Ask for the local estimate without per-category token count calls.
    #[must_use]
    pub fn frame(&self) -> Value {
        json!({"type":"control_request","request_id":self.0,
            "request":{"subtype":"get_context_usage","detail":"summary"}})
    }

    /// Consume the matching response on the originating connection.
    ///
    /// # Errors
    /// Rejects unrelated, failed or inconsistent replies.
    pub fn finish(self, frame: &Value) -> Result<Summary> {
        let reply = &frame["response"];
        if frame["type"] != "control_response"
            || reply["request_id"] != self.0
            || reply["subtype"] != "success"
        {
            return Err(invalid());
        }
        let data = &reply["response"];
        let limit = data["rawMaxTokens"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        let automatic = data["isAutoCompactEnabled"].as_bool().ok_or_else(invalid)?;
        let threshold = optional(&data["autoCompactThreshold"])?;
        if threshold.is_some_and(|n| n > limit) {
            return Err(invalid());
        }
        Ok(Summary {
            used: data["totalTokens"].as_u64().ok_or_else(invalid)?,
            window: Window {
                limit: Some(limit),
                compact_at: threshold.filter(|_| automatic),
            },
            automatic,
        })
    }
}

fn optional(value: &Value) -> Result<Option<u64>> {
    if value.is_null() {
        Ok(None)
    } else {
        value.as_u64().map(Some).ok_or_else(invalid)
    }
}

/// Last message's window use. Input includes cache reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub used: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub window: Window,
    pub cache_expires_ms: Option<u64>,
}

impl Reading {
    /// # Errors
    /// Rejects malformed usage records or inconsistent token counts.
    pub fn read(usage: &Value, window: Window, requested_ms: Option<u64>) -> Result<Option<Self>> {
        if !usage.is_null() && !usage.is_object() {
            return Err(invalid());
        }
        let iterations = &usage["iterations"];
        if !iterations.is_null() && !iterations.is_array() {
            return Err(invalid());
        }
        let sample = iterations
            .as_array()
            .and_then(|items| items.iter().rev().find(|s| s["type"] == "message"))
            .unwrap_or(usage);
        let count = |field: &str| optional(&sample[field]).map(Option::unwrap_or_default);
        let cached = count("cache_read_input_tokens")?;
        let written = count("cache_creation_input_tokens")?;
        let input = count("input_tokens")?
            .checked_add(cached)
            .and_then(|n| n.checked_add(written))
            .ok_or_else(invalid)?;
        if input == 0 {
            return Ok(None);
        }
        let output = count("output_tokens")?;
        let creation = &usage["cache_creation"];
        if !creation.is_null() && !creation.is_object() {
            return Err(invalid());
        }
        let ttl = if optional(&creation["ephemeral_1h_input_tokens"])?.unwrap_or_default() > 0 {
            Some(3_600_000)
        } else if optional(&creation["ephemeral_5m_input_tokens"])?.unwrap_or_default() > 0 {
            Some(300_000)
        } else {
            None
        };
        Ok(Some(Self {
            used: input.checked_add(output).ok_or_else(invalid)?,
            input,
            cached,
            output,
            window,
            cache_expires_ms: requested_ms
                .zip(ttl)
                .and_then(|(at, ms)| at.checked_add(ms)),
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boundary {
    pub automatic: bool,
    pub before: u64,
    pub after: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Ignored,
    Message(Reading),
    Compacted(Boundary),
}

/// Keep one reader per stream and tool owner. A child has no native
/// session of its own. Retain this state while the parent is idle.
pub struct Tracker {
    session: String,
    tool: Option<String>,
    boundaries: BTreeMap<String, Boundary>,
    seen: BTreeSet<String>,
    current: Option<String>,
    latest: Option<Change>,
}

impl Tracker {
    /// Supply the verified session and, only for a child, the exact Agent
    /// tool call ID that started it.
    ///
    /// # Errors
    /// Rejects invalid or unbounded identifiers.
    pub fn new(session: &str, tool: Option<&str>) -> Result<Self> {
        Ok(Self {
            session: id(session)?.into(),
            tool: tool.map(id).transpose()?.map(str::to_owned),
            boundaries: BTreeMap::new(),
            seen: BTreeSet::new(),
            current: None,
            latest: None,
        })
    }

    /// Includes the latest compaction even when its resulting size is unknown.
    #[must_use]
    pub fn latest(&self) -> Option<Change> {
        self.latest
    }

    /// Feed private stream-JSON events in order, including between turns.
    /// Resolve the window for the actual model. The optional cache clock
    /// starts at request submission, not response delivery.
    ///
    /// # Errors
    /// Rejects foreign sessions, malformed or conflicting evidence, overflow
    /// and more than 4096 boundaries or 65536 message IDs. Reconcile
    /// gaps and replay from providers that omit message IDs separately.
    pub fn observe(
        &mut self,
        frame: &Value,
        window: Window,
        requested_ms: Option<u64>,
    ) -> Result<Change> {
        let boundary = frame["type"] == "system" && frame["subtype"] == "compact_boundary";
        if !boundary && frame["type"] != "assistant" {
            return Ok(Change::Ignored);
        }
        if frame["session_id"] != self.session {
            return Err(invalid());
        }
        let tool = match &frame["parent_tool_use_id"] {
            Value::Null => None,
            Value::String(value) => Some(id(value)?),
            _ => return Err(invalid()),
        };
        if tool != self.tool.as_deref() {
            return Ok(Change::Ignored);
        }
        let change = if boundary {
            let key = id(frame["uuid"].as_str().ok_or_else(invalid)?)?;
            let data = &frame["compact_metadata"];
            let evidence = Boundary {
                automatic: match data["trigger"].as_str() {
                    Some("auto") => true,
                    Some("manual") => false,
                    _ => return Err(invalid()),
                },
                before: data["pre_tokens"].as_u64().ok_or_else(invalid)?,
                after: optional(&data["post_tokens"])?,
            };
            if let Some(prior) = self.boundaries.get(key) {
                return if *prior == evidence {
                    Ok(Change::Ignored)
                } else {
                    Err(invalid())
                };
            }
            if self.boundaries.len() >= 4096 {
                return Err(invalid());
            }
            self.boundaries.insert(key.into(), evidence);
            self.current = None;
            Change::Compacted(evidence)
        } else {
            let Some(sample) = Reading::read(&frame["message"]["usage"], window, requested_ms)?
            else {
                return Ok(Change::Ignored);
            };
            if let Some(value) = frame["message"].get("id") {
                let key = id(value.as_str().ok_or_else(invalid)?)?;
                if self.current.as_deref() != Some(key) {
                    if self.seen.contains(key) {
                        return Ok(Change::Ignored);
                    }
                    if self.seen.len() >= 65536 {
                        return Err(invalid());
                    }
                    self.seen.insert(key.into());
                    self.current = Some(key.into());
                }
            } else {
                self.current = None;
            }
            if self.latest == Some(Change::Message(sample)) {
                return Ok(Change::Ignored);
            }
            Change::Message(sample)
        };
        self.latest = Some(change);
        Ok(change)
    }
}
