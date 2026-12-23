//! Enrolled identity acquisition, cross-source constraints and offline closure ownership.
use super::*;

struct Local {
    root: assert_fs::TempDir,
    identity: String,
    entries: Vec<Value>,
    sequence: u64,
}
impl Local {
    fn new() -> Self {
        let root = assert_fs::TempDir::new().unwrap();
        let identity = crate::policy::fingerprint(
            root.path()
                .canonicalize()
                .unwrap()
                .to_str()
                .unwrap()
                .as_bytes(),
        );
        Self {
            root,
            identity,
            entries: Vec::new(),
            sequence: 0,
        }
    }
    fn source(&self) -> Value {
        json!({"identity":self.identity,"location":self.root.path().canonicalize().unwrap(),"key":null})
    }
    fn publish(&mut self, name: &str, version: &str, edges: Value) {
        let pack = json!({"schema_version":2,"id":format!("acme/{name}"),"version":version,"description":"Acme cross-source fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["dependencies-v1","structured-rules-v1"],"dependencies":edges,"rules":[],"kind":"pack"}).to_string();
        let path = format!("{name}-{version}.json");
        std::fs::write(self.root.path().join(&path), &pack).unwrap();
        let entry = json!({"id":format!("acme/{name}"),"version":version,"path":path,"sha256":crate::policy::fingerprint(pack.as_bytes())});
        self.entries
            .retain(|e| e["id"] != entry["id"] || e["version"] != entry["version"]);
        self.entries.push(entry);
        self.sequence += 1;
        std::fs::write(
            self.root.path().join("catalog.json"),
            json!({"schema_version":1,"sequence":self.sequence,"packs":self.entries}).to_string(),
        )
        .unwrap();
        drop(edges);
    }
}

fn sources(context: &Context) -> (Local, Local) {
    let mut a = Local::new();
    let mut b = Local::new();
    a.publish("child", "1.0.0", json!([]));
    b.publish("child", "1.0.0", json!([]));
    b.publish("bridge", "1.0.0", bridge(&a.identity, "^1"));
    a.publish("parent", "1.0.0", edge(&b.identity, "bridge", "^1"));
    a.publish("sibling", "1.0.0", edge(&b.identity, "bridge", "^1"));
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            state.operator["sources"]["a"] = a.source();
            state.operator["sources"]["b"] = b.source();
            state.operator["default"] = json!("a");
            Ok(json!({}))
        })
        .unwrap();
    (a, b)
}

fn edge(identity: &str, name: &str, requirement: &str) -> Value {
    json!([{"pack":format!("acme/{name}"),"registry":identity,"requirement":requirement}])
}
fn bridge(identity: &str, requirement: &str) -> Value {
    json!([{"pack":"acme/child","requirement":requirement},{"pack":"acme/child","registry":identity,"requirement":requirement}])
}
fn read(context: &Context) -> review::model::State {
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .read()
        .unwrap()
}
fn add(context: &Context, connection: &Connection, reference: &str, key: &str) {
    commit_pack_change(
        context,
        connection,
        json!({"kind":"pack_add","reference":reference}),
        key,
    );
}
fn unchanged_policy(before: &review::model::State, after: &review::model::State) {
    assert_eq!(after.policy_revision, before.policy_revision);
    assert_eq!(after.operator, before.operator);
    assert_eq!(after.candidates, before.candidates);
}

