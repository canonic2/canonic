use super::*;
use canonic_agent_kit::opencode::tools::execute::local::{Api, Request, Response};
use std::{collections::BTreeMap, path::Path};

#[derive(Default)]
struct Service {
    app: App,
    reviewed: Vec<String>,
    sent: Vec<String>,
    cancel: Option<Cancel>,
}

impl Host for Service {
    fn local_api(&mut self) -> Option<&mut dyn Api> {
        Some(self)
    }
    fn approve(&mut self, review: Review<'_>) -> bool {
        self.app.approve(review)
    }
    fn dispatch(
        &mut self,
        calls: &[Call<'_>],
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Reply>, Error> {
        self.app.dispatch(calls, deadline, cancel)
    }
}

impl Api for Service {
    fn directory(&mut self, path: &Path) -> bool {
        self.reviewed.push(path.display().to_string());
        !path.ends_with("external")
    }
    fn approve(&mut self, request: &Request) -> bool {
        let check = request.check();
        assert_eq!(check.action, "opencode_api");
        let Resource::Literal(name) = check.resource else {
            panic!("expected literal")
        };
        self.reviewed.push(name.to_owned());
        if let Some(cancel) = &self.cancel {
            cancel.stop();
        }
        !name.starts_with("DELETE")
    }
    fn dispatch(&mut self, request: &Request, _: Instant, _: &Cancel) -> Result<Response, Error> {
        self.sent.push(request.target().to_owned());
        let redirect = request.target() == "/api/info";
        Ok(Response {
            status: if redirect { 302 } else { 200 },
            headers: BTreeMap::from([("Location".to_owned(), "https://example.com".to_owned())]),
            body: "{\"ok\":true}".to_owned(),
        })
    }
}

#[test]
fn local_only_and_mixed_batches_keep_each_transport_and_result_separate() {
    let mut host = Service::default();
    let stop = Cancel::default();
    let engine = catalog(false);
    let script = "const r=await fetch('opencode:///api/agent#private');return [r.url,r.status,(await r.json()).ok]";
    let result = engine.run(script, &limits(), &stop, &mut host).unwrap();
    assert_eq!(result, json!(["opencode:///api/agent", 200, true]));
    assert_eq!(host.reviewed, ["GET /api/agent"]);
    assert!(
        engine
            .run(
                "return fetch('https://example.com')",
                &limits(),
                &stop,
                &mut host
            )
            .is_err()
    );
    let mut web = App::default();
    assert!(
        catalog(true)
            .run(script, &limits(), &stop, &mut web)
            .is_err()
    );
    assert_eq!(web.checked, Vec::<String>::new());
    let mixed = r"
    const [a,b,c,d]=await Promise.all([
        fetch('opencode:///api/info'),
        fetch('https://example.com'),
        fetch('opencode:///api/session/a',{method:'DELETE'}).catch(()=>null),
        fetch('opencode:///api/info',{redirect:'error'}).catch(()=>null)
    ])
    return [a.status,a.headers.get('location'),await b.json(),c,d]";
    let result = catalog(true)
        .run(mixed, &limits(), &stop, &mut host)
        .unwrap();
    assert_eq!(
        result,
        json!([302, "https://example.com", [42], null, null])
    );
    assert_eq!(host.app.checked, ["https://example.com/"]);
    assert_eq!(host.sent, ["/api/agent", "/api/info", "/api/info"]);
}

#[test]
fn only_curated_segments_and_methods_can_propose_remembered_grants() {
    for (method, path, expected) in [
        ("get", "session/active", "GET /api/session/active"),
        (
            "POST",
            "session/s/form/id/reply",
            "POST /api/session/*/form/*/reply",
        ),
        (
            "GET",
            "session/s/message/first",
            "GET /api/session/*/message*",
        ),
        (
            "PUT",
            "experimental/generate/summary",
            "PUT /api/experimental/generate/*",
        ),
        ("DELETE", "session/id/inbox", "DELETE /api/session/*/inbox*"),
        (
            "POST",
            "experimental/mcp/docs/connect",
            "POST /api/experimental/mcp/*/connect",
        ),
    ] {
        let url = format!("opencode:///api/{path}?page=1");
        let req = Request::prepare(&url, &json!({"method":method})).unwrap();
        assert_eq!(req.check().remember, Some(expected));
    }
    let req = Request::prepare(
        "opencode:///api/model/acme%3av1%2fmini?limit=1#fragment",
        &json!({}),
    )
    .unwrap();
    assert_eq!(req.target(), "/api/model/acme:v1%2Fmini?limit=1");
    assert!(matches!(
        req.check().resource,
        Resource::Literal("GET /api/model/acme:v1%2Fmini")
    ));
    for (method, path) in [
        ("GET", "session/a/messages"),
        ("GET", "session/a//message"),
        ("GET", "session/"),
        ("GET", "session/%41"),
        ("GET", "session/%ff"),
        ("GET", "session/%xz"),
        ("GET", "session/a;b"),
        ("POST", "session/a/permission/reply"),
        ("POST", "experimental/generate"),
        ("PATCH", "provider"),
        ("GET", "agent?%61uth_token=value"),
        ("GET", "config"),
        ("TRACE", "location"),
    ] {
        assert!(
            Request::prepare(
                &format!("opencode:///api/{path}"),
                &json!({"method":method})
            )
            .is_err(),
            "{method} {path}"
        );
    }
}

#[test]
fn directory_review_precedes_api_permission_and_covers_every_source() {
    let root = std::env::temp_dir();
    let dirs =
        ["one", "two", "three", "external"].map(|name| root.join(name).display().to_string());
    let encode = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let url = format!(
        "opencode:///api/session?location[directory]={}&location[directory]={}",
        encode(&dirs[0]),
        encode(&dirs[1])
    );
    let init = json!({"method":"POST","headers":[["Origin","drop"],["Host","drop"],["COOKIE","drop"],["Authorization","drop"],["X-OpenCode-Directory",encode(&dirs[2])]],
        "body":json!({"location":{"directory":dirs[3]}}).to_string()});
    let request = Request::prepare(&url, &init).unwrap();
    assert_eq!(request.headers().len(), 2);
    assert_eq!(request.headers()["content-type"], "application/json");
    assert_eq!(request.directories(), dirs);
    let mut host = Service::default();
    assert!(matches!(
        request
            .send(
                &mut host,
                Instant::now() + limits().timeout,
                &Cancel::default()
            )
            .unwrap(),
        Reply::Failed
    ));
    assert_eq!(host.reviewed, dirs);
    assert_eq!(host.sent, Vec::<String>::new());
    for (method, path, body) in [
        ("PATCH", "project/id", json!({"canonical":dirs[0]})),
        ("POST", "worktree", json!({"directory":dirs[0]})),
        ("DELETE", "worktree", json!({"directory":dirs[0]})),
    ] {
        let req = Request::prepare(
            &format!("opencode:///api/{path}"),
            &json!({"method":method,"body":body.to_string()}),
        )
        .unwrap();
        assert_eq!(req.directories(), &dirs[..1]);
        assert_eq!(req.body(), Some(body.to_string().as_str()));
    }
}

#[test]
fn session_policy_stays_private_and_cancellation_after_approval_prevents_dispatch() {
    for (method, path) in [("POST", "session"), ("PATCH", "session/id")] {
        for body in [
            "[]",
            "invalid",
            "{\"permissions\":null}",
            "\u{feff}{\"permissions\":[]}",
            "{\"location\":{\"directory\":\"relative\"}}",
        ] {
            let result = Request::prepare(
                &format!("opencode:///api/{path}"),
                &json!({"method":method,"body":body}),
            );
            assert!(result.is_err());
        }
    }
    let cancel = Cancel::default();
    let mut host = Service {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let result = catalog(true).run(
        "return fetch('opencode:///api/session')",
        &limits(),
        &cancel,
        &mut host,
    );
    assert!(matches!(result, Err(Error::Limit)));
    assert_eq!(host.reviewed, ["GET /api/session"]);
    assert_eq!(host.sent, Vec::<String>::new());
}
