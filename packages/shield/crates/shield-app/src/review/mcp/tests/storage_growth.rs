//! Checkpoint and derived-plan growth through the production storage owners.
use super::*;
use crate::{diagnostics::Log, mcp, review::files};
use std::{collections::BTreeSet, fs, sync::Arc, time::Instant};

fn isolated_project() -> (assert_fs::TempDir, Context, Connection) {
    let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let (root, context, connection) = fixture_with(&bundle);
    files::relocate_cache(&context, &root.path().join("fixture-cache")).unwrap();
    (root, context, connection)
}

fn samples<T>(mut action: impl FnMut(usize) -> T, mut check: impl FnMut(T)) -> Vec<u128> {
    (0..11)
        .filter_map(|sample| {
            let started = Instant::now();
            let result = action(sample);
            let elapsed = started.elapsed().as_micros();
            check(result);
            (sample >= 2).then_some(elapsed)
        })
        .collect()
}

fn add_retained_events(store: &Store, context: &Context, count: usize) {
    if count == 0 {
        return;
    }
    store
        .update_checkpoint(context, &|| Ok(()), |state| {
            let mut event = state
                .authorization_events
                .iter()
                .find(|event| event["kind"] == "proposal_created")
                .unwrap()
                .clone();
            event["details"]["fixture"] = json!("Acme review evidence. ".repeat(180));
            for _ in 0..count {
                event["event_id"] = json!(state.id("event"));
                state.authorization_events.push(event.clone());
            }
            Ok(Value::Null)
        })
        .unwrap();
}

fn checkpoint_growth(log: &Arc<Log>) {
    let (root, context, connection) = isolated_project();
    let cache = root.path().join("fixture-cache");
    files::load_in(root.path(), Some(&cache)).unwrap();
    let store = Store::open(root.path()).unwrap();
    let transport = mcp::tests::Transport::start(mcp::Server::for_review(context.clone()).unwrap());
    for frame in mcp::tests::initialize(&json!({}), "acme-growth-fixture") {
        transport.send(&frame);
    }
    assert!(transport.receive()["result"].is_object());
    let mut proposals = 0;
    let mut added_events = 0;
    for (case, (retained, extra_events)) in [(0, 0), (8, 0), (32, 0), (32, 240), (32, 960)]
        .into_iter()
        .enumerate()
    {
        // Every attempt adds the same rule under its own key, so each one
        // supersedes the last and only the newest stays pending.
        for index in proposals..retained {
            let reply = invoke(
                &context,
                &connection,
                "policy_propose",
                json!({"change":{"kind":"rule_add","rule":rule("acme-growth","allow")},"idempotency_key":format!("acme-{index:03}")}),
            );
            assert!(reply["error"].is_null(), "{reply}");
        }
        proposals = retained;
        add_retained_events(&store, &context, extra_events - added_events);
        added_events = extra_events;
        let (baseline, pending_upgrade) = store.read_diagnostic_checkpoint().unwrap();
        assert!(!pending_upgrade);
        let pending = baseline
            .proposals
            .iter()
            .filter(|row| row.status == "pending")
            .count();
        assert_eq!(pending, usize::from(retained > 0));
        let events = baseline.authorization_events.len();
        assert!(events >= extra_events + retained);
        let path = root.path().join(".shield/state/state.json");
        let checkpoint = fs::read(&path).unwrap();
        let check = |state: (review::model::State, bool)| {
            assert!(!state.1);
            assert_eq!(state.0.project_id, baseline.project_id);
            assert_eq!(state.0.proposals.len(), retained);
            assert_eq!(state.0.authorization_events.len(), events);
        };
        let checkpoint_us = samples(|_| store.read_diagnostic_checkpoint().unwrap(), check);
        let status_us = samples(
            |index| transport.call(json!(2 + case * 16 + index), "status", &json!({})),
            |reply| {
                assert_eq!(reply["result"]["isError"], false, "{reply}");
                let data = &reply["result"]["structuredContent"]["data"];
                assert_eq!(data["pending_configuration_total"], pending, "{data}");
            },
        );
        let trace = log.request("fixture", "checkpoint", None, None).unwrap();
        {
            let _scope = trace.enter();
            check(store.read_diagnostic_checkpoint().unwrap());
        }
        assert_eq!(trace.recorded_count("state.checkpoint_reads"), 1);
        assert_eq!(
            trace.recorded_count("state.read_bytes"),
            checkpoint.len() as u64
        );
        assert_eq!(trace.recorded_count("history.captures"), 0);
        assert_eq!(trace.recorded_count("policy.preparations"), 0);
        trace.finish("success");
        assert_eq!(fs::read(&path).unwrap(), checkpoint);
        println!(
            "checkpoint_growth {}",
            json!({"retained_proposals":retained,"pending_proposals":pending,
            "authorization_events":events,"fixture_events":extra_events,"bytes":checkpoint.len(),
            "checkpoint_us":checkpoint_us,"mcp_status_us":status_us})
        );
    }
    assert!(transport.close().1.is_ok());
}

