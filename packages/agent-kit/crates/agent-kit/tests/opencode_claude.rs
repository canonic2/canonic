#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::{
    claude::{Change, Failure, ID, Probe, Registration, Scope, Source},
    models::{Binding, Selection},
    policy::Policies,
};
use serde_json::{Value, json};
use std::ops::ControlFlow::{Break, Continue};

#[cfg(feature = "sessions")]
#[path = "support/claude_control.rs"]
mod control;

const SCOPE: Scope<'static> = Scope {
    profile: "private",
    binding: Binding::Credential("acct"),
};

fn init(version: &str, rows: &[(&str, &str)]) -> Value {
    let models = rows
        .iter()
        .map(|(alias, wire)| {
            json!({
                "value":alias,"resolvedModel":wire,"displayName":"Sonnet 4.5",
                "description":"not stored","supportedEffortLevels":["medium","high"]
            })
        })
        .collect::<Vec<_>>();
    json!({"claude_code_version":version,"models":models,
        "account":{"apiProvider":"firstParty","tokenSource":"oauth","email":"excluded"}})
}

fn read(data: &Value) -> Probe {
    Probe::read(data, false).expect("probe")
}

#[test]
fn probes_validate_identity_skip_default_and_retain_partial_measurements() {
    let mut data = init(
        "2.1.247",
        &[
            ("default", "one"),
            ("sonnet", "two"),
            ("opus", "three"),
            ("haiku", "four"),
            ("other", "five"),
        ],
    );
    assert!(matches!(Probe::read(&data, false), Err(Failure::Version)));
    data["claude_code_version"] = json!("2.1.248");
    read(&data).measure(|_| panic!("unsupported"));
    data["claude_code_version"] = json!("2.1.257-preview");
    let mut probe = read(&data);
    let mut queried = Vec::new();
    probe.measure(|id| {
        queried.push(id.to_owned());
        match id {
            "sonnet" => Continue(Some(250_000)),
            "opus" => Continue(Some(1 << 54)),
            "haiku" => Continue(None),
            _ => Break(()),
        }
    });
    assert_eq!(queried, ["sonnet", "opus", "haiku", "other"]);
    assert_eq!(probe.models()[0].context_window, Some(250_000));
    assert!(
        probe.models()[1..]
            .iter()
            .all(|m| m.context_window.is_none())
    );
    data["account"]["tokenSource"] = json!("none");
    assert!(matches!(Probe::read(&data, false), Err(Failure::Login)));
    data["account"]["apiKeySource"] = json!("user");
    data["models"][2]["value"] = json!("sonnet");
    assert!(matches!(Probe::read(&data, false), Err(Failure::Invalid)));
}

#[test]
fn chat_updates_move_limits_with_models_and_recheck_only_once() {
    let mut state = Registration::new(SCOPE, None).unwrap();
    assert!(state.needs_refresh(None));
    let data = init("2.1.260", &[("opus", "v1"), ("past", "v0")]);
    let discovery = Source::Discovery(Some("a"));
    let updated = state
        .ready(SCOPE, discovery, read(&data), Some(("opus", 500_000)))
        .unwrap();
    assert_eq!(
        updated,
        Change {
            reload: true,
            persist: true,
            refresh: false
        }
    );
    assert!(!state.needs_refresh(None));
    assert!(!state.needs_refresh(Some("a")));
    let moved = init("2.1.260", &[("opus", "v2")]);
    assert!(
        state
            .ready(SCOPE, Source::Chat, read(&moved), None)
            .unwrap()
            .refresh
    );
    assert_eq!(
        state
            .ready(SCOPE, Source::Chat, read(&moved), None)
            .unwrap(),
        Change::default()
    );
    let saved = state.snapshot();
    assert!(saved["models"][0].get("contextWindow").is_none());
    assert_eq!(saved["models"][1]["hidden"], true);
    assert_eq!(saved["stamp"], "a");
    assert!(!saved.to_string().contains("excluded"));
    let mut restored = Registration::new(SCOPE, Some(&saved)).unwrap();
    assert!(restored.needs_refresh(Some("b")));
    let bump = Source::Discovery(Some("b"));
    assert_eq!(
        restored.ready(SCOPE, bump, read(&moved), None).unwrap(),
        Change {
            persist: true,
            ..Change::default()
        }
    );
    let replaces = init("2.1.260", &[("latest", "v2")]);
    restored.ready(SCOPE, bump, read(&replaces), None).unwrap();
    restored.context(SCOPE, "latest", 750_000).unwrap();
    let saved = restored.snapshot();
    let rows = &saved["models"];
    assert_eq!(rows[0]["id"], "opus");
    assert_eq!(rows[1]["id"], "latest");
    assert_eq!(rows[1]["hidden"], true);
    assert_eq!(rows[0]["contextWindow"], 750_000);
    assert_eq!(rows[1]["contextWindow"], 750_000);
    assert_eq!(
        restored.context(SCOPE, "opus", 750_000).unwrap(),
        Change::default()
    );
}

