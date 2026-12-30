#![cfg(all(feature = "opencode", feature = "relay", feature = "sessions"))]
use canonic_agent_kit::{
    opencode::{
        roles::{Role, Step},
        workers::{Disposition, Kind, Output, TOOL, classify, marker, review},
    },
    sessions::inference::{Format, Request, Tool},
};
use serde_json::{Value, json};

#[test]
fn stateless_generation_uses_only_the_selected_prompt_and_output() {
    use canonic_agent_kit::opencode::workers::{self, Operation, RESPOND};
    let task = workers::Request::parse(
        Operation::Llm,
        None,
        Some("prompt"),
        &json!({"system":"system","schema":{"type":"integer"}}),
    )
    .unwrap();
    let request = task
        .stateless(Format::Messages, "small", 64, "answer", None)
        .unwrap();
    assert_eq!(request.body()["messages"].as_array().unwrap().len(), 1);
    assert_eq!(request.body()["tools"][0]["name"], RESPOND);
    let raw = json!({"role":"assistant","content":[{"type":"tool_use","id":"a","name":RESPOND,"input":{"value":12}}],"stop_reason":"tool_use"});
    let reply = request.receive(&serde_json::to_vec(&raw).unwrap()).unwrap();
    let value = task.generated(&reply).unwrap();
    assert_eq!(task.output.unwrap().check(&value).unwrap(), 12);
}

fn numbers() -> Output {
    Output::new(json!({"type":"array","$defs":{"number":{"type":"integer"}},"items":{"$ref":"#/$defs/number"}})).expect("local schema")
}

#[test]
fn top_level_values_round_trip_without_disclosing_invalid_inputs() {
    let output = numbers();
    assert!(output.wrapped());
    assert_eq!(output.schema()["$defs"]["number"]["type"], "integer");
    assert_eq!(
        output.schema()["properties"]["value"]["items"]["$ref"],
        "#/$defs/number"
    );
    assert_eq!(
        output.check(&json!({"value":[7,8]})).unwrap(),
        &json!([7, 8])
    );
    for invalid in [
        json!([7]),
        json!({"value":[1],"other":42}),
        json!({"value":["secret"]}),
    ] {
        assert!(
            !output
                .check(&invalid)
                .unwrap_err()
                .to_string()
                .contains("secret")
        );
    }
    let schema =
        json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]});
    let object = Output::new(schema.clone()).unwrap();
    assert!(!object.wrapped());
    assert_eq!(object.schema(), &schema);
    let value = json!({"value":"ok"});
    assert_eq!(object.check(&value).unwrap(), &value);
    assert!(Output::new(json!({"$ref":"https://example.com/schema"})).is_err());
    assert!(Output::new(json!(false)).is_err());
}

#[test]
fn worker_run_is_optional_and_lasts_only_for_the_current_invocation() {
    let active = |run| marker("ses_A", Kind::Worker { run }, None);
    assert!(
        active(None).unwrap()["codemodeAgent"]
            .get("runID")
            .is_none()
    );
    for run in ["first", "second"] {
        assert_eq!(
            active(Some(run)).unwrap()["codemodeAgent"],
            json!({"childID":"ses_A","kind":"worker","structured":false,"runID":run})
        );
    }
    assert!(active(Some(" ")).is_err());
    assert!(active(Some("task\n1")).is_err());
    assert!(marker("ses_A/B", Kind::Worker { run: None }, None).is_err());
    let reusable = canonic_agent_kit::opencode::workers::closed_worker("ses_A").unwrap();
    assert_eq!(
        reusable["codemodeAgent"],
        json!({"childID":"ses_A","kind":"worker","structured":false,"closed":true})
    );
}

#[test]
fn replay_checks_turn_boundary_child_and_completion() {
    let output = numbers();
    let task = marker("ses_A", Kind::Agent { run: Some("task") }, Some(&output)).unwrap();
    let once = canonic_agent_kit::opencode::workers::closed("ses_A").unwrap();
    assert_eq!(
        once["codemodeAgent"],
        json!({"childID":"ses_A","structured":false,"closed":true})
    );
    assert_eq!(
        task["codemodeAgent"],
        json!({"kind":"agent","childID":"ses_A","structured":true,"schema":output.schema(),"wrapped":true,"runID":"task"})
    );
    let row = |id: &str, status: &str, input: Value| {
        json!({"type":"assistant","id":id,"sessionID":"ses_A","content":[
            {"type":"tool","name":TOOL,"state":{"status":status,"input":input}}
        ]})
    };
    let mut rows = vec![
        row("m1", "completed", json!({"value":[1]})),
        row("m2", "running", json!({"value":[2]})),
        row("m3", "completed", json!({"value":"wrong"})),
    ];
    assert_eq!(
        output.recorded("ses_A", &rows, None).unwrap(),
        Some(&json!([1]))
    );
    assert_eq!(output.recorded("ses_A", &rows, Some("m1")).unwrap(), None);
    rows.push(row("m4", "completed", json!({"value":[4]})));
    assert_eq!(
        output.recorded("ses_A", &rows, Some("m1")).unwrap(),
        Some(&json!([4]))
    );
    assert!(output.recorded("ses_A", &rows, Some("absent")).is_err());
    assert!(output.recorded("ses_B", &rows, None).is_err());
    rows.push(rows[0].clone());
    assert!(output.recorded("ses_A", &rows, None).is_err());
}

#[test]
fn terminal_step_accepts_a_direct_checked_value_without_executing_mixed_calls() {
    let output = numbers();
    let role = Role {
        model: None,
        system: None,
        steps: Some(2),
        request: None,
    };
    let mut turns = role.allowance();
    let ordinary = turns.reserve().unwrap();
    let last = turns.reserve().unwrap();
    assert_eq!(last, Step::FinalText);
    let reply = |content: Value| {
        let request = Request::new(
            Format::Messages,
            "small",
            None,
            "question",
            64,
            &[
                output.tool("Finish"),
                Tool {
                    name: "read",
                    description: "Read file",
                    schema: &json!({"type":"object"}),
                },
            ],
        )
        .expect("request");
        let bytes = serde_json::to_vec(
            &json!({"role":"assistant","content":content,"stop_reason":"tool_use"}),
        )
        .expect("fixture");
        request.receive(&bytes).expect("response")
    };
    let args = json!({"value":[1,2]});
    let finish = json!({"type":"tool_use","name":TOOL,"id":"a","input":args});
    let read = json!({"type":"tool_use","name":"read","id":"b","input":{}});
    let selected = Some(&output);
    let result = reply(json!([finish]));
    let action = reply(json!([read]));
    assert_eq!(
        review(selected, last, &result).unwrap(),
        Disposition::Result(&args["value"])
    );
    assert_eq!(review(None, last, &result).unwrap(), Disposition::Blocked);
    assert_eq!(
        review(selected, ordinary, &action).unwrap(),
        Disposition::Review
    );
    assert_eq!(
        review(selected, last, &action).unwrap(),
        Disposition::Blocked
    );
    assert_eq!(
        review(selected, ordinary, &reply(json!([read, finish]))).unwrap(),
        Disposition::Blocked
    );
    assert_eq!(
        classify(selected, ordinary, false, TOOL, &args).unwrap(),
        Disposition::Blocked
    );
    assert!(classify(selected, last, true, TOOL, &json!({})).is_err());
    assert!(turns.reserve().is_err());
}
