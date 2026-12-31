//! Rust-owned native recording jobs with bounded stop/finalization and evidence.
use crate::{
    artifacts,
    error::{Error, Result},
};
use canonic_driver_kit_media::Recording as Worker;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

struct Recording {
    worker: Worker<Value>,
    result: Option<Value>,
    temporary: PathBuf,
    android: Option<crate::android::AndroidRecording>,
}

#[derive(Default)]
pub struct Recordings {
    jobs: HashMap<String, Recording>,
}
impl Recordings {
    /// Session teardown releases terminal bookkeeping, never persisted evidence.
    pub(crate) fn forget(&mut self, id: &str) {
        self.jobs.remove(id);
    }
    #[cfg(target_os = "macos")]
    pub async fn start_device(
        &mut self,
        source: std::sync::Arc<crate::device_media::Source>,
        evidence: &Path,
        duration_ms: u64,
    ) -> Result<Value> {
        if !(100..=MAX_DURATION_MS).contains(&duration_ms) {
            return Err(Error::invalid("maxDurationMs must be 100..600000"));
        }
        let id = Uuid::new_v4().to_string();
        let temporary = evidence.join(format!(".{id}.partial.mp4"));
        let worker_id = id.clone();
        let evidence = evidence.to_owned();
        let worker_job = Worker::start(Duration::from_secs(10), |signal| async move {
            crate::device_media::record::run(source, &evidence, &worker_id, duration_ms, signal)
                .await
        });
        self.jobs.insert(
            id.clone(),
            Recording {
                worker: worker_job,
                result: None,
                temporary,
                android: None,
            },
        );
        Ok(
            json!({"recordingId":id,"status":"active","maxDurationMs":duration_ms,"finalizationBudgetMs":10000,"sizeLimitBytes":512*1024*1024,"codec":"hevc","container":"mp4","audio":false}),
        )
    }
    pub(crate) async fn start(
        &mut self,
        source: std::sync::Arc<crate::simulator::Source>,
        evidence: &Path,
        duration_ms: u64,
    ) -> Result<Value> {
        if !(100..=MAX_DURATION_MS).contains(&duration_ms) {
            return Err(Error::invalid("maxDurationMs must be 100..600000"));
        }
        let id = Uuid::new_v4().to_string();
        let temporary = evidence.join(format!(".{id}.partial.mp4"));
        let final_path = evidence.join(format!("{id}.mp4"));
        let path = temporary.clone();
        let worker_id = id.clone();
        let worker_job = Worker::start(Duration::from_secs(75), |signal| async move {
            let finalization = async {
                let result = source
                    .record_until(worker_id.clone(), path.clone(), duration_ms, signal)
                    .await?;
                let verification = verify_mp4(&path).await?;
                publish(&path, &final_path, &worker_id, result, verification)
            };
            tokio::time::timeout(Duration::from_millis(duration_ms + 90000), finalization)
                .await
                .map_err(|_| {
                    Error::new("TIMEOUT", "Recording finalization exceeded its deadline")
                })?
        });
        self.jobs.insert(
            id.clone(),
            Recording {
                worker: worker_job,
                result: None,
                temporary,
                android: None,
            },
        );
        Ok(
            json!({"recordingId":id,"status":"active","maxDurationMs":duration_ms,"finalizationBudgetMs":75000,"sizeLimitBytes":512*1024*1024,"codec":"h264","container":"mp4","audio":false}),
        )
    }
    /// Starts one owned Android screenrecord job bounded by the target's limit,
    /// which is also the default duration.
    pub(crate) async fn start_android(
        &mut self,
        serial: &str,
        evidence: &Path,
        requested_ms: Option<u64>,
    ) -> Result<Value> {
        let adapter = crate::android::Android::default();
        let limit = android_limit(adapter.recording_limit(serial).await?);
        let duration_ms = requested_ms.unwrap_or(limit);
        if !(100..=limit).contains(&duration_ms) {
            return Err(Error::invalid(format!(
                "This Android target records at most {limit} ms; choose maxDurationMs 100..{limit}"
            ))
            .details(json!({"targetMaxDurationMs":limit})));
        }
        let id = Uuid::new_v4().to_string();
        let temporary = evidence.join(format!(".{id}.partial.mp4"));
        let final_path = evidence.join(format!("{id}.mp4"));
        let path = temporary.clone();
        let worker_id = id.clone();
        let android = adapter.recording(serial, &id);
        let worker = android.clone();
        let worker_job = Worker::start(Duration::from_secs(140), |signal| async move {
            let finalization = async {
                let statistics = worker.run(&path, duration_ms, signal).await?;
                let verification = verify_mp4(&path).await?;
                publish(&path, &final_path, &worker_id, statistics, verification)
            };
            tokio::time::timeout(Duration::from_millis(duration_ms + 150000), finalization)
                .await
                .map_err(|_| {
                    Error::new("TIMEOUT", "Recording finalization exceeded its deadline")
                })?
        });
        self.jobs.insert(
            id.clone(),
            Recording {
                worker: worker_job,
                result: None,
                temporary,
                android: Some(android),
            },
        );
        Ok(
            json!({"recordingId":id,"status":"active","maxDurationMs":duration_ms,"targetMaxDurationMs":limit,"finalizationBudgetMs":140000,"sizeLimitBytes":512*1024*1024,"codec":"h264","container":"mp4","audio":false,"backend":"adb_screenrecord"}),
        )
    }
    pub async fn stop(&mut self, id: &str) -> Result<Value> {
        let recording = self
            .jobs
            .get_mut(id)
            .ok_or_else(|| Error::new("NOT_FOUND", "Recording does not exist"))?;
        if recording.result.is_none() {
            let result = match recording.worker.stop(Duration::from_secs(10)).await {
                Ok(Some(value)) => value.clone(),
                Ok(None) => {
                    return Ok(
                        json!({"recordingId":id,"status":"finalizing","retryAfterMs":1000,"bytes":recording.temporary.metadata().ok().map(|metadata|metadata.len())}),
                    );
                }
                Err(error) => {
                    json!({"recordingId":id,"status":"failed","error":error,"partialPath":if recording.temporary.is_file(){Some(&recording.temporary)}else{None}})
                }
            };
            recording.result = Some(result);
        }
        // Cache the operation result before awaiting cleanup: a cancelled stop
        // caller can resume cleanup without polling a completed JoinHandle twice.
        if recording
            .result
            .as_ref()
            .is_some_and(|result| result["error"]["details"].get("cleanupError").is_some())
        {
            return Ok(recording.result.clone().unwrap());
        }
        if let Some(android) = &recording.android {
            match android.cleanup().await {
                Ok(()) => {
                    recording.android.take();
                }
                Err(cleanup) => {
                    recording.result = Some(json!({"recordingId":id,"status":"failed",
                    "error":Error::new("CLEANUP_FAILED", "Android recording cleanup failed")
                        .details(json!({"result":recording.result,"cleanupError":cleanup})),
                    "partialPath":if recording.temporary.is_file(){Some(&recording.temporary)}else{None}}));
                }
            }
        }
        Ok(recording.result.clone().unwrap())
    }
    pub fn active(&self, id: &str) -> bool {
        self.jobs
            .get(id)
            .is_some_and(|r| r.android.is_some() || (r.result.is_none() && !r.worker.is_finished()))
    }
    pub async fn status(&mut self, id: &str) -> Result<Value> {
        let recording = self
            .jobs
            .get(id)
            .ok_or_else(|| Error::new("NOT_FOUND", "Recording does not exist"))?;
        if recording.worker.is_finished() {
            return self.stop(id).await;
        }
        Ok(recording.result.clone().unwrap_or_else(||json!({"recordingId":id,"status":if recording.worker.is_stopping(){"finalizing"}else{"active"},"durationMs":recording.worker.elapsed().as_millis(),"bytes":recording.temporary.metadata().ok().map(|m|m.len())})))
    }
}

