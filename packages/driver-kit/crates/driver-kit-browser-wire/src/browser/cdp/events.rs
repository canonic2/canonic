//! Bounded CDP events: diagnostic loss is explicit, critical overflow is terminal.

use super::{Loss, MAX_CRITICAL_EVENTS, MAX_EVENT_BYTES, MAX_EVENTS, MAX_EVENTS_BYTES};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

/// Prefix bytes kept when compacting an oversized WebSocket frame event.
/// Exceeds the 2 KiB diagnostic text budget so projection keeps its exact prefix
/// and truncation boundary without retaining multi-MiB base64 payloads.
const WEBSOCKET_FRAME_PREFIX_BYTES: usize = 4096;

/// Private protocol data. Consumers must resolve ownership before acting on it.
#[derive(Debug)]
pub struct Event {
    pub method: String,
    pub session_id: Option<String>,
    pub params: Value,
}

impl Event {
    fn ignorable(&self) -> bool {
        (self.method == "Page.lifecycleEvent"
            && !matches!(
                self.params["name"].as_str(),
                Some("init" | "DOMContentLoaded" | "load" | "networkIdle")
            ))
            || (self.method.starts_with("Page.frame")
                && !matches!(
                    self.method.as_str(),
                    "Page.frameAttached"
                        | "Page.frameNavigated"
                        | "Page.frameDetached"
                        | "Page.frameRequestedNavigation"
                        | "Page.frameStoppedLoading"
                ))
    }

    fn critical(&self) -> bool {
        self.method.starts_with("Target.")
            || self.method.starts_with("Runtime.executionContext")
            || (self.method == "Page.lifecycleEvent"
                && matches!(
                    self.params["name"].as_str(),
                    Some("init" | "DOMContentLoaded" | "load" | "networkIdle")
                ))
            || matches!(
                self.method.as_str(),
                "Page.frameAttached"
                    | "Page.frameNavigated"
                    | "Page.frameDetached"
                    | "Page.frameRequestedNavigation"
                    | "Page.frameStoppedLoading"
                    | "Page.javascriptDialogOpening"
                    | "Tracing.tracingComplete"
                    | "HeapProfiler.resetProfiles"
                    | "Debugger.paused"
                    | "Debugger.resumed"
                    | "Page.javascriptDialogClosed"
                    | "Page.fileChooserOpened"
                    | "Page.screencastFrame"
                    | "Page.navigatedWithinDocument"
                    | "Page.documentOpened"
                    | "Runtime.bindingCalled"
                    | "Browser.downloadWillBegin"
                    | "Browser.downloadProgress"
                    | "Fetch.requestPaused"
                    | "Fetch.authRequired"
                    | "Input.dragIntercepted"
                    | "Inspector.detached"
                    | "Inspector.targetCrashed"
                    | "Inspector.targetReloadedAfterCrash"
                    // A dropped record would lose a page-registered passkey.
                    | "WebAuthn.credentialAdded"
                    | "WebAuthn.credentialAsserted"
                    | "WebAuthn.credentialUpdated"
                    | "WebAuthn.credentialDeleted"
            )
    }
}

/// Which noncritical event families experienced drops during a source gap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GapScope {
    pub console: bool,
    pub network: bool,
    pub websocket: bool,
    pub other: bool,
}

impl GapScope {
    pub const ALL: Self = Self {
        console: true,
        network: true,
        websocket: true,
        other: true,
    };

