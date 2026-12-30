use super::*;
use storage::Measurement;

fn private_project() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(project.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    project
}

#[test]
fn report_is_private_rebuildable_and_references_same_execution() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let parent = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let child = "cccccccccccccccccccccccccccccccc";
    let other = "dddddddddddddddddddddddddddddddd";
    let state = root.join("run-reports");
    assert_eq!(
        list(root, &Filters::default(), &pagination::Arguments::default()).unwrap()["items"],
        json!([])
    );
    assert!(!state.exists());
    let run = Measurement::start(
        root,
        task,
        parent,
        Agent::CODEX,
        None,
        Evidence {
            category: Some("implementation".into()),
            role: Some("author".into()),
            ..Evidence::default()
        },
        false,
    )
    .unwrap()
    .unwrap();
    let id = run.id().to_owned();
    assert_eq!(show(root, &id).unwrap()["outcome"], "incomplete");
    assert_eq!(delete(root, &id, true).unwrap_err().code, "report_active");
    let mut nested = Measurement::start(
        root,
        other,
        child,
        Agent::CLAUDE,
        Some(parent),
        Evidence {
            category: Some("verification".into()),
            skill: Some("review".into()),
            ..Evidence::default()
        },
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(nested.id(), id);
    nested.wait_at(true, std::time::Instant::now());
    nested
        .finish(
            Outcome::Completed,
            Coverage::Partial,
            Tokens {
                input: Some(1),
                ..Tokens::default()
            },
            Some("fixture-model".into()),
        )
        .unwrap();
    run.finish(
        Outcome::Completed,
        Coverage::Unknown,
        Tokens::default(),
        Some("/private/host".into()),
    )
    .unwrap();
    let shown = show(root, &id).unwrap();
    assert_eq!(shown["outcome"], "completed");
    assert_eq!(shown["coverage"], "partial");
    assert_eq!(shown["tokens"]["total"], 1);
    assert!(shown["executions"][0].get("normalized_tokens").is_none());
    assert_eq!(shown["executions"][1]["normalized_tokens"]["total"], 1);
    assert!(shown["wall_elapsed_ms"].is_u64());
    assert_eq!(shown["executions"][1]["parent_execution_id"], parent);
    assert_eq!(shown["executions"][1]["workspace_id"], other);
    assert!(shown["executions"][0]["facets"]["model"].is_null());
    std::fs::remove_file(state.join("records").join(format!("{id}.index"))).unwrap();
    let mut filters = Filters {
        category: Some("verification".into()),
        agent: Some(Agent::CLAUDE),
        ..Filters::default()
    };
    let page = list(root, &filters, &pagination::Arguments::default()).unwrap();
    let item = &page["items"][0];
    assert_eq!(item["id"], id);
    assert_eq!(item["coverage"], shown["coverage"]);
    assert_eq!(item["tokens"]["total"], shown["tokens"]["total"]);
    filters.role = Some("author".into());
    assert_eq!(
        list(root, &filters, &pagination::Arguments::default()).unwrap()["items"],
        json!([])
    );
    assert_eq!(task_links(root, task)["items"][0]["id"], id);
    assert_eq!(delete(root, &id, false).unwrap()["outcome"], "preview");
    assert_eq!(delete(root, &id, true).unwrap()["outcome"], "deleted");
    assert_eq!(task_links(root, task)["total"], 0);
}

