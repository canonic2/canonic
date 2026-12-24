//! Cooperative cancellation for one or more plugin calls.
use super::{Error, Value};
use crate::sessions::Exchange;
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Share this one-way signal with the caller responsible for cancellation.
/// A process deadline still bounds handlers that ignore their abort signal.
/// Host service callbacks own their own deadlines and cancellation.
#[derive(Clone)]
pub struct Interrupt {
    cancelled: Arc<AtomicBool>,
    interval: Duration,
}

impl Interrupt {
    /// Select how often to check cancellation while waiting for child output.
    #[must_use]
    pub fn new(interval_ms: NonZeroU32) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            interval: Duration::from_millis(u64::from(interval_ms.get())),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

pub(super) struct Control<'a> {
    interrupt: Option<&'a Interrupt>,
    pub(super) sent: bool,
}

impl<'a> Control<'a> {
    pub(super) fn new(interrupt: Option<&'a Interrupt>) -> Self {
        Self {
            interrupt,
            sent: false,
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.interrupt.is_some_and(Interrupt::cancelled)
    }

    pub(super) async fn next(&mut self, exchange: &mut Exchange, id: u64) -> Result<Value, Error> {
        if let Some(interrupt) = self.interrupt
            && !self.sent
        {
            while !interrupt.cancelled() {
                if let Some(frame) = exchange.next_record_within(interrupt.interval).await? {
                    return Ok(frame);
                }
            }
            exchange
                .send(format!("{{\"abort\":{id}}}\n").as_bytes())
                .await?;
            self.sent = true;
        }
        exchange.next_record().await
    }
}