    pub fn from_method(method: &str) -> Self {
        if matches!(
            method,
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" | "Log.entryAdded"
        ) {
            Self {
                console: true,
                ..Self::default()
            }
        } else if method.starts_with("Network.webSocket") {
            Self {
                websocket: true,
                ..Self::default()
            }
        } else if method.starts_with("Network.") {
            Self {
                network: true,
                ..Self::default()
            }
        } else {
            Self::ALL
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.console |= other.console;
        self.network |= other.network;
        self.websocket |= other.websocket;
        self.other |= other.other;
    }
}

#[derive(Debug)]
pub enum EventItem {
    Event(Event),
    /// An oversized WebSocket frame whose `payloadData` was compacted to a
    /// bounded UTF-8 prefix while preserving its original encoded byte count.
    CompactedEvent {
        event: Event,
        payload_encoded_bytes: usize,
    },
    /// Only noncritical diagnostics were evicted; lifecycle events remain ordered.
    Gap {
        dropped: u64,
        scope: GapScope,
    },
}

type LifecycleKey = (Option<String>, String, String, String);

fn lifecycle_key(event: &Event) -> Option<LifecycleKey> {
    if event.method != "Page.lifecycleEvent" {
        return None;
    }
    Some((
        event.session_id.clone(),
        event.params["frameId"].as_str()?.to_owned(),
        event.params["loaderId"].as_str()?.to_owned(),
        event.params["name"].as_str()?.to_owned(),
    ))
}

/// Preserve oversized WebSocket frame metadata and a bounded payload prefix so
/// multi-MiB messages are recorded normally instead of dropping as a source gap.
/// Keeps `event.params` schema-pure and returns the original encoded byte length.
fn compact_websocket_frame(event: &mut Event, bytes: &mut usize) -> Option<usize> {
    if *bytes <= MAX_EVENT_BYTES
        || !matches!(
            event.method.as_str(),
            "Network.webSocketFrameReceived" | "Network.webSocketFrameSent"
        )
    {
        return None;
    }
    let response = event
        .params
        .get_mut("response")
        .and_then(Value::as_object_mut)?;
    let payload = response.get("payloadData").and_then(Value::as_str)?;
    if payload.len() <= WEBSOCKET_FRAME_PREFIX_BYTES {
        return None;
    }
    let original_len = payload.len();
    let end = payload.floor_char_boundary(WEBSOCKET_FRAME_PREFIX_BYTES);
    let prefix = payload[..end].to_owned();
    response.insert("payloadData".into(), Value::String(prefix));
    // Recompute the retained serialized size rather than subtracting decoded
    // payload bytes from raw JSON bytes, so heavily JSON-escaped text frames
    // (such as newlines or quotes) don't remain miscounted above MAX_EVENT_BYTES.
    if let Ok(encoded) = serde_json::to_vec(&event.params) {
        *bytes = encoded.len()
            + event.method.len()
            + event.session_id.as_deref().map_or(0, str::len)
            + 64;
    }
    Some(original_len)
}

#[derive(Default)]
struct Queue {
    items: VecDeque<(Event, usize, Option<usize>)>,
    lifecycle_keys: HashSet<LifecycleKey>,
    bytes: usize,
    critical: usize,
    dropped: u64,
    dropped_scope: GapScope,
    closed: bool,
    heap: Option<(String, Arc<Mutex<HeapData>>)>,
}

impl Queue {
    fn record_drop(&mut self, method: &str) {
        self.dropped = self.dropped.saturating_add(1);
        self.dropped_scope.merge(GapScope::from_method(method));
    }

    fn take_gap(&mut self) -> Option<EventItem> {
        if self.dropped == 0 {
            return None;
        }
        Some(EventItem::Gap {
            dropped: std::mem::take(&mut self.dropped),
            scope: std::mem::take(&mut self.dropped_scope),
        })
    }