/// Removing the bare `acme/child` name lists both installed children, and the
/// published output schema declares every field of that ambiguity error.
fn assert_bare_child_removal_is_ambiguous(
    context: &Context,
    connection: &Connection,
    children: &[&Value],
) {
    let ambiguous = pack_change(
        context,
        connection,
        json!({"kind":"pack_remove","reference":"acme/child"}),
        "ambiguous",
    );
    assert_eq!(
        ambiguous["error"]["code"], "ambiguous_reference",
        "{ambiguous}"
    );
    assert_eq!(ambiguous["error"]["alternatives_total"], 2, "{ambiguous}");
    let alternatives = ambiguous["error"]["alternatives"].as_array().unwrap();
    for (alternative, child) in alternatives.iter().zip(children) {
        let qualified = format!("{}/acme/child", child["source_alias"].as_str().unwrap());
        assert!(
            *alternative == child["selector"] || *alternative == json!(qualified),
            "{ambiguous}"
        );
        let message = ambiguous["error"]["message"].as_str().unwrap();
        assert!(
            message.contains(alternative.as_str().unwrap()),
            "{ambiguous}"
        );
    }
    let catalog = tools();
    let propose = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "policy_propose")
        .unwrap();
    let output = &propose["outputSchema"]["properties"];
    for key in ambiguous.as_object().unwrap().keys() {
        assert!(output.get(key).is_some(), "{key}: {ambiguous}");
    }
    let declared = &output["error"]["anyOf"][0]["properties"];
    for key in ambiguous["error"].as_object().unwrap().keys() {
        assert!(declared.get(key).is_some(), "{key}: {ambiguous}");
    }
    let limit = output["error"]["anyOf"][0]["properties"]["alternatives"]["maxItems"]
        .as_u64()
        .unwrap();
    assert!(alternatives.len() as u64 <= limit, "{ambiguous}");
}

