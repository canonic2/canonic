//! Foreground protocol pump shared by owned children and supervised transports.
use crate::{
    relay::{FRAME_BYTES, Reader, Received, Result, Turn, error},
    usage::Outcome,
};
use serde_json::Value;
use std::{
    io::{self, BufRead},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// One reader per private agent output stream. Start before sending initialization.
pub struct Frames {
    frames: Receiver<Result<Received>>,
    reader: Option<JoinHandle<()>>,
}

impl Frames {
    /// # Errors
    /// Returns the thread creation error if the reader could not start.
    pub fn start(source: Reader, output: impl BufRead + Send + 'static) -> io::Result<Self> {
        let (send, frames) = mpsc::sync_channel(16);
        let reader = thread::Builder::new().spawn(move || source.read(output, &send))?;
        Ok(Self {
            frames,
            reader: Some(reader),
        })
    }

    /// # Errors
    /// Returns invalid traffic or disconnection. An elapsed wait yields `None`.
    pub fn receive(&self, timeout: Duration) -> Result<Option<Received>> {
        match self.frames.recv_timeout(timeout) {
            Ok(frame) => frame.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(error(
                "agent_disconnected",
                "The child agent closed its native protocol connection",
            )),
        }
    }

    /// Join after shutting down the output stream to unblock reads.
    pub fn join(&mut self) {
        // Reader::read uses try_send, so a full channel never blocks shutdown.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Product-specific ownership and framing around one private connection.
pub trait Transport {
    fn frames(&self) -> &Frames;
    /// # Errors
    /// Return the host's cancellation error when delivery must stop.
    fn check(&self) -> Result<()> {
        Ok(())
    }
    /// Whether the supervisor recorded a stop before a disconnect.
    fn stopped(&self) -> bool {
        false
    }
    /// # Errors
    /// Fail on incomplete writes. Never replay a partial delivery.
    fn write(&mut self, line: &[u8]) -> Result<()>;
}

/// Serialize a single bounded native frame. Recheck cancellation just before delivery.
///
/// # Errors
/// Returns an error for oversized frames, cancellation or transport failure.
pub fn send(io: &mut impl Transport, frame: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if bytes.len() >= FRAME_BYTES {
        return Err(error(
            "agent_protocol",
            "Native protocol input exceeds the frame limit",
        ));
    }
    bytes.push(b'\n');
    io.check()?;
    io.write(&bytes)
}

/// Wait once and drain observable frames, including withdrawals, before offering input.
/// The observer receives timestamps for wait and usage accounting. The host retains
/// authority to settle a racing stop against the native outcome.
///
/// # Errors
/// Stop driving the turn on any error and release its transport.
pub fn drive(
    turn: &mut Turn,
    io: &mut impl Transport,
    mut wait: Duration,
    mut observe: impl FnMut(&Turn, Instant),
) -> Result<Option<Outcome>> {
    loop {
        if let Err(stop) = io.check() {
            return turn.finish_on_stop().map(Some).ok_or(stop);
        }
        let now = Instant::now();
        if let Some(outcome) = turn.advance(None, now, |value| send(io, value))? {
            observe(turn, now);
            return Ok(Some(outcome));
        }
        let received = match io.frames().receive(std::mem::take(&mut wait)) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(None),
            Err(err) => {
                return turn
                    .on_disconnect()
                    .or_else(|| io.stopped().then_some(Outcome::Cancelled))
                    .map(Some)
                    .ok_or(err);
            }
        };
        let outcome = turn.advance(Some(&received.frame), received.at, |value| send(io, value))?;
        observe(turn, received.at);
        if outcome.is_some() {
            return Ok(outcome);
        }
    }
}
