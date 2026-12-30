#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::{
    Api, Error, Location, Response,
    project::{Comparison, Untracked, View, Worktrees},
};
use serde_json::{Value, json};
use std::num::NonZeroUsize;

#[path = "fixtures/service.rs"]
mod service;
#[path = "opencode_project/visibility.rs"]
mod visibility;

const ROUTES: &[service::Route] = &[
    (
        "project.list",
        "get",
        "/api/project",
        "archived",
        false,
        200,
    ),
    (
        "project.update",
        "patch",
        "/api/project/{projectID}",
        "",
        true,
        200,
    ),
    (
        "reference.list",
        "get",
        "/api/reference",
        "location",
        false,
        200,
    ),
    (
        "worktree.list",
        "get",
        "/api/worktree",
        "projectID",
        false,
        200,
    ),
    ("worktree.create", "post", "/api/worktree", "", true, 200),
    ("worktree.remove", "delete", "/api/worktree", "", true, 204),
    (
        "worktree.refresh",
        "post",
        "/api/worktree/refresh",
        "",
        true,
        204,
    ),
    (
        "vcs.init",
        "post",
        "/api/vcs/init",
        "location provider",
        false,
        204,
    ),
    ("vcs.get", "get", "/api/vcs", "location", false, 200),
    ("vcs.base", "get", "/api/vcs/base", "location", false, 200),
    (
        "vcs.status",
        "get",
        "/api/vcs/status",
        "location",
        false,
        200,
    ),
    (
        "vcs.branch.list",
        "get",
        "/api/vcs/branch",
        "location search limit",
        false,
        200,
    ),
    (
        "vcs.diff",
        "get",
        "/api/vcs/diff",
        "location mode base context untracked",
        false,
        200,
    ),
    (
        "experimental.migration.v1.status",
        "get",
        "/api/experimental/migration/v1",
        "",
        false,
        200,
    ),
    (
        "experimental.flag.get",
        "get",
        "/api/experimental/flag",
        "location",
        false,
        200,
    ),
    ("config.get", "get", "/api/config", "location", false, 200),
    (
        "experimental.config.update",
        "patch",
        "/api/experimental/config",
        "",
        true,
        204,
    ),
];

fn response(value: Value) -> Response {
    Response {
        status: 200,
        body: Some(value),
    }
}

fn scoped(data: &Value) -> Response {
    response(json!({"location":{"directory":"/demo"},"data":data}))
}

fn root() -> Response {
    response(
        json!({"directory":"/demo","project":{"id":"p","canonical":"/demo","directory":"/demo"}}),
    )
}

fn location<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(None, |_| Ok(root()))
        .expect("resolved project")
}

fn done() -> Response {
    Response {
        status: 204,
        body: None,
    }
}

#[test]
fn migration_reports_distinguish_required_running_complete_and_failed_states() {
    use canonic_agent_kit::opencode::api::project::Migration;
    assert!(matches!(
        Migration::inspect(&json!({"status":"required"})),
        Ok(Migration::Required)
    ));
    assert!(matches!(
        Migration::inspect(&json!({"status":"completed"})),
        Ok(Migration::Completed)
    ));
    let running =
        json!({"status":"running","progress":{"label":"scan","numerator":2,"denominator":6}});
    assert!(
        matches!(Migration::inspect(&running),Ok(Migration::Running{label:"scan",numerator:Some(n),denominator:Some(d)}) if n<d)
    );
    let error = json!({"status":"error","error":"interrupted"});
    assert!(matches!(
        Migration::inspect(&error),
        Ok(Migration::Failed("interrupted"))
    ));
    for invalid in [
        json!({"status":"running"}),
        json!({"status":"running","progress":{"label":"work","numerator":"2"}}),
        json!({"status":"error"}),
        json!({"status":"done"}),
    ] {
        assert!(Migration::inspect(&invalid).is_err());
    }
}