fn write_rules(root: &Path, count: usize, revision: usize) -> usize {
    let rules: Vec<_> = (0..count)
        .map(|index| {
            let name = if index == 0 { format!("acme-edit-{revision:03}") } else { format!("acme-program-{index:04}") };
            json!({"id":format!("acme-rule-{index:04}"),"decision":"allow","reason":"Acme growth fixture",
                "conditions":{"domain":"argv","executable":name,"arguments":{"kind":"any"}}})
        })
        .collect();
    let source = json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1"],"rules":rules}).to_string();
    fs::write(root.join(".shield/rules.yml"), &source).unwrap();
    source.len()
}

fn plan_cache_growth(log: &Arc<Log>, rules: usize) {
    let (root, _context, _connection) = isolated_project();
    let root = root.path();
    let cache = root.join("fixture-cache");
    fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    let source_bytes = write_rules(root, rules, 0);
    let base = files::load_in(root, Some(&cache)).unwrap();
    let mut keys = BTreeSet::from([base.digest.clone()]);
    let mut revisions = BTreeSet::from([base.evaluator.revision().to_owned()]);
    let mut cold_us = Vec::new();
    for count in 1..=128 {
        if count > 1 {
            assert_eq!(write_rules(root, rules, count - 1), source_bytes);
            let started = Instant::now();
            let policy = files::load_in(root, Some(&cache)).unwrap();
            cold_us.push(started.elapsed().as_micros());
            assert!(keys.insert(policy.digest));
            assert!(revisions.insert(policy.evaluator.revision().to_owned()));
        }
        if ![1, 32, 128].contains(&count) {
            continue;
        }
        // Compare the same policy and key at each cache size.
        write_rules(root, rules, 0);
        let check = |policy: files::Policy| {
            assert_eq!(policy.digest, base.digest);
            assert_eq!(policy.evaluator.revision(), base.evaluator.revision());
        };
        let hit_us = samples(|_| files::load_in(root, Some(&cache)).unwrap(), check);
        let trace = log.request("fixture", "plan_hit", None, None).unwrap();
        {
            let _scope = trace.enter();
            check(files::load_in(root, Some(&cache)).unwrap());
        }
        assert_eq!(trace.recorded_count("policy.plan_hits"), 1);
        assert_eq!(trace.recorded_count("policy.plan_misses"), 0);
        assert_eq!(trace.recorded_count("policy.preparations"), 0);
        trace.finish("success");
        let mut disk_bytes = 0;
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(files::plans(&cache)).unwrap() {
            let entry = entry.unwrap();
            let info = entry.metadata().unwrap();
            assert!(info.is_file());
            disk_bytes += info.len();
            let name = entry.file_name().into_string().unwrap();
            names.insert(name.strip_suffix(".bin").unwrap().to_owned());
        }
        assert_eq!(names, keys);
        println!(
            "plan_cache_growth {}",
            json!({"rules":rules,"rule_source_bytes":source_bytes,
            "plan_files":names.len(),"logical_bytes":disk_bytes,"hit_us":hit_us,"new_plan_us":cold_us})
        );
        cold_us.clear();
    }
}

#[test]
fn checkpoint_and_plan_cache_growth_profile() {
    let logs = assert_fs::TempDir::new().unwrap();
    let log = Arc::new(Log::create(logs.path()).unwrap());
    checkpoint_growth(&log);
    for rules in [64, 512] {
        plan_cache_growth(&log, rules);
    }
    let binary = std::env::current_exe()
        .ok()
        .and_then(|path| fs::read(path).ok());
    println!(
        "growth_profile_build {}",
        json!({"version":env!("CARGO_PKG_VERSION"),
        "binary_blake3":binary.as_deref().map(crate::policy::fingerprint)})
    );
}
