//! Real in-memory duplex pipes exercise the complete connection task and writer.

use super::*;
use crate::browser::dispatcher::fixtures::creates;
use std::time::Duration;
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

pub struct Fixture {
    reader: transport::Reader<ReadHalf<DuplexStream>>,
    writer: transport::Writer<WriteHalf<DuplexStream>>,
    pub host_writer_dropped: Arc<AtomicBool>,
}

struct ObservedWriter {
    inner: WriteHalf<DuplexStream>,
    dropped: Arc<AtomicBool>,
}

impl AsyncWrite for ObservedWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, bytes)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Drop for ObservedWriter {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

pub(super) fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

impl Fixture {
    pub async fn request(&mut self) -> Value {
        self.request_named("request").await
    }
    pub(super) async fn request_named(&mut self, stage: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(5), self.reader.read())
            .await
            .unwrap_or_else(|_| panic!("No complete driver request for {stage}"))
            .unwrap()
            .unwrap()
    }
    pub async fn send(&mut self, message: &Value) {
        self.writer.write(message).await.unwrap();
    }
}

pub async fn fixture(capacity: usize) -> (Connection, Events, Fixture) {
    let (host, peer) = tokio::io::duplex(capacity);
    let (read, write) = tokio::io::split(host);
    let host_writer_dropped = Arc::new(AtomicBool::new(false));
    let write = ObservedWriter {
        inner: write,
        dropped: host_writer_dropped.clone(),
    };
    let (peer_read, peer_write) = tokio::io::split(peer);
    let mut peer = Fixture {
        reader: transport::Reader::new(peer_read),
        writer: transport::Writer::new(peer_write),
        host_writer_dropped,
    };
    let driver = async {
        let initialize = peer.request_named("initialize").await;
        assert_eq!(initialize["params"]["sdkLanguage"], "javascript");
        for message in creates() {
            peer.send(&message).await;
        }
        peer.send(&json!({"id":initialize["id"],"result":{"playwright":{"guid":"playwright"}}}))
            .await;
        peer
    };
    let (connected, peer) = tokio::join!(
        Connection::open(read, write, super::super::DRIVER_VERSION, deadline()),
        driver
    );
    let (connection, events) = connected.unwrap();
    assert!(connection.status().ready);
    (connection, events, peer)
}
