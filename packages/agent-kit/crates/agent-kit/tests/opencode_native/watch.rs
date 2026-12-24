use super::oauth;
use canonic_agent_kit::opencode::{
    config::{
        Layer, Settings,
        watch::{Inputs, Live, Match, Root, Watch},
    },
    mcp::Plan,
    policy::Source,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path};

fn compare_files(project: &Path) -> Value {
    let hidden = project.join(".opencode");
    fs::create_dir(&hidden).expect("config directory");
    let outside = project.parent().expect("private root").join("guide.md");
    fs::write(&outside, "reviewed").expect("external target");
    let link = hidden.join("guide");
    symlink(&outside, &link).expect("reference");
    let missing = project.join("missing");
    let direct = project.join("opencode.json");
    let explicit = project.join("settings.jsonc");
    let agents = project.join("AGENTS.md");
    let claude = project.join("CLAUDE.md");
    let files = [
        direct.clone(),
        explicit.clone(),
        agents.clone(),
        claude.clone(),
    ];
    let roots = [
        Root {
            directory: &hidden,
            present: true,
            replaceable: true,
        },
        Root {
            directory: &missing,
            present: false,
            replaceable: true,
        },
    ];
    let inputs = Inputs::plan(
        &roots,
        &files,
        std::slice::from_ref(&link),
        Match::Folded,
        |path| Ok(Some(path.canonicalize().expect("linked file"))),
    )
    .expect("watch inputs");
    let selected = inputs
        .watches()
        .iter()
        .map(|watch| match watch {
            Watch::Directory(path) => json!({"type":"directory","path":path}),
            Watch::Entries { parent, names } => json!({"type":"entries","path":parent,
            "names":names.iter().map(|name|name.to_str().expect("file name")).collect::<Vec<_>>()}),
        })
        .collect::<Vec<_>>();
    let events = [
        hidden.clone(),
        hidden.join("OpenCode.JSONC"),
        hidden.join("other"),
        missing.clone(),
        direct.clone(),
        explicit.clone(),
        agents.clone(),
        claude.clone(),
        link.clone(),
        outside.clone(),
        outside.with_extension("tmp"),
    ]
    .map(|path| json!([path, inputs.contains(&path).expect("input")]));
    json!({"sources":{"project":[{"path":hidden,"present":true},{"path":missing,"present":false}],
        "direct":[direct],"explicit":explicit,"agents":[agents],"claude":[claude]},
        "references":[link],"targets":[outside],"selected":selected,"events":events})
}

#[test]
#[ignore = "requires the installed configuration plugin in offline isolation"]
fn isolated_config_watches_include_real_targets_and_policy_precedes_mcp_setup() {
    let mut live = Live::default();
    let mut cases = Vec::new();
    for policies in [
        json!([]),
        json!([{"action":"mcp.use","resource":"*","effect":"deny"}]),
        json!([{"action":"mcp.use","resource":"internal*","effect":"deny"}]),
        json!([]),
    ] {
        let info = json!({"mcp":{"servers":{
            "public":{"type":"local","command":["fixture"]},
            "internal-db":{"type":"remote","url":"https://example.org/mcp"}
        }},"policies":policies});
        let layer = Layer::parse(Source::Managed, &info.to_string()).unwrap();
        let token = live.begin();
        let inputs = Inputs::plan(&[], &[], &[], Match::Exact, |_| panic!()).unwrap();
        live.publish(token, inputs, Settings::resolve([layer]).unwrap())
            .unwrap();
        let names = Plan::visible(&live).collect::<Vec<_>>();
        cases.push(json!({"info":info,"names":names}));
    }
    oauth::exercise_fixture("AGENT_KIT_LIVE_CONFIG_WATCH", |project| {
        serde_json::to_vec(&json!({"files":compare_files(project),"cases":cases})).expect("input")
    });
}
