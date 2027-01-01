//! An owned recording worker. Hosts choose the output and publish its evidence.
use crate::error::{Error, Result};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};

/// Sends one stop request and keeps the finalization deadline across cancelled
/// callers. Dropping the handle aborts outstanding work.
pub struct Recording<T> {
    started: Instant,
    stop: Option<oneshot::Sender<()>>,
    worker: JoinHandle<Result<T>>,
    budget: Duration,
    finalizing: Option<Instant>,
    expired: Arc<AtomicBool>,
    watchdog: Option<JoinHandle<()>>,
    result: Option<Result<T>>,
}

impl<T: Send + 'static> Recording<T> {
    /// Start one worker. Its receiver becomes ready when the caller requests a stop.
    pub fn start<F: Future<Output = Result<T>> + Send + 'static>(
        budget: Duration,
        run: impl FnOnce(oneshot::Receiver<()>) -> F,
    ) -> Self {
        let (stop, signal) = oneshot::channel();
        Self {
            started: Instant::now(),
            stop: Some(stop),
            worker: tokio::spawn(run(signal)),
            budget,
            finalizing: None,
            expired: Arc::default(),
            watchdog: None,
            result: None,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn is_finished(&self) -> bool {
        self.worker.is_finished() || self.expired.load(Ordering::Acquire)
    }

    pub fn is_stopping(&self) -> bool {
        self.finalizing.is_some() && self.result.is_none()
    }

    /// Request a stop. Polling can resume after a short wait or cancellation.
    /// A pending worker remains owned until its original deadline.
    pub async fn stop(&mut self, wait: Duration) -> Result<Option<&T>> {
        if self.result.is_none() {
            if let Some(stop) = self.stop.take() {
                self.finalizing = Some(Instant::now());
                let _ = stop.send(());
                let abort = self.worker.abort_handle();
                let expired = self.expired.clone();
                let budget = self.budget;
                self.watchdog = Some(tokio::spawn(async move {
                    tokio::time::sleep(budget).await;
                    if !abort.is_finished() {
                        expired.store(true, Ordering::Release);
                        abort.abort();
                    }
                }));
            }
            let started = self.finalizing.expect("stop requested");
            let remaining = self.budget.saturating_sub(started.elapsed());
            let timeout = || Error::new("TIMEOUT", "Recording finalization exceeded its deadline");
            let result = match tokio::time::timeout(remaining.min(wait), &mut self.worker).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) if self.expired.load(Ordering::Acquire) => Err(timeout()),
                Ok(Err(_)) => Err(Error::new(
                    "RECORDING_FAILED",
                    "Recording worker task stopped",
                )),
                Err(_) if started.elapsed() < self.budget => return Ok(None),
                Err(_) => {
                    self.worker.abort();
                    let _ = (&mut self.worker).await;
                    Err(timeout())
                }
            };
            self.result = Some(result);
            if let Some(watchdog) = self.watchdog.take() {
                watchdog.abort();
            }
        }
        self.result
            .as_ref()
            .expect("terminal result")
            .as_ref()
            .map(Some)
            .map_err(Clone::clone)
    }
}

impl<T> Drop for Recording<T> {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.worker.abort();
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_stop_keeps_the_deadline_and_terminal_result() {
        let (tx, rx) = oneshot::channel();
        let mut job = Recording::start(Duration::from_secs(2), |stop| async move {
            stop.await.unwrap();
            Ok(rx.await.unwrap())
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), job.stop(Duration::from_secs(2)))
                .await
                .is_err()
        );
        assert!(job.is_stopping());
        tx.send(42).unwrap();
        assert_eq!(job.stop(Duration::from_secs(1)).await.unwrap(), Some(&42));
        assert_eq!(job.stop(Duration::ZERO).await.unwrap(), Some(&42));
    }
}
