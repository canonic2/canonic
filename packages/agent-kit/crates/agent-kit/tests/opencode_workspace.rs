#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Request, Response,
        session::workspace::{Host, Inspection, Review, Tool, Workspace},
    },
    definitions::Resource,
};
use serde_json::{Value, json};

#[path = "opencode_workspace/cross.rs"]
mod cross;
#[path = "opencode_workspace/directories.rs"]
mod directories;
#[path = "fixtures/service.rs"]
mod service;

const ROUTES: &[service::Route] = &[
    ("location.get", "get", "/location", "location", false, 200),
    (
        "session.get",
        "get",
        "/api/session/{sessionID}",
        "",
        false,
        200,
    ),
    (
        "session.update",
        "patch",
        "/api/session/{sessionID}",
        "",
        true,
        204,
    ),
    (
        "session.move",
        "post",
        "/api/session/{sessionID}/move",
        "",
        true,
        204,
    ),
    (
        "project.list",
        "get",
        "/api/project",
        "archived",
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
];

fn reply(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(value.clone()),
    }
}

fn session(id: &str, path: &str) -> Response {
    reply(&json!({"data":{"id":id,"projectID":"p","location":{"directory":path}}}))
}

fn workspace<'a>(api: &'a Api<'a>) -> Workspace<'a> {
    api.open_session("ses_actor", |_| Ok(session("ses_actor", "/root")))
        .expect("session")
        .workspace()
        .expect("dispatch")
}

#[derive(Default)]
struct App {
    writes: Vec<Request>,
    other_reads: usize,
    lists: usize,
    locations: usize,
    reviews: Vec<String>,
    actor: Option<String>,
    other: Option<String>,
    deny: Option<String>,
    change: Option<Change>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Change {
    Dirty,
    Active,
    AfterReview,
    Strategy,
    Replaced,
    Root,
    Foreign,
    Lost,
}

impl Host for App {
    fn approve(&mut self, review: Review<'_>) -> bool {
        let label = match review {
            Review::Select { actor, target } => {
                assert_eq!(actor, "ses_actor");
                assert_eq!(target, "ses_other");
                "select"
            }
            Review::Rename {
                title,
                session,
                check,
            } => {
                assert_eq!(title, "Title");
                assert_eq!(check.action, "opencode_session_rename");
                assert_eq!(check.remember, Some("*"));
                assert!(matches!(check.resource, Resource::Literal(id) if session["id"] == id));
                "rename"
            }
            Review::Move {
                directory, check, ..
            } => {
                assert_eq!(check.action, "opencode_session_move");
                assert_eq!(check.remember, Some("*"));
                assert!(
                    matches!(check.resource, Resource::Path(path) | Resource::WindowsPath(path) if path == directory)
                );
                "move"
            }
            Review::Create {
                project,
                name,
                check,
            } => {
                assert_eq!(name, "feature");
                assert_eq!(project["id"], "p");
                assert_eq!(check.action, "edit");
                let expected = if self.actor.is_some() {
                    "/tree"
                } else {
                    "/root"
                };
                assert!(matches!(check.resource, Resource::Path(path) if path == expected));
                "create"
            }
            Review::List { .. } => "list",
            Review::Remove {
                check,
                force,
                dirty,
                ..
            } => {
                assert_eq!(check.action, "edit");
                assert!(matches!(check.resource, Resource::Path("/tree")));
                assert!(!dirty || force);
                "remove"
            }
        };
        self.reviews.push(label.into());
        self.deny.as_deref() != Some(label)
    }

    fn resolve(&mut self, base: &str, input: &str) -> Result<String, Error> {
        Ok(if input.starts_with('/') {
            input.into()
        } else {
            format!("{base}/{input}")
        })
    }

