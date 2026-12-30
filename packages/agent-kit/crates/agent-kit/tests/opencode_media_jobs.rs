#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::{
    dispatch::workflow::{Status, Store},
    opencode::{
        api::{
            Api, Error, Location, Request, Response,
            catalog::{
                Catalog,
                media::{Artifact, Host, Limits, Options, Plan, Stage},
            },
        },
        config::Settings,
        models::{Binding, Selection},
        tools::media::{Input, Kind},
    },
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

#[path = "fixtures/service.rs"]
mod service;

const ROUTES: &[service::Route] = &[
    (
        "model.list",
        "get",
        "/api/model",
        "location types",
        false,
        200,
    ),
    (
        "experimental.generate.image",
        "post",
        "/api/experimental/generate/image",
        "",
        true,
        200,
    ),
    (
        "experimental.generate.video.create",
        "post",
        "/api/experimental/generate/video",
        "",
        true,
        200,
    ),
    (
        "experimental.generate.video.get",
        "get",
        "/api/experimental/generate/video/{id}",
        "",
        false,
        200,
    ),
    (
        "provider.list",
        "get",
        "/api/provider",
        "location",
        false,
        200,
    ),
    (
        "integration.list",
        "get",
        "/api/integration",
        "location",
        false,
        200,
    ),
];

const LIMITS: Limits = Limits {
    references: 5,
    output: 16,
};
const VIDEO: &str = "video_0123456789ab0123456789ABCD";

fn location<'a>(api: &'a Api<'a>, path: &Path) -> Location<'a> {
    api.location(None, |_| {
        Ok(Response {
            status: 200,
            body: Some(json!({"directory":path,
        "project":{"id":"p","directory":path,"canonical":path}})),
        })
    })
    .expect("test location")
}

fn catalog<'a>(scope: &Location<'a>) -> Catalog<'a> {
    scope
        .catalog(&["image", "video"], &["test"], |request| {
            let data = match request.path.as_str() {
                "/api/provider" => json!([{"id":"test","activation":"enabled"}]),
                "/api/integration" => json!([{"id":"test","connections":[
                {"type":"credential","id":"one"},{"type":"credential","id":"two"}]}]),
                "/api/model" => json!([
                    {"providerID":"test","id":"plain","modelID":"a","enabled":true,"type":"image",
                        "capabilities":{"input":["text"]}},
                    {"providerID":"test","id":"edit","modelID":"b","enabled":true,"type":"image",
                        "capabilities":{"input":["text","image"]},"variants":[{"id":"fast"}]},
                    {"providerID":"test","id":"clip","modelID":"c","enabled":true,"type":"video",
                        "capabilities":{"input":["text","image"]}}
                ]),
                _ => return Err(Error::Parameters),
            };
            Ok(Response {
                status: 200,
                body: Some(json!({"data":data,"location":{"directory":scope.directory()}})),
            })
        })
        .expect("media catalog")
}

fn plan<'a>(
    catalog: &Catalog<'a>,
    kind: Kind,
    args: Value,
    account: &str,
) -> Result<Plan<'a>, Error> {
    let settings = Settings::resolve([]).expect("settings");
    let choices = ["plain", "edit", "clip"].map(|model| Selection {
        provider: "test",
        model,
        variant: (model == "edit").then_some("fast"),
        binding: Binding::Credential(account),
    });
    let config = json!({"experimental":{"image_generate":{"model":"test/plain"},
        "video_generate":{"model":"test/clip","duration":8}}});
    let options = Options {
        models: &choices,
        session: "ses_media",
        default_path: Path::new("generated"),
        worktree: None,
        settings: &config,
    };
    catalog.media(
        Input::parse(kind, args).expect("input"),
        &options,
        settings.policies(),
        |path, _| Ok(path.into()),
    )
}

#[derive(Default)]
struct Local {
    deny: Option<Stage>,
    reads: Vec<PathBuf>,
    requests: Vec<Request>,
    replies: VecDeque<Value>,
    retained: Vec<Vec<u8>>,
    published: Vec<PathBuf>,
    notifications: Vec<(String, Option<PathBuf>)>,
    effects: Vec<String>,
}

