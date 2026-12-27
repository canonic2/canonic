//! Execute application futures on the existing bounded worker lanes.

use crate::{
    Client, RpcError, ServerInfo, rpc,
    stdio::{Context, Handler, Outcome, Request},
};
use std::time::Duration;
use tokio::runtime::Handle;

/// A handler backed by an async function. Construct with a running Tokio
/// handle with time enabled. Each dispatched call occupies its lane slot
/// until the future completes or is dropped on interruption. Keep blocking
/// work off the runtime and ensure application futures are cancellation-safe.
pub struct AsyncHandler<F> {
    runtime: Handle,
    info: ServerInfo,
    invoke: F,
}

impl<F> AsyncHandler<F>
where
    F: AsyncFn(Request, &Context) -> Outcome + Send + Sync + 'static,
{
    /// Registers the application callback. No runtime is created.
    pub fn new(runtime: Handle, info: ServerInfo, invoke: F) -> Self {
        Self {
            runtime,
            info,
            invoke,
        }
    }
}

impl<F> Handler for AsyncHandler<F>
where
    F: AsyncFn(Request, &Context) -> Outcome + Send + Sync + 'static,
{
    fn initialize(&self, _: &Client) -> Result<ServerInfo, RpcError> {
        Ok(self.info.clone())
    }

    fn call(&self, request: Request, context: &Context) -> Outcome {
        self.runtime.block_on(async {
            let mut work = std::pin::pin!((self.invoke)(request, context));
            while context.check().is_ok() {
                let wait = context.remaining().min(Duration::from_millis(25));
                if let Ok(outcome) = tokio::time::timeout(wait, work.as_mut()).await {
                    return outcome;
                }
            }
            Outcome::Method(Err(RpcError::new(
                rpc::REQUEST_CANCELLED,
                "Request stopped",
            )))
        })
    }
}