    fn inspect(&mut self, _: &Value, entry: &Value) -> Result<Inspection, Error> {
        assert_eq!(entry["directory"], "/tree");
        let changed = self.change == Some(Change::Replaced) && self.lists > 1;
        Ok(Inspection {
            directory: if changed {
                "/other".into()
            } else {
                "/tree".into()
            },
            windows: false,
            dirty: self.change == Some(Change::Dirty),
            active: self.change == Some(Change::Active)
                || (self.change == Some(Change::AfterReview) && self.lists > 1),
        })
    }

    fn send(&mut self, req: Request) -> Result<Response, Error> {
        if req.method == "GET" {
            return Ok(match req.path.as_str() {
                "/location" => {
                    let dir = self.actor.as_deref().unwrap_or("/root");
                    assert_eq!(req.query, [("location[directory]".into(), dir.into())]);
                    self.locations += 1;
                    let root = if self.change == Some(Change::Root) && self.locations > 1 {
                        "/changed"
                    } else if self.actor.is_some() {
                        "/tree"
                    } else {
                        "/root"
                    };
                    let id = if self.change == Some(Change::Foreign) {
                        "q"
                    } else {
                        "p"
                    };
                    reply(
                        &json!({"directory":dir,"project":{"id":id,"directory":root,"canonical":"/root"}}),
                    )
                }
                "/api/session/ses_actor" => {
                    session("ses_actor", self.actor.as_deref().unwrap_or("/root"))
                }
                "/api/session/ses_other" => {
                    self.other_reads += 1;
                    session("ses_other", self.other.as_deref().unwrap_or("/other"))
                }
                "/api/project" => {
                    reply(&json!([{"id":"p","canonical":"/root"},{"id":"q","canonical":"/q"}]))
                }
                "/api/worktree" => {
                    self.lists += 1;
                    assert_eq!(req.query, [("projectID".into(), "p".into())]);
                    let strategy = if self.change == Some(Change::Strategy) && self.lists > 1 {
                        "new"
                    } else {
                        "git"
                    };
                    reply(&json!([{"directory":"/tree","strategy":strategy,"private":true}]))
                }
                _ => return Err(Error::Parameters),
            });
        }
        let created = req.method == "POST" && req.path == "/api/worktree";
        self.writes.push(req);
        if self.change == Some(Change::Lost) {
            return Err(Error::Transport);
        }
        if created {
            return Ok(reply(&json!({"directory":"/created"})));
        }
        Ok(Response {
            status: 204,
            body: None,
        })
    }
}

#[test]
fn selected_session_lookups_need_approval_and_cannot_override_other_fields() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    let mut app = App {
        deny: Some("select".into()),
        ..App::default()
    };
    let args = json!({"title":"  Title  ","sessionID":"ses_other"});
    assert!(
        dispatch
            .run("opencode_session_rename", &args, &mut app)
            .is_err()
    );
    assert_eq!(app.other_reads, 0);
    app.deny = None;
    let receipt = dispatch
        .run("opencode.session.rename", &args, &mut app)
        .unwrap();
    assert_eq!(receipt["sessionID"], "ses_other");
    assert_eq!(app.writes[0].path, "/api/session/ses_other");
    assert_eq!(app.writes[0].body, Some(json!({"title":"Title"})));
    assert!(
        dispatch
            .run(
                "opencode.session.rename",
                &json!({"title":"Title","permissions":[]}),
                &mut app
            )
            .is_err()
    );
    app.actor = Some("/other".into());
    assert!(
        dispatch
            .run(
                "opencode_session_rename",
                &json!({"title":"Title"}),
                &mut app
            )
            .is_err()
    );
    assert_eq!(app.writes.len(), 1);
}

