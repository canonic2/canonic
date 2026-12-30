use super::oauth;
use canonic_agent_kit::opencode::api::automation::tools::{Call, Receipt, Tool};
use serde_json::json;

#[test]
#[ignore = "requires installed automation tools in the isolated runtime"]
fn isolated_local_automation_tools_preserve_targets_and_project_views() {
    let caller = "ses_actor";
    let session = json!({"id":caller,"projectID":"project","location":{"directory":"/local"}});
    let action = json!({"type":"prompt","prompt":"Read the status","to":{"subagent":"check","model":"provider/model#fast"}});
    let trigger = json!({"type":"every","every":"1 hour","tz":"Asia/Tokyo"});
    let record = json!({
        "id":"aut_first","projectID":"project","sessionID":caller,"directory":"/local","name":"check",
        "trigger":trigger,"action":action,"tz":"Asia/Tokyo","status":"active","state":null,
        "time":{"created":1,"updated":1},"running":false,
        "nextDueAt":1_704_067_200_000_u64,"runCount":0
    });
    let mut cases = Vec::new();
    for tool in Tool::ALL {
        let input = match tool {
            Tool::List => json!({}),
            Tool::Create => json!({"name":"check","trigger":trigger,"action":action}),
            Tool::Update => json!({"id":"aut_first","state":null,"timeout":false}),
            _ => json!({"id":"aut_first"}),
        };
        let call = Call::bind(
            caller,
            &session,
            tool.path(),
            input.clone(),
            true,
            |_, _| Ok(record.clone()),
        )
        .unwrap();
        let bound = call.input().clone();
        let receipt = match tool {
            Tool::List => Receipt::Listed {
                now: "2024-01-01T00:00:00.000Z".into(),
                rows: vec![record.clone()],
            },
            Tool::Delete => Receipt::Removed,
            _ => Receipt::Saved(record.clone()),
        };
        let view = call
            .output(receipt, |zone, at| {
                assert_eq!(zone, "Asia/Tokyo");
                assert_eq!(at, 1_704_067_200_000);
                Ok("2024-01-01T09:00:00.000+09:00".into())
            })
            .unwrap();
        let name = tool.path().strip_prefix("automation.").unwrap();
        cases.push(json!({"name":name,"idempotent":tool.idempotent(),"input":input,"bound":bound,"view":view}));
    }
    let data = json!({"session":session,"record":record,"cases":cases});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_AUTOMATIONS",
        serde_json::to_vec(&data).unwrap(),
    );
}