impl Host for Local {
    fn approve(&mut self, _: &Plan<'_>, stage: Stage) -> bool {
        Some(stage) != self.deny
    }
    fn read(&mut self, path: &Path, _: usize) -> Result<(String, Vec<u8>), Error> {
        self.reads.push(path.into());
        Ok(("image/png".into(), vec![1, 2]))
    }
    fn send(&mut self, operation: &str, request: Request) -> Result<Response, Error> {
        if request.method == "POST" {
            self.effects.push(operation.into());
        }
        self.requests.push(request);
        let data = self.replies.pop_front().ok_or(Error::Transport)?;
        Ok(Response {
            status: 200,
            body: Some(json!({"data":data})),
        })
    }
    fn retain(&mut self, _: &str, mime: &str, bytes: &[u8]) -> Result<String, Error> {
        assert_eq!(mime, "image/png");
        self.retained.push(bytes.into());
        Ok("staged".into())
    }
    fn publish(
        &mut self,
        operation: &str,
        path: &Path,
        artifact: Artifact<'_>,
    ) -> Result<(), Error> {
        self.effects.push(operation.into());
        match artifact {
            Artifact::Image {
                token,
                sha256,
                mime,
                bytes,
            } => {
                assert_eq!((token, bytes, mime), ("staged", 3, "image/png"));
                assert_eq!(sha256.len(), 64);
            }
            Artifact::Video { blob, mime, bytes } => {
                assert_eq!((blob, mime, bytes), ("blob_one", "video/mp4", 10));
            }
        }
        self.published.push(path.into());
        Ok(())
    }
    fn notify(&mut self, operation: &str, session: &str, path: Option<&Path>) -> Result<(), Error> {
        self.effects.push(operation.into());
        self.notifications
            .push((session.into(), path.map(Path::to_owned)));
        Ok(())
    }
}

#[test]
fn model_admission_and_reference_approval_precede_any_disclosure() {
    let root = tempfile::tempdir().unwrap();
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api, root.path());
    let catalog = catalog(&scope);
    let request = json!({"prompt":"update","images":["src.png"],"path":"dst.png"});
    let mut explicit = request.clone();
    explicit["model"] = "test/plain".into();
    assert!(plan(&catalog, Kind::Image, explicit, "one").is_err());
    assert!(plan(&catalog, Kind::Image, request.clone(), "missing").is_err());
    assert!(
        plan(
            &catalog,
            Kind::Image,
            json!({"prompt":"edit","path":"src","images":["src"]}),
            "one"
        )
        .is_err()
    );
    assert!(Input::parse(Kind::Image, json!({"prompt":"edit","headers":{}})).is_err());
    let media = plan(&catalog, Kind::Image, request, "one").unwrap();
    assert_eq!(media.model(), "test/edit#fast");
    assert_eq!(
        media
            .checks()
            .iter()
            .map(|check| check.action)
            .collect::<Vec<_>>(),
        ["generate_image", "read", "edit"]
    );
    let store = Store::new(root.path().canonicalize().unwrap()).unwrap();
    let mut host = Local {
        deny: Some(Stage::Submit),
        ..Local::default()
    };
    let queued = media.enqueue(&store, "call", &mut host).unwrap();
    assert!(media.advance(&store, &queued, LIMITS, &mut host).is_err());
    assert_eq!(host.reads.len(), 0);
    host.deny = None;
    let small = Limits {
        references: 1,
        ..LIMITS
    };
    assert!(media.advance(&store, &queued, small, &mut host).is_err());
    assert_eq!(host.requests.len(), 0);
    scope.invalidate();
    assert!(media.advance(&store, &queued, LIMITS, &mut host).is_err());
    assert_eq!(host.reads.len(), 1);
}

#[test]
fn restart_uses_the_staged_image_and_preserves_session_path_and_caller_choice() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let catalog = catalog(&location(&api, &root));
    let args = json!({"prompt":"make","images":["ref.png"],"path":"icon.png"});
    let media = plan(&catalog, Kind::Image, args.clone(), "one").unwrap();
    let mut host = Local::default();
    host.replies.push_back(
        json!({"images":[{"type":"image","mime":"image/png","name":"other","data":"AQID"}]}),
    );
    let store = Store::new(root.clone()).unwrap();
    let ready = media.enqueue(&store, "task", &mut host).unwrap();
    let submitted = media.advance(&store, &ready, LIMITS, &mut host).unwrap();
    assert_eq!(host.retained, [vec![1, 2, 3]]);
    let body = host.requests[0].body.as_ref().unwrap();
    assert_eq!(
        body["model"],
        json!({"providerID":"test","id":"edit","variant":"fast"})
    );
    assert_eq!(body["images"], json!([{"data":"AQI=","mime":"image/png"}]));
    assert!(body.get("path").is_none());
    assert!(media.advance(&store, &ready, LIMITS, &mut host).is_err());
    let store = Store::new(root.clone()).unwrap();
    let changed = plan(&catalog, Kind::Image, args.clone(), "two").unwrap();
    assert!(changed.enqueue(&store, "task", &mut host).is_err());
    assert!(
        changed
            .advance(&store, &submitted, LIMITS, &mut host)
            .is_err()
    );
    let restored = plan(&catalog, Kind::Image, args, "one").unwrap();
    let receipt = restored.enqueue(&store, "task", &mut host).unwrap();
    let saved = restored
        .advance(&store, &receipt, LIMITS, &mut host)
        .unwrap();
    let completed = restored.advance(&store, &saved, LIMITS, &mut host).unwrap();
    assert_eq!(completed.status(), &Status::Completed);
    assert_eq!(host.published, [root.join("icon.png")]);
    assert_eq!(
        host.notifications,
        [("ses_media".into(), Some(root.join("icon.png")))]
    );
    assert_eq!(host.requests.len(), 1);
    host.effects.sort();
    host.effects.dedup();
    assert_eq!(host.effects.len(), 3);
}