#[test]
fn application_policy_resolves_variants_without_adopting_other_provider_settings() {
    let mut state = Registration::new(SCOPE, None).unwrap();
    let mut data = init("2.1.257", &[("sonnet", "anthropic.claude-3-5-sonnet[1m]")]);
    for (provider, source, custom, billable) in [
        ("firstParty", "anthropic", false, false),
        ("bedrock", "amazon-bedrock", false, true),
        ("foundry", "azure", false, true),
        ("vertex", "google-vertex", false, true),
        ("mantle", "anthropic", false, true),
        ("vertex", "anthropic", true, false),
    ] {
        data["account"]["apiProvider"] = json!(provider);
        state
            .ready(
                SCOPE,
                Source::Chat,
                Probe::read(&data, custom).unwrap(),
                None,
            )
            .unwrap();
        let inventory = state.inventory(|name, id| {
            assert_eq!(name, source);
            (id == "claude-3-5-sonnet").then(|| {
                json!({"cost":[{"input":4}],
                "experimental":{"defaultVariant":"medium"},"headers":{"other":"excluded"}})
            })
        });
        let selection = Selection {
            provider: ID,
            model: "sonnet",
            binding: SCOPE.binding,
            variant: Some("high"),
        };
        let resolved = selection.resolve(&inventory, &Policies::default()).unwrap();
        assert_eq!(
            resolved.model["cost"].as_array().unwrap().len(),
            usize::from(billable)
        );
        assert_eq!(resolved.model["family"], "claude-sonnet");
        assert_eq!(resolved.model["experimental"]["defaultVariant"], "medium");
        assert_eq!(
            resolved.request,
            json!({"settings":{"effort":"high"},"headers":{},"body":{}})
        );
        assert!(
            Selection {
                binding: Binding::Credential("other"),
                ..selection
            }
            .resolve(&inventory, &Policies::default())
            .is_err()
        );
    }
}

#[test]
fn reject_stale_profile_reports_and_corrupt_storage_atomically() {
    let data = init("2.1.258", &[("sonnet", "old")]);
    let mut state = Registration::new(SCOPE, None).unwrap();
    state.ready(SCOPE, Source::Chat, read(&data), None).unwrap();
    let saved = state.snapshot();
    let foreign = Scope {
        profile: "other",
        ..SCOPE
    };
    assert!(state.context(foreign, "sonnet", 7000).is_err());
    assert!(
        state
            .ready(foreign, Source::Discovery(Some("stale")), read(&data), None)
            .is_err()
    );
    assert!(
        state
            .ready(
                SCOPE,
                Source::Discovery(Some("new")),
                read(&data),
                Some(("sonnet", 0))
            )
            .is_err()
    );
    assert_eq!(state.snapshot(), saved);
    let row = &saved["models"][0];
    assert!(Registration::new(SCOPE, Some(&json!({"models":[row,row]}))).is_err());
    let offline = Scope {
        profile: "offline",
        binding: Binding::Anonymous,
    };
    let mut idle = Registration::new(offline, Some(&saved)).unwrap();
    assert!(!idle.needs_refresh(Some("b")));
    assert_eq!(
        idle.inventory(|_, _| panic!("offline"))["models"],
        json!([])
    );
    assert!(
        idle.ready(offline, Source::Chat, read(&data), None)
            .is_err()
    );
}