#[test]
fn moves_resolve_against_the_target_and_suspend_the_dispatcher_until_confirmed() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    let mut app = App::default();
    let receipt = dispatch
        .run(
            "opencode.session.move",
            &json!({"sessionID":"ses_other","directory":"sub"}),
            &mut app,
        )
        .unwrap();
    assert_eq!(receipt["queued"], true);
    assert_eq!(
        app.writes[0].body,
        Some(json!({"directory":"/other/sub","delivery":"queue"}))
    );
    assert_eq!(dispatch.pending_move(), Some(("ses_other", "/other/sub")));
    assert!(
        dispatch
            .run("opencode_worktree_list", &json!({}), &mut app)
            .is_err()
    );
    assert!(!dispatch.confirm_move(&mut app).unwrap());
    app.other = Some("/other/sub".into());
    assert!(dispatch.confirm_move(&mut app).unwrap());
    assert_eq!(dispatch.pending_move(), None);
    assert_eq!(app.writes.len(), 1);
}

#[test]
fn an_uncertain_move_can_be_reconciled_after_restart_without_another_write() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    let mut app = App {
        change: Some(Change::Lost),
        ..App::default()
    };
    assert!(
        dispatch
            .run(
                "opencode_session_move",
                &json!({"directory":"/tree"}),
                &mut app
            )
            .is_err()
    );
    let (id, dir) = dispatch.pending_move().unwrap();
    let mut restored = workspace(&api);
    restored.expect_move(id, dir).unwrap();
    app.actor = Some(dir.into());
    app.change = None;
    assert!(restored.confirm_move(&mut app).unwrap());
    let listing = restored
        .run("opencode.worktree_list", &json!({}), &mut app)
        .unwrap();
    assert_eq!(listing, json!([{"directory":"/tree","strategy":"git"}]));
    assert_eq!(app.writes.len(), 1);
}

#[test]
fn removal_refuses_unlisted_active_changed_dirty_and_unapproved_targets() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    for path in ["/unknown", "/root"] {
        let mut app = App::default();
        assert!(
            dispatch
                .run(
                    "opencode.worktree_remove",
                    &json!({"directory":path,"force":true}),
                    &mut app
                )
                .is_err()
        );
        assert_eq!(app.writes.len(), 0);
    }
    for change in [
        Change::Active,
        Change::AfterReview,
        Change::Replaced,
        Change::Dirty,
        Change::Strategy,
    ] {
        let mut app = App {
            change: Some(change),
            ..App::default()
        };
        let args = json!({"directory":"/tree","force":change!=Change::Dirty});
        assert!(
            dispatch
                .run("opencode_worktree_remove", &args, &mut app)
                .is_err()
        );
        assert_eq!(app.writes.len(), 0);
    }
    let mut app = App {
        change: Some(Change::Dirty),
        deny: Some("remove".into()),
        ..App::default()
    };
    let args = json!({"directory":"/tree","force":true});
    assert!(
        dispatch
            .run("opencode_worktree_remove", &args, &mut app)
            .is_err()
    );
    app.deny = None;
    dispatch
        .run("opencode.worktree_remove", &args, &mut app)
        .unwrap();
    assert_eq!(app.writes.len(), 1);
    assert_eq!(app.writes[0].method, "DELETE");
    assert_eq!(
        app.writes[0].body,
        Some(json!({"projectID":"p","directory":"/tree","force":true}))
    );
}

#[test]
fn creation_uses_the_session_project_and_its_configured_destination() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    let mut app = App::default();
    let tool = Tool::Create;
    assert!(
        dispatch
            .run(
                tool.path(),
                &json!({"name":"feature","projectID":"q"}),
                &mut app
            )
            .is_err()
    );
    let result = dispatch
        .run(&tool.direct(), &json!({"name":"feature"}), &mut app)
        .unwrap();
    assert_eq!(result["directory"], "/created");
    assert_eq!(
        app.writes[0].body,
        Some(json!({"name":"feature","projectID":"p"}))
    );
}

