//! Optional Tower service over the same dispatcher as the HTTP/1.1 driver.
//!
//! Mount [`McpService`] in a Tokio runtime with time enabled. Hold the
//! returned [`Server`] until shutdown. The host owns HTTP framing, TLS,
//! the socket write timeout and polling or dropping every response body.

mod body;
mod handler;
pub use body::Body;
pub use handler::AsyncHandler;

use super::{
    Driver, Event, Handler, HttpOptions, Live, Mailbox, Options, ServeError, Shared, Shutdown,
    admission::Work,
};
use crate::{
    Catalog,
    http::{EndpointPolicy, RequestHead, Response},
};
use ::http::{Request, request::Parts};
use bytes::Bytes;
use std::{
    convert::Infallible,
    future::{Future, poll_fn},
    pin::Pin,
    sync::{Arc, atomic::Ordering, mpsc},
    task::{Context, Poll},
    thread,
};
use tokio::sync::oneshot;
use tower_service::Service;

/// A cloneable Tower service accepting streaming HTTP bodies.
#[derive(Clone)]
pub struct McpService {
    shared: Arc<Shared>,
    shutdown: Shutdown,
}

/// The lifetime of one dispatcher. Dropping this handle requests shutdown.
#[must_use]
pub struct Server {
    shutdown: Shutdown,
    done: oneshot::Receiver<Result<(), ServeError>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.shutdown();
    }
}

impl Server {
    /// Stops admission and waits for live requests, responses and workers.
    /// Finish or drop outstanding bodies before waiting for shutdown.
    ///
    /// # Errors
    /// Reports dispatcher, publication or worker shutdown failures.
    pub async fn shutdown(mut self) -> Result<(), ServeError> {
        self.shutdown.shutdown();
        (&mut self.done)
            .await
            .map_err(|_| ServeError::Protocol("HTTP dispatcher stopped"))?
    }
}

impl McpService {
    /// Prepares one dispatcher on a dedicated thread. Call once at startup.
    /// Mount the MCP and protected-resource metadata paths on this service.
    ///
    /// # Errors
    /// Returns configuration and thread-start failures before serving requests.
    pub fn start(
        handler: Arc<impl Handler>,
        catalog: Arc<Catalog>,
        http: HttpOptions,
        options: Options,
        policy: EndpointPolicy,
    ) -> Result<(Self, Server), ServeError> {
        let shutdown = Shutdown::new();
        let stop = shutdown.clone();
        let (started, ready) = mpsc::sync_channel(1);
        let (complete, done) = oneshot::channel();
        thread::Builder::new()
            .name("mcp-tower".into())
            .spawn(move || {
                match Driver::start(handler, catalog, &http, &options, policy, &stop, None) {
                    Ok(driver) => {
                        if started.send(Ok(Arc::clone(&driver.shared))).is_err() {
                            stop.shutdown();
                        }
                        let _ = complete.send(driver.run(&stop));
                    }
                    Err(error) => {
                        let _ = started.send(Err(error));
                    }
                }
            })
            .map_err(ServeError::Spawn)?;
        let shared = ready
            .recv()
            .map_err(|_| ServeError::Protocol("HTTP dispatcher failed to start"))??;
        Ok((
            Self {
                shared,
                shutdown: shutdown.clone(),
            },
            Server { shutdown, done },
        ))
    }