    fn pop_event(&mut self) -> Option<EventItem> {
        let (event, bytes, compacted) = self.items.pop_front()?;
        self.bytes -= bytes;
        self.critical -= usize::from(event.critical());
        if let Some(key) = lifecycle_key(&event) {
            self.lifecycle_keys.remove(&key);
        }
        Some(match compacted {
            Some(payload_encoded_bytes) => EventItem::CompactedEvent {
                event,
                payload_encoded_bytes,
            },
            None => EventItem::Event(event),
        })
    }
}

struct HeapData {
    bytes: Vec<u8>,
    max: usize,
    truncated: bool,
}
/// An explicitly registered, bounded snapshot stream bypasses ordinary diagnostic eviction.
/// Its bytes survive reader loss and remain private to the registering owner.
pub struct HeapStream {
    data: Arc<Mutex<HeapData>>,
    owner: Buffer,
}
impl HeapStream {
    pub fn summary(&self) -> (usize, bool) {
        let data = self.data.lock().expect("Heap stream");
        (data.bytes.len(), data.truncated)
    }
    pub fn finish(self) -> (Vec<u8>, bool) {
        let mut data = self.data.lock().expect("Heap stream");
        (std::mem::take(&mut data.bytes), data.truncated)
    }
}
impl Drop for HeapStream {
    fn drop(&mut self) {
        let mut queue = self.owner.queue.lock().expect("CDP event owner");
        if queue
            .heap
            .as_ref()
            .is_some_and(|(_, data)| Arc::ptr_eq(data, &self.data))
        {
            queue.heap = None;
        }
    }
}

#[derive(Clone, Default)]
pub struct Buffer {
    queue: Arc<Mutex<Queue>>,
    notify: Arc<Notify>,
}

/// One protocol consumer; lifecycle/control events must be handled before public
/// references are exposed. An overflowing critical queue loses the connection.
pub struct Events(pub Buffer);

impl Buffer {
    pub fn push(&self, mut event: Event, mut bytes: usize) -> Result<(), Loss> {
        if event.ignorable() {
            return Ok(());
        }
        let compacted = compact_websocket_frame(&mut event, &mut bytes);
        let mut queue = self.queue.lock().expect("CDP event owner");
        if queue.closed {
            return Err(Loss::Closed);
        }
        let lifecycle = lifecycle_key(&event);
        if let Some(key) = &lifecycle
            && queue.lifecycle_keys.contains(key)
        {
            return Ok(());
        }
        if event.critical() && queue.critical == MAX_CRITICAL_EVENTS {
            return Err(Loss::EventCapacity);
        }
        if event.method == "HeapProfiler.addHeapSnapshotChunk"
            && let Some((session, data)) = &queue.heap
            && event.session_id.as_deref() == Some(session.as_str())
        {
            let chunk = event.params["chunk"].as_str().ok_or(Loss::Protocol)?;
            let mut data = data.lock().expect("Heap stream");
            let remaining = data.max.saturating_sub(data.bytes.len());
            data.truncated |= chunk.len() > remaining;
            data.bytes
                .extend_from_slice(&chunk.as_bytes()[..chunk.len().min(remaining)]);
            return Ok(());
        }
        if bytes > MAX_EVENT_BYTES {
            if event.critical() {
                return Err(Loss::EventCapacity);
            }
            queue.record_drop(&event.method);
        } else {
            while queue.items.len() >= MAX_EVENTS || queue.bytes + bytes > MAX_EVENTS_BYTES {
                let Some(index) = queue
                    .items
                    .iter()
                    .position(|(event, _, _)| !event.critical())
                else {
                    if event.critical() {
                        return Err(Loss::EventCapacity);
                    }
                    queue.record_drop(&event.method);
                    drop(queue);
                    self.notify.notify_one();
                    return Ok(());
                };
                let (removed_event, removed, _) =
                    queue.items.remove(index).expect("Known diagnostic event");
                if let Some(key) = lifecycle_key(&removed_event) {
                    queue.lifecycle_keys.remove(&key);
                }
                queue.bytes -= removed;
                queue.record_drop(&removed_event.method);
            }
            queue.bytes += bytes;
            queue.critical += usize::from(event.critical());
            if let Some(key) = lifecycle {
                queue.lifecycle_keys.insert(key);
            }
            queue.items.push_back((event, bytes, compacted));
        }
        drop(queue);
        self.notify.notify_one();
        Ok(())
    }

    pub fn close(&self) {
        self.queue.lock().expect("CDP event owner").closed = true;
        self.notify.notify_one();
    }
}

impl Events {
    pub fn heap_stream(&mut self, session: String, max: usize) -> Option<HeapStream> {
        if !(1024..=32 * 1024 * 1024).contains(&max) {
            return None;
        }
        let mut queue = self.0.queue.lock().expect("CDP event owner");
        if queue.closed || queue.heap.is_some() {
            return None;
        }
        let data = Arc::new(Mutex::new(HeapData {
            bytes: Vec::new(),
            max,
            truncated: false,
        }));
        queue.heap = Some((session, data.clone()));
        Some(HeapStream {
            data,
            owner: self.0.clone(),
        })
    }
    /// Drain events already ordered before a completed command reply. The
    /// single lifecycle consumer applies these before exposing new references.
    pub fn try_next(&mut self) -> Option<EventItem> {
        let mut queue = self.0.queue.lock().expect("CDP event owner");
        if let Some(gap) = queue.take_gap() {
            return Some(gap);
        }
        queue.pop_event()
    }

