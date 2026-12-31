//! Resolve explicitly selected warming configuration against the active model.
use super::{Duration, Error, Plan};
use crate::opencode::{
    config::{Release, Settings},
    models::Resolved,
};
use serde_json::Value;

/// An optional keep-alive prompt. Pass it explicitly as the fallback to resolve.
pub const PRESET: &str = "Do no work and call no tools. Respond only with OK.";

pub struct Choice {
    pub plan: Option<Plan>,
    /// The selected local override was malformed. The top-level policy applies.
    pub ignored_override: bool,
}

/// Provider cache lifetimes travel on the wire. Their grammar is narrower
/// than the human-readable warming durations.
pub(in crate::opencode) fn lifetime(text: &str) -> Result<Duration, Error> {
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let count = text[..text.len() - unit.len()]
        .parse::<u64>()
        .map_err(|_| Error::Timing)?;
    if count == 0 {
        return Err(Error::Timing);
    }
    let seconds = match unit {
        "ms" => return Ok(Duration::from_millis(count)),
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(Error::Timing),
    };
    count
        .checked_mul(seconds)
        .map(Duration::from_secs)
        .ok_or(Error::Timing)
}

fn duration(text: &str) -> Result<Duration, Error> {
    let text = text.trim();
    let n = text
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .len();
    let (amount, unit) = text.split_at(n);
    let scale = match unit {
        "nano" | "nanos" => 0.000_000_001,
        "micro" | "micros" => 0.000_001,
        "ms" | "milli" | "millis" | "millisecond" | "milliseconds" => 0.001,
        "s" | "second" | "seconds" => 1.0,
        "m" | "minute" | "minutes" => 60.0,
        "h" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86400.0,
        "week" | "weeks" => 604_800.0,
        _ => return Err(Error::Timing),
    };
    let seconds = amount.trim().parse::<f64>().map_err(|_| Error::Timing)? * scale;
    let result = Duration::try_from_secs_f64(seconds).map_err(|_| Error::Timing)?;
    if result.is_zero() {
        return Err(Error::Timing);
    }
    Ok(result)
}

// A provider may advertise several cache lifetimes, including fractional
// values. Keep the stricter wire grammar for configured provider settings.
fn advertised(text: &str) -> Option<Duration> {
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    match unit {
        "ms" | "s" | "m" | "h" | "d" => duration(text).ok(),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Options<'a> {
    enabled: bool,
    prompt: Option<&'a str>,
    interval: Option<Duration>,
    window: Duration,
}

impl<'a> Options<'a> {
    fn apply(mut self, value: &'a Value, global: bool) -> Result<Self, Error> {
        if let Some(active) = value.as_bool() {
            self.enabled = active;
            return Ok(self);
        }
        self.enabled = true;
        for (field, v) in value.as_object().ok_or(Error::Timing)? {
            let text = v.as_str().ok_or(Error::Timing)?;
            match field.as_str() {
                "prompt" if global => self.prompt = Some(text),
                "interval" if text == "auto" => self.interval = None,
                "interval" => self.interval = Some(duration(text)?),
                "duration" => self.window = duration(text)?,
                _ => return Err(Error::Timing),
            }
        }
        if self.interval.is_some_and(|d| d >= self.window) {
            return Err(Error::Timing);
        }
        Ok(self)
    }

    fn plan(
        self,
        mut ttl: Option<Duration>,
        capabilities: Option<&Value>,
    ) -> Result<Option<Plan>, Error> {
        let auto = self.interval.is_none();
        let expire_idle = auto || capabilities.is_none();
        if auto && let Some(model) = capabilities {
            let explicit = &model["cache"]["explicit"];
            if explicit != true && !explicit.is_object() {
                return Ok(None);
            }
            ttl = ttl.or_else(|| {
                explicit["ttl"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(advertised)
                    .min()
            });
        }
        let interval = self.interval.unwrap_or_else(|| {
            ttl.map_or(Duration::from_mins(4), |time| {
                time.saturating_sub(time / 10)
            })
        });
        if auto && capabilities.is_some() {
            ttl.get_or_insert(Duration::from_mins(5));
        }
        if interval >= self.window
            || ttl.is_some_and(|value| {
                (expire_idle && interval >= value) || (auto && value >= self.window)
            })
        {
            return Ok(None);
        }
        let prompt = self
            .prompt
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::Prompt)?;
        Ok(Some(Plan {
            prompt: prompt.into(),
            interval,
            window: self.window,
            ttl,
            expire_idle,
        }))
    }
}

/// Resolve warming for this model. A model setting takes priority over a
/// provider setting. Both inherit missing fields from the global options.
/// No default prompt is inserted implicitly.
///
/// # Errors
/// Refuses malformed global settings, invalid lifetimes and an enabled
/// schedule with no reviewed prompt.
pub fn resolve(
    settings: &Settings,
    model: &Resolved<'_>,
    fallback: Option<&str>,
) -> Result<Choice, Error> {
    resolve_for(Release::V2_6_7, settings, model, &Value::Null, fallback)
}

/// Resolve the chosen release's idle policy. Pass the runtime model's
/// capabilities after provider resolution. In 2.7, automatic warming
/// requires explicit caching. A fixed interval works on any model and
/// uses the configured cache lifetime only while waiting for a busy call.
///
/// # Errors
/// Returns the same configuration and prompt errors as [`resolve`].
pub fn resolve_for(
    release: Release,
    settings: &Settings,
    model: &Resolved<'_>,
    capabilities: &Value,
    fallback: Option<&str>,
) -> Result<Choice, Error> {
    let runtime = match release {
        Release::V2_6_7 => None,
        Release::V2_7_0 | Release::Development => Some(capabilities),
    };
    let mut options = Options {
        enabled: false,
        prompt: fallback,
        interval: None,
        window: Duration::from_mins(30),
    };
    if let Some(global) = settings.values().get("warming") {
        options = options.apply(global, true)?;
    }
    let local = |key: &str| {
        [model.model, model.provider]
            .into_iter()
            .find_map(|layer| layer["settings"]["cache"].get(key))
    };
    let mut ignored_override = false;
    if let Some(selected) = local("warming") {
        if let Ok(current) = options.apply(selected, false) {
            options = current;
        } else {
            ignored_override = true;
        }
    }
    if !options.enabled {
        return Ok(Choice {
            plan: None,
            ignored_override,
        });
    }
    let ttl = local("ttl")
        .map(|v| lifetime(v.as_str().ok_or(Error::Timing)?))
        .transpose()?;
    Ok(Choice {
        plan: options.plan(ttl, runtime)?,
        ignored_override,
    })
}
