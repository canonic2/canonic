#![cfg(all(feature = "opencode", feature = "sessions"))]
use canonic_agent_kit::opencode::credentials::{Error, Limits, Refresh, Selection, Status, Store};
use std::{
    future::{Future, ready},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    runtime::{Builder, Handle},
    time::{advance, sleep},
};

#[derive(Default)]
struct Row {
    revision: Option<u64>,
    fresh: bool,
    sent: usize,
    settled: usize,
    uncertain: bool,
}

struct Account {
    row: Mutex<Row>,
    delay: Duration,
    storage_failure: bool,
}

impl Store for Account {
    type Lease = u64;
    type Replacement = u64;

    fn select(&self) -> impl Future<Output = Result<Selection<u64>, Error>> + Send {
        let row = self.row.lock().expect("row");
        ready(Ok(match row.revision {
            None => Selection::Missing,
            Some(_) if row.fresh => Selection::Current,
            Some(id) => Selection::Stale(id),
        }))
    }

    async fn exchange(&self, lease: &mut u64) -> Result<u64, Error> {
        self.row.lock().expect("row").sent += 1;
        sleep(self.delay).await;
        Ok(*lease + 1)
    }

    fn settle(
        &self,
        lease: u64,
        result: Result<u64, Error>,
    ) -> impl Future<Output = Result<Status, Error>> + Send {
        let mut row = self.row.lock().expect("row");
        row.settled += 1;
        ready(match (row.revision, result) {
            (None, _) => Ok(Status::Missing),
            (Some(current), _) if current != lease => Ok(Status::Superseded),
            (_, Err(error)) => {
                row.uncertain = true;
                Err(error)
            }
            (_, Ok(_)) if self.storage_failure => Err(Error::Store),
            (_, Ok(revision)) => {
                row.revision = Some(revision);
                row.fresh = true;
                Ok(Status::Refreshed)
            }
        })
    }
}

fn clock(future: impl Future<Output = ()>) {
    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("clock")
        .block_on(future);
}

fn fixture(delay: u64, storage_failure: bool) -> (Refresh<Account>, Arc<Account>) {
    let account = Arc::new(Account {
        row: Mutex::new(Row {
            revision: Some(7),
            ..Row::default()
        }),
        delay: Duration::from_secs(delay),
        storage_failure,
    });
    (
        Refresh::new(Handle::current(), account.clone(), Limits::opencode()),
        account,
    )
}

#[test]
fn a_late_rotation_survives_the_first_waiter_and_a_second_caller_joins_it() {
    clock(async {
        let (service, account) = fixture(45, false);
        let before = tokio::time::Instant::now();
        assert_eq!(service.refresh().await, Err(Error::Wait));
        assert_eq!(before.elapsed(), Duration::from_secs(30));
        assert_eq!(account.row.lock().unwrap().revision, Some(7));
        let next = service.start().unwrap();
        assert_eq!(service.refresh().await, Ok(Status::Refreshed));
        assert_eq!(next.wait(Duration::ZERO).await, Ok(Status::Refreshed));
        assert_eq!(service.refresh().await, Ok(Status::Current));
        let row = account.row.lock().unwrap();
        assert_eq!((row.revision, row.sent, row.settled), (Some(8), 1, 1));
    });
}

#[test]
fn a_detached_worker_commits_without_waiters_and_cannot_undo_account_replacement() {
    clock(async {
        for revision in [None, Some(7), Some(99)] {
            let (service, account) = fixture(32, false);
            drop(service.start().unwrap());
            tokio::task::yield_now().await;
            assert_eq!(account.row.lock().unwrap().sent, 1);
            account.row.lock().unwrap().revision = revision;
            drop(service);
            advance(Duration::from_secs(34)).await;
            tokio::task::yield_now().await;
            let row = account.row.lock().unwrap();
            assert_eq!(row.settled, 1);
            assert_eq!(
                row.revision,
                if revision == Some(7) {
                    Some(8)
                } else {
                    revision
                }
            );
        }
    });
}

#[test]
fn a_lost_runtime_requires_reconciliation_instead_of_an_automatic_retry() {
    let worker = Builder::new_current_thread().enable_time().build().unwrap();
    let (coordinator, account) = {
        let _guard = worker.enter();
        fixture(100, false)
    };
    let ticket = coordinator.start().unwrap();
    drop(worker);
    clock(async {
        assert_eq!(
            ticket.wait(Duration::from_secs(1)).await,
            Err(Error::Stopped)
        );
        assert_eq!(coordinator.refresh().await, Err(Error::Stopped));
    });
    assert_eq!(account.row.lock().unwrap().sent, 0);
}

#[test]
fn a_hung_exchange_or_lost_commit_cannot_be_replayed() {
    clock(async {
        for (delay, storage) in [(350, false), (1, true)] {
            let (service, account) = fixture(delay, storage);
            let started = tokio::time::Instant::now();
            let ticket = service.start().unwrap();
            let concurrent = service.start().unwrap();
            assert_eq!(
                ticket.wait(Duration::from_secs(301)).await,
                Err(Error::Uncertain)
            );
            if !storage {
                assert_eq!(started.elapsed(), Duration::from_secs(300));
                assert!(account.row.lock().unwrap().uncertain);
            }
            assert_eq!(concurrent.wait(Duration::ZERO).await, Err(Error::Uncertain));
            assert_eq!(service.refresh().await, Err(Error::Uncertain));
            let row = account.row.lock().unwrap();
            assert_eq!((row.sent, row.settled), (1, 1));
        }
    });
}