    pub async fn next(&mut self) -> Option<EventItem> {
        loop {
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut queue = self.0.queue.lock().expect("CDP event owner");
                if let Some(gap) = queue.take_gap() {
                    return Some(gap);
                }
                if let Some(item) = queue.pop_event() {
                    return Some(item);
                }
                if queue.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn diagnostic_byte_overflow_reports_loss_and_draining_releases_critical_capacity() {
        let buffer = Buffer::default();
        let mut events = Events(buffer.clone());
        let critical = || Event {
            method: "Target.targetDestroyed".into(),
            session_id: None,
            params: json!({}),
        };
        for _ in 0..MAX_CRITICAL_EVENTS {
            buffer.push(critical(), 64).unwrap();
        }
        assert_eq!(buffer.push(critical(), 64), Err(Loss::EventCapacity));
        assert!(matches!(events.try_next(), Some(EventItem::Event(_))));
        assert!(matches!(events.next().await, Some(EventItem::Event(_))));
        buffer.push(critical(), 64).unwrap();
        buffer.push(critical(), 64).unwrap();
        assert_eq!(buffer.push(critical(), 64), Err(Loss::EventCapacity));
        for _ in 0..MAX_EVENTS_BYTES / MAX_EVENT_BYTES {
            buffer
                .push(
                    Event {
                        method: "Network.dataReceived".into(),
                        session_id: None,
                        params: json!({}),
                    },
                    MAX_EVENT_BYTES,
                )
                .unwrap();
        }
        assert!(matches!(
            events.try_next(),
            Some(EventItem::Gap {
                dropped: 1,
                scope: GapScope {
                    console: false,
                    network: true,
                    websocket: false,
                    other: false,
                },
            })
        ));
        // The byte bound evicts only diagnostics even when many record slots
        // remain; all critical events survive in their original order.
        for _ in 0..MAX_CRITICAL_EVENTS {
            assert!(
                matches!(events.try_next(), Some(EventItem::Event(event)) if event.method == "Target.targetDestroyed")
            );
        }
        for _ in 0..MAX_EVENTS_BYTES / MAX_EVENT_BYTES - 1 {
            assert!(
                matches!(events.try_next(), Some(EventItem::Event(event)) if event.method == "Network.dataReceived")
            );
        }
        assert!(events.try_next().is_none());
    }

    #[test]
    fn oversized_websocket_frames_compact_without_reporting_a_gap() {
        let buffer = Buffer::default();
        let mut events = Events(buffer.clone());
        let encoded_len = 2 * 1024 * 1024 * 4 / 3;
        let payload = "A".repeat(encoded_len);
        buffer
            .push(
                Event {
                    method: "Network.webSocketFrameReceived".into(),
                    session_id: Some("session-acme".into()),
                    params: json!({
                        "requestId": "ws-1",
                        "timestamp": 1.0,
                        "response": {
                            "opcode": 2,
                            "mask": false,
                            "payloadData": payload,
                        }
                    }),
                },
                encoded_len + 128,
            )
            .unwrap();
        let Some(EventItem::CompactedEvent {
            event,
            payload_encoded_bytes,
        }) = events.try_next()
        else {
            panic!("Expected compacted WebSocket frame event, not a gap");
        };
        assert_eq!(event.method, "Network.webSocketFrameReceived");
        assert_eq!(payload_encoded_bytes, encoded_len);
        assert!(
            event.params["response"]
                .get("_payloadEncodedBytes")
                .is_none()
        );
        let retained = event.params["response"]["payloadData"].as_str().unwrap();
        assert_eq!(retained.len(), WEBSOCKET_FRAME_PREFIX_BYTES);
        assert!(events.try_next().is_none());

        // Heavily JSON-escaped text frames (600 KiB of `\n` -> ~1.2 MiB raw JSON)
        // must also compact to their actual serialized retained size without a gap.
        let escaped_text = "\n".repeat(600 * 1024);
        let escaped_params = json!({
            "requestId": "ws-escaped",
            "timestamp": 2.0,
            "response": {
                "opcode": 1,
                "mask": false,
                "payloadData": escaped_text,
            }
        });
        let raw_json_bytes = serde_json::to_vec(&escaped_params).unwrap().len() + 64;
        assert!(raw_json_bytes > MAX_EVENT_BYTES);
        buffer
            .push(
                Event {
                    method: "Network.webSocketFrameReceived".into(),
                    session_id: Some("session-acme".into()),
                    params: escaped_params,
                },
                raw_json_bytes,
            )
            .unwrap();
        let Some(EventItem::CompactedEvent {
            event,
            payload_encoded_bytes,
        }) = events.try_next()
        else {
            panic!("Expected compacted escaped-text WebSocket frame, not a gap");
        };
        assert_eq!(payload_encoded_bytes, 600 * 1024);
        assert_eq!(
            event.params["response"]["payloadData"]
                .as_str()
                .unwrap()
                .len(),
            WEBSOCKET_FRAME_PREFIX_BYTES
        );
        assert!(events.try_next().is_none());

        // An unclassified oversized event drops with GapScope::ALL so every
        // dependent subsystem fences safely.
        buffer
            .push(
                Event {
                    method: "Tracing.dataCollected".into(),
                    session_id: Some("session-acme".into()),
                    params: json!({}),
                },
                MAX_EVENT_BYTES + 1,
            )
            .unwrap();
        assert!(matches!(
            events.try_next(),
            Some(EventItem::Gap {
                dropped: 1,
                scope: GapScope::ALL,
            })
        ));
    }

    #[test]
    fn idle_lifecycle_duplicates_and_unused_frame_events_do_not_exhaust_critical_capacity() {
        let buffer = Buffer::default();
        let mut events = Events(buffer.clone());
        for _ in 0..MAX_CRITICAL_EVENTS + 100 {
            buffer
                .push(
                    Event {
                        method: "Page.lifecycleEvent".into(),
                        session_id: Some("session-acme".into()),
                        params: json!({
                            "frameId": "frame-1",
                            "loaderId": "loader-1",
                            "name": "networkIdle",
                            "timestamp": 1.0,
                        }),
                    },
                    128,
                )
                .unwrap();
            buffer
                .push(
                    Event {
                        method: "Page.lifecycleEvent".into(),
                        session_id: Some("session-acme".into()),
                        params: json!({
                            "frameId": "frame-1",
                            "loaderId": "loader-1",
                            "name": "networkAlmostIdle",
                            "timestamp": 1.0,
                        }),
                    },
                    128,
                )
                .unwrap();
            buffer
                .push(
                    Event {
                        method: "Page.frameResized".into(),
                        session_id: Some("session-acme".into()),
                        params: json!({}),
                    },
                    64,
                )
                .unwrap();
        }
        let mut lifecycle_seen = 0;
        let mut resized_seen = 0;
        while let Some(item) = events.try_next() {
            match item {
                EventItem::Event(event) if event.method == "Page.lifecycleEvent" => {
                    lifecycle_seen += 1;
                }
                EventItem::Event(event) if event.method == "Page.frameResized" => {
                    resized_seen += 1;
                }
                other => panic!("Unexpected item: {other:?}"),
            }
        }
        // Only the single deduplicated critical `networkIdle` is retained;
        // unused `networkAlmostIdle` and `Page.frameResized` are dropped at ingress.
        assert_eq!(lifecycle_seen, 1);
        assert_eq!(resized_seen, 0);
    }

    #[test]
    fn owned_heap_stream_accepts_large_chunks_bounds_retention_and_preserves_control_events() {
        let buffer = Buffer::default();
        let mut events = Events(buffer.clone());
        let stream = events
            .heap_stream("Acme".into(), 2 * MAX_EVENT_BYTES)
            .unwrap();
        assert!(events.heap_stream("other".into(), 1024).is_none());
        let chunk = "x".repeat(MAX_EVENT_BYTES + 1);
        buffer
            .push(
                Event {
                    method: "HeapProfiler.addHeapSnapshotChunk".into(),
                    session_id: Some("Acme".into()),
                    params: json!({"chunk":chunk}),
                },
                chunk.len() + 128,
            )
            .unwrap();
        assert_eq!(stream.summary(), (chunk.len(), false));
        assert!(events.try_next().is_none());
        buffer
            .push(
                Event {
                    method: "Page.javascriptDialogOpening".into(),
                    session_id: Some("Acme".into()),
                    params: json!({}),
                },
                128,
            )
            .unwrap();
        assert!(
            matches!(events.try_next(),Some(EventItem::Event(event)) if event.method=="Page.javascriptDialogOpening")
        );
        buffer
            .push(
                Event {
                    method: "HeapProfiler.addHeapSnapshotChunk".into(),
                    session_id: Some("Acme".into()),
                    params: json!({"chunk":chunk}),
                },
                chunk.len() + 128,
            )
            .unwrap();
        assert_eq!(stream.summary(), (2 * MAX_EVENT_BYTES, true));
        buffer.close();
        let (bytes, truncated) = stream.finish();
        assert_eq!(bytes.len(), 2 * MAX_EVENT_BYTES);
        assert!(truncated);
        assert!(events.heap_stream("Acme".into(), 1024).is_none());
    }
    #[test]
    fn heap_stream_registration_does_not_admit_foreign_chunks_and_drop_releases_its_slot() {
        let buffer = Buffer::default();
        let mut events = Events(buffer.clone());
        let stream = events.heap_stream("Acme".into(), 1024).unwrap();
        buffer
            .push(
                Event {
                    method: "HeapProfiler.addHeapSnapshotChunk".into(),
                    session_id: Some("other".into()),
                    params: json!({"chunk":"Acme foreign"}),
                },
                128,
            )
            .unwrap();
        assert_eq!(stream.summary(), (0, false));
        assert!(matches!(events.try_next(), Some(EventItem::Event(_))));
        drop(stream);
        assert!(events.heap_stream("Acme".into(), 1024).is_some());
    }
}
