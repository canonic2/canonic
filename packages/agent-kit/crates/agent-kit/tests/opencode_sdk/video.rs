use super::{
    inventory::read,
    pricing::{available, generate},
    *,
};
use canonic_agent_kit::opencode::api::{
    blob::Record,
    generate::{Status, VideoJob},
};
use serde_json::Value;

const GET: &str = "experimental.generate.video.get";

pub(super) fn configure(config: &mut Value) {
    config["providers"]["offline"]["models"]["clip"] = json!({
        "type":"video","name":"Sample clip","package":"@opencode/ai/providers/xai/videos",
        "settings":{"baseURL":"https://model.invalid/v1"}
    });
}

pub(super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    root: &Path,
) {
    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let _ = available(&mut client, root, "video", "clip").await;
    let input = json!({"model":{"id":"clip","providerID":"offline"},
        "prompt":"fixture motion","duration":5,"sound":false});
    let Output::Json(submitted) = generate(
        &mut client,
        root,
        "experimental.generate.video.create",
        &input,
    )
    .await
    else {
        panic!("video submission")
    };
    let job = VideoJob::started(submitted).unwrap();
    let id = job.id().to_owned();
    let key = job.poll_input().unwrap();
    let pending = read(&mut client, GET, &key).await;
    assert_eq!(pending["status"], "running");
    client.close().await.unwrap();

    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let _ = available(&mut client, root, "video", "clip").await;
    let mut job = VideoJob::resume(&id, read(&mut client, GET, &key).await).unwrap();
    tokio::time::timeout(Duration::from_secs(16), async {
        while let Some(input) = job.poll_input() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            job.refresh(read(&mut client, GET, &input).await).unwrap();
        }
    })
    .await
    .expect("video poll");
    assert_eq!(job.status(), Status::Completed);
    let records = job.state()["blobs"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    let record = Record::uploaded(records[0].clone(), 20, None).unwrap();
    let Output::Bytes(content) =
        offline_call(&mut client, "experimental.blob.content", &record.key()).await
    else {
        panic!("blob content")
    };
    assert_eq!(content.len(), 20);
    assert_eq!(&content[4..12], b"ftypisom");
    client.close().await.unwrap();
}