#[test]
fn cross_source_add_captures_colliding_names_transitive_edges_and_offline_removal() {
    let (_root, context, connection) = fixture();
    let (a, b) = sources(&context);
    let custom = proposal(&context, &connection, "custom");
    review::operator::commit_proposal_fixture(
        &context,
        custom["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    let before = read(&context);
    let added = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"a/acme/parent"}),
        "closure",
    );
    assert_eq!(added["error"], Value::Null, "{added}");
    unchanged_policy(&before, &read(&context));
    drop(a);
    drop(b);
    review::operator::commit_proposal_fixture(
        &context,
        added["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    let installed = read(&context);
    let rows = installed.operator["installed"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    let children: Vec<_> = rows.iter().filter(|r| r["id"] == "acme/child").collect();
    assert_eq!(children.len(), 2);
    assert_ne!(
        children[0]["source_identity"],
        children[1]["source_identity"]
    );
    assert_ne!(children[0]["selector"], children[1]["selector"]);
    assert!(rows.iter().all(|r| r.get("profile").is_none()));
    for child in &children {
        assert_eq!(child["incoming"][0]["parent"], "acme/bridge");
        assert_eq!(
            child["incoming"][0]["registry_identity"],
            rows.iter().find(|r| r["id"] == "acme/bridge").unwrap()["source_identity"]
        );
    }
    assert_bare_child_removal_is_ambiguous(&context, &connection, &children);
    let blocked = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":children[0]["selector"]}),
        "required",
    );
    assert_eq!(blocked["error"]["code"], "dependency_required");
    add(
        &context,
        &connection,
        children[0]["selector"].as_str().unwrap(),
        "direct-child",
    );
    commit_pack_change(
        &context,
        &connection,
        json!({"kind":"pack_remove","reference":"acme/parent"}),
        "prune",
    );
    let remaining = read(&context);
    assert_eq!(remaining.operator["installed"].as_array().unwrap().len(), 1);
    assert_eq!(
        remaining.operator["installed"][0]["selector"],
        children[0]["selector"]
    );
    assert_eq!(remaining.operator["installed"][0]["direct"], true);
    assert_eq!(
        remaining.candidates["project"]["rules"],
        before.candidates["project"]["rules"]
    );
}

/// Moves an enrolled source to a new alias, keeping its identity.
fn rename_source(context: &Context, from: &str, to: &str) {
    review::settings::registries_fixture(context, |registries| {
        let source = registries.sources.remove(from).unwrap();
        registries.sources.insert(to.into(), source);
    });
}

#[test]
fn exact_dependency_updates_preserve_dependency_role_and_every_parent_constraint() {
    for (version, compatible) in [
        ("1.1.0", true),
        ("1.2.0", false),
        ("2.0.0", false),
        ("9.0.0", false),
    ] {
        let (_root, context, connection) = fixture();
        let (mut a, _b) = sources(&context);
        a.publish("parent", "1.0.0", edge(&a.identity, "child", "^1"));
        a.publish("sibling", "1.0.0", edge(&a.identity, "child", "<1.2"));
        add(&context, &connection, "a/acme/parent@1.0.0", "parent");
        add(&context, &connection, "a/acme/sibling@1.0.0", "sibling");
        for version in ["1.1.0", "1.2.0", "2.0.0"] {
            a.publish("child", version, json!([]));
        }
        let before = read(&context);
        let child = before.operator["installed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "acme/child")
            .unwrap();
        assert_eq!(child["direct"], false);
        let proposed = pack_change(
            &context,
            &connection,
            json!({"kind":"pack_update","reference":format!("a/acme/child@{version}")}),
            "exact-child",
        );
        unchanged_policy(&before, &read(&context));
        if !compatible {
            assert!(proposed["error"].is_object(), "{version}: {proposed}");
            assert_eq!(read(&context).proposals.len(), before.proposals.len());
            continue;
        }
        assert!(proposed["error"].is_null(), "{proposed}");
        review::operator::commit_proposal_fixture(
            &context,
            proposed["data"]["proposal_id"].as_str().unwrap(),
        )
        .unwrap();
        let after = read(&context);
        let rows = after.operator["installed"].as_array().unwrap();
        let updated = rows.iter().find(|row| row["id"] == "acme/child").unwrap();
        assert_eq!(updated["version"], version);
        for field in ["selector", "direct", "pinned", "source_identity"] {
            assert_eq!(updated[field], child[field], "{field}");
        }
        assert_eq!(updated["incoming"].as_array().unwrap().len(), 2);
        for parent in rows.iter().filter(|row| row["direct"] == true) {
            assert_eq!(parent["version"], "1.0.0");
            assert_eq!(parent["pinned"], true);
        }
    }
}

#[test]
fn unchanged_updates_tell_current_packs_from_releases_they_cannot_select() {
    let (_root, context, connection) = fixture();
    let (mut a, _b) = sources(&context);
    a.publish("parent", "1.0.0", edge(&a.identity, "child", "^1"));
    add(&context, &connection, "a/acme/parent", "parent");
    add(&context, &connection, "a/acme/child", "child");
    let update = |arguments: Value| {
        let result = invoke(&context, &connection, "pack_update", arguments);
        assert!(result["error"].is_null(), "{result}");
        assert_eq!(result["data"]["unchanged"], true, "{result}");
        result["data"].clone()
    };
    let current = update(json!({}));
    assert_eq!(current["pack_updates"]["availability"], "none");
    assert_eq!(current["pack_updates"]["direct_total"], 2);
    assert!(
        current["summary"]
            .as_str()
            .unwrap()
            .starts_with("Already up to date"),
        "{current}"
    );

    a.publish("child", "2.0.0", json!([]));
    let held = update(json!({}));
    assert_eq!(held["pack_updates"]["availability"], "available");
    let summary = held["summary"].as_str().unwrap();
    assert!(summary.contains("a/acme/child 1.0.0 → 2.0.0"), "{summary}");
    assert!(
        summary.contains("acme/parent requires acme/child ^1"),
        "{summary}"
    );
    // Only the selected pack is explained, and status has the refreshed data.
    let parent = update(json!({"reference":"acme/parent"}));
    assert_eq!(parent["pack_updates"]["direct_total"], 1);
    assert_eq!(parent["pack_updates"]["total"], 0);
    // The last refresh may land a second later than `held`.
    let status = invoke(&context, &connection, "status", json!({}));
    let observed = |items: &Value| {
        let mut items = items.clone();
        let mut times = Vec::new();
        for item in items.as_array_mut().unwrap() {
            let time = item.as_object_mut().unwrap().remove("observed_at");
            times.push(time.unwrap().as_str().unwrap().to_owned());
        }
        (items, times)
    };
    let (latest, latest_times) = observed(&status["data"]["pack_updates"]["items"]);
    let (shown, shown_times) = observed(&held["pack_updates"]["items"]);
    assert_eq!(latest, shown);
    for (later, earlier) in latest_times.iter().zip(&shown_times) {
        assert!(later >= earlier, "{later} < {earlier}");
    }
}

/// The shared record can describe the installed releases differently, such as
/// by an earlier alias. An update that selects the same releases must not offer
/// refreshing that record as a change: its review would have nothing to show.
#[test]
fn an_unchanged_update_with_an_older_shared_record_creates_no_proposal() {
    let (_root, context, connection) = fixture();
    let (_a, _b) = sources(&context);
    add(&context, &connection, "a/acme/child", "child");
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["shared_installed"][0]["source_alias"] = json!("earlier");
            Ok(json!({}))
        })
        .unwrap();
    assert_eq!(
        read(&context).operator["shared_installed"][0]["source_alias"],
        "earlier"
    );
    assert_update_is_unchanged(&context, &connection);
}

