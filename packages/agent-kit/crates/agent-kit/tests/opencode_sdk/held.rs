use super::*;
use canonic_agent_kit::opencode::api::{
    automation::Jobs,
    session::subagent::restart::{Action as Restart, Activity, Recovery, Snapshot},
};

async fn running(host: &mut Host, parent: &str) -> Value {
    let filter = Jobs {
        session: Some(parent),
        kind: Some("subagent"),
        status: Some("running"),
        descendants: true,
    };
    let (name, input) = filter.operation();
    let rows = read(host, name, &input).await;
    filter.check(&rows).unwrap();
    rows
}

async fn checkpoint(host: &mut Host, parent: &Value, root: &Path) -> (String, Vec<u8>) {
    let id = parent["id"].as_str().unwrap();
    let (jobs, child) = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if root.join("waiting").is_file() {
                let page = running(host, id).await;
                if let Some(outer) = page
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["sessionID"] == id)
                {
                    let info = read(
                        host,
                        "session.get",
                        &json!({"sessionID":outer["childSessionID"]}),
                    )
                    .await;
                    if info["outcome"] == "succeeded" && page.as_array().unwrap().len() == 2 {
                        break (page, info);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("idle child and blocked leaf");
    let middle = child["id"].as_str().unwrap();
    let rows = jobs.as_array().unwrap();
    let outer = rows.iter().find(|row| row["sessionID"] == id).unwrap();
    let inner = rows.iter().find(|row| row["sessionID"] == middle).unwrap();
    let leaf = read(
        host,
        "session.get",
        &json!({"sessionID":inner["childSessionID"]}),
    )
    .await;
    let leaf_id = leaf["id"].as_str().unwrap();
    let round = Round::begin(id, &child, Some("General"), 3, 0, Policy::Join).unwrap();
    let work = Work {
        descendants: std::slice::from_ref(&leaf),
        jobs: std::slice::from_ref(inner),
        active: &[leaf_id],
        ..Work::default()
    };
    assert!(matches!(
        round.assess(&child, 3, &work, []),
        Ok(Decision::Wait)
    ));
    let pending = read(
        host,
        "session.message.list",
        &json!({"sessionID":id,"type":"synthetic"}),
    )
    .await;
    assert!(
        !pending["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["metadata"]["source"] == "subagent")
    );
    // This is a separate private host claim. No second delivery is sent.
    let record = Recovery::new(round, "msg_held").unwrap();
    let saved = serde_json::to_vec(&record).unwrap();
    let mut restored: Recovery = serde_json::from_slice(&saved).unwrap();
    let snapshot = Snapshot {
        parent: Some(parent),
        child: Some(&child),
        job: outer,
        generation: 3,
        activity: Activity::Idle,
    };
    assert_eq!(
        restored.recover(&snapshot, 0, |_| panic!()).unwrap(),
        Restart::Recheck
    );
    (middle.into(), saved)
}

pub(in super::super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
    root: &Path,
) {
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let parent = read(
        &mut host,
        "session.create",
        &json!({"location":{"directory":project},"title":"restart"}),
    )
    .await;
    let id = parent["id"].as_str().unwrap();
    offline_call(
        &mut host,
        "session.prompt",
        &json!({"sessionID":id,"text":"nested-parent"}),
    )
    .await;
    let (middle, saved) = checkpoint(&mut host, &parent, root).await;
    // Abruptly lose this private process while the nested fetch is blocked.
    drop(host);
    std::fs::write(root.join("restart"), "").unwrap();
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let key = json!({"sessionID":id});
    let report = notice(&mut host, &key, 1, "second-report").await;
    apply(&mut host, id, Action::Wait).await;
    let child = read(&mut host, "session.get", &json!({"sessionID":middle})).await;
    let rows = chronological(&mut host, &middle).await;
    let restored: Recovery = serde_json::from_slice(&saved).unwrap();
    let Decision::Ready(result) = restored
        .round()
        .assess(&child, 3, &Work::default(), (1..).zip(&rows))
        .unwrap()
    else {
        panic!("still held")
    };
    assert!(
        result.text.as_deref() == Some("first-report\n\nsecond-report"),
        "both final answers"
    );
    assert!(
        report["metadata"] == result.metadata(),
        "recovered identity"
    );
    assert!(
        report["text"]
            .as_str()
            .unwrap()
            .contains("first-report\n\nsecond-report")
    );
    assert!(running(&mut host, id).await == json!([]));
    let messages = read(&mut host, "session.message.list", &key).await;
    assert_eq!(
        messages["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["metadata"]["source"] == "subagent")
            .count(),
        1
    );
    host.close().await.unwrap();
}
