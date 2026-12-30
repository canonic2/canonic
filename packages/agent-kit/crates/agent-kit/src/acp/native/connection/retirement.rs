//! Complete a dedicated connection's close and the host's state write
//! independently of a short-lived requester.
use super::{Connection, Event, Limits, Result, invalid};
use crate::relay;
use std::{future::Future, process::ExitStatus, time::Instant};
use tokio::{runtime::Handle, task::JoinHandle};

/// A reply is evidence about the native session, separate from the
/// exit status of the local adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    NotRequested,
    Confirmed,
    Refused,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shutdown {
    pub close: Close,
    pub exit: Option<ExitStatus>,
}

/// Dropping the waiter detaches only the observer. The host must keep
/// its runtime alive through shutdown, including its own state write.
pub struct Retirement(JoinHandle<Result<Shutdown>>);

impl Retirement {
    /// # Errors
    /// Returns a failed host write or a lost task. Reconcile the original
    /// host intent before issuing any further native operation.
    pub async fn wait(self) -> Result<Shutdown> {
        self.0
            .await
            .map_err(|_| relay::error("acp_release", "ACP release task interrupted"))?
    }
}

impl Connection {
    /// Admit retirement of an idle, dedicated adapter on the current
    /// Tokio runtime. Persist intent under the host's lock first. Bind
    /// `record` to its generation and recheck before committing the result.
    /// A successful admission takes the child immediately. Neither a
    /// disconnected client nor a dropped waiter cancels the work.
    ///
    /// Choose `Some(id)` to send session/close before EOF or `None` for
    /// process shutdown only. The timeout covers native work, including
    /// the close receipt. Unexpected requests decline further processing.
    /// The host owns scheduling, durable state and all retries.
    ///
    /// # Errors
    /// Rejects a missing runtime, unbounded or invalid limits, pending
    /// activity, an unsupported close or a previously retired connection.
    pub fn retire<F>(
        &mut self,
        session: Option<&str>,
        limits: Limits,
        record: impl FnOnce(Shutdown) -> F + Send + 'static,
    ) -> Result<Retirement>
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let runtime = Handle::try_current().map_err(|_| {
            relay::error(
                "acp_runtime",
                "ACP retirement needs a running Tokio runtime",
            )
        })?;
        let timeout = limits
            .timeout
            .filter(|delay| !delay.is_zero())
            .ok_or_else(invalid)?;
        if self.io.is_none()
            || self.client.version().is_none()
            || !self.client.pending.is_empty()
            || !self.client.incoming.is_empty()
            || !self.client.preview.busy.is_empty()
            || !(1..u64::MAX).contains(&limits.output_bytes)
            || Instant::now().checked_add(timeout).is_none()
            || limits.record_bytes == 0
        {
            return Err(invalid());
        }
        let request = session.map(|id| self.client.close(id)).transpose()?;
        let mut owner = Self {
            client: std::mem::take(&mut self.client),
            io: self.io.take(),
        };
        Ok(Retirement(runtime.spawn(async move {
            let mut close = if request.is_some() {
                Close::Unconfirmed
            } else {
                Close::NotRequested
            };
            let exit = tokio::time::timeout(timeout, async {
                if let Some(frame) = request {
                    let id = frame["id"].as_u64()?;
                    owner.send(&frame).await.ok()?;
                    close = owner.close_reply(id).await?;
                }
                owner.shutdown(limits).await.ok()
            })
            .await
            .ok()
            .flatten();
            let result = Shutdown { close, exit };
            record(result).await?;
            Ok(result)
        })))
    }

    async fn close_reply(&mut self, expected: u64) -> Option<Close> {
        loop {
            match self.next().await.ok()? {
                Event::Reply {
                    id,
                    method: "session/close",
                    result,
                    ..
                } if id == expected => {
                    return Some(if result.is_ok() {
                        Close::Confirmed
                    } else {
                        Close::Refused
                    });
                }
                Event::Notification { .. } | Event::Update(_) => {}
                Event::Request { .. } | Event::Reply { .. } => return None,
            }
        }
    }
}
