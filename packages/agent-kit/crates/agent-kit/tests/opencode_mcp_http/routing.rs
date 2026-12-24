use super::*;
use canonic_agent_kit::opencode::mcp::{Endpoint, Mode};

const DIRECT: &str = "https://example.com/mcp?codemode=false";

#[test]
fn direct_negotiation_is_optional_and_does_not_change_the_account_endpoint() {
    for address in [
        "http://localhost/mcp",
        "http://127.0.0.2/mcp",
        "http://[::1]/mcp",
        "https://service.googleapis.com/mcp",
        "https://api.zohomcp.eu/mcp",
        "https://mcp.dropbox.com/mcp",
        "https://agenttools.wolfram.com/mcp",
        "https://mcp.launchdarkly.com/mcp",
        "https://example.com/mcp?codemode=true",
        "https://example.com/mcp?code%6dode=false",
    ] {
        assert_eq!(
            plan(address, &json!({}))
                .with_direct_tools()
                .transport_url(),
            Some(address)
        );
    }
    let mut base = plan(URL, &json!({}));
    assert_eq!(base.transport_url(), Some(URL));
    let alternate = base.with_direct_tools();
    assert_eq!(alternate.transport_url(), Some(DIRECT));
    assert!(matches!(alternate.endpoint(),Endpoint::Remote{url,..} if url==URL));
    base.codemode = false;
    assert_eq!(base.with_direct_tools().transport_url(), Some(URL));
    assert_eq!(
        plan("https://example.com/mcp?a=1&a=two", &json!({}))
            .with_direct_tools()
            .transport_url(),
        Some("https://example.com/mcp?a=1&a=two&codemode=false")
    );
}

struct Server {
    status: u16,
    requests: Rc<RefCell<Vec<String>>>,
}

impl Host for Server {
    type Body = Cursor<Vec<u8>>;
    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        self.requests.borrow_mut().push(request.url.to_owned());
        let frame: Value = serde_json::from_slice(&request.body).expect("JSON");
        if request.url == DIRECT && self.status != 200 {
            assert_eq!(frame["method"], "server/discover");
            return Ok(response(
                self.status,
                "text/plain",
                b"unsupported query".to_vec(),
            ));
        }
        assert_eq!(frame["method"], "server/discover");
        Ok(message(
            200,
            &rpc::success(
                frame["id"].clone(),
                json!({
                    "supportedVersions":["2026-07-28"],"capabilities":{}
                }),
            ),
        ))
    }
}

#[test]
fn only_reviewed_startup_rejections_open_a_fresh_original_connection() {
    for status in [400, 404, 401, 403, 429, 503] {
        for allow in [false, true] {
            let mut base = plan(URL, &json!({}));
            base.mode = Mode::Discover;
            let alternate = base.with_direct_tools();
            let requests = Rc::new(RefCell::new(Vec::new()));
            let mut reviews = Vec::new();
            let mut peers = pool();
            let outcome = peers.acquire(
                &alternate,
                &scope(),
                |attempt| {
                    let target = attempt.plan.transport_url().expect("HTTP target");
                    reviews.push(target.to_owned());
                    target == DIRECT || allow
                },
                |attempt| {
                    Http::new(
                        attempt.plan,
                        Server {
                            status,
                            requests: requests.clone(),
                        },
                    )
                },
            );
            if matches!(status, 400 | 404) {
                assert_eq!(reviews, [DIRECT, URL]);
                if allow {
                    let active = outcome.expect("fallback");
                    assert_eq!(*requests.borrow(), [DIRECT, URL]);
                    let shared = peers
                        .acquire(&base, &scope(), |attempt| attempt.reuse, |_| panic!())
                        .expect("same original address");
                    assert!(active.shared_with(&shared));
                    let direct = peers
                        .acquire(
                            &alternate,
                            &scope(),
                            |attempt| !attempt.reuse,
                            |attempt| {
                                Http::new(
                                    attempt.plan,
                                    Server {
                                        status: 200,
                                        requests: requests.clone(),
                                    },
                                )
                            },
                        )
                        .expect("separate direct dial");
                    assert!(!active.shared_with(&direct));
                    assert_eq!(*requests.borrow(), [DIRECT, URL, DIRECT]);
                    continue;
                }
                assert!(matches!(outcome, Err(Error::Denied)));
            } else {
                assert_eq!(reviews, [DIRECT]);
                assert!(matches!(outcome, Err(Error::Negotiation)));
            }
            assert_eq!(*requests.borrow(), [DIRECT]);
        }
    }
}
