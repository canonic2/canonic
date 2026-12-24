#![cfg(feature = "opencode-search")]
use canonic_agent_kit::opencode::search::{
    Direction, Error, Index, Limits, Query, Read, Scope, Sort,
};
use serde_json::{Value, json};

fn limits() -> Limits {
    Limits {
        source_bytes: 128 * 1024,
        query_bytes: 4096,
        result_bytes: 32 * 1024,
    }
}

fn info(id: &str, title: &str, updated: i64) -> Value {
    json!({"id":id,"projectID":"acme","location":{"directory":"/app"},"title":title,"time":{"created":0,"updated":updated}})
}

fn row(id: &str, kind: &str, text: &str, time: i64) -> Value {
    json!({"type":kind,"id":id,"time":{"created":time},"text":text})
}

fn query(text: &str) -> Query {
    Query {
        query: Some(text.to_owned()),
        ..Query::default()
    }
}

fn read() -> Read {
    Read {
        session: "ses_one".into(),
        message: None,
        direction: Direction::Around,
        limit: None,
        full: false,
    }
}

#[test]
fn match_all_words_and_literal_operators_on_one_source_including_summaries() {
    let mut index = Index::new(limits()).unwrap();
    let sentence = format!("{} Rød Café, quiet orchard", "preface ".repeat(86));
    let mut compaction = row("msg_3", "compaction", "", 30);
    compaction["status"] = "completed".into();
    compaction["summary"] = "Hiking OR skiing".into();
    let rows = vec![
        row("msg_1", "user", &sentence, 10),
        row("msg_2", "user", "different phrase", 20),
        compaction,
    ];
    index.replace(&info("ses_one", "Résumé", 40), rows).unwrap();
    let search = |q: &str| index.search(&query(q), None).expect("valid search");
    let item = search("orch*\0rod cafe");
    let hit = &item["items"][0]["matches"][0];
    assert_eq!(hit["messageID"], "msg_1");
    let snippet = hit["snippet"].as_str().unwrap();
    assert!(snippet.starts_with('…') && snippet.contains("Rød Café"));
    assert_eq!(search("resume")["items"][0]["matches"][0]["type"], "title");
    assert_eq!(
        search("hiking OR skiing")["items"][0]["matches"][0]["type"],
        "compaction"
    );
    assert_eq!(search("orchard OR quiet")["items"], json!([]));
    assert_eq!(search("different orchard")["items"], json!([]));
    assert_eq!(search("\"orchard quiet\"")["items"], json!([]));
    assert_eq!(
        search("\"quiet orchard\"")["items"][0]["sessionID"],
        "ses_one"
    );
    assert_eq!(search("*()")["items"], json!([]));
}

#[test]
fn dates_use_hit_time_for_search_and_updated_time_for_listing() {
    let mut index = Index::new(limits()).unwrap();
    let rows = vec![
        row("msg_day", "user", "target", 86_399_999),
        row("msg_next", "user", "target", 86_400_000),
    ];
    index
        .replace(&info("ses_one", "title", 86_400_001), rows)
        .unwrap();
    let mut params = query("target");
    params.sort = Sort::Recent;
    assert_eq!(
        index.search(&params, None).unwrap()["items"][0]["matches"][0]["messageID"],
        "msg_next"
    );
    params.since = Some("1970-01-02T00:59:59.999+01:00".into());
    params.until = Some("1970-01-01".into());
    let page = index.search(&params, None).unwrap();
    assert_eq!(
        page["items"][0]["matches"],
        json!([{"type":"user","messageID":"msg_day","time":"1970-01-01 23:59","snippet":"target"}])
    );
    params.query = None;
    assert_eq!(index.search(&params, None).unwrap()["items"], json!([]));
    params.since = Some("1970-01-03".into());
    assert!(matches!(index.search(&params, None), Err(Error::Input)));
    params.until = None;
    for invalid in [
        "1970-02-29",
        "2026-01-01T25:00",
        "invalid",
        "1970-01-01T00:00:00.9999Z",
    ] {
        params.since = Some(invalid.into());
        assert!(matches!(index.search(&params, None), Err(Error::Input)));
    }
}

