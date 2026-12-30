//! A synthetic model conversation shared with the installed database comparison.
use canonic_agent_kit::opencode::models::updates::{Frame, Timeline};
use serde_json::{Value, json};

pub(super) fn tool(name: &str, version: u8) -> Value {
    json!({"name":name,"description":format!("revision {version}"),"inputSchema":{"type":"object"}})
}

pub(super) fn transcript() -> Vec<Value> {
    let mut timeline = Timeline::new("tenant", "main", 64 * 1024).expect("timeline");
    let mut cases = Vec::new();
    let user = (Some(1), json!({"id":"u","role":"user","content":"test"}));
    let mut history = vec![user.clone()];
    let read = tool("read", 1);
    let write = tool("write", 1);
    let mut apply = |timeline: &mut Timeline,
                     session: &str,
                     model: &str,
                     items: &[(Option<u64>, Value)],
                     tools: &[Value]| {
        let result = timeline
            .apply(
                &Frame {
                    model,
                    messages: items,
                    tools,
                },
                |_| true,
            )
            .expect("projected turn");
        cases.push(json!({
            "session":session,"model":model,"tools":tools,"items":items,
            "expected":{"tools":result.tools,"messages":result.messages,"replayed":result.replayed}
        }));
    };
    let model = "offline/chat";
    let original = std::slice::from_ref(&read);
    let remaining = std::slice::from_ref(&write);
    apply(&mut timeline, "main", model, &history, original);
    history.extend([
        (
            Some(2),
            json!({"id":"a","role":"assistant","content":"result"}),
        ),
        (None, json!({"role":"tool","content":[] })),
        (None, json!({"role":"tool","content":[] })),
    ]);
    apply(
        &mut timeline,
        "main",
        model,
        &history,
        &[read.clone(), write.clone()],
    );
    apply(
        &mut timeline,
        "main",
        model,
        &history,
        &[tool("read", 2), write.clone()],
    );
    history.push((
        Some(3),
        json!({"id":"follow","role":"user","content":"more"}),
    ));
    apply(&mut timeline, "main", model, &history, remaining);
    let saved = timeline.save().expect("private storage");
    timeline = Timeline::restore("tenant", "main", 64 * 1024, &saved).expect("resume");
    apply(&mut timeline, "main", model, &history[..4], original);
    apply(&mut timeline, "main", model, &history, remaining);
    let mut fork = timeline.fork("child", 2).expect("fork");
    apply(
        &mut fork,
        "child",
        model,
        &history[..4],
        &[tool("read", 2), write.clone()],
    );
    timeline.rewind(3);
    apply(&mut timeline, "main", model, &history[..4], original);
    timeline.clear_if_model_changed("offline/other");
    apply(&mut timeline, "main", "offline/other", &history, &[write]);
    timeline.clear();
    apply(&mut timeline, "main", "offline/other", &[user], &[read]);
    cases
}
