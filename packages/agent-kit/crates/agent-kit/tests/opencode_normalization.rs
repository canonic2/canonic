#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    config::{
        Layer, Settings,
        normalize::{Kind, Review},
    },
    policy::{Action, Source},
};
use serde_json::json;

const INPUT: &str = r#"{"snapshot":true,"custom":"private"}"#;

#[test]
fn approval_binds_both_documents_and_keeps_workspace_authority() {
    let layer = Layer::workspace("console", Some("org"), INPUT).unwrap();
    let response = json!({"type":"normalized","encoded":{
        "snapshots":true, "policies":[{"action":"tool.use","resource":"run","effect":"deny"}]
    },"diagnostics":[{"kind":"conflict","path":["snapshots"],"message":"inspect"}]})
    .to_string();
    let review = || Review::parse(layer.clone(), &response).unwrap();
    assert_eq!(review().into_original().document(), layer.document());
    assert!(review().accept(|_| false).is_err());
    let approved = review()
        .accept(|r| {
            assert_eq!(r.source(), Source::Workspace);
            assert_eq!(r.original()["custom"], "private");
            assert_eq!(r.diagnostics()[0].kind, Kind::Conflict);
            assert_eq!(r.diagnostics()[0].path, ["snapshots"]);
            let next = r.candidate().unwrap();
            next["snapshots"] == true && next.get("custom").is_none()
        })
        .unwrap();
    let admin = Layer::parse(
        Source::System,
        r#"{"policies":[{"action":"integration.use","resource":"console#org","effect":"deny"}]}"#,
    )
    .unwrap();
    let visible = Settings::resolve([approved.clone()]).unwrap();
    assert_eq!(visible.values()["snapshots"], true);
    let withheld = Settings::resolve([approved, admin]).unwrap();
    assert!(withheld.values().get("snapshots").is_none());
    assert!(withheld.policies().blocked(Action::Tool, "run"));
}

#[test]
fn only_one_complete_result_can_reach_review_and_rejections_never_apply() {
    let layer = Layer::parse(Source::Global, INPUT).unwrap();
    for reply in [
        r#"{"type":"normalized","encoded":{"a":1,"a":2},"diagnostics":[]}"#,
        r#"{"type":"normalized","encoded":{},"source":"managed","diagnostics":[]}"#,
        r#"{"type":"rejected","encoded":{},"diagnostics":[]}"#,
        r#"{"type":"normalized","encoded":[],"diagnostics":[]}"#,
        r#"{"type":"normalized","encoded":{},"diagnostics":[]} {}"#,
        r#"{"type":"normalized","encoded":{}}"#,
        r#"{"type":"normalized","encoded":{},"diagnostics":[{"path":["private"],"kind":"other","message":""}]}"#,
    ] {
        assert!(Review::parse(layer.clone(), reply).is_err());
    }
    let rejected = Review::parse(layer,r#"{"type":"rejected","diagnostics":[{"kind":"invalid","path":["$"],"message":"invalid root"}]}"#).unwrap();
    assert!(rejected.candidate().is_none());
    assert_eq!(rejected.diagnostics()[0].kind, Kind::Invalid);
    assert!(rejected.accept(|_| panic!("no proposal")).is_err());
}

#[cfg(all(feature = "sessions", unix))]
#[path = "support/opencode.rs"]
mod support;

#[cfg(all(feature = "sessions", unix))]
#[test]
fn private_conversion_uses_stdin_and_checks_the_exit_and_output_limit() {
    use canonic_agent_kit::opencode::config::normalize::run;
    use std::path::Path;
    let dir = tempfile::tempdir().unwrap();
    let runner =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-normalizer.mjs");
    let execute = |mode: &str, output_bytes| {
        let mut command = support::node(dir.path());
        command.arg(&runner).arg(mode);
        let mut limits = support::limits();
        limits.output_bytes = output_bytes;
        support::runtime().block_on(run(
            Layer::parse(Source::Global, INPUT).unwrap(),
            command,
            limits,
        ))
    };
    let review = execute("ok", 1024).unwrap();
    assert_eq!(review.candidate().unwrap()["snapshots"], true);
    assert!(review.diagnostics().is_empty());
    assert!(
        review
            .accept(|r| r.original().get("custom").is_none())
            .is_err()
    );
    assert!(execute("fail", 1024).is_err());
    assert!(execute("ok", 8).is_err());
}
