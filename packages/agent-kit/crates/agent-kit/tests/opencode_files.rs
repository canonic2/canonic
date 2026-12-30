#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::api::{
    Api, Error, Location, Response,
    blob::Removal,
    events::Event,
    files::{
        Kind, Watch,
        ranges::{Conditions, Representation, Validator},
    },
};
use serde_json::{Value, json};

fn schema() -> Value {
    let mut paths = json!({});
    for (id, verb, path) in [
        ("location.get", "get", "/api/location"),
        ("location.reload", "post", "/api/location/reload"),
        (
            "experimental.location.scratch",
            "post",
            "/api/experimental/location/scratch",
        ),
        ("debug.location.list", "get", "/api/debug/location"),
        ("debug.location.evict", "delete", "/api/debug/location"),
        ("fs.read", "get", "/api/fs/read/*"),
        ("fs.list", "get", "/api/fs/list"),
        ("fs.find", "get", "/api/fs/find"),
        (
            "experimental.fs.write",
            "post",
            "/api/experimental/fs/write",
        ),
        (
            "experimental.fs.watch",
            "post",
            "/api/experimental/fs/watch",
        ),
        (
            "experimental.fs.unwatch",
            "delete",
            "/api/experimental/fs/watch",
        ),
        ("experimental.blob.list", "get", "/api/experimental/blob"),
        ("experimental.blob.create", "post", "/api/experimental/blob"),
        (
            "experimental.blob.get",
            "get",
            "/api/experimental/blob/{blobID}",
        ),
        (
            "experimental.blob.update",
            "patch",
            "/api/experimental/blob/{blobID}",
        ),
        (
            "experimental.blob.remove",
            "delete",
            "/api/experimental/blob/{blobID}",
        ),
        (
            "experimental.blob.content",
            "get",
            "/api/experimental/blob/{blobID}/content",
        ),
    ] {
        let mut op = json!({"operationId":id});
        if matches!(id, "location.get" | "debug.location.evict") || id.contains("fs.") {
            op["parameters"] = json!([{"in":"query","name":"location"}]);
        }
        if matches!(id, "experimental.blob.create" | "experimental.fs.write") {
            op["requestBody"] = json!({"required":true,"content":{"application/octet-stream":{}}});
        }
        paths[path][verb] = op;
    }
    json!({"paths":paths})
}

fn ok(value: Value) -> Response {
    Response {
        status: 200,
        body: Some(value),
    }
}

fn location<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(None,|request|{
        assert_eq!(request.path,"/api/location");
        assert_eq!(request.query,[] as [(String,String);0]);
        Ok(ok(json!({"directory":"/work/sub","project":{"id":"a","directory":"/work","canonical":"/work"}})))
    }).expect("resolved project")
}

#[test]
fn loaded_directory_reports_require_distinct_complete_paths() {
    use canonic_agent_kit::opencode::api::loaded_directories;
    let items = json!([{"directory":"/b"},{"directory":"/a"}]);
    assert_eq!(loaded_directories(&items).unwrap(), ["/b", "/a"]);
    for value in [
        json!([items[0], items[0]]),
        json!([{"directory":"x\0y"}]),
        json!([{}]),
    ] {
        assert!(loaded_directories(&value).is_err());
    }
}

#[test]
fn explicit_location_survives_server_default_changes_and_retires_on_shutdown() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    assert_eq!(root.project()["id"], "a");
    assert!(
        root.request("POST", "location.reload", &[], vec![], None)
            .is_err()
    );
    assert!(
        root.request(
            "GET",
            "fs.list",
            &[],
            vec![("location[directory]".into(), "/else".into())],
            None
        )
        .is_err()
    );
    let subscriber = root.clone();
    let events = |directory: &str| {
        Event::parse(json!({
       "type":"location.shutdown","created":0,"id":"evt_one","location":{"directory":directory},"data":{}
    })).expect("shutdown event")
    };
    subscriber.observe(&events("/another"));
    let read = root.read_file("one/two three.bin").unwrap();
    assert_eq!(read.path, "/api/fs/read/one/two%20three.bin");
    assert_eq!(
        read.query,
        [("location[directory]".to_owned(), "/work/sub".to_owned())]
    );
    subscriber.observe(&events("/work/sub"));
    assert!(root.read_file("one").is_err());
    assert!(
        root.data(ok(json!({"location":{"directory":"/work/sub"},"data":[]})))
            .is_err()
    );
    let reload = api.reload_locations().unwrap();
    assert_eq!(reload.query, [] as [(String, String); 0]);
    assert_eq!(reload.method, "POST");
    assert_eq!(
        api.scratch_directory(|_| Ok(ok(json!({"directory":"/scratch"}))))
            .unwrap(),
        "/scratch"
    );
    assert_eq!(
        api.loaded_directories(|_| Ok(ok(json!([{"directory":"/work/sub"}]))))
            .unwrap(),
        ["/work/sub"]
    );
    let new = location(&api);
    assert!(new.evict(|_| Err(Error::Transport)).is_err());
    assert!(new.read_file("one").is_err());
}

