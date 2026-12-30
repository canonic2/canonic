//! MCP JSON lines on an isolated child. Use a blocking caller and the
//! product's async runtime. Each operation owns the process until it reaches
//! a complete record and flushes its pending write.
use super::{Channel, Delivery, Failure};
use crate::{
    mcp::{Changes, Questions},
    relay::FRAME_BYTES,
    sessions::{Error, InputMode, Limits, NativeProcess},
};
use canonic_mcp_kit::rpc;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, process::Command};
mod listen;
use listen::Streams;
pub use listen::{EventWatch, Watch};
use std::time::Duration;

/// One private child transfer. The host chooses how to drive the future.
pub type Transfer<'a> = Pin<Box<dyn Future<Output = Result<Packet, Failure>> + Send + 'a>>;

pub struct Packet {
    child: NativeProcess,
    notices: Vec<Value>,
    reply: Option<Value>,
}

pub trait Host {
    /// Drive the exchange to completion. Use a blocking worker outside
    /// any async task and keep the same runtime alive across calls.
    ///
    /// # Errors
    /// Never restart a cancelled or failed transfer.
    fn drive(&mut self, operation: Transfer<'_>) -> Result<Packet, Failure>;

    /// Inspect a bounded notification before returning the final reply.
    fn notification(&mut self, _: &Delivery<'_>, _: &Value) {}

    fn input_limit(&self) -> u8 {
        0
    }

    /// # Errors
    /// Fail if input cannot be safely obtained for this caller.
    fn answer(&mut self, _: Delivery<'_>, _: Questions<'_>) -> Result<Value, Failure> {
        Err(Failure::Unavailable)
    }
}

impl<F> Host for F
where
    F: FnMut(Transfer<'_>) -> Result<Packet, Failure>,
{
    fn drive(&mut self, operation: Transfer<'_>) -> Result<Packet, Failure> {
        self(operation)
    }
}

enum State {
    Initial(Box<Command>),
    Running(Box<NativeProcess>),
}

pub struct Stdio<H> {
    state: Option<State>,
    streams: Streams,
    limits: Limits,
    host: H,
    changes: Changes,
}

impl<H: Host> Stdio<H> {
    /// Schedule a fully configured command for the first exchange. Use an
    /// absolute program and working directory, set the environment explicitly
    /// and apply the host's sandbox before handing over the command.
    #[must_use]
    pub fn new(command: Command, limits: Limits, host: H) -> Self {
        Self {
            state: Some(State::Initial(Box::new(command))),
            streams: Streams::default(),
            limits,
            host,
            changes: Changes::default(),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if matches!(error, Error::Timeout) {
            Self::Timeout
        } else {
            Self::Unavailable
        }
    }
}

fn line(frame: &Value, limit: u64) -> Result<Vec<u8>, Failure> {
    let mut bytes = serde_json::to_vec(frame).map_err(|_| Failure::Unavailable)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > limit {
        return Err(Failure::Unavailable);
    }
    Ok(bytes)
}

async fn exchange(
    state: State,
    streams: &mut Streams,
    frame: Option<Value>,
    wait: Option<u64>,
    limits: Limits,
) -> Result<Packet, Failure> {
    let mut message = Vec::new();
    for cancel in streams.retire() {
        message.extend(line(&cancel, limits.record_bytes)?);
    }
    if let Some(frame) = &frame {
        message.extend(line(frame, limits.record_bytes)?);
    }
    let expects_reply = frame.as_ref().is_some_and(|frame| {
        frame.get("id").is_some()
            && !matches!(
                frame["method"].as_str(),
                Some("subscriptions/listen" | "events/stream")
            )
    });
    let process = match state {
        State::Initial(command) => NativeProcess::spawn((*command).into())?,
        State::Running(process) => *process,
    };
    let mut io = process.exchange(message, InputMode::Interactive, limits)?;
    let mut notices = Vec::new();
    let mut reply = None;
    if expects_reply || wait.is_some() {
        let mut arrived = false;
        for _ in 0..128 {
            let record = io.next_record_or_eof().await?.ok_or(Failure::EndOfStream)?;
            if streams.owns_reply(&record)
                || record["params"]["_meta"]
                    .get(canonic_mcp_kit::subscription::SUBSCRIPTION_KEY)
                    .is_some()
                || record["result"]["_meta"]
                    .get(canonic_mcp_kit::subscription::SUBSCRIPTION_KEY)
                    .is_some()
            {
                let id = streams.push(record)?;
                if wait == Some(id) {
                    arrived = true;
                    break;
                }
                continue;
            }
            match rpc::classify(record.clone()).map_err(|_| Failure::Unavailable)? {
                rpc::Message::Notification { .. } => notices.push(record),
                rpc::Message::Request { method, id, .. } if method == "ping" => {
                    let output = line(&rpc::success(id, json!({})), limits.record_bytes)?;
                    io.send(&output).await?;
                }
                _ => {
                    reply = Some(record);
                    break;
                }
            }
        }
        if (expects_reply && reply.is_none()) || (wait.is_some() && !arrived) {
            return Err(Failure::Unavailable);
        }
    }
    let child = io.finish().await?.ok_or(Failure::Unavailable)?;
    Ok(Packet {
        child,
        notices,
        reply,
    })
}

impl<H: Host> Stdio<H> {
    fn transfer(
        &mut self,
        timeout: Duration,
        frame: Option<Value>,
        wait: Option<u64>,
    ) -> Result<(Option<Value>, Vec<Value>), Failure> {
        let state = self.state.take().ok_or(Failure::Unavailable)?;
        let limits = Limits {
            record_bytes: self.limits.record_bytes.min(FRAME_BYTES as u64),
            output_bytes: self.limits.output_bytes,
            timeout: Some(
                self.limits
                    .timeout
                    .map_or(timeout, |limit| limit.min(timeout)),
            ),
        };
        let packet = self.host.drive(Box::pin(exchange(
            state,
            &mut self.streams,
            frame,
            wait,
            limits,
        )))?;
        self.state = Some(State::Running(Box::new(packet.child)));
        Ok((packet.reply, packet.notices))
    }
}

impl<H: Host> Channel for Stdio<H> {
    fn exchange(&mut self, delivery: Delivery<'_>, frame: Value) -> Result<Option<Value>, Failure> {
        let (reply, notices) = self.transfer(delivery.timeout, Some(frame), None)?;
        for notice in notices {
            if let Some(method) = notice["method"].as_str() {
                self.changes.record(method);
            }
            self.host.notification(&delivery, &notice);
        }
        Ok(reply)
    }

    fn input_limit(&self) -> u8 {
        self.host.input_limit()
    }

    fn answer(
        &mut self,
        delivery: Delivery<'_>,
        questions: Questions<'_>,
    ) -> Result<Value, Failure> {
        self.host.answer(delivery, questions)
    }

    fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }
}