/// The lock file on disk can hold the same packs in another form, such as one
/// an earlier Shield rendered. Rewriting it is no change to the policy.
#[test]
fn an_unchanged_update_leaves_a_differently_formatted_lock_alone() {
    let (_root, context, connection) = fixture();
    let (_a, _b) = sources(&context);
    add(&context, &connection, "a/acme/child", "child");
    let lock = crate::layout::bundle_file(Path::new(&context.project_root), "shield.lock");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&lock).unwrap()).unwrap();
    let reformatted = serde_json::to_string_pretty(&written).unwrap();
    std::fs::write(&lock, &reformatted).unwrap();
    assert_update_is_unchanged(&context, &connection);
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), reformatted);
}

fn assert_update_is_unchanged(context: &Context, connection: &Connection) {
    let before = review::project::load(context).unwrap();
    for arguments in [json!({}), json!({"reference":"acme/child"})] {
        let result = invoke(context, connection, "pack_update", arguments);
        assert!(result["error"].is_null(), "{result}");
        assert_eq!(result["data"]["unchanged"], true, "{result}");
        assert!(result["data"]["proposal_id"].is_null(), "{result}");
    }
    let (_, metadata) = review::packs::prepare_update(context, &before, None).unwrap();
    assert_eq!(metadata, before.operator, "the terminal compares metadata");
    let after = review::project::load(context).unwrap();
    unchanged_policy(&before, &after);
    assert_eq!(after.proposals.len(), before.proposals.len());
}

#[test]
fn status_pages_every_available_update() {
    let (_root, context, connection) = fixture();
    let (mut a, _b) = sources(&context);
    let names: Vec<_> = (0..10).map(|index| format!("pack-{index}")).collect();
    for name in &names {
        a.publish(name, "1.0.0", json!([]));
    }
    let changes: Vec<_> = names
        .iter()
        .map(|name| json!({"kind":"pack_add","reference":format!("a/acme/{name}")}))
        .collect();
    let proposed = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"changes":changes,"idempotency_key":"packs"}),
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    review::operator::commit_proposal_fixture(
        &context,
        proposed["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    for name in &names {
        a.publish(name, "1.1.0", json!([]));
    }
    invoke(&context, &connection, "pack_search", json!({"query":"a/"}));
    let status = invoke(&context, &connection, "status", json!({}));
    let updates = &status["data"]["pack_updates"];
    assert_eq!(updates["total"], 10, "{status}");
    assert_eq!(updates["items_total"], 10);
    assert_eq!(updates["truncated"], false);
    let mut seen = std::collections::BTreeSet::new();
    let mut arguments = json!({"section":updates["items_list"]["section"],"limit":4});
    loop {
        let page = invoke(&context, &connection, "status", arguments.clone());
        for row in page["data"]["items"].as_array().unwrap() {
            assert!(seen.insert(row["id"].as_str().unwrap().to_owned()));
        }
        if page["data"]["next_cursor"].is_null() {
            break;
        }
        arguments["cursor"] = page["data"]["next_cursor"].clone();
    }
    assert_eq!(seen.len(), 10);
}

