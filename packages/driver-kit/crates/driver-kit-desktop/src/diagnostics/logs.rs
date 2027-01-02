//! The macOS unified log, live and past.
use super::{absolute, supported};
use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    path::PathBuf,
    process::Stdio,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    task::JoinHandle,
};

const LOG: &str = "/usr/bin/log";

/// The least important messages to include.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    /// Default, error and fault messages.
    #[default]
    Default,
    Info,
    Debug,
}

/// Which messages to read. The default is every process at [`Level::Default`].
/// `log` also applies the options and filters in the user's `~/.logrc`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// A process name or identifier.
    pub process: Option<String>,
    /// An `NSPredicate` filter, such as `subsystem == "com.example.acme"`.
    pub predicate: Option<String>,
    pub level: Level,
    /// More arguments for `log`, such as `--source`.
    pub options: Vec<String>,
}

/// The time a search of past messages covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Range {
    /// Counted back from now, or from the end of an archive.
    Last(Duration),
    /// Whole seconds, widened to include both ends. No end means now.
    Between(SystemTime, Option<SystemTime>),
    /// Everything in the store or archive. The store can hold days of messages.
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    pub range: Range,
    /// Include signposts, the intervals and events that mark performance.
    pub signposts: bool,
    /// Read a `.logarchive` instead of this Mac's own store.
    pub archive: Option<PathBuf>,
}

/// One message, signpost or activity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// `logEvent`, `signpostEvent`, `activityCreateEvent` or `lossEvent`.
    #[serde(rename = "eventType", default)]
    pub event: String,
    /// Local time with its offset, such as `2027-01-02 09:30:00.123456-0500`.
    #[serde(default)]
    pub timestamp: String,
    /// `Default`, `Info`, `Debug`, `Error` or `Fault`.
    #[serde(rename = "messageType", default)]
    pub level: Option<String>,
    /// The text, with `<private>` in place of values the app keeps private.
    #[serde(rename = "eventMessage", default)]
    pub message: Option<String>,
    #[serde(default)]
    pub subsystem: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(rename = "processID", default)]
    pub process: Option<u32>,
    #[serde(rename = "processImagePath", default)]
    pub program: Option<String>,
    #[serde(rename = "threadID", default)]
    pub thread: Option<u64>,
    /// Every other field `log` reported, under its own name.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Query {
    /// Follow new messages. Messages sent before macOS starts the stream aren't
    /// included, and macOS can drop some when a process logs heavily.
    ///
    /// # Errors
    /// `CAPABILITY_UNAVAILABLE` outside macOS. A filter that `log` rejects fails
    /// the first [`Logs::next`].
    pub fn stream(&self) -> Result<Logs> {
        let level = match self.level {
            Level::Default => "default",
            Level::Info => "info",
            Level::Debug => "debug",
        };
        let mut args = vec!["stream".to_owned(), "--level".into(), level.into()];
        self.filter(&mut args);
        Logs::open(&args)
    }

    /// Search messages macOS has already stored. Only an administrator account
    /// can read this Mac's store. macOS keeps most `Info` and all `Debug`
    /// messages for a short time or not at all.
    ///
    /// # Errors
    /// As for [`Query::stream`]. `INVALID_ARGUMENT` also rejects times before
    /// 1970 and an archive path that isn't absolute.
    pub fn history(&self, history: &History) -> Result<Logs> {
        let mut args = vec!["show".to_owned()];
        for (name, enabled) in [
            ("info", self.level != Level::Default),
            ("debug", self.level == Level::Debug),
            ("signpost", history.signposts),
        ] {
            args.push(format!("--{}{name}", if enabled { "" } else { "no-" }));
        }
        match &history.range {
            Range::Last(period) => {
                let seconds = period.as_millis().div_ceil(1000);
                args.extend(["--last".into(), format!("{seconds}s")]);
            }
            Range::Between(start, end) => {
                args.extend(["--start".into(), format!("@{}", seconds(*start)?)]);
                if let Some(end) = end {
                    args.extend(["--end".into(), format!("@{}", seconds(*end)? + 1)]);
                }
            }
            Range::All => {}
        }
        self.filter(&mut args);
        if let Some(archive) = &history.archive {
            args.push(absolute(archive)?.into());
        }
        Logs::open(&args)
    }

    fn filter(&self, args: &mut Vec<String>) {
        args.extend(["--style".into(), "ndjson".into()]);
        if let Some(predicate) = self.combined() {
            args.extend(["--predicate".into(), predicate]);
        }
        args.extend(self.options.iter().cloned());
    }

    /// Both filters as one. `log` has its own process option, but doesn't keep
    /// it apart from the predicate: a message can pass by matching only one.
    fn combined(&self) -> Option<String> {
        let process = self.process.as_ref().map(|process| {
            if process.parse::<u32>().is_ok() {
                return format!("processIdentifier == {process}");
            }
            let name = process.replace('\\', "\\\\").replace('"', "\\\"");
            format!("process == \"{name}\"")
        });
        match (process, &self.predicate) {
            (Some(process), Some(predicate)) => Some(format!("({process}) AND ({predicate})")),
            (process, predicate) => process.or_else(|| predicate.clone()),
        }
    }
}

