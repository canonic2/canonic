//! iOS continuous-video and simulator preview worker helpers over Driver Kit media transport.
use crate::error::{Error, Result};
use canonic_driver_kit_media::media::{Frame, Health, Media, Preview, encode_packet};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc, watch};
use uuid::Uuid;

/// Register a physical iOS continuous-video preview stream with `media`.
#[cfg(target_os = "macos")]
pub async fn start_device_preview(
    media: &Media,
    source: Arc<crate::device_media::Source>,
    target: &Value,
) -> Result<Value> {
    let stream_id = Uuid::new_v4().to_string();
    let mut lifecycle = source.subscribe_latest();
    let initial = lifecycle
        .borrow()
        .clone()
        .ok_or_else(|| Error::new("FIRST_FRAME_TIMEOUT", "Device source has no frame"))?;
    let (frames, _) = watch::channel(Some(Arc::new(initial.media.clone())));
    let (delivery, _) = tokio::sync::broadcast::channel(64);
    let mut incoming = source.subscribe_frames();
    let output = delivery.clone();
    let latest = frames.clone();
    let (requests, mut commands) = mpsc::channel::<()>(8);
    let keyframes = source.request_sender();
    let health = Arc::new(Mutex::new(Health {
        last_seen: Instant::now(),
        encoded: 0,
        activity: "0".into(),
        alive: true,
    }));
    let worker_health = health.clone();
    let worker_id = stream_id.clone();
    let worker = tokio::spawn(async move {
        loop {
            tokio::select! {
                message=incoming.recv()=>{match message{
                    Ok(value)=>{
                        let mut frame=value.media.clone();frame.metadata["streamId"]=json!(worker_id);
                        let offset=24+u32::from_be_bytes(frame.packet[12..16].try_into().unwrap_or([0;4]))as usize;
                        match encode_packet(&frame.metadata,&frame.packet[offset..],1,value.key){Ok(packet)=>frame.packet=packet,Err(_)=>break}
                        match encode_packet(&frame.metadata,&value.format.description,2,true){Ok(packet)=>frame.configuration=Some(packet),Err(_)=>break}
                        let frame=Arc::new(frame);latest.send_replace(Some(frame.clone()));let _=output.send(frame);
                        if let Ok(mut h)=worker_health.lock(){h.last_seen=Instant::now();h.encoded+=1;}
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{let _=keyframes.try_send(());},
                    Err(_)=>break,
                }},
                command=commands.recv()=>{if command.is_none(){break;}let _=keyframes.try_send(());},
                changed=lifecycle.changed()=>{if changed.is_err()||lifecycle.borrow().is_none(){break;}},
                _=tokio::time::sleep(Duration::from_secs(10))=>break,
            }
        }
        latest.send_replace(None);
        if let Ok(mut h) = worker_health.lock() {
            h.alive = false;
        }
    });
    let profile = json!({"codec":"hevc","codecString":initial.media.metadata["codecString"],"payloadFraming":"length-prefixed-4","sourceMode":"continuous_video","fpsCeiling":60,"width":initial.format.width,"height":initial.format.height,"hardwareEncoder":"device"});
    media.insert_preview(
        stream_id.clone(),
        Preview {
            browser: false,
            _simulator: None,
            grants: Arc::default(),
            frames,
            slots: Arc::new(Semaphore::new(8)),
            worker,
            requests,
            health,
            _source: Some(Box::new(source)),
            delivery: Some(delivery),
        },
    )?;
    Ok(json!({
        "streamId": stream_id,
        "mediaUrl": format!("{}/v1/ios/streams/{stream_id}/media", media.address()),
        "grantBrokerPath": media.broker(),
        "state": "live",
        "profile": profile,
        "target": target
    }))
}

/// Register an iOS Simulator preview stream with `media`.
#[expect(
    clippy::too_many_lines,
    reason = "Preview admission and its subscription pump share one consumer lifetime"
)]
pub async fn start_simulator_preview(
    media: &Media,
    source: Arc<crate::simulator::Source>,
    target: &Value,
    format: &str,
) -> Result<Value> {
    let stream_id = Uuid::new_v4().to_string();
    let subscription = source.subscribe(format);
    subscription.keyframe();
    let mut subscribed_frames = subscription.frames.clone();
    let mut source_health = subscription.health.clone();
    let source = Arc::downgrade(&source);
    let worker_stream = stream_id.clone();
    let worker_target = target.clone();
    let (frames, mut readiness) = watch::channel(None);
    let (requests, mut commands) = mpsc::channel::<()>(16);
    let health = Arc::new(Mutex::new(Health {
        last_seen: Instant::now(),
        encoded: 0,
        activity: "0".into(),
        alive: true,
    }));
    let worker_health = health.clone();
    let sender = frames.clone();
    let worker = tokio::spawn(async move {
        let mut configuration = None;
        loop {
            tokio::select! {
                result = source_health.changed() => {
                    if result.is_err() { break; }
                    let Some(seen) = *source_health.borrow_and_update() else { break; };
                    if let Ok(mut health) = worker_health.lock() { health.last_seen = seen; }
                    continue;
                }
                command = commands.recv() => {
                    if command.is_none() { break; }
                    if let Some(source) = source.upgrade() { source.keyframe(); }
                    continue;
                }
                result = subscribed_frames.changed() => if result.is_err() { break; },
            }
            let Some(message) = subscribed_frames.borrow_and_update().clone() else {
                break;
            };
            let mut metadata = message.metadata.clone();
            metadata["streamId"] = json!(worker_stream);
            metadata["target"] = worker_target.clone();
            let key = metadata["keyframe"] == true;
            if metadata["codec"] == "h264" && key {
                let Ok(bytes) = crate::media::h264_configuration(&message.payload) else {
                    break;
                };
                let Ok(packet) = encode_packet(&metadata, &bytes, 2, true) else {
                    break;
                };
                configuration = Some(packet);
            }
            if metadata["codec"] == "h264" && configuration.is_none() {
                continue;
            }
            let Ok(packet) = encode_packet(&metadata, &message.payload, 1, key) else {
                break;
            };
            if let Ok(mut health) = worker_health.lock() {
                health.last_seen = Instant::now();
                health.encoded += 1;
                health.activity = metadata["activityCounter"].as_str().unwrap_or("0").into();
            }
            sender.send_replace(Some(Arc::new(Frame {
                packet,
                metadata,
                configuration: configuration.clone(),
                received: Instant::now(),
            })));
        }
        sender.send_replace(None);
        if let Ok(mut health) = worker_health.lock() {
            health.alive = false;
        }
    });
    let preview = Preview {
        browser: false,
        _simulator: Some(Box::new(subscription)),
        grants: Arc::default(),
        frames,
        slots: Arc::new(Semaphore::new(8)),
        worker,
        requests,
        health,
        #[cfg(target_os = "macos")]
        _source: None,
        delivery: None,
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if readiness.borrow().is_some() {
                return Ok::<(), Error>(());
            }
            readiness.changed().await.map_err(|_| {
                Error::new(
                    "NATIVE_STREAM_ENDED",
                    "Simulator preview ended before its first frame",
                )
            })?;
        }
    })
    .await
    .map_err(|_| {
        Error::new(
            "NATIVE_STREAM_UNAVAILABLE",
            "Simulator preview did not deliver a frame within five seconds",
        )
    })??;
    let frame = readiness
        .borrow()
        .clone()
        .ok_or_else(|| Error::new("NATIVE_STREAM_ENDED", "Simulator preview ended"))?;
    media.insert_preview(stream_id.clone(), preview)?;
    Ok(json!({
        "streamId": stream_id,
        "mediaUrl": format!("{}/v1/ios/streams/{stream_id}/media", media.address()),
        "grantBrokerPath": media.broker(),
        "state": "live",
        "profile": {
            "codec": format,
            "sourceMode": frame.metadata["sourceMode"],
            "fpsCeiling": 30,
            "width": frame.metadata["width"],
            "height": frame.metadata["height"],
            "hardwareEncoder": frame.metadata["hardwareEncoder"]
        },
        "target": target
    }))
}