#[test]
fn a_new_pack_the_store_cannot_hold_is_not_reported_as_a_missing_locked_pack() {
    let (_root, context, connection) = fixture();
    let (mut a, _b) = sources(&context);
    a.publish("unsaved", "1.0.0", json!([]));
    let digest = a.entries.last().unwrap()["sha256"].as_str().unwrap();
    // A folder in the artifact's place blocks only this pack's write.
    let blocked = review::files::artifact_store()
        .unwrap()
        .join(format!("{digest}.yml"));
    std::fs::create_dir_all(blocked.join("occupied")).unwrap();
    let refused = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"a/acme/unsaved"}),
        "unsaved",
    );
    std::fs::remove_dir_all(&blocked).unwrap();
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("user cache folder"), "{message}");
    assert!(!message.contains("pack_restore"), "{message}");
    assert_eq!(refused["error"]["code"], "io_failure", "{refused}");
}

#[test]
fn pinned_pack_updates_are_on_demand_reviewed_and_honor_exact_versions() {
    for target in [
        "lock-derived",
        "all",
        "name",
        "selector-version",
        "selector-prerelease",
        "recovered",
    ] {
        let (_root, context, connection) = fixture();
        let (mut a, _b) = sources(&context);
        a.publish("fixed", "1.0.0", json!([]));
        a.publish("other", "1.0.0", json!([]));
        add(&context, &connection, "a/acme/fixed@1.0.0", "fixed");
        add(&context, &connection, "a/acme/other@1.0.0", "other");
        let before = read(&context);
        let fixed = before.operator["installed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "acme/fixed")
            .unwrap();
        let selector = fixed["selector"].as_str().unwrap();
        a.publish("fixed", "1.1.0", json!([]));
        a.publish("fixed", "1.1.0-beta.1", json!([]));
        a.publish("fixed", "2.0.0", json!([]));
        a.publish("other", "2.0.0", json!([]));
        // Registry publication and ordinary inspection never move a selection.
        unchanged_policy(&before, &read(&context));
        if ["recovered", "lock-derived"].contains(&target) {
            let mut recovered = read(&context);
            for row in recovered.operator["installed"].as_array_mut().unwrap() {
                if target == "lock-derived" {
                    *row = review::publication::projections::portable(row);
                    assert!(row["source"].get("location").is_none());
                    continue;
                }
                row["source_alias"] = json!("project-files");
                row["source"] = json!({"identity":a.identity,"location":".shield","key":null});
            }
            let (_, metadata) =
                review::packs::prepare_update(&context, &recovered, Some(selector)).unwrap();
            let replacement = metadata["installed"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["selector"] == selector)
                .unwrap();
            assert_eq!(replacement["version"], "2.0.0");
            assert_eq!(replacement["source"]["identity"], a.identity);
            assert_eq!(replacement["source"]["location"], a.source()["location"]);
            assert!(replacement["source"]["key"].is_null());
            assert_eq!(replacement["pinned"], true);
            unchanged_policy(&before, &read(&context));
            continue;
        }
        let mut change = json!({"kind":"pack_update"});
        if target != "all" {
            change["reference"] = json!(if target == "selector-version" {
                format!("{selector}@1.1.0")
            } else if target == "selector-prerelease" {
                format!("{selector}@1.1.0-beta.1")
            } else {
                "a/acme/fixed".into()
            });
        }
        let proposed = pack_change(&context, &connection, change, "update");
        assert!(proposed["error"].is_null(), "{target}: {proposed}");
        unchanged_policy(&before, &read(&context));
        review::operator::commit_proposal_fixture(
            &context,
            proposed["data"]["proposal_id"].as_str().unwrap(),
        )
        .unwrap();
        let after = read(&context);
        for row in after.operator["installed"].as_array().unwrap() {
            assert_eq!(row["pinned"], true);
            assert!(row.get("profile").is_none());
            let expected = if row["id"] == "acme/fixed" {
                if target == "selector-version" {
                    "1.1.0"
                } else if target == "selector-prerelease" {
                    "1.1.0-beta.1"
                } else {
                    "2.0.0"
                }
            } else if target == "all" {
                "2.0.0"
            } else {
                "1.0.0"
            };
            assert_eq!(row["version"], expected, "{target}: {row}");
            if row["id"] == "acme/fixed" {
                assert_eq!(row["selector"], selector);
            }
        }
    }
}

/// Explicit updates preserve source identity and pin mode while moving every root;
/// the shared bridge keeps both incoming constraints.
fn assert_refreshed_rows(before: &review::model::State, after: &review::model::State) {
    for row in after.operator["installed"].as_array().unwrap() {
        let old = before.operator["installed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["selector"] == row["selector"])
            .unwrap();
        assert_eq!(row["source_identity"], old["source_identity"]);
        assert_eq!(row["pinned"], old["pinned"]);
        assert_eq!(
            row["version"],
            match row["id"].as_str().unwrap() {
                "acme/parent" => "2.0.0",
                "acme/sibling" => "1.0.0",
                _ => "1.1.0",
            }
        );
    }
    let bridge = after.operator["installed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "acme/bridge")
        .unwrap();
    assert_eq!(bridge["incoming"].as_array().unwrap().len(), 2);
}

#[test]
fn cross_source_updates_refresh_foreign_dependencies_and_preserve_pins_and_shared_constraints() {
    let (_root, context, connection) = fixture();
    let (mut a, mut b) = sources(&context);
    add(&context, &connection, "a/acme/parent", "parent");
    add(
        &context,
        &connection,
        "a/acme/sibling@1.0.0",
        "pinned-parent",
    );
    add(&context, &connection, "b/acme/child@1.0.0", "pinned-child");
    a.publish("child", "1.1.0", json!([]));
    b.publish("child", "1.1.0", json!([]));
    b.publish("bridge", "1.1.0", bridge(&a.identity, "^1"));
    b.publish("bridge", "2.0.0", bridge(&a.identity, "^2"));
    a.publish("parent", "2.0.0", edge(&b.identity, "bridge", ">=1,<3"));
    rename_source(&context, "b", "renamed");
    let before = read(&context);
    let updated = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update"}),
        "update",
    );
    assert_eq!(updated["error"], Value::Null, "{updated}");
    unchanged_policy(&before, &read(&context));
    // Pin mode is retained; explicit updates no longer skip these roots.
    let pinned: Vec<_> = before.operator["installed"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["pinned"] == true)
        .map(|row| json!({"selector":row["selector"],"id":row["id"],"version":row["version"]}))
        .collect();
    assert_eq!(pinned.len(), 2, "{}", before.operator);
    assert!(updated["data"].get("skipped_pinned").is_none());
    review::operator::commit_proposal_fixture(
        &context,
        updated["data"]["proposal_id"].as_str().unwrap(),
    )
    .unwrap();
    let after = read(&context);
    assert_refreshed_rows(&before, &after);
    // The current alias bound to the retained source identity names its rows.
    let child = after.operator["installed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "acme/child" && r["pinned"] == true)
        .unwrap()
        .clone();
    assert_eq!(child["pinned"], true);
    let named = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_update","reference":"renamed/acme/child"}),
        "renamed-update",
    );
    assert_eq!(named["error"], Value::Null, "{named}");
    assert_eq!(named["data"]["unchanged"], true, "{named}");
    assert!(named["data"].get("skipped_pinned").is_none());
    // Adding an installed selection without a version keeps its version and pin.
    let readded = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"renamed/acme/child"}),
        "renamed-add",
    );
    assert_eq!(readded["error"], Value::Null, "{readded}");
    assert_eq!(readded["data"]["unchanged"], true, "{readded}");
    assert_eq!(readded["data"]["committed"], false, "{readded}");
    let state = read(&context);
    let rows = state.operator["installed"].as_array().unwrap();
    let kept = rows
        .iter()
        .find(|r| r["selector"] == child["selector"])
        .unwrap();
    assert_eq!(kept["pinned"], true, "{kept}");
    assert_eq!(kept["version"], "1.1.0", "{kept}");
    assert_eq!(
        rows.len(),
        after.operator["installed"].as_array().unwrap().len()
    );
}