#[test]
fn empty_search_preserves_the_explicit_query_and_server_directory_order() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    let entries = root
        .find_files("", None, None, |request| {
            assert_eq!(request.query[0], ("query".to_owned(), String::new()));
            Ok(ok(json!({"location":{"directory":"/work/sub"},"data":[
                {"path":"docs/item","type":"file"},{"path":"docs/","type":"directory"}
            ]})))
        })
        .unwrap();
    assert_eq!(entries[0].path, "docs/item");
    assert_eq!(entries[1].path, "docs/");
    assert_eq!(entries[1].kind, Kind::Directory);
}

#[test]
fn ranked_entries_watches_and_uploads_remain_in_the_selected_location() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    let files = || {
        ok(json!({"location":{"directory":"/work/sub"},"data":[
            {"path":"second","type":"file"},{"path":"first","type":"file"}
        ]}))
    };
    let entries = root
        .find_files("sample", Some(Kind::File), Some(2), |r| {
            assert_eq!(r.query[0].1, "sample");
            assert_eq!(r.query[1].1, "file");
            assert_eq!(r.query[2].1, "2");
            Ok(files())
        })
        .unwrap();
    assert_eq!(entries[0].path, "second");
    assert_eq!(entries[1].kind, Kind::File);
    assert!(
        root.find_files("sample", Some(Kind::Directory), None, |_| Ok(files()))
            .is_err()
    );
    assert!(
        root.list_files(None, |_| Ok(ok(
            json!({"location":{"directory":"/other"},"data":[]})
        )))
        .is_err()
    );
    for invalid in ["../outside", "/absolute", "a/%2E", "x\\y"] {
        assert!(root.read_file(invalid).is_err());
        assert!(
            root.watch_file(invalid, Watch::Start, |_| panic!())
                .is_err()
        );
    }
    for (action, verb) in [(Watch::Start, "POST"), (Watch::Stop, "DELETE")] {
        root.watch_file("artifact", action, |r| {
            assert_eq!(r.method, verb);
            assert_eq!(r.body, Some(json!({"path":"artifact"})));
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
    }
    let bytes = [0, 255, 13];
    assert!(
        root.write_file("/other", &bytes, |_, _, _| false, |_| panic!())
            .is_err()
    );
    let stored = root
        .write_file(
            "out",
            &bytes,
            |scope, path, body| scope.directory() == "/work/sub" && path == "out" && body == bytes,
            |upload| {
                assert_eq!(upload.request.body, None);
                assert_eq!(upload.bytes, bytes);
                assert_eq!(upload.request.query[0].1, "out");
                Ok(ok(
                    json!({"location":{"directory":"/work/sub"},"data":{"path":"/work/sub/out"}}),
                ))
            },
        )
        .unwrap();
    assert_eq!(stored, "/work/sub/out");
    assert!(api.upload("fs.list", &[], vec![], &[]).is_err());
    assert!(
        api.prepare("experimental.fs.write", &[], vec![], None)
            .is_err()
    );
}

#[test]
fn single_range_selection_handles_clamping_overflow_cache_and_changed_versions() {
    let file = Representation {
        size: 10,
        etag: r#""rev""#,
        last_modified: Some(17),
    };
    let choose = |range: &str| {
        file.select(&Conditions {
            range: Some(range),
            ..Conditions::default()
        })
    };
    for (range, status, bytes, header) in [
        ("bytes=1-4", 206, 1..5, Some("bytes 1-4/10")),
        ("bytes=7-", 206, 7..10, Some("bytes 7-9/10")),
        ("bytes=-2", 206, 8..10, Some("bytes 8-9/10")),
        ("bytes=10-", 416, 0..0, Some("bytes */10")),
        ("bytes=-0", 416, 0..0, Some("bytes */10")),
        (
            "bytes=1-18446744073709551616",
            206,
            1..10,
            Some("bytes 1-9/10"),
        ),
        ("bytes=18446744073709551616-", 416, 0..0, Some("bytes */10")),
        ("bytes=4-1", 200, 0..10, None),
        ("bytes=1-2,4-5", 200, 0..10, None),
        ("bytes=??", 200, 0..10, None),
    ] {
        let selection = choose(range);
        assert_eq!(selection.status, status);
        assert_eq!(selection.bytes, bytes);
        assert_eq!(selection.content_range.as_deref(), header);
    }
    let mut conditions = Conditions {
        range: Some("bytes=3-4"),
        if_modified_since: Some(100),
        ..Conditions::default()
    };
    assert_eq!(file.select(&conditions).status, 304);
    conditions.if_none_match = Some(&[r#""other""#]);
    assert_eq!(file.select(&conditions).status, 206);
    conditions.if_range = Some(Validator::Date(10));
    assert_eq!(file.select(&conditions).status, 200);
    conditions.if_range = Some(Validator::Tag(r#""rev""#));
    assert_eq!(file.select(&conditions).status, 206);
    conditions.if_none_match = Some(&[r#"W/"rev""#]);
    assert_eq!(file.select(&conditions).status, 304);
}

#[test]
fn sdk_blob_receipts_bind_payload_size_session_and_immutable_properties() {
    use canonic_agent_kit::opencode::api::blob::Record;

    let id = "blob_0000000000aaABCDEFGHIJKLMN";
    let row = json!({"id":id,"sessionID":"ses_one","type":"audio",
        "bytes":7,"mime":"audio/wav","durationMs":5,"time":{"created":1,"updated":1}});
    assert!(Record::uploaded(row.clone(), 7, None).is_err());
    assert!(Record::uploaded(row.clone(), 6, Some("ses_one")).is_err());
    assert!(Record::bind("blob_0000000000aaABCDEFGHIJKLMX", row.clone()).is_err());
    let mut blob = Record::uploaded(row.clone(), 7, Some("ses_one")).unwrap();
    assert_eq!(blob.key(), json!({"blobID":id}));
    for invalid in [
        json!({"blobID":id}),
        json!({"name":null}),
        json!({"metadata":[]}),
        json!({"bytes":2}),
    ] {
        assert!(blob.edit(invalid).is_err());
    }
    let room = 100 * 1024 - r#"{"x":""}"#.len();
    let at_limit = json!({"metadata":{"x":"a".repeat(room)}});
    assert_eq!(blob.edit(at_limit).unwrap()["blobID"], id);
    assert!(
        blob.edit(json!({"metadata":{"x":"a".repeat(room+1)}}))
            .is_err()
    );
    for (key, value) in [
        ("id", json!("blob_invalid")),
        ("durationMs", json!(6)),
        ("sessionID", json!("ses_two")),
        ("sessionID", json!(false)),
        ("mime", json!("video/mp4")),
    ] {
        let mut changed = row.clone();
        changed[key] = value;
        assert!(blob.refresh(changed).is_err());
        assert_eq!(blob.info(), &row);
    }
    let mut edited = row;
    edited["name"] = json!("updated");
    blob.refresh(edited).unwrap();
    assert_eq!(blob.info()["name"], "updated");
}

#[test]
fn blobs_keep_binary_identity_across_metadata_edits_and_report_reference_conflicts() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let id = "blob_00000000000000000000000000";
    let info = |bytes: u64| {
        ok(json!({"data":{"id":id,"sessionID":"ses_one","type":"audio",
        "bytes":bytes,"mime":"audio/wav","name":"voice","time":{"created":1,"updated":2}}}))
    };
    let mut pages = canonic_agent_kit::opencode::api::blob::List::new(
        &api,
        Some("ses_one"),
        Some("audio/"),
        1,
        2,
    )
    .unwrap();
    let entry = info(2).body.unwrap()["data"].clone();
    let first = pages
        .next(|_| Ok(ok(json!({"data":[entry],"cursor":{"next":"more"}}))))
        .unwrap()
        .unwrap();
    assert_eq!(first[0].info()["id"], id);
    assert!(
        pages
            .next(|request| {
                assert!(
                    request
                        .query
                        .iter()
                        .any(|(key, value)| key == "cursor" && value == "more")
                );
                Ok(ok(
                    json!({"data":[{"type":"file","id":id,"mime":"text/plain","bytes":2}]}),
                ))
            })
            .is_err()
    );
    assert!(pages.next(|_| panic!()).unwrap().is_none());
    let mut blob = api
        .store_blob(&[0, 1], Some("voice"), Some("ses_one"), |upload| {
            assert_eq!(upload.request.path, "/api/experimental/blob");
            assert_eq!(upload.bytes, [0, 1]);
            Ok(info(2))
        })
        .unwrap();
    assert_eq!(
        blob.content().unwrap().path,
        format!("/api/experimental/blob/{id}/content")
    );
    assert!(blob.update(json!({"bytes":4}), |_| panic!()).is_err());
    assert!(blob.update(json!({"name":"a"}), |_| Ok(info(4))).is_err());
    assert_eq!(blob.info()["bytes"], 2);
    blob.update(json!({"name":"updated"}), |r| {
        assert_eq!(r.method, "PATCH");
        let mut changed = info(2);
        changed.body.as_mut().unwrap()["data"]["name"] = "updated".into();
        Ok(changed)
    })
    .unwrap();
    assert_eq!(blob.info()["name"], "updated");
    assert_eq!(
        blob.remove(|_| Ok(Response {
            status: 409,
            body: None
        }))
        .unwrap(),
        Removal::Referenced
    );
    assert!(api.blob("blob_other", |_| panic!()).is_err());
    assert!(
        api.blob("blob_00000000000000000000000001", |_| Ok(info(2)))
            .is_err()
    );
    let current = api.blob(id, |_| Ok(info(2))).unwrap();
    assert_eq!(
        current
            .remove(|_| Ok(Response {
                status: 204,
                body: None
            }))
            .unwrap(),
        Removal::Deleted
    );
}