#[test]
fn listing_and_search_keep_project_directory_subagent_and_offset_rules_distinct() {
    let mut index = Index::new(limits()).unwrap();
    let mut sibling = info("ses_two", "note", 200);
    sibling["location"]["directory"] = "/apple".into();
    sibling["projectID"] = "other".into();
    let mut child = info("ses_child", "note", 300);
    child["parentID"] = "ses_one".into();
    child["location"]["directory"] = "/app/sub".into();
    for entry in [info("ses_one", "note", 10), sibling, child] {
        index.replace(&entry, vec![]).unwrap();
    }
    let mut input = Query {
        limit: Some(1),
        ..Query::default()
    };
    let page = index.search(&input, None).unwrap();
    assert_eq!(page["items"][0]["sessionID"], "ses_two");
    assert_eq!(page["next"], 1);
    input.offset = 1;
    let next = index.search(&input, None).unwrap();
    assert_eq!(next["items"][0]["sessionID"], "ses_one");
    assert!(next["next"].is_null());
    index.set_partial(true);
    let mut filter = query("note");
    filter.scope = Scope::Project;
    assert!(index.search(&filter, None).is_err());
    assert_eq!(
        index.search(&filter, Some("other")).unwrap()["items"][0]["sessionID"],
        "ses_two"
    );
    filter.directory = Some("/app/".into());
    let result = index.search(&filter, Some("other")).unwrap();
    assert_eq!(result["partial"], true);
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    filter.subagents = Some(false);
    assert_eq!(
        index.search(&filter, None).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    filter.session = Some("ses_child".into());
    assert_eq!(
        index.search(&filter, None).unwrap()["items"][0]["parentID"],
        "ses_one"
    );
}

#[test]
fn windows_never_repeat_the_cursor_and_require_explicit_detail_authority() {
    let mut index = Index::new(limits()).unwrap();
    let mut reply = row("msg_3", "assistant", "", 3);
    reply["content"] = json!([{"type":"text","text":"answer"},{"type":"tool","name":"read",
      "state":{"status":"completed","input":{"file":"example"},"content":[{"type":"text","text":"private result"}]}}]);
    index
        .replace(
            &info("ses_one", "title", 4),
            vec![
                row("msg_1", "system", "private system", 1),
                row("msg_2", "user", "question", 2),
                reply,
                row("msg_4", "synthetic", "notice", 4),
            ],
        )
        .unwrap();
    let mut input = Read {
        message: Some("msg_3".into()),
        limit: Some(1),
        ..read()
    };
    let current = index.read(&input, false).unwrap();
    assert_eq!(current["older"], "msg_3");
    assert_eq!(current["newer"], "msg_3");
    assert_eq!(
        current["messages"][0]["calls"][0],
        r#"read({"file":"example"})"#
    );
    input.direction = Direction::Before;
    let earlier = index.read(&input, false).unwrap();
    assert_eq!(earlier["messages"][0]["messageID"], "msg_2");
    assert!(earlier.get("older").is_none());
    input.direction = Direction::After;
    assert_eq!(
        index.read(&input, false).unwrap()["messages"][0]["messageID"],
        "msg_4"
    );
    input.message = Some("msg_1".into());
    input.direction = Direction::Around;
    assert!(index.read(&input, false).is_err());
    input = Read {
        full: true,
        ..read()
    };
    assert!(index.read(&input, false).is_err());
    let full = index.read(&input, true).unwrap();
    assert_eq!(full["messages"][0]["text"], "private system");
    assert_eq!(full["messages"][2]["calls"][0]["output"], "private result");
    assert_eq!(
        index.search(&query("private"), None).unwrap()["items"],
        json!([])
    );
}

#[test]
fn budgets_cover_queries_and_results_and_each_tool_has_a_distinct_schema() {
    use canonic_agent_kit::opencode::search::Tool;
    let mut index = Index::new(Limits {
        query_bytes: 256,
        result_bytes: 48,
        ..limits()
    })
    .unwrap();
    index
        .replace(&info("ses_one", "title", 10), vec![])
        .unwrap();
    assert!(matches!(
        index.search(&query(&"x".repeat(500)), None),
        Err(Error::Limit)
    ));
    assert!(matches!(
        index.search(&Query::default(), None),
        Err(Error::Limit)
    ));
    assert!(matches!(index.read(&read(), false), Err(Error::Limit)));
    assert_eq!(Tool::Search.path(), "opencode.session.search");
    assert_eq!(Tool::Read.schema()["required"], json!(["sessionID"]));
    #[cfg(feature = "opencode-execute")]
    {
        use canonic_agent_kit::opencode::tools::execute::Catalog;
        let catalog = Catalog::new(
            vec![
                Tool::Search.definition("Search".into()),
                Tool::Read.definition("Read".into()),
            ],
            false,
        )
        .unwrap();
        assert_eq!(catalog.nested().count(), 2);
    }
}

#[test]
fn failed_replacement_keeps_original_and_removal_retires_both_views() {
    let mut index = Index::new(Limits {
        source_bytes: 1024,
        ..limits()
    })
    .unwrap();
    let info = info("ses_one", "alpha", 1);
    let message = row("msg_1", "user", "orange", 1);
    index.replace(&info, vec![message.clone()]).unwrap();
    assert!(
        index
            .replace(&info, vec![message.clone(), message])
            .is_err()
    );
    assert!(matches!(
        index.replace(&info, vec![row("msg_2", "user", &"x".repeat(2000), 2)]),
        Err(Error::Limit)
    ));
    assert_eq!(
        index.search(&query("orange"), None).unwrap()["items"][0]["sessionID"],
        "ses_one"
    );
    index
        .replace(&info, vec![row("msg_2", "user", "pear", 2)])
        .unwrap();
    assert_eq!(
        index.search(&query("orange"), None).unwrap()["items"],
        json!([])
    );
    assert!(index.remove("ses_one").unwrap());
    assert!(index.read(&read(), false).is_err());
    assert_eq!(
        index.search(&query("pear"), None).unwrap()["items"],
        json!([])
    );
}