#[test]
fn report_pages_verify_each_cached_row_and_isolate_an_unreadable_record() {
    use std::{fs, io::Write};
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let record_dir = root.join("run-reports/records");
    let run = |execution| {
        Measurement::start(
            root,
            task,
            execution,
            Agent::CODEX,
            None,
            Evidence {
                role: Some("old-role".into()),
                ..Evidence::default()
            },
            false,
        )
        .unwrap()
        .unwrap()
    };
    let valid = run("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let valid_id = valid.id().to_owned();
    valid
        .finish(
            Outcome::Completed,
            Coverage::Complete,
            Tokens::default(),
            None,
        )
        .unwrap();
    let file = record_dir.join(format!("{valid_id}.json"));
    let mut value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    value["executions"][0]["facets"]["evidence"]["role"] = json!("new-role");
    // Edit contents without replacing the inode or changing the directory mtime.
    let mut raw = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&file)
        .unwrap();
    raw.write_all(&serde_json::to_vec(&value).unwrap()).unwrap();
    raw.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    drop(raw);
    let invalid = "cccccccccccccccccccccccccccccccc";
    let invalid_file = record_dir.join(format!("{invalid}.json"));
    crate::workspaces::storage::atomic(&invalid_file, b"{corrupt").unwrap();
    let newer = "dddddddddddddddddddddddddddddddd";
    let newer_file = record_dir.join(format!("{newer}.json"));
    crate::workspaces::storage::atomic(&newer_file, br#"{"version":2,"future":true}"#).unwrap();
    let inherited = Measurement::start(
        root,
        task,
        "99999999999999999999999999999999",
        Agent::CODEX,
        Some("88888888888888888888888888888888"),
        Evidence::default(),
        true,
    )
    .unwrap();
    assert!(inherited.is_none());
    let filters = Filters {
        role: Some("new-role".into()),
        ..Default::default()
    };
    let listed = list(root, &filters, &pagination::Arguments::default()).unwrap();
    assert_eq!(listed["items"][0]["id"], valid_id);
    assert_eq!(listed["unavailable_total"], 2);
    assert_eq!(show(root, newer).unwrap_err().code, "report_version");
    assert_eq!(
        delete(root, newer, true).unwrap_err().code,
        "report_version"
    );
    assert!(newer_file.exists());
    assert_eq!(delete(root, invalid, true).unwrap()["outcome"], "deleted");
    assert!(!invalid_file.exists());
    let afterward = run("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee");
    assert_eq!(show(root, afterward.id()).unwrap()["outcome"], "incomplete");
}

#[test]
fn a_later_report_page_rebuilds_only_the_candidate_after_its_cursor() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let record_dir = root.join("run-reports/records");
    let index = |id: &str| record_dir.join(format!("{id}.index"));
    let mut ids = Vec::new();
    for number in 1..=3 {
        let run = Measurement::start(
            root,
            task,
            &format!("{number:032x}"),
            Agent::CODEX,
            None,
            Evidence::default(),
            false,
        )
        .unwrap()
        .unwrap();
        ids.push(run.id().to_owned());
        run.finish(
            Outcome::Completed,
            Coverage::Unknown,
            Tokens::default(),
            None,
        )
        .unwrap();
    }
    ids.sort();
    for id in &ids {
        std::fs::remove_file(index(id)).unwrap();
    }
    let filter = Filters::default();
    let mut page = pagination::Arguments {
        limit: Some(1),
        cursor: None,
    };
    let first = list(root, &filter, &page).unwrap();
    assert_eq!(first["items"][0]["id"], ids[0]);
    assert!(index(&ids[0]).is_file());
    assert!(!index(&ids[1]).exists());
    std::fs::remove_file(index(&ids[0])).unwrap();

    page.cursor = first["next_cursor"].as_str().map(str::to_owned);
    let second = list(root, &filter, &page).unwrap();
    assert_eq!(second["items"][0]["id"], ids[1]);
    assert!(index(&ids[1]).is_file());
    assert!(!index(&ids[0]).exists());
    assert!(!index(&ids[2]).exists());
}

#[test]
fn an_empty_report_page_advances_past_a_bounded_group_of_unavailable_records() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let run = Measurement::start(
        root,
        task,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        Agent::CODEX,
        None,
        Evidence::default(),
        false,
    )
    .unwrap()
    .unwrap();
    let id = run.id().to_owned();
    let records = root.join("run-reports/records");
    for number in 0..256 {
        let file = crate::workspaces::storage::options()
            .write(true)
            .create_new(true)
            .open(records.join(format!("{number:032x}.json")))
            .unwrap();
        if number == 0 {
            file.set_len(256 * 1024 + 1).unwrap();
        }
    }
    let filters = Filters::default();
    let mut page = pagination::Arguments::default();
    let empty = list(root, &filters, &page).unwrap();
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["unavailable_total"], 256);
    assert_eq!(empty["unavailable"].as_array().unwrap().len(), 16);
    page.cursor = Some(empty["next_cursor"].as_str().unwrap().to_owned());
    let resumed = list(root, &filters, &page).unwrap();
    assert_eq!(resumed["items"][0]["id"], id);
    assert!(resumed["next_cursor"].is_null());
}

