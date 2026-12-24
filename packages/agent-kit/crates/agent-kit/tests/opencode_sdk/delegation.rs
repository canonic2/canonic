use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::api::session::{
    Action,
    subagent::completion::{Decision, Policy, Round, Work},
};
use serde_json::Value;

#[path = "held.rs"]
mod held;
pub(super) use held::restart;

pub(super) async fn chronological(host: &mut Host, id: &str) -> Vec<Value> {
    let mut pages = canonic_agent_kit::opencode::api::MessagePages::new(id, 3, 24).unwrap();
    let mut rows = Vec::new();
    while let Some((op, input)) = pages.operation().unwrap() {
        rows.extend(pages.accept_bound(read(host, op, &input).await).unwrap());
    }
    rows
}

async fn notice(host: &mut Host, key: &Value, count: usize, reply: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let page = read(host, "session.message.list", key).await;
            let rows = page["data"].as_array().unwrap();
            let mut reports = Vec::new();
            for row in rows {
                if row["type"] == "synthetic" && row["metadata"]["source"] == "subagent" {
                    reports.push(row);
                }
                if row["type"] == "assistant" {
                    assert!(row.get("error").is_none(), "parent model failure");
                    for tool in row["content"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|p| p["type"] == "tool")
                    {
                        assert!(tool["name"] == "subagent");
                        assert!(tool["state"]["status"] != "error", "subagent tool failure");
                    }
                }
            }
            assert!(reports.len() <= count);
            if reports.len() == count {
                return reports
                    .into_iter()
                    .find(|row| row["text"].as_str().unwrap().contains(reply))
                    .expect("matching child answer")
                    .clone();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("automatic parent notification")
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let parent = read(
        host,
        "session.create",
        &json!({"location":location,"title":"delegation","model":{"providerID":"offline","id":"sample"}}),
    )
    .await;
    let id = parent["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    let mut child = String::new();
    let mut after = 0;
    for (i, reply) in ["result-alpha", "result-bravo"].into_iter().enumerate() {
        let text = if i == 0 {
            "delegate-case-one".into()
        } else {
            format!("delegate-case-two {child}")
        };
        offline_call(host, "session.prompt", &json!({"sessionID":id,"text":text})).await;
        let report = notice(host, &key, i + 1, reply).await;
        apply(host, id, Action::Wait).await;
        let target = report["metadata"]["childID"].as_str().unwrap();
        if i == 0 {
            target.clone_into(&mut child);
        } else {
            assert!(child == target);
        }
        let sub = json!({"sessionID":target});
        let info = read(host, "session.get", &sub).await;
        let (agent, display, model) = if i == 0 {
            ("general", "General", "sample")
        } else {
            ("explore", "Explore", "review")
        };
        assert!(info["parentID"] == id && info["agent"] == agent);
        assert!(
            info["model"]["id"] == model && info["model"]["providerID"] == "offline",
            "stored model for turn {}",
            i + 1
        );
        assert!(info["projectID"] == parent["projectID"]);
        let rows = chronological(host, target).await;
        // Both rounds use a stable, complete oldest-first history.
        let last = rows
            .iter()
            .rev()
            .find(|row| row["type"] == "assistant")
            .expect("completed child turn");
        assert!(
            last["model"]["id"] == model && last["model"]["providerID"] == "offline",
            "assistant model for turn {}",
            i + 1
        );
        let round = Round::begin(id, &info, Some(display), 1, after, Policy::Join).unwrap();
        let Decision::Ready(result) = round
            .assess(&info, 1, &Work::default(), (1..).zip(&rows))
            .unwrap()
        else {
            panic!("child still busy")
        };
        assert!(
            result.text.as_deref() == Some(reply),
            "selected turn {}",
            i + 1
        );
        assert!(
            report["metadata"] == result.metadata(),
            "child identity and outcome"
        );
        assert!(report["description"] == "Check selected sample");
        let body = report["text"].as_str().unwrap();
        assert!(body.contains(&format!("state=\"{}\"", result.state())));
        if i == 1 {
            assert!(!body.contains("result-alpha"));
        }
        after = rows.len() as u64;
    }
}
