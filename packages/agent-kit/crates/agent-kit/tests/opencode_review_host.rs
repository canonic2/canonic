#![cfg(all(feature = "opencode", feature = "sessions", feature = "relay"))]
use canonic_agent_kit::{
    plugin::reviews::{Method, Service},
    sessions::Error,
};
use serde_json::{Value, json};
use std::future::{Future, ready};
#[cfg(unix)]
#[path = "support/opencode.rs"]
mod support;

#[derive(Default)]
struct App {
    idle: bool,
    denied: bool,
    change: Option<&'static str>,
    reads: usize,
    reviews: Vec<Value>,
    writes: Vec<Value>,
    detail: Value,
}

fn permission() -> Value {
    json!({"sessionID":"ses_peer","id":"per_1","action":"read","resources":["report"],"save":["report"]})
}

fn form() -> Value {
    json!({"sessionID":"ses_peer","id":"frm_1","title":"Region","fields":[{"key":"region","type":"string"}],"state":{"status":"pending"}})
}

impl Service for App {
    fn allowed(&mut self, _: Method, input: &Value, owner: Option<&Value>) -> bool {
        input["sessionID"] == "ses_peer" && owner.is_none_or(|v| v["projectID"] == "p")
    }

    fn loaded(&mut self, owner: &Value) -> impl Future<Output = Result<bool, Error>> + Send {
        assert_eq!(owner["location"]["directory"], "/other");
        ready(Ok(!self.idle))
    }

    fn approve(
        &mut self,
        _: Method,
        _: &Value,
        owner: &Value,
        detail: Option<&Value>,
    ) -> impl Future<Output = bool> + Send {
        assert_eq!(owner["location"]["directory"], "/other");
        self.reviews.push(detail.cloned().unwrap_or(Value::Null));
        ready(!self.denied)
    }

