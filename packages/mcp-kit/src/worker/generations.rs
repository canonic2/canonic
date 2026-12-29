//! Origin-bound MCP execution on concurrently serving application generations.
//!
//! Native launch, version selection and product-handle lookup are adapters.
//! The driver keeps one host session and binds work before queueing it. A new
//! generation changes future dispatch without moving callbacks or resources.

use super::{Contract, Error, Failure, wire};
use crate::{Catalog, stdio};
use canonic_supervisor_kit::{self as process, generations as lifetime, protocol::Identity};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

/// Private application protocol versions, independent of executable source and
/// package versions. Products negotiate these alongside their complete driver
/// and product declarations; matching source hashes are not required.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    pub backend: u32,
    pub handles: u32,
    pub results: u32,
}

impl Protocol {
    /// Initial whole-application adapter contract.
    pub const V1: Self = Self {
        backend: 1,
        handles: 1,
        results: 1,
    };
}

/// Complete consumer application adapter. `call` executes the actual product
/// handler in the authenticated generation, including native agent adapters.
/// A resident clone dispatching to a small command worker does not implement
/// whole-application updates.
pub trait Implementation: lifetime::Backend {
    /// Authenticated private application/handle/result contracts.
    fn protocol(&self) -> Protocol;
    /// Complete supported broker declarations. Its resident value declares
    /// explicit protocol/policy versions, never application source identity.
    fn contract(&self) -> &Contract;
    /// Execute once on this generation, forwarding cancellation and progress.
    /// Continuation outcomes must proxy to this exact process and token.
    ///
    /// # Errors
    /// Neither failure variant authorizes replay. Unknown execution pins this
    /// generation until `settled` positively proves its execution has ended.
    fn call(
        &self,
        request: stdio::Request,
        context: &stdio::Context,
    ) -> Result<stdio::Outcome, Failure>;
    /// Prove all uncertain assignments in this process ended. This is not a
    /// health check or successful RPC; native reaping or exact settlement is
    /// required. Product resource holds remain independent.
    ///
    /// # Errors
    /// An observation failure preserves every uncertainty obligation.
    fn settled(&self) -> process::Result<bool> {
        Ok(false)
    }
}

/// Product-specific handle router. Bind exact tokens/IDs to an `Origin` when
/// they are created, and remove them only after product settlement. Routing
/// grants no authority; the source handler still validates every answer.
pub trait Router: Send + Sync + 'static {
    /// Select an existing owner, or independent admission to the latest backend.
    ///
    /// # Errors
    /// Refuse stale/unknown continuation handles instead of treating them as
    /// new work. Never infer ownership from a shared manager's successful RPC.
    fn origin(
        &self,
        request: &stdio::Request,
        context: Option<&crate::RequestContext>,
    ) -> Result<Option<Arc<Origin>>, Error>;
}

struct Process {
    implementation: Arc<dyn Implementation>,
    identity: Identity,
    failed: AtomicBool,
}

impl lifetime::Backend for Process {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn retire(&self, deadline: Instant) -> process::Result<()> {
        self.implementation.retire(deadline)
    }
}

/// Opt-in application-generation controller. All candidates count against the
/// process limit before launch; callers observe the latest installation again
/// after capacity becomes available instead of queueing native candidates.
pub struct Frontend {
    pool: lifetime::Pool<Process>,
    protocol: Protocol,
    contract: Mutex<Contract>,
    control: Mutex<()>,
    router: Arc<dyn Router>,
    attached: AtomicBool,
    bytes: AtomicUsize,
    max_bytes: usize,
    uncertain: Mutex<BTreeMap<String, Arc<lifetime::Call<Process>>>>,
    rejected: Mutex<Option<Process>>,
}

impl Frontend {
    /// Start from an authenticated ready application. The adapter must already
    /// have validated its artifact, native process and private channel. Writer
    /// authority stays in the product's existing exclusive manager/lock owner.
    ///
    /// # Errors
    /// Returns invalid bounds, identity or unsupported private protocol.
    pub fn new(
        active: Arc<dyn Implementation>,
        router: Arc<dyn Router>,
        generations: usize,
        obligations: usize,
        max_bytes: usize,
    ) -> Result<Arc<Self>, Error> {
        if max_bytes == 0 || max_bytes > 64 * 1024 * 1024 || active.protocol() != Protocol::V1 {
            return Err(Error::Contract);
        }
        let protocol = active.protocol();
        let contract = active.contract().clone();
        let process = implementation(active);
        Ok(Arc::new(Self {
            pool: lifetime::Pool::new(process, generations, obligations)?,
            protocol,
            contract: Mutex::new(contract),
            control: Mutex::new(()),
            router,
            attached: AtomicBool::new(false),
            bytes: AtomicUsize::new(0),
            max_bytes,
            uncertain: Mutex::new(BTreeMap::new()),
            rejected: Mutex::new(None),
        }))
    }

