use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    api::loaded_directories,
    sdk::directory::{Change, Directory},
};
use serde_json::Value;

pub(super) async fn loaded(host: &mut Host) -> Vec<String> {
    let Output::Json(value) = offline_request(host, "debug.location.list", Input::Omitted).await
    else {
        panic!("loaded services")
    };
    loaded_directories(&value).unwrap()
}

pub(super) async fn resolve(host: &mut Host, path: &str) -> Value {
    read(
        host,
        "location.get",
        &json!({"location":{"directory":path}}),
    )
    .await
}

pub(super) async fn compare(host: &mut Host, root: &Path, project: &Path) {
    // The pinned debug handler rejects a relative directory before
    // reaching the writer. Never request a snapshot or its default path.
    let mapper = root.join("diagnostic-error.mjs");
    std::fs::write(
        &mapper,
        include_bytes!("../fixtures/opencode-generation-error.mjs"),
    )
    .expect("error classifier");
    let ticket = host
        .start(
            Target::Operation("debug.heapDump"),
            Input::Json(&json!({"directory":"relative"})),
            &Headers::new(),
        )
        .await
        .expect("invalid destination");
    let (answer, classification) = host
        .poll_with_failure(&ticket, 5000, &mapper)
        .await
        .expect("diagnostic refusal");
    observe(&ticket, &answer);
    assert!(matches!(answer, Poll::Failed));
    assert_eq!(
        classification.as_ref().and_then(|v| v["tag"].as_str()),
        Some("InvalidRequestError")
    );
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    let first = project.to_str().unwrap();
    let second = other.to_str().unwrap();
    let generation = host.directories();
    let value = resolve(host, first).await;
    let directory = generation.bind(first, value).unwrap();
    let retained = resolve(host, second).await;
    let before = loaded(host).await;
    assert!(
        [first, second]
            .into_iter()
            .all(|name| before.iter().any(|path| path == name))
    );
    let ticket = directory
        .change(host, Change::Evict, &Headers::new())
        .await
        .unwrap();
    assert!(generation.bind(second, retained).is_err());
    assert!(matches!(
        result(host, &ticket).await,
        Poll::Complete(Output::Undefined)
    ));
    let after = loaded(host).await;
    assert!(after.iter().all(|s| s != first) && after.iter().any(|s| s == second));
    let current = resolve(host, first).await;
    let rebound = Directory::bind(host, first, current).unwrap();
    assert_eq!(rebound.project()["id"], directory.project()["id"]);
    assert!(loaded(host).await.iter().any(|s| s == first));
}