    fn call(
        &mut self,
        owner: Option<&Value>,
        operation: &'static str,
        input: &Value,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send {
        self.reads += 1;
        if operation == "session.get" {
            assert!(owner.is_none());
            assert_eq!(input, &json!({"sessionID":"ses_peer"}));
            let mut info =
                json!({"id":"ses_peer","location":{"directory":"/other"},"projectID":"p"});
            if !self.reviews.is_empty()
                && let Some(field) = self.change
            {
                info[field] = json!("changed");
                if field == "location" {
                    info[field] = json!({"directory":"/moved"});
                }
            }
            return ready(Ok(Some(info)));
        }
        let owner = owner.expect("must resolve an owner");
        assert_eq!(owner["location"]["directory"], "/other");
        assert_eq!(input["sessionID"], owner["id"]);
        let detail = match operation {
            "session.permission.get" | "session.form.get" => {
                if self.change == Some("detail") && !self.reviews.is_empty() {
                    self.detail["metadata"] = json!({"required":true});
                }
                self.detail.clone()
            }
            "session.form.list" => json!([form()]),
            "session.permission.list" => json!([permission()]),
            "session.form.create" => {
                self.writes.push(input.clone());
                form()
            }
            "session.form.cancel" | "session.form.reply" | "session.permission.reply" => {
                self.writes.push(input.clone());
                return ready(Ok(None));
            }
            _ => panic!("unexpected operation {operation}"),
        };
        ready(Ok(Some(detail)))
    }
}

fn run(future: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(future);
}

#[test]
fn idle_lists_and_unauthorized_requests_do_not_load_services() {
    run(async {
        let mut app = App {
            idle: true,
            ..App::default()
        };
        for method in [Method::ListForms, Method::ListPermissions] {
            let input = json!({"sessionID":"ses_peer"});
            assert_eq!(
                method.invoke(&[input], &mut app).await.unwrap(),
                Some(json!([]))
            );
            for invalid in [
                json!({"sessionID":"ses_other"}),
                json!({"sessionID":"ses_peer","location":{"directory":"/other"}}),
            ] {
                assert!(method.invoke(&[invalid], &mut app).await.is_err());
            }
        }
        assert_eq!(app.reads, 2);
        assert_eq!(app.reviews, [] as [Value; 0]);
    });
}

#[test]
fn stale_or_withheld_permissions_never_write_a_grant() {
    run(async {
        let args = [
            json!({"sessionID":"ses_peer","requestID":"per_1","decision":"always","message":"reviewed"}),
        ];
        for change in [
            "location",
            "parentID",
            "projectID",
            "permissions",
            "detail",
            "denied",
            "foreign",
            "required",
            "empty",
            "otherID",
        ] {
            let mut app = App {
                change: Some(change),
                denied: change == "denied",
                detail: permission(),
                ..App::default()
            };
            match change {
                "foreign" => app.detail["sessionID"] = json!("ses_wrong"),
                "required" => app.detail["metadata"] = json!({"required":true}),
                "empty" => app.detail["save"] = json!([]),
                "otherID" => app.detail["id"] = json!("per_2"),
                _ => {}
            }
            assert!(
                Method::Decide.invoke(&args, &mut app).await.is_err(),
                "{change}"
            );
            assert_eq!(app.writes, [] as [Value; 0]);
        }
        let mut app = App {
            detail: permission(),
            ..App::default()
        };
        assert_eq!(Method::Decide.invoke(&args, &mut app).await.unwrap(), None);
        assert_eq!(app.reviews, [permission()]);
        assert_eq!(app.writes, args);
    });
}

#[test]
fn settlements_remain_readable_but_cannot_be_answered_twice() {
    run(async {
        let mut app = App {
            detail: form(),
            ..App::default()
        };
        let answer = json!({"sessionID":"ses_peer","formID":"frm_1","answer":{"region":"west"}});
        let cancel = json!({"sessionID":"ses_peer","formID":"frm_1","message":"later"});
        for (method, input) in [
            (Method::Answer, answer.clone()),
            (Method::Cancel, cancel.clone()),
        ] {
            assert_eq!(method.invoke(&[input], &mut app).await.unwrap(), None);
        }
        assert_eq!(app.writes, [answer, cancel.clone()]);
        assert_eq!(app.reviews, [form(), form()]);
        app.detail["state"] = json!({"status":"cancelled","message":"later"});
        let read = [json!({"sessionID":"ses_peer","formID":"frm_1"})];
        assert_eq!(
            Method::GetForm.invoke(&read, &mut app).await.unwrap(),
            Some(app.detail.clone())
        );
        assert!(Method::Cancel.invoke(&[cancel], &mut app).await.is_err());
        assert_eq!(app.writes.len(), 2);
        let mut foreign = form();
        foreign["sessionID"] = json!("ses_other");
        app.detail = foreign;
        assert!(Method::GetForm.invoke(&read, &mut app).await.is_err());
    });
}

#[cfg(unix)]
#[test]
fn a_reviewed_plugin_uses_only_the_selected_methods_for_the_session_owner() {
    use canonic_agent_kit::plugin::{Host, Plugin};
    use std::{path::Path, sync::Arc};
    use tokio::sync::Mutex;

    support::runtime().block_on(async {
        let home = tempfile::tempdir().unwrap();
        let app = Arc::new(Mutex::new(App {
            detail: permission(),
            ..App::default()
        }));
        let mut host = Host::default();
        for method in [
            Method::ListForms,
            Method::CreateForm,
            Method::ListPermissions,
            Method::GetPermission,
            Method::Decide,
        ] {
            let peer = app.clone();
            host.provide(method.name(), move |args| {
                let peer = peer.clone();
                async move {
                    let mut service = peer.lock().await;
                    method.invoke(&args, &mut *service).await
                }
            })
            .unwrap();
        }
        let mut plugin = Plugin::open_with(
            support::node(home.path()),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-reviews.mjs"),
            "example.reviews",
            json!({}),
            json!({"directory":"/here"}),
            support::limits(),
            host,
        )
        .await
        .unwrap();
        let result = plugin.hook("session.context", json!({})).await.unwrap();
        assert_eq!(
            result,
            json!({"form":"frm_1","pending":"frm_1","resource":"report","unavailable":true})
        );
        plugin.close().await.unwrap();
        let state = app.lock().await;
        assert_eq!(state.reviews, [Value::Null, permission()]);
        assert_eq!(state.writes.len(), 2);
        assert_eq!(
            state.writes[1],
            json!({"sessionID":"ses_peer","requestID":"per_1","decision":"once"})
        );
    });
}
