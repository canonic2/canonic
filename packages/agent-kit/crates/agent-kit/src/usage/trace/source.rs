//! Effect and OpenTelemetry-compatible T3 span lines.

use super::{Collector, Location, Span, retain};
use serde_json::Value;
use std::{
    cmp::Reverse,
    io::{self, BufRead, Read},
    time::Duration,
};

/// Normalized log levels. Custom labels are never retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
    Other,
}

impl Level {
    fn parse(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" | "warning" => Self::Warning,
            "error" => Self::Error,
            "fatal" => Self::Fatal,
            _ => Self::Other,
        }
    }
}

/// An event in an admitted span. The event index starts at zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert<K> {
    pub operation: K,
    pub location: Location,
    pub index: usize,
    pub level: Level,
    pub at_unix_ns: i128,
}

fn timestamp(value: &Value) -> Option<i128> {
    let nanos = value.as_str()?.parse::<i128>().ok()?;
    // ECMAScript Date covers one hundred million days either side of the epoch.
    (nanos.unsigned_abs() <= 8_640_000_000_000_000_000_000).then_some(nanos)
}

fn span(value: &Value) -> Option<(&str, Span)> {
    let name = value["name"].as_str()?;
    let end_unix_ns = timestamp(&value["endTimeUnixNano"])?;
    let duration = Duration::try_from_secs_f64(value["durationMs"].as_f64()? / 1000.0).ok()?;
    let exit = match value.get("exit") {
        Some(exit) => Some(exit["_tag"].as_str()?),
        None => None,
    };
    let status = &value["status"];
    if value.get("status").is_some_and(|s| !s.is_object())
        || value.get("attributes").is_some_and(|s| !s.is_object())
        || ["code", "message"]
            .iter()
            .any(|key| status.get(*key).is_some_and(|v| !v.is_string()))
    {
        return None;
    }
    Some((
        name,
        Span {
            end_unix_ns,
            duration,
            interrupted: exit == Some("Interrupted")
                || status["message"] == "Interrupted"
                || value["attributes"]["effect.fiber.interrupted"] == true,
            failed: exit == Some("Failure") || status["code"] == "2",
        },
    ))
}

impl<K: Clone + Ord> Collector<K> {
    /// Scan one authorized input. Supply a distinct source number per
    /// rotation. The byte limit counts everything before the newline. An
    /// oversized record is discarded through its next newline. The caller
    /// chooses a safe key or excludes the operation by returning `None`.
    ///
    /// # Errors
    /// An open or read failure returns only its kind. Complete preceding
    /// records are retained and another source can still be submitted.
    pub fn read(
        &mut self,
        source: usize,
        input: io::Result<impl BufRead>,
        max_line_bytes: usize,
        classify: impl FnMut(&str) -> Option<K>,
    ) -> Result<(), io::ErrorKind> {
        let mut reader = input.map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                self.report.counts.missing_sources += 1;
            } else {
                self.report.counts.read_errors += 1;
            }
            error.kind()
        })?;
        self.scan(source, &mut reader, max_line_bytes, classify)
            .map_err(|error| {
                self.report.counts.read_errors += 1;
                error.kind()
            })
    }

    fn scan(
        &mut self,
        source: usize,
        reader: &mut impl BufRead,
        max_line_bytes: usize,
        mut classify: impl FnMut(&str) -> Option<K>,
    ) -> io::Result<()> {
        let mut buffer = Vec::new();
        let mut location = Location { source, line: 0 };
        let limit = (max_line_bytes as u64).saturating_add(1);
        loop {
            buffer.clear();
            let n = reader.by_ref().take(limit).read_until(b'\n', &mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            location.line += 1;
            if buffer.last() == Some(&b'\n') {
                buffer.pop();
            } else if n > max_line_bytes {
                self.report.counts.oversized += 1;
                reader.skip_until(b'\n')?;
                continue;
            }
            if buffer.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&buffer) else {
                self.report.counts.malformed += 1;
                continue;
            };
            let Some((name, measurement)) = span(&value) else {
                self.report.counts.malformed += 1;
                continue;
            };
            let Some(key) = classify(name) else {
                self.report.counts.excluded += 1;
                continue;
            };
            if self.admit(key.clone(), measurement, location) {
                self.events(&value, &key, measurement.end_unix_ns, location);
            }
        }
    }

    fn events(&mut self, value: &Value, key: &K, end: i128, location: Location) {
        let Some(events) = value["events"].as_array() else {
            return;
        };
        for (index, event) in events.iter().enumerate() {
            let Some(raw) = event["attributes"]["effect.logLevel"].as_str() else {
                continue;
            };
            if raw.trim().is_empty() {
                continue;
            }
            let level = Level::parse(raw);
            *self.report.log_levels.entry(level).or_default() += 1;
            if matches!(level, Level::Warning | Level::Error | Level::Fatal) {
                let alert = Alert {
                    operation: key.clone(),
                    location,
                    index,
                    level,
                    at_unix_ns: timestamp(&event["timeUnixNano"]).unwrap_or(end),
                };
                retain(
                    &mut self.report.latest_alerts,
                    self.window.details,
                    alert,
                    |v| Reverse(v.at_unix_ns),
                );
            }
        }
    }
}
