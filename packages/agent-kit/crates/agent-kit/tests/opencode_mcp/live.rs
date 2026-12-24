use canonic_agent_kit::opencode::{
    config::{
        Layer, Settings,
        watch::{Inputs, Live, Match},
    },
    mcp::Plan,
    policy::Source,
};
use serde_json::json;

pub(super) fn remote() -> (Live, Plan) {
    let mut live = Live::default();
    let token = live.begin();
    let inputs = Inputs::plan(&[], &[], &[], Match::Exact, |_| panic!()).expect("empty inputs");
    let doc = json!({"mcp":{"servers":{"docs":{"type":"remote","url":"https://example.com/mcp",
        "headers":{"X-Application":"one"},"oauth":{"client_id":"app","scope":"read"}}}}});
    let layer = Layer::parse(Source::Global, &doc.to_string()).expect("project");
    live.publish(token, inputs, Settings::resolve([layer]).expect("settings"))
        .expect("revision");
    let plan = Plan::from_live(&live, "docs", |_| panic!()).expect("visible");
    (live, plan)
}