#[test]
fn an_unwritable_sidecar_does_not_change_the_committed_outcome() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let run = Measurement::start(
        root,
        task,
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        Agent::CODEX,
        None,
        Evidence::default(),
        false,
    )
    .unwrap()
    .unwrap();
    let id = run.id().to_owned();
    let index = root.join("run-reports/records").join(format!("{id}.index"));
    std::fs::remove_file(&index).unwrap();
    std::fs::create_dir(&index).unwrap();
    run.finish(
        Outcome::Completed,
        Coverage::Complete,
        Tokens::default(),
        None,
    )
    .unwrap();
    assert_eq!(show(root, &id).unwrap()["outcome"], "completed");
    assert_eq!(
        list(root, &Filters::default(), &pagination::Arguments::default()).unwrap()["items"][0]["outcome"],
        "completed"
    );
}

#[test]
fn report_capacity_records_omitted_executions_on_the_parent() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let parent = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let run = Measurement::start(
        root,
        task,
        parent,
        Agent::CODEX,
        None,
        Evidence::default(),
        false,
    )
    .unwrap()
    .unwrap();
    let id = run.id().to_owned();
    let record_path = root.join("run-reports/records").join(format!("{id}.json"));
    let mut record: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    let rows = record["executions"].as_array_mut().unwrap();
    let prototype = rows[0].clone();
    for number in 1..MAX_EXECUTIONS {
        let mut row = prototype.clone();
        row["id"] = json!(format!("{number:032x}"));
        row["parent_execution_id"] = json!(parent);
        rows.push(row);
    }
    crate::workspaces::storage::atomic(&record_path, &serde_json::to_vec(&record).unwrap())
        .unwrap();
    let result = Measurement::start(
        root,
        task,
        "cccccccccccccccccccccccccccccccc",
        Agent::CLAUDE,
        Some(parent),
        Evidence::default(),
        true,
    );
    let error = result.err().unwrap();
    assert_eq!(error.code, "report_capacity");
    assert_eq!(error.context["report_id"], id);
    assert_eq!(show(root, &id).unwrap()["omitted_executions"], 1);
}

#[test]
fn report_configuration_overlays_only_the_selected_fields() {
    let base =
        "version: 2\nreporting:\n  measure_by_default: true\n  retention:\n    max_age_days: 15\n";
    let local = "version: 2\nreporting:\n  measure_by_default: false\n";
    let config =
        configuration::Configuration::parse(base, Some(local), &BTreeMap::default()).unwrap();
    let settings = config.recipe.reporting.as_ref().unwrap();
    assert!(!settings.measure_by_default);
    assert_eq!(
        settings
            .retention
            .as_ref()
            .unwrap()
            .max_age_days
            .unwrap()
            .get(),
        15
    );
    assert!(
        configuration::Configuration::parse(
            "version: 2\nreporting:\n  retention:\n    max_age_days: 0\n",
            None,
            &BTreeMap::default()
        )
        .is_err()
    );
}

