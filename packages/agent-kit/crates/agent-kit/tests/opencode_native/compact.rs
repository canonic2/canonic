use super::*;
use canonic_agent_kit::opencode::acp::compaction::Timeline;

async fn record(agent: &mut Process, session: &str, project: Option<&Path>) -> String {
    let mut call = agent
        .begin(limits(), |client| {
            if let Some(cwd) = project {
                client.open(
                    Open::Load(session),
                    &Session {
                        cwd,
                        servers: &[],
                        additional_directories: Some(&[]),
                    },
                )
            } else {
                client.prompt(session, &[Content::Text("/compact")])
            }
        })
        .unwrap();
    let mut timeline = Timeline::new(session, 4, 524_288);
    let mut updates = 0;
    loop {
        match call.next().await.expect("compaction event") {
            Event::Update(update) => {
                if timeline
                    .apply(&update)
                    .expect("scoped compaction")
                    .is_some()
                {
                    updates += 1;
                }
            }
            Event::Reply {
                result: Ok(body), ..
            } => {
                if project.is_none() {
                    assert!(body["stopReason"] == "end_turn", "compaction stopped");
                }
                break;
            }
            Event::Notification { .. } => {}
            _ => panic!("unexpected compaction exchange"),
        }
    }
    let [entry] = timeline.entries() else {
        panic!("expected one compaction from {updates} updates")
    };
    assert!(
        entry.owner == session && entry.status == "completed",
        "incomplete compaction"
    );
    let text: String = entry
        .summary
        .iter()
        .filter_map(|v| v["text"].as_str())
        .collect();
    assert!(
        text.contains("Preserve the scoped note."),
        "missing summary"
    );
    if project.is_some() {
        assert_eq!(updates, 1);
    }
    entry.key.clone()
}

pub(super) async fn compare(agent: &mut Process, project: &Path, session: &str) {
    blocks(
        agent,
        session,
        &[Content::Text("acp-compact-start")],
        "note accepted",
        false,
    )
    .await;
    let key = record(agent, session, None).await;
    call(agent, |client| client.close(session)).await;
    let replayed = record(agent, session, Some(project)).await;
    assert!(replayed.eq(&key), "summary replaced on replay");
    blocks(
        agent,
        session,
        &[Content::Text("acp-compact-resume")],
        "note restored",
        false,
    )
    .await;
}