#[test]
fn uncertain_admission_is_never_repeated_and_cancellation_stops_queued_work() {
    let root = tempfile::tempdir().unwrap();
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let catalog = catalog(&location(&api, root.path()));
    let media = plan(&catalog, Kind::Image, json!({"prompt":"draw"}), "one").unwrap();
    let store = Store::new(root.path().canonicalize().unwrap()).unwrap();
    let mut host = Local::default();
    let ready = media.enqueue(&store, "lost", &mut host).unwrap();
    assert!(media.advance(&store, &ready, LIMITS, &mut host).is_err());
    let receipt = media.enqueue(&store, "lost", &mut host).unwrap();
    assert_eq!(receipt.status(), &Status::Running);
    assert!(media.advance(&store, &receipt, LIMITS, &mut host).is_err());
    let ready = media.enqueue(&store, "stop", &mut host).unwrap();
    store.control(&ready, Status::Cancelled).unwrap();
    assert!(media.advance(&store, &ready, LIMITS, &mut host).is_err());
    assert_eq!(host.requests.len(), 1);
}

#[test]
fn untrusted_media_metadata_cannot_select_another_session_or_exceed_limits() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().canonicalize().unwrap()).unwrap();
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let catalog = catalog(&location(&api, temp.path()));
    let media = plan(&catalog, Kind::Video, json!({"prompt":"clip"}), "one").unwrap();
    let mut host = Local::default();
    host.replies
        .push_back(json!({"id":VIDEO,"status":"running"}));
    let ready = media.enqueue(&store, "clip", &mut host).unwrap();
    let submitted = media.advance(&store, &ready, LIMITS, &mut host).unwrap();
    for (session, size) in [("ses_other", 1), ("ses_media", 17)] {
        host.replies
            .push_back(json!({"id":VIDEO,"status":"completed","blobs":[{
                "type":"video","mime":"video/mp4","bytes":size,"id":"blob_one","sessionID":session
            }]}));
        assert!(
            media
                .advance(&store, &submitted, LIMITS, &mut host)
                .is_err()
        );
    }
    let image = plan(&catalog, Kind::Image, json!({"prompt":"draw"}), "one").unwrap();
    host.replies
        .push_back(json!({"images":[{"type":"image","mime":"image/png","data":"AQID"}]}));
    let ready = image.enqueue(&store, "image", &mut host).unwrap();
    assert!(
        image
            .advance(
                &store,
                &ready,
                Limits {
                    output: 2,
                    ..LIMITS
                },
                &mut host
            )
            .is_err()
    );
    assert_eq!(host.retained.len(), 0);
    assert_eq!(host.published.len(), 0);
    assert_eq!(host.notifications.len(), 0);
}

#[test]
fn video_polls_without_restarting_and_delivers_the_saved_path_or_failure() {
    let root = tempfile::tempdir().unwrap();
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let catalog = catalog(&location(&api, root.path()));
    let store = Store::new(root.path().canonicalize().unwrap()).unwrap();
    for success in [true, false] {
        let mut host = Local::default();
        let mut args = json!({"prompt":"animate","start":"source.png","sound":false});
        if success {
            args["duration"] = 4.into();
        }
        let media = plan(&catalog, Kind::Video, args, "one").unwrap();
        let pending = json!({"id":VIDEO,"status":"running"});
        let done = if success {
            json!({"id":VIDEO,"status":"completed","blobs":[{"type":"video","id":"blob_one","bytes":10,"mime":"video/mp4"}]})
        } else {
            json!({"id":VIDEO,"status":"error","reason":"other","error":"private"})
        };
        host.replies.extend([pending.clone(), pending, done]);
        let key = if success { "saved" } else { "failure" };
        let ready = media.enqueue(&store, key, &mut host).unwrap();
        let sent = media.advance(&store, &ready, LIMITS, &mut host).unwrap();
        let body = host.requests[0].body.as_ref().unwrap();
        assert_eq!(body["duration"], if success { 4 } else { 8 });
        assert_eq!(body["start"]["data"], "AQI=");
        let poll = media.advance(&store, &sent, LIMITS, &mut host).unwrap();
        assert_eq!(poll.revision(), sent.revision());
        let outcome = media.advance(&store, &poll, LIMITS, &mut host).unwrap();
        let finished = media.advance(&store, &outcome, LIMITS, &mut host).unwrap();
        assert_eq!(finished.status(), &Status::Completed);
        assert_eq!(host.published.len(), usize::from(success));
        assert_eq!(host.notifications[0].1.is_some(), success);
        assert_eq!(
            host.requests.iter().map(|r| r.method).collect::<Vec<_>>(),
            ["POST", "GET", "GET"]
        );
    }
}