    async fn request<B>(&self, request: Request<B>) -> ::http::Response<Body>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
    {
        let live = Arc::new(Live::new(&self.shared));
        if self.shutdown.requested()
            || self.shared.live.load(Ordering::SeqCst) > self.shared.max_connections
        {
            return body::fixed(Response::empty(503));
        }
        let (parts, body) = request.into_parts();
        if parts.headers.len() > super::MAX_HEADER_FIELDS
            || parts
                .headers
                .iter()
                .map(|(key, value)| key.as_str().len() + value.len() + 4)
                .sum::<usize>()
                > super::MAX_HEADER_BYTES
        {
            return body::fixed(Response::empty(431));
        }
        let head = Head {
            target: parts.uri.to_string(),
            parts,
        };
        if head.target.len() + head.parts.method.as_str().len() > super::MAX_REQUEST_LINE_BYTES {
            return body::fixed(Response::empty(414));
        }
        let cors = head.with(|h| self.shared.endpoint.cors(h));
        let fixed = |mut reply| {
            cors.apply(&mut reply);
            body::fixed(reply)
        };
        let admission = tokio::time::timeout(
            self.shared.read_timeout,
            admit(head, body, Arc::clone(&live)),
        )
        .await
        .unwrap_or_else(|_| Err(Response::empty(408)));
        let (admitted, grant, scopes) = match admission {
            Ok(Work::Request(admitted, grant, scopes)) => (admitted, grant, scopes),
            Ok(Work::Notification(None)) => return fixed(Response::accepted()),
            Ok(Work::Notification(Some(event))) => {
                return fixed(
                    if !self.shutdown.requested() && enqueue(&self.shared, event) {
                        Response::accepted()
                    } else {
                        Response::empty(503)
                    },
                );
            }
            Err(reply) => return fixed(reply),
        };
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let form = admitted.form;
        let mailbox = Arc::new(Mailbox::default());
        let event = Event::Submit {
            id,
            admitted,
            grant,
            scopes,
            mailbox: Arc::clone(&mailbox),
        };
        if self.shutdown.requested() || !enqueue(&self.shared, event) {
            return fixed(Response::empty(503));
        }
        body::response(live, mailbox, form, cors).await
    }
}

impl<B> Service<Request<B>> for McpService
where
    B: http_body::Body<Data = Bytes> + Send + 'static,
{
    type Response = ::http::Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let service = self.clone();
        Box::pin(async move { Ok(service.request(request).await) })
    }
}

struct Head {
    target: String,
    parts: Parts,
}

impl Head {
    fn with<R>(&self, apply: impl FnOnce(&RequestHead<'_>) -> R) -> R {
        let mut fields: Vec<_> = self
            .parts
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        if let Some(authority) = self.parts.uri.authority()
            && !self.parts.headers.contains_key(::http::header::HOST)
        {
            fields.push(("host", authority.as_str().as_bytes()));
        }
        apply(&RequestHead {
            method: self.parts.method.as_str(),
            target: &self.target,
            headers: &fields,
        })
    }
}

async fn admit<B>(head: Head, body: B, live: Arc<Live>) -> Result<Work, Response>
where
    B: http_body::Body<Data = Bytes> + Send,
{
    let checking = Arc::clone(&live);
    let (head, target) = tokio::task::spawn_blocking(move || {
        let target = head.with(|h| checking.0.check(h))?;
        Ok::<_, Response>((head, target))
    })
    .await
    .map_err(|_| Response::empty(500))??;
    target.check_length(
        &live.0,
        usize::try_from(body.size_hint().lower()).unwrap_or(usize::MAX),
    )?;
    let mut body = std::pin::pin!(body);
    let mut bytes = Vec::new();
    let mut batch = 0;
    loop {
        let Some(frame) = poll_fn(|cx| body.as_mut().poll_frame(cx)).await else {
            break;
        };
        let chunk = frame
            .map_err(|_| Response::empty(400))?
            .into_data()
            .map_err(|_| Response::empty(400))?;
        target.check_length(&live.0, bytes.len().saturating_add(chunk.len()))?;
        bytes.extend_from_slice(&chunk);
        // Even a run of immediately ready, empty frames must yield to the
        // runtime so the read timeout and other requests can make progress.
        batch += 1;
        if batch == 32 {
            tokio::task::yield_now().await;
            batch = 0;
        }
    }
    tokio::task::spawn_blocking(move || head.with(|h| target.receive(&live.0, h, &bytes)))
        .await
        .map_err(|_| Response::empty(500))?
}

fn enqueue(shared: &Shared, event: Event) -> bool {
    let sent = shared.events.try_send(event).is_ok();
    shared.dispatcher.wake();
    sent
}