#[test]
fn worktree_edits_bind_to_the_current_checkout_and_revalidate_after_review() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    for change in [None, Some(Change::Root), Some(Change::Foreign)] {
        let mut dispatch = api
            .open_session("ses_actor", |_| Ok(session("ses_actor", "/tree/sub")))
            .unwrap()
            .workspace()
            .unwrap();
        let mut app = App {
            actor: Some("/tree/sub".into()),
            change,
            ..App::default()
        };
        let result = dispatch.run(Tool::Create.path(), &json!({"name":"feature"}), &mut app);
        assert_eq!(result.is_ok(), change.is_none());
        assert_eq!(app.writes.len(), usize::from(change.is_none()));
        assert_eq!(
            app.reviews.len(),
            usize::from(change != Some(Change::Foreign))
        );
    }
}

#[test]
fn denied_writes_never_queue_a_move_or_modify_the_project() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut dispatch = workspace(&api);
    for (tool, label, args) in [
        (Tool::Rename, "rename", json!({"title":"Title"})),
        (Tool::Move, "move", json!({"directory":"/tree"})),
        (Tool::Create, "create", json!({"name":"feature"})),
    ] {
        let mut app = App {
            deny: Some(label.into()),
            ..App::default()
        };
        assert!(dispatch.run(&tool.direct(), &args, &mut app).is_err());
        assert_eq!(app.reviews, [label]);
        assert_eq!(app.writes.len(), 0);
        assert_eq!(dispatch.pending_move(), None);
    }
}

#[cfg(feature = "opencode-execute")]
mod nested {
    use super::{Api, App, ROUTES, Tool, Workspace, json, service, workspace};
    use canonic_agent_kit::opencode::tools::{
        Error,
        execute::{Call, Cancel, Catalog, Host, Limits, Reply, Review},
    };
    use std::time::{Duration, Instant};

    struct Bridge<'a> {
        tools: Workspace<'a>,
        app: App,
    }

    impl Host for Bridge<'_> {
        fn approve(&mut self, review: Review<'_>) -> bool {
            matches!(
                review,
                Review::Execute { .. } | Review::Nested(Call::Tool { .. })
            )
        }

        fn dispatch(
            &mut self,
            calls: &[Call<'_>],
            _: Instant,
            _: &Cancel,
        ) -> Result<Vec<Reply>, Error> {
            calls
                .iter()
                .map(|call| {
                    let Call::Tool { definition, input } = call else {
                        return Err(Error::Target);
                    };
                    self.tools
                        .run(&definition.direct, input, &mut self.app)
                        .map(Reply::Value)
                        .map_err(|_| Error::Backend)
                })
                .collect()
        }
    }

    #[test]
    fn code_mode_and_direct_calls_share_the_same_session_review() {
        let doc = service::schema(ROUTES);
        let api = Api::discover(&doc).unwrap();
        let mut bridge = Bridge {
            tools: workspace(&api),
            app: App::default(),
        };
        let catalog = Catalog::new(
            Tool::ALL
                .into_iter()
                .map(|tool| tool.definition(tool.path().into()))
                .collect(),
            false,
        )
        .unwrap();
        assert_eq!(catalog.direct(false).count(), 5);
        assert_eq!(catalog.nested().count(), 5);
        let limits = Limits {
            memory_bytes: 16 * 1024 * 1024,
            wire_bytes: 64 * 1024,
            calls: 5,
            parallel: 1,
            timeout: Duration::from_secs(10),
        };
        let reply = catalog
            .run(
                r#"
            const created = await opencode.worktree_create({name: "feature"})
            await opencode.session.rename({title: "Title"})
            return await opencode.session.move({directory: created.directory})
        "#,
                &limits,
                &Cancel::default(),
                &mut bridge,
            )
            .unwrap();
        assert_eq!(
            reply,
            json!({"sessionID":"ses_actor","directory":"/created","queued":true})
        );
        assert_eq!(bridge.app.reviews, ["create", "rename", "move"]);
        assert_eq!(bridge.tools.pending_move(), Some(("ses_actor", "/created")));
    }
}