#[test]
fn concurrent_projects_keep_the_new_stamp_and_unrelated_model_updates() {
    use canonic_agent_kit::opencode::claude::installation_stamp;
    let mut state = Registration::new(SCOPE, None).unwrap();
    let shim = std::env::current_exe().unwrap();
    let before = installation_stamp(&shim, Some(b"original")).unwrap();
    let after = installation_stamp(&shim, Some(b"updated")).unwrap();
    assert_ne!(before, after);
    let start = init("2.1.257", &[("sonnet", "v1")]);
    state
        .ready(SCOPE, Source::Discovery(Some(&before)), read(&start), None)
        .unwrap();
    let mut other = state.clone();
    let newer = init("2.1.260", &[("sonnet", "v1"), ("added", "v2")]);
    other
        .ready(SCOPE, Source::Discovery(Some(&after)), read(&newer), None)
        .unwrap();
    let change = state
        .reconcile(SCOPE, &other.snapshot(), |state| {
            state.context(SCOPE, "sonnet", 123_456)
        })
        .unwrap();
    assert!(change.persist && change.reload);
    let updated = state.snapshot();
    assert_eq!(updated["stamp"], after);
    assert_eq!(updated["models"][0]["contextWindow"], 123_456);
    assert_eq!(updated["models"][1]["id"], "added");
    assert!(
        state
            .reconcile(SCOPE, &other.snapshot(), |state| state
                .context(SCOPE, "missing", 1))
            .is_err()
    );
    assert_eq!(state.snapshot(), updated);
}

#[cfg(feature = "sessions")]
#[test]
fn interactive_discovery_shares_one_budget_and_keeps_confirmed_measurements() {
    use canonic_agent_kit::{
        opencode::claude::discovery::{ARGUMENTS, DiscoveryError, Mode, discover},
        sessions::{Error, Limits},
    };
    use std::time::Duration;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let run = |scenario: &str, mode, output_bytes| {
        let temp = tempfile::tempdir().unwrap();
        let limits = Limits {
            record_bytes: 4096,
            output_bytes,
            timeout: Some(Duration::from_secs(10)),
        };
        let result = runtime.block_on(async {
            discover(
                control::launch(temp.path(), scenario, ARGUMENTS),
                limits,
                mode,
                false,
            )
            .await
        });
        let calls = std::fs::read_to_string(temp.path().join("calls")).unwrap_or_else(|error| {
            panic!(
                "missing {scenario} fixture record ({error}), discovery error {:?}",
                result.as_ref().err()
            )
        });
        (result, calls)
    };
    let (data, calls) = run("normal", Mode::Measure, 8192);
    let data = data.unwrap();
    assert!(data.interrupted.is_none());
    assert_eq!(
        calls,
        "initialize\nset_model one\nget_context_usage\nset_model denied\nset_model two\nget_context_usage\n"
    );
    let rows = data.probe.models();
    assert_eq!(rows[0].context_window, Some(200_000));
    assert_eq!(rows[1].context_window, None);
    assert_eq!(rows[2].context_window, Some(1_000_000));
    let partial = run("interrupt", Mode::Measure, 8192).0.unwrap();
    assert!(partial.interrupted.is_some());
    assert_eq!(partial.probe.models()[0].context_window, Some(200_000));
    assert_eq!(partial.probe.models()[2].context_window, None);
    for (scenario, mode) in [("normal", Mode::Initialize), ("old", Mode::Measure)] {
        let (result, calls) = run(scenario, mode, 8192);
        assert!(result.is_ok());
        assert_eq!(calls, "initialize\n");
    }
    assert!(matches!(
        run("mismatch", Mode::Measure, 8192).0,
        Err(DiscoveryError::Transport(Error::Response))
    ));
    assert!(matches!(
        run("normal", Mode::Measure, 16).0,
        Err(DiscoveryError::Transport(Error::Limit))
    ));
}