#[test]
fn archived_projects_and_canonical_directories_are_bound_to_the_selected_record() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let project = json!({"id":"p","canonical":"/demo"});
    let archived = json!({"id":"other","canonical":"/other","time":{"archived":123}});
    assert!(
        api.projects(false, |_| Ok(response(json!([archived]))))
            .is_err()
    );
    assert!(
        api.projects(true, |_| Ok(response(json!([project, project]))))
            .is_err()
    );
    let mut projects = api
        .projects(true, |request| {
            assert_eq!(request.query, [("archived".into(), "true".into())]);
            Ok(response(json!([archived, project])))
        })
        .unwrap();
    let p = projects.pop().unwrap();
    assert_eq!(p.id(), "p");
    let updated = p
        .update(json!({"name":"alpha"}), |r| {
            assert_eq!(r.path, "/api/project/p");
            assert_eq!(r.method, "PATCH");
            Ok(response(
                json!({"id":"p","canonical":"/demo","name":"alpha"}),
            ))
        })
        .unwrap();
    assert_eq!(updated.info()["name"], "alpha");
    assert!(
        updated
            .update(json!({"name":"other"}), |_| Ok(response(archived)))
            .is_err()
    );
}

#[test]
fn creation_never_replays_setup_and_removal_uses_a_listed_directory() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let p = api
        .projects(false, |_| {
            Ok(response(json!([{"id":"p","canonical":"/demo"}])))
        })
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        p.create_worktree(json!({"projectID":"other"}), |_| panic!())
            .is_err()
    );
    assert!(
        p.create_worktree(json!({"directory":"/demo"}), |_| panic!())
            .is_err()
    );
    let options = json!({"branch":"topic","from":"/demo","directory":"/trees","name":"checkout"});
    let mut writes = 0;
    assert!(
        p.create_worktree(options.clone(), |request| {
            writes += 1;
            assert_eq!(request.body.unwrap()["projectID"], "p");
            Err(Error::Transport)
        })
        .is_err()
    );
    assert_eq!(writes, 1);
    assert!(
        p.create_worktree(options.clone(), |_| Ok(response(
            json!({"directory":"/elsewhere"})
        )))
        .is_err()
    );
    assert_eq!(
        p.create_worktree(options, |_| Ok(response(
            json!({"directory":"/trees/checkout"})
        )))
        .unwrap(),
        "/trees/checkout"
    );
    p.refresh(|request| {
        assert_eq!(request.body.unwrap(), json!({"projectID":"p"}));
        Ok(done())
    })
    .unwrap();
    let mut entries = p
        .worktrees(|request| {
            assert_eq!(request.query, [("projectID".into(), "p".into())]);
            Ok(response(
                json!([{"directory":"/demo"},{"directory":"/checkout","strategy":"custom"}]),
            ))
        })
        .unwrap();
    let checkout = entries.pop().unwrap();
    assert_eq!(checkout.info()["strategy"], "custom");
    checkout
        .remove(false, |r| {
            assert_eq!(r.method, "DELETE");
            assert_eq!(
                r.body.unwrap(),
                json!({"projectID":"p","directory":"/checkout","force":false})
            );
            Ok(done())
        })
        .unwrap();
    assert!(entries.pop().unwrap().remove(true, |_| panic!()).is_err());
}

#[test]
fn sdk_checkout_receipts_and_removal_stay_within_the_reviewed_project() {
    let project = json!({"id":"p","canonical":"/demo"});
    let bound = Worktrees::bind(&project).unwrap();
    assert_eq!(bound.key(), json!({"projectID":"p"}));
    for name in [".", "..", "../escape", "other/child", r"other\child", ""] {
        assert!(bound.create(json!({"name":name})).is_err());
    }
    let plan = || {
        bound
            .create(json!({"directory":"/trees/","name":"topic"}))
            .unwrap()
    };
    assert_eq!(plan().input()["projectID"], "p");
    for dir in [
        "/trees",
        "/trees/topic-1",
        "/trees/topic-11",
        "/trees/else",
        "/trees/x/topic",
        "/demo",
        "/tree/topic",
        r"/trees\topic",
    ] {
        assert!(plan().confirm(&json!({"directory":dir})).is_err());
    }
    let dir = "/trees/topic-2";
    assert_eq!(plan().confirm(&json!({"directory":dir})).unwrap(), dir);
    let selected = json!({"directory":dir,"strategy":"git"});
    let changed = json!({"directory":dir,"strategy":"custom"});
    assert!(bound.remove(&selected, &[changed], true).is_err());
    assert!(
        bound
            .remove(&selected, &[selected.clone(), selected.clone()], false)
            .is_err()
    );
    let root = json!({"directory":"/demo","strategy":"git"});
    assert!(
        bound
            .remove(&root, std::slice::from_ref(&root), true)
            .is_err()
    );
    assert_eq!(
        bound
            .remove(&selected, std::slice::from_ref(&selected), false)
            .unwrap(),
        json!({"projectID":"p","directory":dir,"force":false})
    );
    let win = json!({"id":"p","canonical":r"C:\main"});
    let checkout = Worktrees::bind(&win)
        .unwrap()
        .create(json!({"directory":r"C:\trees","name":"x"}))
        .unwrap();
    assert_eq!(
        checkout
            .confirm(&json!({"directory":r"C:\trees\x-10"}))
            .unwrap(),
        r"C:\trees\x-10"
    );
}