#[test]
fn prune_uses_last_activity_and_leaves_an_active_report_available() {
    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    std::fs::write(
        root.join("hub.yml"),
        "version: 2\nreporting:\n  retention:\n    max_age_days: 1\n",
    )
    .unwrap();
    let mut reports = Vec::new();
    for (execution, active) in [
        ("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", false),
        ("cccccccccccccccccccccccccccccccc", true),
    ] {
        let run = Measurement::start(
            root,
            task,
            execution,
            Agent::CODEX,
            None,
            Evidence::default(),
            false,
        )
        .unwrap()
        .unwrap();
        let id = run.id().to_owned();
        let lease = if active {
            Some(run)
        } else {
            run.finish(
                Outcome::Completed,
                Coverage::Unknown,
                Tokens::default(),
                None,
            )
            .unwrap();
            None
        };
        let path = root.join("run-reports/records").join(format!("{id}.json"));
        let mut record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["executions"][0]["started_at"] = json!(1);
        record["executions"][0]["ended_at"] = if active { Value::Null } else { json!(2) };
        crate::workspaces::storage::atomic(&path, &serde_json::to_vec(&record).unwrap()).unwrap();
        reports.push((id, lease));
    }
    assert_eq!(
        prune(root, false).unwrap(),
        json!({"eligible":1,"deleted":0})
    );
    assert_eq!(
        prune(root, true).unwrap(),
        json!({"eligible":1,"deleted":1})
    );
    assert_eq!(
        show(root, &reports[0].0).unwrap_err().code,
        "report_missing"
    );
    assert_eq!(show(root, &reports[1].0).unwrap()["outcome"], "incomplete");
    drop(reports[1].1.take());
    assert_eq!(
        prune(root, true).unwrap(),
        json!({"eligible":1,"deleted":1})
    );
}

#[test]
fn report_agents_and_provider_qualified_models_round_trip() {
    use clap::Parser;
    use std::str::FromStr;

    #[derive(Parser)]
    struct ReportCli {
        #[command(flatten)]
        filters: Filters,
    }

    let project = private_project();
    let root = project.path();
    let task = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    for surface in canonic_agent_kit::SURFACES {
        let parsed = Agent::from_str(surface.id).expect(surface.id);
        assert_eq!(parsed.to_string(), surface.id);
        assert_eq!(serde_json::to_value(parsed).unwrap(), json!(surface.id));
        assert_eq!(
            serde_json::from_value::<Agent>(json!(surface.id)).unwrap(),
            parsed
        );
        let cli = ReportCli::try_parse_from(["report", "--agent", surface.id]).expect(surface.id);
        assert_eq!(cli.filters.agent, Some(parsed));
    }
    assert!(Agent::from_str("unknown-agent").is_err());
    assert!(serde_json::from_value::<Agent>(json!("unknown-agent")).is_err());
    assert!(ReportCli::try_parse_from(["report", "--agent", "unknown-agent"]).is_err());

    for (index, (agent, expected_name, model)) in [
        (Agent::GEMINI, "gemini", "gemini-2.5-pro"),
        (Agent::AGY, "agy", "gemini-4-neon-high"),
        (Agent::COPILOT_CLI, "copilot-cli", "claude-sonnet-5.5"),
        (
            Agent::OPENCODE,
            "opencode",
            "github-copilot/claude-haiku-4.5",
        ),
        (
            Agent::from_id("cursor").unwrap(),
            "cursor",
            "claude-sonnet-5.5",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(serde_json::to_value(agent).unwrap(), json!(expected_name));
        assert_eq!(
            serde_json::from_value::<Agent>(json!(expected_name)).unwrap(),
            agent
        );
        assert_eq!(Agent::from_str(expected_name).unwrap(), agent);
        let execution = format!("{:032x}", index + 1);
        let run = Measurement::start(
            root,
            task,
            &execution,
            agent,
            None,
            Evidence::default(),
            false,
        )
        .unwrap()
        .unwrap();
        let id = run.id().to_owned();
        run.finish(
            Outcome::Completed,
            Coverage::Partial,
            Tokens {
                input: Some(10),
                output: Some(4),
                ..Tokens::default()
            },
            Some(model.into()),
        )
        .unwrap();
        let shown = show(root, &id).unwrap();
        assert_eq!(shown["executions"][0]["facets"]["agent"], expected_name);
        assert_eq!(shown["executions"][0]["facets"]["model"], model);
        let filters = Filters {
            agent: Some(agent),
            model: Some(model.into()),
            ..Filters::default()
        };
        assert_eq!(
            list(root, &filters, &pagination::Arguments::default()).unwrap()["items"][0]["id"],
            id
        );
    }
    for rejected in ["/private/host", "provider/../escape", "bad model"] {
        let filters = Filters {
            model: Some(rejected.into()),
            ..Filters::default()
        };
        assert_eq!(
            list(root, &filters, &pagination::Arguments::default())
                .unwrap_err()
                .code,
            "invalid_arguments",
            "{rejected}"
        );
    }
}
