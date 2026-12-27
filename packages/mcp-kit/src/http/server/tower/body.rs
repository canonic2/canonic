//! Pull one frame at a time from the bounded dispatcher mailbox.

use super::{Live, Mailbox};
use crate::{
    http::{Form, Response, SSE_KEEP_ALIVE, policy::Cors, server::Last, sse_event},
    stdio::PendingInput,
};
use bytes::Bytes;
use http_body::Frame;
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll},
};

enum Item {
    Event(Vec<u8>),
    Last(Last),
    End,
}

fn try_next(mailbox: &Mailbox) -> Option<Item> {
    let mut state = mailbox.lock();
    if let Some(bytes) = state.events.pop_front() {
        return Some(Item::Event(bytes));
    }
    if let Some(last) = state.last.take() {
        return Some(Item::Last(last));
    }
    state.ended.then_some(Item::End)
}

async fn next(mailbox: &Mailbox) -> Item {
    loop {
        if let Some(item) = try_next(mailbox) {
            return item;
        }
        mailbox.output.notified().await;
    }
}

struct Stream {
    live: Arc<Live>,
    mailbox: Arc<Mailbox>,
    waiting: Option<Pin<Box<dyn Future<Output = Option<Item>> + Send>>>,
    finished: bool,
}

impl Stream {
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        if self.waiting.is_none()
            && let Some(item) = try_next(&self.mailbox)
        {
            return Poll::Ready(Some(item));
        }
        let wait = self.live.0.keep_alive;
        let waiting = self.waiting.get_or_insert_with(|| {
            let mailbox = Arc::clone(&self.mailbox);
            Box::pin(async move { tokio::time::timeout(wait, next(&mailbox)).await.ok() })
        });
        let item = std::task::ready!(waiting.as_mut().poll(cx));
        self.waiting = None;
        Poll::Ready(item)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.finished {
            // Cancellation must still reach the dispatcher when its channel
            // is saturated. A queued submission checks its own flag as well.
            self.mailbox.cancelled.store(true, Ordering::Release);
            self.live.0.cancelled.store(true, Ordering::Release);
            self.live.0.dispatcher.wake();
        }
    }
}

/// A JSON response or a live SSE stream. Drop an unfinished stream to
/// cancel its work. An interim state is committed when its frame is yielded.
pub struct Body {
    first: Option<Bytes>,
    pending: Option<PendingInput>,
    stream: Option<Stream>,
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let body = self.get_mut();
        let bytes = if let Some(bytes) = body.first.take() {
            if let Some(interim) = body.pending.take() {
                interim.mark_delivered();
            }
            bytes
        } else if let Some(stream) = &mut body.stream {
            match std::task::ready!(stream.poll(cx)) {
                None => Bytes::from_static(SSE_KEEP_ALIVE),
                Some(Item::Event(bytes)) => Bytes::from(sse_event(&bytes)),
                Some(Item::Last(last)) => {
                    stream.finished = true;
                    body.stream = None;
                    let (response, interim) = last.into_response();
                    if let Some(interim) = interim {
                        interim.mark_delivered();
                    }
                    Bytes::from(sse_event(&response.body))
                }
                Some(Item::End) => {
                    stream.finished = true;
                    body.stream = None;
                    return Poll::Ready(None);
                }
            }
        } else {
            return Poll::Ready(None);
        };
        Poll::Ready(Some(Ok(Frame::data(bytes))))
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_none() && self.stream.is_none()
    }
}

pub(super) async fn response(
    live: Arc<Live>,
    mailbox: Arc<Mailbox>,
    form: Form,
    cors: Cors,
) -> ::http::Response<Body> {
    let mut stream = Stream {
        live,
        mailbox,
        waiting: None,
        finished: false,
    };
    let (mut response, pending, stream) = match next(&stream.mailbox).await {
        Item::Event(bytes) => {
            let mut response = Response::stream();
            response.body = sse_event(&bytes);
            (response, None, Some(stream))
        }
        Item::Last(last) => {
            stream.finished = true;
            let use_sse = form == Form::Stream && !last.keeps_status();
            let (mut response, pending) = last.into_response();
            if use_sse {
                let frame = sse_event(&response.body);
                response = Response::stream();
                response.body = frame;
            }
            (response, pending, None)
        }
        Item::End => {
            stream.finished = true;
            (Response::empty(503), None, None)
        }
    };
    cors.apply(&mut response);
    build(response, pending, stream)
}

pub(super) fn fixed(response: Response) -> ::http::Response<Body> {
    build(response, None, None)
}

fn build(
    response: Response,
    pending: Option<PendingInput>,
    stream: Option<Stream>,
) -> ::http::Response<Body> {
    let mut builder = ::http::Response::builder().status(response.status);
    for (key, value) in response.headers {
        builder = builder.header(key, value.as_ref());
    }
    let first = (!response.body.is_empty()).then(|| Bytes::from(response.body));
    builder
        .body(Body {
            first,
            pending,
            stream,
        })
        .unwrap_or_else(|_| {
            let mut error = ::http::Response::new(Body {
                first: None,
                pending: None,
                stream: None,
            });
            *error.status_mut() = ::http::StatusCode::INTERNAL_SERVER_ERROR;
            error
        })
}
