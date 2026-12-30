#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    plugins::{Candidate, Entry, Kind, Parts, discovered},
    policy::Source,
};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};

#[path = "opencode_plugins/activation.rs"]
mod activation;

#[path = "opencode_plugins/watch.rs"]
mod watch;

#[test]
fn plugin_controls_apply_in_order_and_keep_trusted_builtin_provenance() {
    let base = Layer::parse(
        Source::Global,
        &json!({"plugins":["*","-acme.*","-opencode.*"]}).to_string(),
    )
    .unwrap();
    let project = Layer::parse(
        Source::Hidden(0),
        &json!({"plugins":["acme.review",{"package":"@team/tool@1.*","options":{"strict":true}}]})
            .to_string(),
    )
    .unwrap();
    let settings = Settings::resolve([project, base]).unwrap();
    let plugins = settings.plugins().unwrap();
    let entries = plugins.entries();
    assert!(entries[0].control_only());
    assert!(!entries[4].control_only());
    assert_eq!(entries[4].options, Some(&json!({"strict":true})));
    let enabled = |id, kind| {
        plugins
            .selected(
                &Candidate {
                    id,
                    kind,
                    configured: "package",
                    resolved: "verified",
                },
                false,
            )
            .unwrap()
    };
    assert!(enabled("acme.review", Kind::Local));
    assert!(!enabled("acme.other", Kind::Remote));
    assert!(enabled("acme2.other", Kind::Local));
    assert!(enabled("opencode.config.policy", Kind::Builtin));
    assert!(enabled("opencode.provider.opencode", Kind::Builtin));
    assert!(!enabled("opencode.config.policy", Kind::Remote));
    assert!(!enabled("opencode.fork-notice", Kind::Builtin));
}

#[test]
fn resolved_and_configured_plugin_denials_survive_a_later_wildcard() {
    let managed = Layer::parse(
        Source::Managed,
        &json!({"policies":[
            {"action":"plugin.use","resource":"forbidden","effect":"deny"},
            {"action":"plugin.use","resource":"alias","effect":"deny"}
        ]})
        .to_string(),
    )
    .unwrap();
    let local = Layer::parse(Source::Project(1), r#"{"plugins":["*"]}"#).unwrap();
    let settings = Settings::resolve([local, managed]).unwrap();
    let plugins = settings.plugins().unwrap();
    for (configured, resolved) in [("alias", "reviewed"), ("package", "forbidden")] {
        assert!(
            !plugins
                .selected(
                    &Candidate {
                        id: "demo",
                        kind: Kind::Remote,
                        configured,
                        resolved
                    },
                    true
                )
                .unwrap()
        );
    }
    for bad in [
        json!(""),
        json!({"package":"-demo","options":{}}),
        json!({"package":"demo","options":false}),
    ] {
        assert!(Entry::parse(Source::Global, &bad).is_err());
    }
}

#[test]
fn discover_direct_files_and_resolve_local_parts_in_precedence_order() {
    let root = Path::new(if cfg!(windows) {
        "C:/repo/.opencode"
    } else {
        "/repo/.opencode"
    });
    let dir = root.join("plugins");
    let package = dir.join("demo");
    for source in [Source::Global, Source::System, Source::Hidden(1)] {
        assert!(discovered(source, root, &dir.join("direct.ts"), false));
        assert!(discovered(source, root, &package, true));
        assert!(!discovered(source, root, &package.join("nested.js"), false));
        assert!(!discovered(source, root, &dir.join("ignored.mjs"), false));
    }
    assert!(!discovered(Source::Project(1), root, &package, true));
    let mut files =
        BTreeSet::from(["server.js", "index.ts", "rpc.ts"].map(|name| package.join(name)));
    let parts = Parts::local(&package, &files);
    assert_eq!(parts.server, Some(package.join("server.js")));
    assert_eq!(parts.rpc, Some(package.join("rpc.ts")));
    files.remove(&package.join("server.js"));
    assert_eq!(
        Parts::local(&package, &files).server,
        Some(package.join("index.ts"))
    );
}