#[test]
fn comparison_is_scoped_and_carries_base_and_context_only_on_the_diff() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    for (view, path) in [
        (View::Info, "/api/vcs"),
        (View::Base, "/api/vcs/base"),
        (View::Status, "/api/vcs/status"),
    ] {
        scope
            .vcs(view, |r| {
                assert_eq!(r.path, path);
                assert_eq!(r.query, [("location[directory]".into(), "/demo".into())]);
                Ok(scoped(&Value::Null))
            })
            .unwrap();
    }
    let branches = View::Branches {
        search: Some("topic/"),
        limit: NonZeroUsize::new(3),
    };
    assert_eq!(
        branches.operation(),
        ("vcs.branch.list", json!({"limit":3,"search":"topic/"}))
    );
    scope
        .vcs(branches, |r| {
            assert!(r.query.contains(&("limit".into(), "3".into())));
            assert!(r.query.contains(&("search".into(), "topic/".into())));
            Ok(scoped(&json!(["topic/one"])))
        })
        .unwrap();
    for (mode, wire) in [
        (Comparison::Working, "working"),
        (Comparison::Branch, "branch"),
        (Comparison::Committed, "committed"),
    ] {
        let view = View::Diff {
            mode,
            base: Some("branch/name"),
            context: Some(0),
            untracked: Some(Untracked::Folders),
        };
        assert_eq!(
            view.operation(),
            (
                "vcs.diff",
                json!({"mode":wire,"base":"branch/name","context":0,"untracked":"folders"})
            )
        );
        let data = scope
            .vcs(view, |r| {
                for (key, value) in [
                    ("mode", wire),
                    ("base", "branch/name"),
                    ("context", "0"),
                    ("untracked", "folders"),
                ] {
                    assert!(r.query.contains(&(key.into(), value.into())));
                }
                Ok(scoped(&json!([{"file":"a","patch":"partial","more":true}])))
            })
            .unwrap();
        assert_eq!(data[0]["more"], true);
    }
    assert!(
        scope
            .init_vcs("hg", |r| {
                assert!(r.query.contains(&("provider".into(), "hg".into())));
                Err(Error::Transport)
            })
            .is_err()
    );
    assert!(scope.vcs(View::Info, |_| panic!()).is_err());
}

#[test]
fn config_changes_retire_independent_locations_and_pending_discovery_even_on_lost_reply() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let one = location(&api);
    let two = location(&api);
    let documents =
        json!([{"type":"directory","path":"/cfg"},{"type":"document","info":{"shell":"app"}}]);
    let entries = one.config_entries(|_| Ok(response(documents))).unwrap();
    assert_eq!(entries[0]["path"], "/cfg");
    assert_eq!(entries[1]["info"]["shell"], "app");
    one.flags(|_| Ok(scoped(&json!({"dev":true})))).unwrap();
    two.references(|_| Ok(scoped(&json!([])))).unwrap();
    assert!(
        api.patch_config(json!({"shell":null}), |r| {
            assert_eq!(r.method, "PATCH");
            assert_eq!(r.body.unwrap(), json!({"shell":null}));
            assert!(one.flags(|_| panic!()).is_err());
            Err(Error::Transport)
        })
        .is_err()
    );
    assert!(two.references(|_| panic!()).is_err());
    assert!(
        api.location(None, |_| {
            api.invalidate_locations();
            Ok(root())
        })
        .is_err()
    );
    let status = api
        .migration_status(|_| {
            Ok(response(
                json!({"status":"running","progress":{"label":"working"}}),
            ))
        })
        .unwrap();
    assert_eq!(status["status"], "running");
    location(&api).flags(|_| Ok(scoped(&json!({})))).unwrap();
}