    /// Reserve capacity, then authenticate and prepare one application. A
    /// compatible ready successor takes new work immediately while old work
    /// drains. An incompatible candidate is retained solely for exact cleanup.
    ///
    /// # Errors
    /// Returns busy/capacity before launch, launch errors, or incompatibility.
    /// The launch adapter must retain any native process on uncertain failure.
    pub fn replace(
        &self,
        launch: impl FnOnce() -> Result<Arc<dyn Implementation>, Error>,
    ) -> Result<(), Error> {
        let _control = self.control.try_lock().map_err(|_| Error::Busy)?;
        if self.rejected.lock().map_err(|_| Error::Busy)?.is_some() {
            return Err(Error::Busy);
        }
        let preparation = self.pool.prepare()?;
        let candidate = launch()?;
        let candidate_protocol = candidate.protocol();
        let candidate_contract = candidate.contract().clone();
        let compatible = candidate_protocol == self.protocol
            && candidate_contract == *self.contract.lock().map_err(|_| Error::Busy)?;
        let candidate = implementation(candidate);
        let result = if compatible {
            preparation.publish(candidate)
        } else {
            preparation.retain(candidate)
        };
        if let Err((error, candidate)) = result {
            // Closing or identity refusal cannot abandon the launched process.
            // Keep its reserved capacity and native owner until cleanup proves
            // exit. No more launch is permitted while this slot is retained.
            *self
                .rejected
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(candidate);
            return Err(error.into());
        }
        if compatible {
            Ok(())
        } else {
            Err(Error::Contract)
        }
    }

    /// Secret-free process, call, resource and cleanup status.
    #[must_use]
    pub fn status(&self) -> lifetime::Status {
        let mut status = self.pool.status();
        if let Some(rejected) = &*self
            .rejected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            status.generations.push(lifetime::GenerationStatus {
                incarnation: rejected.identity.manager_id.clone(),
                build: rejected.identity.build.clone(),
                phase: lifetime::Phase::CleanupRequired,
                calls: 0,
                holds: 0,
            });
        }
        status
    }

    /// Reconcile uncertain execution using each exact source adapter, then
    /// retire only idle draining generations. No failed assignment is replayed.
    ///
    /// # Errors
    /// Returns failed observation or cleanup while retaining its obligations.
    pub fn reap(&self, deadline: Instant) -> Result<(), Error> {
        let _control = self.control.try_lock().map_err(|_| Error::Busy)?;
        let rejected = self.rejected.lock().map_err(|_| Error::Busy)?.take();
        if let Some(rejected) = rejected {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rejected.implementation.retire(deadline)
            }))
            .unwrap_or(Err(process::Error::Worker));
            if let Err(error) = result {
                *self.rejected.lock().map_err(|_| Error::Busy)? = Some(rejected);
                return Err(error.into());
            }
        }
        let uncertain: Vec<_> = self
            .uncertain
            .lock()
            .map_err(|_| Error::Busy)?
            .iter()
            .map(|(id, call)| (id.clone(), call.clone()))
            .collect();
        for (id, call) in uncertain {
            if call.backend().implementation.settled()? {
                self.uncertain.lock().map_err(|_| Error::Busy)?.remove(&id);
            }
        }
        self.pool.reap(deadline)?;
        Ok(())
    }

    /// Close independent admission. Existing owner routes remain valid.
    pub fn close(&self) {
        self.pool.close();
    }

    pub(crate) fn attach(
        self: &Arc<Self>,
        catalog: &Catalog,
        options: &stdio::Options,
    ) -> Result<Attachment, Error> {
        if self.pool.status().closing
            || !self
                .contract
                .lock()
                .map_err(|_| Error::Busy)?
                .matches(catalog, options)
        {
            return Err(Error::Contract);
        }
        self.attached
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Busy)?;
        Ok(Attachment(self.clone()))
    }

    pub(crate) fn reserve(
        self: &Arc<Self>,
        request: &stdio::Request,
        context: Option<&crate::RequestContext>,
    ) -> Result<Arc<Reservation>, Error> {
        let dispatch = if let Some(origin) = self.router.origin(request, context)? {
            if !origin
                .frontend
                .upgrade()
                .is_some_and(|frontend| Arc::ptr_eq(&frontend, self))
            {
                return Err(Error::Contract);
            }
            origin.hold.admit()?
        } else {
            self.pool.admit()?
        };
        if dispatch.backend().failed.load(Ordering::Acquire) {
            return Err(process::Error::Worker.into());
        }
        let bytes = wire::request_bytes(request, self.max_bytes).map_err(|_| Error::Contract)?;
        super::reserve(&self.bytes, bytes, self.max_bytes)?;
        Ok(Arc::new(Reservation {
            frontend: self.clone(),
            dispatch: Arc::new(dispatch),
            bytes,
        }))
    }

    pub(crate) fn finish(&self, deadline: Instant) -> Result<(), Error> {
        self.close();
        self.reap(deadline)?;
        if self.status().generations.is_empty() {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }

    pub(crate) fn publish_next(
        &self,
        receiver: &stdio::ChangeReceiver,
        session: &mut crate::Session,
    ) -> Option<Result<Vec<serde_json::Value>, crate::ConfigurationError>> {
        let _control = self.control.try_lock().ok()?;
        let mut contract = self.contract.lock().ok()?;
        let pending = receiver.try_recv().ok()?;
        let result = session.publish(pending.change.clone());
        if result.is_ok() {
            contract.changed(&pending.change);
        }
        Some(result)
    }
}