fn seconds(time: SystemTime) -> Result<u64> {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| Error::invalid("expected a time after 1970"))
}

/// Messages as `log` reports them. Dropping this stops `log`.
pub struct Logs {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
    errors: Option<JoinHandle<String>>,
    /// What `log` said outside its messages, to explain a failure.
    notes: String,
}

impl Logs {
    fn open(args: &[String]) -> Result<Self> {
        supported()?;
        let missing = || Error::new("PREREQUISITE_MISSING", "could not start the log tool");
        let mut child = Command::new(LOG)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| missing())?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let mut stderr = child.stderr.take().ok_or_else(missing)?;
        // Keep the start of what it reports, and keep the pipe empty after that.
        let errors = tokio::spawn(async move {
            let mut kept = Vec::new();
            let _ = (&mut stderr).take(4096).read_to_end(&mut kept).await;
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            String::from_utf8_lossy(&kept).into_owned()
        });
        Ok(Self {
            child,
            lines: BufReader::new(stdout).lines(),
            errors: Some(errors),
            notes: String::new(),
        })
    }

    /// Wait for the next message. `None` is the end of a search; a stream goes
    /// on until it is dropped. Cancelling the wait loses no message.
    ///
    /// # Errors
    /// `PLATFORM_FAILED` carries what `log` reported in `diagnostic`, such as a
    /// rejected filter or an account without access to the store.
    pub async fn next(&mut self) -> Result<Option<Entry>> {
        let unreadable = |_| Error::new("PLATFORM_IO", "could not read the log");
        while let Some(line) = self.lines.next_line().await.map_err(unreadable)? {
            if !line.starts_with('{') {
                self.notes = line.chars().take(1024).collect();
                continue;
            }
            let entry: Entry = serde_json::from_str(&line)
                .map_err(|_| Error::new("INVALID_OUTPUT", "the log tool returned invalid JSON"))?;
            // A search ends with a count, which isn't an event.
            if !entry.event.is_empty() {
                return Ok(Some(entry));
            }
        }
        if let Some(errors) = &mut self.errors {
            let errors = errors.await.unwrap_or_default();
            self.errors = None;
            if !errors.trim().is_empty() {
                self.notes = errors;
            }
        }
        let status = self.child.wait().await;
        let status =
            status.map_err(|_| Error::new("PLATFORM_IO", "could not reap the log tool"))?;
        if status.success() {
            return Ok(None);
        }
        Err(
            Error::new("PLATFORM_FAILED", "the log tool failed").details(serde_json::json!({
                "exitCode": status.code(),
                "diagnostic": self.notes.trim(),
            })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Query};

    #[test]
    fn a_process_and_a_predicate_must_both_match() {
        let mut query = Query {
            process: Some("Acme \"Beta\"".into()),
            ..Query::default()
        };
        let name = r#"process == "Acme \"Beta\"""#;
        assert_eq!(query.combined().unwrap(), name);
        query.predicate = Some("size > 1 OR size < 9".into());
        query.process = Some("71".into());
        let both = "(processIdentifier == 71) AND (size > 1 OR size < 9)";
        assert_eq!(query.combined().unwrap(), both);
        query.process = None;
        assert_eq!(query.combined(), query.predicate);
    }

    #[test]
    fn entries_keep_every_field_and_accept_missing_ones() {
        let line = r#"{"eventType":"logEvent","messageType":"Error","eventMessage":"Acme failed","subsystem":"com.example.acme","category":null,"processID":7,"userID":501}"#;
        let entry: Entry = serde_json::from_str(line).unwrap();
        assert_eq!(entry.level.as_deref(), Some("Error"));
        assert_eq!(entry.message.as_deref(), Some("Acme failed"));
        assert_eq!((entry.category, entry.process), (None, Some(7)));
        assert_eq!(entry.other["userID"], 501);

        let count: Entry = serde_json::from_str(r#"{"count":2,"finished":1}"#).unwrap();
        assert!(count.event.is_empty());
    }
}
