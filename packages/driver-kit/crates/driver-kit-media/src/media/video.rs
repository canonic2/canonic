//! H.264 feeds from a capture driver using the private viewer/grant transport.

use super::{Frame, Health, Media, Preview, encode_packet, h264_configuration, packet::h264_codec};
use crate::error::{Error, Result};
use canonic_driver_kit_core::video;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};

impl Media {
    /// Show a live H.264 feed to private viewers, without sound. Viewers report
    /// a stall after two seconds without a frame, and a new one starts at the
    /// next keyframe, so a source sends both regularly. Stopping the preview
    /// closes `source`, and closing `source` ends the preview.
    ///
    /// # Errors
    /// Reports an ID in use, or a source with no keyframe within five seconds.
    pub async fn video_preview(
        &self,
        id: &str,
        target: &Value,
        mut source: mpsc::Receiver<video::Frame>,
    ) -> Result<Value> {
        let first = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(frame) = source.recv().await {
                if frame.keyframe {
                    return Ok(frame);
                }
            }
            Err(Error::new(
                "NATIVE_STREAM_ENDED",
                "Video ended before its first keyframe",
            ))
        })
        .await
        .map_err(|_| {
            Error::new(
                "NATIVE_STREAM_UNAVAILABLE",
                "Video did not deliver a keyframe within five seconds",
            )
        })??;
        let mut encoder = Encoder {
            id: id.into(),
            target: target.clone(),
            codec: String::new(),
        };
        let first = Arc::new(encoder.encode(&first)?);
        let (frames, _) = watch::channel(Some(first.clone()));
        let (delivery, _) = broadcast::channel(64);
        let health = Arc::new(Mutex::new(Health {
            last_seen: Instant::now(),
            encoded: 1,
            activity: "video-source".into(),
            alive: true,
        }));
        let (latest, output, seen) = (frames.clone(), delivery.clone(), health.clone());
        let worker = tokio::spawn(async move {
            while let Some(frame) = source.recv().await {
                let Ok(frame) = encoder.encode(&frame) else {
                    break;
                };
                let frame = Arc::new(frame);
                // Stopping the preview clears its frame under this lock, so none can follow.
                let Ok(mut health) = seen.lock() else { break };
                if !health.alive {
                    break;
                }
                health.last_seen = Instant::now();
                health.encoded += 1;
                latest.send_replace(Some(frame.clone()));
                let _ = output.send(frame);
            }
            latest.send_replace(None);
            if let Ok(mut health) = seen.lock() {
                health.alive = false;
            }
        });
        let preview = Preview {
            browser: false,
            grants: Arc::default(),
            frames,
            slots: Arc::new(Semaphore::new(8)),
            worker,
            _simulator: None,
            // The source repeats keyframes, so nothing answers viewer requests.
            requests: mpsc::channel(1).0,
            health,
            #[cfg(target_os = "macos")]
            _source: None,
            delivery: Some(delivery),
        };
        self.register(id, preview)?;
        Ok(json!({
            "streamId": id,
            "mediaUrl": format!("{}/v1/desktop/streams/{id}/media", self.address),
            "grantBrokerPath": self.broker,
            "access": "read_only",
            "codec": "h264",
            "codecString": first.metadata["codecString"],
            "width": first.metadata["width"],
            "height": first.metadata["height"],
            "audio": false
        }))
    }
}

struct Encoder {
    id: String,
    target: Value,
    codec: String,
}

impl Encoder {
    fn encode(&mut self, frame: &video::Frame) -> Result<Frame> {
        // Viewers only use the configuration that comes with a keyframe.
        let configuration = frame
            .keyframe
            .then(|| h264_configuration(&frame.data))
            .transpose()?;
        if let Some(configuration) = &configuration {
            self.codec = h264_codec(configuration)?;
        }
        let metadata = json!({
            "streamId": self.id,
            "target": self.target,
            "seq": frame.sequence.to_string(),
            "frameId": format!("{}:{}", self.id, frame.sequence),
            "ptsNs": frame.time.as_nanos().to_string(),
            "timestampDomain": "stream_relative",
            "width": frame.width,
            "height": frame.height,
            "geometryVersion": format!("{}x{}", frame.width, frame.height),
            "codec": "h264",
            "codecString": self.codec,
            "payloadFraming": "annex-b",
            "keyframe": frame.keyframe,
            "sourceMode": "continuous_video",
            "privacy": "local"
        });
        let configuration = configuration
            .map(|configuration| encode_packet(&metadata, &configuration, 2, true))
            .transpose()?;
        Ok(Frame {
            packet: encode_packet(&metadata, &frame.data, 1, frame.keyframe)?,
            metadata,
            configuration,
            received: Instant::now(),
        })
    }
}