fn implementation(implementation: Arc<dyn Implementation>) -> Process {
    Process {
        identity: implementation.identity().clone(),
        implementation,
        failed: AtomicBool::new(false),
    }
}

pub(crate) struct Attachment(Arc<Frontend>);
impl Drop for Attachment {
    fn drop(&mut self) {
        self.0.attached.store(false, Ordering::Release);
    }
}

pub(crate) struct Reservation {
    frontend: Arc<Frontend>,
    dispatch: Arc<lifetime::Call<Process>>,
    bytes: usize,
}

impl Reservation {
    pub(crate) fn call(&self, request: stdio::Request, context: &stdio::Context) -> stdio::Outcome {
        self.execute(|| {
            self.dispatch
                .backend()
                .implementation
                .call(request, context)
        })
    }
    pub(crate) fn resume(&self, callback: impl FnOnce() -> stdio::Outcome) -> stdio::Outcome {
        self.execute(|| Ok(callback()))
    }
    fn execute(
        &self,
        callback: impl FnOnce() -> Result<stdio::Outcome, Failure>,
    ) -> stdio::Outcome {
        let process = self.dispatch.backend();
        if process.failed.load(Ordering::Acquire) {
            return stdio::Outcome::Method(Err(crate::RpcError::new(
                crate::rpc::INTERNAL_ERROR,
                "Application generation is unavailable; request was not dispatched",
            )));
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
        let (error, uncertain) = match outcome {
            Ok(Ok(outcome)) => return outcome,
            Ok(Err(Failure::Settled(error))) => (error, false),
            Ok(Err(Failure::Uncertain(error))) => (error, true),
            Err(_) => (
                crate::RpcError::new(
                    crate::rpc::INTERNAL_ERROR,
                    "Application exchange failed; effects may have occurred",
                ),
                true,
            ),
        };
        process.failed.store(true, Ordering::Release);
        if uncertain {
            self.frontend
                .uncertain
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(process.identity.manager_id.clone())
                .or_insert_with(|| self.dispatch.clone());
        }
        stdio::Outcome::Method(Err(error))
    }
    pub(crate) fn hold(&self) -> Result<Origin, Error> {
        Ok(Origin {
            frontend: Arc::downgrade(&self.frontend),
            hold: self.dispatch.hold()?,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.frontend.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Product workflow's exact source. This cannot be serialized, fabricated from
/// a build label or reconstructed from manager availability. Bind it to the
/// product's validated handle and release only on proven settlement.
pub struct Origin {
    frontend: Weak<Frontend>,
    hold: lifetime::Hold<Process>,
}

impl Origin {
    /// Secret-free source identity for product inspection.
    #[must_use]
    pub fn identity(&self) -> &Identity {
        &self.hold.backend().identity
    }
}
