use super::{oauth, prompt};
use canonic_agent_kit::opencode::{
    config::{
        Layer, Settings,
        normalize::{self, Kind},
    },
    policy::Source,
};
use serde_json::json;

#[test]
#[ignore = "requires isolated OpenCode core and command modules"]
fn isolated_command_and_config_text_matches_native_readers() {
    use canonic_agent_kit::opencode::{
        commands::parse_arguments, config::Reference, definitions::markdown::Document,
    };
    let args = [
        "O'Brien it’s it's end",
        "'' 'alpha beta' tail",
        "x [Image 1] and [image  12]x",
        "a 'unclosed b",
        "‘straight’ \"double phrase\" 'a b's",
        "!`literal` $1 $ARGUMENTS",
        "one\u{feff}two\u{85}three",
    ]
    .map(|input| json!([input, parse_arguments(input).unwrap()]));
    let markdown = [
        "---\nname: focus\nargument-hint: [doc:line] target\ntools.read: Scope: src\n---\nInspect\n",
        "---\ndescription: @org helper\nsummary: `log` view\nhint: % done\nnote: *important* step\n---\nBody",
        "---\ndescription: [Tag] hi\noptions: {list: [foo, 'bar]']}\nlist: [\n one, two\n]\n---\nBody\n",
    ].map(|source|{
        let doc=Document::parse(source).unwrap();
        json!([source,doc.fields,doc.body])
    });
    let source = json!({"text":"{env:MESSAGE}","rules":"{file:{env:DIR}/instructions.md}"});
    let env = json!({"MESSAGE":"{file:other}","DIR":"project"});
    let file = "\n  Note \"literal\" {env:MESSAGE}  \n";
    let expected = Layer::parse(Source::Global, &source.to_string())
        .unwrap()
        .expand_opencode(|token| {
            Ok(Some(match token {
                Reference::Environment(name) => env[name].as_str().unwrap().to_owned(),
                Reference::File(name) => {
                    assert_eq!(name, "project/instructions.md");
                    file.to_owned()
                }
            }))
        })
        .unwrap();
    let input = json!({"args":args,"markdown":markdown,"source":source,"env":env,
        "file":file,"expected":expected.document()});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_CONFIG_TEXT",
        serde_json::to_vec(&input).unwrap(),
    );
}

fn compare_servers(document: &serde_json::Value, candidate: &serde_json::Value) {
    use canonic_agent_kit::opencode::mcp::publication::Entry;
    for name in ["docs", "files", "private"] {
        let converted = Entry::from_legacy(&document["mcp"][name]).expect("legacy entry");
        assert_eq!(converted.value(), &candidate["mcp"]["servers"][name]);
    }
}

#[test]
#[ignore = "requires AGENT_KIT_LIVE_NORMALIZE with the pinned core on a disposable host"]
fn isolated_config_conversion_preserves_review_and_native_priority() {
    let document = json!({
        "snapshot":true, "snapshots":false, "autoupdate":"notify", "autoshare":true,
        "server":{"port":1234}, "custom":"review omissions",
        "skills":{"paths":["./skills"],"urls":["https://example.invalid/skills/"]},
        "compaction":{"reserved":2048,"preserve_recent_tokens":4096},
        "tools":{"read":false},"permission":{"edit":{"docs/*":"ask"}},
        "permissions":[{"action":"read","resource":"docs/*","effect":"allow"}],
        "instructions":["{env:PRIVATE}",42],
        "providers":{"local":{"models":{"test-model":{"variants":{
            "default":{"settings":{"reasoningEffort":"private-setting"}}
        }}}}},
        "experimental":{"mcp_timeout":2500,"automations":true},
        "mcp":{
            "docs":{"type":"local","command":["reviewed-only","serve"],"enabled":true,
                "protocol":"legacy","timeout":3200,"cwd":"tools","environment":{"NAME":"{env:NAME}"}},
            "files":{"type":"remote","url":"https://example.invalid/mcp","oauth":false,
                "protocol":"2026-07-28","codemode":false},
            "private":{"type":"remote","url":"https://example.invalid/account","enabled":false,
                "protocol":"legacy","oauth":{"client_id":"fixture","clientSecret":"{env:SECRET}",
                    "callbackPort":4444,"redirect_uri":"http://127.0.0.1:4444/callback","scope":"read"}}
        },
        "lsp":{"example":{"command":["unused"],"extensions":[".acme"]}},
        "plugin":[["example@1",{"flag":true}]]
    });
    let layer = Layer::parse(Source::Project(1), &document.to_string()).unwrap();
    let (_temp, command) = oauth::command("AGENT_KIT_LIVE_NORMALIZE");
    let review = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(normalize::run(layer, command, prompt::limits()))
        .unwrap();
    assert_eq!(review.source(), Source::Project(1));
    assert!(review.original() == &document);
    for kind in [
        Kind::Conflict,
        Kind::Invalid,
        Kind::Unsupported,
        Kind::Removed,
    ] {
        assert!(
            review.diagnostics().iter().any(|item| item.kind == kind),
            "missing {kind:?}"
        );
    }
    let value = review.candidate().unwrap();
    assert!(value["providers"].get("local").is_none());
    let invalid = review
        .diagnostics()
        .iter()
        .find(|item| item.kind == Kind::Invalid && item.path == ["providers", "local"])
        .expect("invalid provider");
    assert!(invalid.message.contains("models.test-model.variants"));
    assert!(
        review
            .diagnostics()
            .iter()
            .all(|item| !item.message.contains("private-setting"))
    );
    assert_eq!(value["snapshots"], false);
    assert_eq!(value["update"], "notify");
    assert_eq!(value["share"], "auto");
    assert_eq!(
        value["skills"],
        json!(["./skills", "https://example.invalid/skills/"])
    );
    assert_eq!(value["instructions"], json!(["{env:PRIVATE}"]));
    assert_eq!(value["compaction"]["keep"]["tokens"], 4096);
    assert_eq!(value["compaction"]["buffer"], 2048);
    assert_eq!(value["mcp"]["timeout"]["execution"], 2500);
    compare_servers(&document, value);
    assert_eq!(
        value["mcp"]["servers"]["docs"]["command"],
        json!(["reviewed-only", "serve"])
    );
    assert_eq!(value["plugins"][0]["package"], "example@1");
    assert_eq!(value["plugins"][0]["options"]["flag"], true);
    assert_eq!(value["lsp"], document["lsp"]);
    assert_eq!(value["permissions"][0]["effect"], "deny");
    assert_eq!(value["permissions"][1]["effect"], "ask");
    assert_eq!(value["permissions"][2]["effect"], "allow");
    let approved = review
        .accept(|r| {
            r.original()["custom"] == "review omissions"
                && r.candidate().unwrap().get("custom").is_none()
        })
        .unwrap();
    let resolved = Settings::resolve([approved]).unwrap();
    assert_eq!(resolved.values()["lsp"], document["lsp"]);
}