/// Preserve finalized-video evidence even if its separate manifest cannot be written.
fn publish(
    temporary: &Path,
    final_path: &Path,
    id: &str,
    statistics: Value,
    verification: Value,
) -> Result<Value> {
    let artifact = artifacts::register(temporary, final_path, "video/mp4")?;
    let completed = json!({"recordingId":id,"status":statistics["status"],"artifact":artifact,"statistics":statistics,"verification":verification});
    let manifest = final_path.with_extension("json");
    artifacts::write(&manifest, &serde_json::to_vec_pretty(&completed)
        .map_err(|_|Error::new("INTERNAL", "Cannot encode recording manifest"))?)
        .map_err(|cause|Error::new(&cause.code, "Finalized recording is preserved but its manifest could not be published")
            .details(json!({"recordingId":id,"artifact":completed["artifact"],"manifestPath":manifest,"manifestPublished":false,"cause":cause})))?;
    Ok(completed)
}

/// Checks the MP4 container and, on macOS, decodes it with the native verifier.
async fn verify_mp4(path: &Path) -> Result<Value> {
    let mut header = [0; 12];
    {
        use std::io::Read;
        std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|_| Error::new("RECORDING_FAILED", "Recording is missing or truncated"))?;
    }
    if &header[4..8] != b"ftyp" {
        return Err(Error::new(
            "RECORDING_FAILED",
            "Recording is not an MP4 container",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let executable = std::env::current_exe()
            .map_err(|_| Error::new("INTERNAL", "Cannot resolve video verifier"))?;
        let output = crate::process::run(
            executable,
            &[
                "native-verify-video",
                "--path",
                path.to_str()
                    .ok_or_else(|| Error::invalid("Video path is not UTF-8"))?,
            ],
            Duration::from_secs(65),
            4096,
        )
        .await?;
        let verified: Value = serde_json::from_slice(&output.bytes).map_err(|_| {
            Error::new(
                "INVALID_ARTIFACT",
                "Video verifier returned invalid evidence",
            )
        })?;
        if verified["decodable"] != true || verified["verification"] != "full_track" {
            return Err(Error::new(
                "INVALID_ARTIFACT",
                "Video verifier did not establish full-track readability",
            ));
        }
        Ok(verified)
    }
    #[cfg(not(target_os = "macos"))]
    Ok(json!({"verification":"container_only","decodable":null}))
}

const MAX_DURATION_MS: u64 = 600_000;

pub(crate) fn android_limit(native: Option<u64>) -> u64 {
    native.map_or(MAX_DURATION_MS, |limit| limit.min(MAX_DURATION_MS))
}

#[cfg(test)]
mod tests;