#[test]
fn cross_source_bare_add_acquires_from_the_default_source_beside_another_sources_row() {
    let (_root, context, connection) = fixture();
    let (a, b) = sources(&context);
    add(&context, &connection, "b/acme/child", "other-source");
    let retained = read(&context).operator["installed"][0].clone();
    assert_eq!(retained["source_identity"], json!(b.identity));
    // A bare name uses the default source `a`; b's same-named row does not answer.
    add(&context, &connection, "acme/child", "default-source");
    let rows = read(&context).operator["installed"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let kept = rows
        .iter()
        .find(|row| row["selector"] == retained["selector"])
        .unwrap();
    for field in ["source_identity", "version", "direct", "pinned"] {
        assert_eq!(kept[field], retained[field], "{field}: {kept}");
    }
    let added = rows
        .iter()
        .find(|row| row["selector"] != retained["selector"])
        .unwrap();
    assert_eq!(added["id"], "acme/child");
    assert_eq!(added["source_identity"], json!(a.identity));
    assert_eq!(added["direct"], true);
    // An alias-qualified name keeps matching its own source's installed row.
    let readded = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"b/acme/child"}),
        "same-source",
    );
    assert_eq!(readded["error"], Value::Null, "{readded}");
    assert_eq!(readded["data"]["unchanged"], true, "{readded}");
    assert_eq!(readded["data"]["committed"], false, "{readded}");
    assert_eq!(
        read(&context).operator["installed"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn cross_source_guided_add_keeps_default_registry_scoping() {
    for batch in [false, true] {
        for reference in ["acme/child", "acme/child@1.0.0", "child", "child@1.0.0"] {
            let pinned = reference.contains('@');
            let (_root, context, connection) = fixture();
            let (a, b) = sources(&context);
            add(&context, &connection, "b/acme/child", "other-source");
            let before = read(&context);
            let retained = before.operator["installed"][0].clone();
            assert_eq!(retained["source_identity"], json!(b.identity));
            let selection = json!({"reference":reference});
            let arguments = if batch {
                json!({"packs":[selection]})
            } else {
                selection
            };
            let question =
                super::super::elicitation::PackQuestion::prepare(&context, "pack_add", &arguments)
                    .unwrap();
            assert!(!question.needs_input);
            let proposed =
                question.propose(&context, &connection, &json!({}), "default-source", &|| {
                    Ok(())
                });
            assert!(proposed["error"].is_null(), "{proposed}");
            let state = read(&context);
            unchanged_policy(&before, &state);
            let proposal = state
                .proposals
                .iter()
                .find(|p| proposed["data"]["proposal_id"] == p.id)
                .unwrap();
            let rows = proposal.candidate_metadata["installed"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows.iter()
                    .find(|row| row["selector"] == retained["selector"]),
                Some(&retained)
            );
            let added = rows
                .iter()
                .find(|row| row["source_identity"] == a.identity)
                .unwrap();
            assert_eq!(added["id"], "acme/child");
            assert!(added.get("profile").is_none());
            assert_eq!(added["pinned"], pinned);
            review::operator::commit_proposal_fixture(
                &context,
                proposed["data"]["proposal_id"].as_str().unwrap(),
            )
            .unwrap();
            // Re-adding the bare name also stays scoped when both rows already exist.
            assert!(
                super::super::elicitation::PackQuestion::prepare(
                    &context,
                    "pack_add",
                    &json!({"reference":"acme/child"}),
                )
                .is_ok()
            );
        }
    }
}

#[test]
fn cross_source_add_of_a_missing_catalog_name_is_not_found() {
    let (_root, context, connection) = fixture();
    let (_a, _b) = sources(&context);
    let missing = pack_change(
        &context,
        &connection,
        json!({"kind":"pack_add","reference":"a/acme/absent"}),
        "missing",
    );
    assert_eq!(missing["error"]["code"], "not_found", "{missing}");
}

#[test]
fn cross_source_enrollment_and_artifact_failures_preserve_policy_and_pending_proposals() {
    for failure in ["unenrolled", "alias", "binding", "artifact", "release"] {
        let (_root, context, connection) = fixture();
        let (a, mut b) = sources(&context);
        add(&context, &connection, "a/acme/parent", "install");
        let other = Local::new();
        match failure {
            "unenrolled" | "alias" | "binding" => {
                review::settings::registries_fixture(&context, |registries| {
                    registries.sources.remove("b");
                    if failure != "unenrolled" {
                        let mut source = other.source();
                        if failure == "binding" {
                            source["identity"] = json!(b.identity);
                        }
                        registries
                            .sources
                            .insert("b".into(), serde_json::from_value(source).unwrap());
                    }
                });
            }
            "artifact" => {
                // A retained artifact is already verified and need not be
                // downloaded again. Corrupt a newly selected candidate.
                b.publish("child", "1.1.0", json!([]));
                std::fs::write(b.root.path().join("child-1.1.0.json"), "altered").unwrap();
            }
            _ => b.publish("child", "1.0.0", edge(&a.identity, "parent", "^1")),
        }
        let before = read(&context);
        let failed = pack_change(
            &context,
            &connection,
            json!({"kind":"pack_update"}),
            "failed",
        );
        assert!(failed["error"].is_object(), "{failure}: {failed}");
        let after = read(&context);
        unchanged_policy(&before, &after);
        assert_eq!(after.proposals.len(), before.proposals.len());
        drop(a);
        drop(b);
        // Existing locks remain usable without registrations or their source directories.
        add(&context, &connection, "acme/parent", "offline-readd");
    }
}

#[test]
fn cross_source_unenrolled_identities_and_cycles_refuse_initial_installation() {
    for failure in ["identity", "alias", "cycle", "version"] {
        let (_root, context, connection) = fixture();
        let (mut a, mut b) = sources(&context);
        match failure {
            "identity" => a.publish("parent", "1.0.0", edge("unenrolled", "bridge", "^1")),
            "alias" => a.publish("parent", "1.0.0", edge("b", "bridge", "^1")),
            "cycle" => b.publish("child", "1.0.0", edge(&a.identity, "parent", "^1")),
            _ => a.publish("parent", "1.0.0", edge(&b.identity, "bridge", "^9")),
        }
        let before = read(&context);
        let failed = pack_change(
            &context,
            &connection,
            json!({"kind":"pack_add","reference":"a/acme/parent"}),
            "failed",
        );
        assert!(failed["error"].is_object(), "{failure}: {failed}");
        let after = read(&context);
        unchanged_policy(&before, &after);
        assert_eq!(after.proposals.len(), before.proposals.len());
    }
}

#[test]
fn cross_source_add_preserves_unrelated_roots_without_refreshing_their_sources() {
    let (_root, context, connection) = fixture();
    let (_a, _b) = sources(&context);
    let mut unrelated = Local::new();
    unrelated.publish("standalone", "1.0.0", json!([]));
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["sources"]["unrelated"] = unrelated.source();
            Ok(json!({}))
        })
        .unwrap();
    add(
        &context,
        &connection,
        "unrelated/acme/standalone",
        "unrelated",
    );
    let before = read(&context).operator["installed"][0].clone();
    drop(unrelated);
    add(&context, &connection, "a/acme/parent", "cross-source");
    let after = read(&context);
    let standalone = after.operator["installed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["selector"] == before["selector"])
        .unwrap();
    assert_eq!(standalone["version"], before["version"]);
    assert_eq!(standalone["source"], before["source"]);
    assert_eq!(after.operator["installed"].as_array().unwrap().len(), 5);
}
