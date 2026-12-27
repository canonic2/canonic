//! Composable wrappers around admitted, in-process handler calls.
//!
//! The driver still owns validation, approval, scheduling, deadlines and
//! result encoding. Layers wrap [`Handler::call`] after dispatch. Install them
//! in the process that executes the handler, including a delegated worker.

mod rate;
mod spans;

pub use rate::{LimitError, RateLimit};
pub use spans::{OperationSpan, SpanStatus, Telemetry};

use crate::{
    Client, RequestContext, RpcError, ServerInfo, ToolCall, ToolResult, rpc,
    schema::ArgumentError,
    stdio::{Admission, ChangeSender, Context, DeadlineMessages, Handler, Outcome, Request},
};

/// One application service or policy. The first layer is the outermost.
pub trait Layer: Send + Sync + 'static {
    /// Runs once during construction. On failure clean up any partially
    /// acquired resources before returning.
    ///
    /// # Errors
    /// Return a diagnostic for the server operator to abort startup.
    fn setup(&self) -> Result<(), String> {
        Ok(())
    }

    /// Return an early outcome or invoke the remaining layers once.
    fn handle(&self, next: Next<'_>) -> Outcome {
        next.run()
    }

    /// Releases resources after the final handler reference is dropped.
    /// Implementations must not panic.
    fn teardown(&self) {}
}

/// The remainder of one call. A layer can inspect the request but cannot
/// replace validated arguments or dispatch the same request twice.
#[must_use]
pub struct Next<'a> {
    request: Request,
    context: &'a Context,
    layers: &'a [Box<dyn Layer>],
    handler: &'a dyn Handler,
}

impl<'a> Next<'a> {
    /// The driver's admitted work.
    #[must_use]
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// The driver's original cancellation, grant and progress context.
    #[must_use]
    pub fn context(&self) -> &'a Context {
        self.context
    }

    /// Continues the original call unless it has already been interrupted.
    #[must_use]
    pub fn run(self) -> Outcome {
        if self.context.check().is_err() {
            return Outcome::Method(Err(RpcError::new(
                rpc::REQUEST_CANCELLED,
                "Request stopped",
            )));
        }
        if let Some((layer, layers)) = self.layers.split_first() {
            layer.handle(Self { layers, ..self })
        } else {
            self.handler.call(self.request, self.context)
        }
    }
}

/// A layer refused startup. Earlier layers have already been torn down.
#[derive(Debug, thiserror::Error)]
#[error("cannot start handler layer {index}: {message}")]
pub struct SetupError {
    /// Zero-based position of the refused layer.
    pub index: usize,
    /// Application diagnostic for the server operator.
    pub message: String,
}

/// A handler whose layers start in declaration order and stop in reverse
/// order. The stack can be shared across connections.
pub struct Stack<H> {
    handler: H,
    layers: Vec<Box<dyn Layer>>,
}

impl<H: Handler> Stack<H> {
    /// Starts each layer exactly once before the handler can be served.
    ///
    /// # Errors
    /// Rejects more than 32 layers before setup. On a setup error, successfully
    /// started layers are torn down in reverse order.
    pub fn start(handler: H, layers: Vec<Box<dyn Layer>>) -> Result<Self, SetupError> {
        if layers.len() > 32 {
            return Err(SetupError {
                index: 32,
                message: "at most 32 layers".into(),
            });
        }
        let mut stack = Self {
            handler,
            layers: Vec::new(),
        };
        for (index, layer) in layers.into_iter().enumerate() {
            layer
                .setup()
                .map_err(|message| SetupError { index, message })?;
            stack.layers.push(layer);
        }
        Ok(stack)
    }
}

impl<H> Drop for Stack<H> {
    fn drop(&mut self) {
        while let Some(layer) = self.layers.pop() {
            layer.teardown();
        }
    }
}

impl<H: Handler> Handler for Stack<H> {
    fn connected(&self, changes: ChangeSender) {
        self.handler.connected(changes);
    }

    fn disconnected(&self) {
        self.handler.disconnected();
    }

    fn initialize(&self, client: &Client) -> Result<ServerInfo, RpcError> {
        self.handler.initialize(client)
    }

    fn admit(&self, request: &Request) -> Admission {
        self.handler.admit(request)
    }

    fn admit_context(&self, request: &Request, context: Option<&RequestContext>) -> Admission {
        self.handler.admit_context(request, context)
    }

    fn deadline_messages(&self, request: &Request) -> DeadlineMessages {
        self.handler.deadline_messages(request)
    }

    fn call(&self, request: Request, context: &Context) -> Outcome {
        Next {
            request,
            context,
            layers: &self.layers,
            handler: &self.handler,
        }
        .run()
    }

    fn invalid_arguments(&self, call: &ToolCall, error: &ArgumentError) -> ToolResult {
        self.handler.invalid_arguments(call, error)
    }
}
