use super::{Error, Feed, Result, disconnected, uncertain};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply<T> {
    Success { ok: T },
    Failure { error: String },
}

/// At most one request is outstanding. A late reply poisons the pipe rather
/// than becoming the response to a different request.
pub(super) struct Pipe {
    child: Child,
    send: Option<SyncSender<Vec<u8>>>,
    replies: Receiver<Vec<u8>>,
    timeout: Duration,
}

impl Pipe {
    /// With a `feed`, the helper sends live media through its standard error,
    /// the one channel every platform's child already has.
    pub(super) fn start(
        command: &mut Command,
        timeout: Duration,
        feed: Option<Feed>,
    ) -> Result<Self> {
        // Terminal interrupts should leave the owner alive to handle EOF.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if feed.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .map_err(|_| disconnected())?;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (out, replies) = mpsc::sync_channel(1);
        let mut input = child.stdin.take().ok_or_else(disconnected)?;
        let mut output = BufReader::new(child.stdout.take().ok_or_else(disconnected)?);
        let media = child.stderr.take();
        let streams = feed.clone();
        let pipe = Self {
            child,
            send: Some(tx),
            replies,
            timeout,
        };
        thread::Builder::new()
            .name("desktop-requests".into())
            .spawn(move || {
                for request in rx {
                    if input.write_all(&request).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| disconnected())?;
        thread::Builder::new()
            .name("desktop-replies".into())
            .spawn(move || {
                loop {
                    let mut line = Vec::new();
                    if output
                        .by_ref()
                        .take(LIMIT)
                        .read_until(b'\n', &mut line)
                        .is_err()
                        || !line.ends_with(b"\n")
                        || out.send(line).is_err()
                    {
                        break;
                    }
                }
                // The helper is gone, but a process it left behind can hold the
                // media channel open. Don't keep a reader waiting for that.
                if let Some(streams) = streams {
                    streams.end();
                }
            })
            .map_err(|_| disconnected())?;
        if let Some((feed, media)) = feed.zip(media) {
            thread::Builder::new()
                .name("desktop-media".into())
                .spawn(move || feed.run(BufReader::new(media)))
                .map_err(|_| disconnected())?;
        }
        Ok(pipe)
    }

    pub(super) fn call<T: DeserializeOwned>(&mut self, request: &Value, input: bool) -> Result<T> {
        let send = self.send.as_ref().ok_or_else(disconnected)?;
        let mut data = serde_json::to_vec(request).map_err(|_| disconnected())?;
        data.push(b'\n');
        send.try_send(data).map_err(|_| disconnected())?;
        let reply = self
            .replies
            .recv_timeout(self.timeout)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        match reply {
            Some(Reply::Success { ok }) => Ok(ok),
            Some(Reply::Failure { error }) if error == "INPUT_UNCERTAIN" => Err(uncertain()),
            Some(Reply::Failure { error })
                if matches!(
                    error.as_str(),
                    "TARGET_BUSY"
                        | "LEASE_UNAVAILABLE"
                        | "TARGET_EXITED"
                        | "STALE_TARGET"
                        | "CAPABILITY_UNAVAILABLE"
                        | "PERMISSION_DENIED"
                        | "PRESENTATION_VIOLATION"
                        | "STALE_ELEMENT"
                        | "CLEANUP_FAILED"
                        | "INCONCLUSIVE"
                        | "LAUNCH_FAILED"
                        | "INVALID_ARGUMENT"
                        | "TARGET_OBSCURED"
                        | "TARGET_NOT_FOCUSED"
                        | "ELEMENT_NOT_FOUND"
                        | "RECORDING_FAILED"
                        | "STREAM_FAILED"
                ) =>
            {
                Err(Error::new(&error, "desktop owner refused request"))
            }
            _ => {
                self.send = None;
                Err(if input { uncertain() } else { disconnected() })
            }
        }
    }

    pub(super) fn close(mut self) -> Result<()> {
        let result: Result<bool> = self.call(&serde_json::json!({"op":"close"}), false);
        self.send = None;
        let until = Instant::now() + self.timeout;
        let mut delay = Duration::from_millis(10);
        loop {
            if let Some(status) = self.child.try_wait().map_err(|_| disconnected())? {
                return if result? && status.success() {
                    Ok(())
                } else {
                    Err(disconnected())
                };
            }
            if Instant::now() >= until {
                return Err(Error::new("CLEANUP_FAILED", "desktop owner did not exit"));
            }
            thread::sleep(delay.min(until.saturating_duration_since(Instant::now())));
            delay = (delay * 2).min(Duration::from_millis(200));
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.send = None;
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
